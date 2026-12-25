use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use serde::Deserialize;
use serde::de::{SeqAccess, Visitor};

use crate::buffer::BufferTextStyle;
use crate::runtime::{LayoutTabSpec, Runtime};
use crate::theme;
use crate::vm::{Value, format_lisp_value};

use super::{
    DEFAULT_UI_ZOOM, MAX_TEXT_ZOOM, MAX_UI_ZOOM, MIN_TEXT_ZOOM, MIN_UI_ZOOM, step_ui_zoom_factor,
};

#[derive(Clone, Debug, Deserialize)]
struct TensorAssetHeader {
    shape: Vec<u64>,
    #[serde(deserialize_with = "deserialize_data_length")]
    data: usize,
    #[serde(default, deserialize_with = "deserialize_optional_string")]
    kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_string")]
    layout: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_string")]
    source: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_positive_u64")]
    waves_per_set: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_strings")]
    sets: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_optional_strings")]
    wave_names: Option<Vec<String>>,
}

fn deserialize_data_length<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct DataLengthVisitor;
    impl<'de> Visitor<'de> for DataLengthVisitor {
        type Value = usize;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a flat array of finite numbers")
        }

        fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut length = 0usize;
            while let Some(value) = sequence.next_element::<f64>()? {
                if !value.is_finite() {
                    return Err(serde::de::Error::custom("tensor data must be finite"));
                }
                length = length
                    .checked_add(1)
                    .ok_or_else(|| serde::de::Error::custom("tensor data is too large"))?;
            }
            Ok(length)
        }
    }

    deserializer.deserialize_seq(DataLengthVisitor)
}

fn deserialize_optional_string<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_str().map(str::to_string))
}

fn deserialize_optional_positive_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_u64().filter(|value| *value > 0))
}

fn deserialize_optional_strings<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    let Some(values) = value.as_array() else {
        return Ok(None);
    };
    let Some(strings) = values
        .iter()
        .map(|value| value.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    Ok(Some(strings))
}

#[derive(Clone)]
struct CachedAssetMetadata {
    modified: SystemTime,
    header: Option<TensorAssetHeader>,
}

/// `set-buffer-footer` (`top` false) and `set-buffer-header` (`top` true).
fn buffer_band_native(
    args: Vec<Value>,
    ctx: &mut crate::runtime::NativeContext,
    native: &str,
    top: bool,
) -> crate::runtime::NativeResult {
    let Some(Value::String(buffer)) = args.first() else {
        return Err(format!("{native}: expected a buffer name"));
    };
    let footer = match args.get(1) {
        Some(Value::String(name)) => name.clone(),
        Some(Value::Nil) | None => {
            ctx.set_buffer_footer(buffer.clone(), None, top);
            return Ok(Value::Bool(true));
        }
        Some(other) => {
            return Err(format!(
                "{native}: expected a footer buffer name or nil, got {other:?}"
            ));
        }
    };
    let mut spec = crate::runtime::FooterSpec {
        buffer: footer,
        rows: 2.0,
        auto_rows: false,
        max_rows: 8.0,
        background_color_name: None,
    };
    let mut rest = args.iter().skip(2);
    while let Some(key) = rest.next() {
        let (Value::Keyword(key), Some(value)) = (key, rest.next()) else {
            return Err(format!("{native}: options are :keyword value pairs"));
        };
        match (key.as_str(), value) {
            ("rows", Value::Number(n)) => spec.rows = (*n as f32).max(0.0),
            ("rows", Value::Keyword(mode)) if mode == "auto" => {
                spec.auto_rows = true;
                spec.rows = spec.rows.min(1.0);
            }
            ("min-rows", Value::Number(n)) => spec.rows = (*n as f32).max(0.0),
            ("max-rows", Value::Number(n)) => spec.max_rows = (*n as f32).max(0.0),
            ("background-color", Value::Keyword(name) | Value::String(name)) => {
                spec.background_color_name = Some(name.clone());
            }
            ("background-color", Value::Nil) => {}
            _ => return Err(format!("{native}: bad option :{key}")),
        }
    }
    ctx.set_buffer_footer(buffer.clone(), Some(spec), top);
    Ok(Value::Bool(true))
}

fn asset_metadata_cache() -> &'static Mutex<HashMap<PathBuf, CachedAssetMetadata>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedAssetMetadata>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn load_asset_metadata(path: &Path) -> Option<TensorAssetHeader> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    if let Ok(cache) = asset_metadata_cache().lock() {
        if let Some(cached) = cache.get(path).filter(|cached| cached.modified == modified) {
            return cached.header.clone();
        }
    }

    // Buffered: serde_json::from_reader over a raw File reads one byte per
    // syscall, and counting the tensor's `data` elements walks the whole
    // array even though only the header survives.
    let header = std::fs::File::open(path)
        .ok()
        .and_then(|file| {
            serde_json::from_reader::<_, TensorAssetHeader>(std::io::BufReader::new(file)).ok()
        })
        .filter(|header| {
            !header.shape.is_empty()
                && header.shape.iter().all(|dimension| *dimension > 0)
                && header
                    .shape
                    .iter()
                    .try_fold(1usize, |product, dimension| {
                        usize::try_from(*dimension)
                            .ok()
                            .and_then(|dimension| product.checked_mul(dimension))
                    })
                    == Some(header.data)
        });
    if let Ok(mut cache) = asset_metadata_cache().lock() {
        cache.insert(
            path.to_path_buf(),
            CachedAssetMetadata {
                modified,
                header: header.clone(),
            },
        );
    }
    header
}

/// Resolve an `@options` asset reference to its label list for `key`, using
/// the same resolution and cached header parse as the `asset-metadata`
/// native. `base` is the compile's registered asset source root (draft dir);
/// without one the reference resolves through the shared library precedence.
/// The host uses this to bake tensor-backed option labels into an Enum param
/// descriptor at manifest load, matching the compile the labels came from.
pub fn asset_option_labels(
    reference: &str,
    base: Option<&Path>,
    key: &str,
) -> Option<Vec<String>> {
    let path = match base {
        Some(base) => crate::widget_render::patcher::resolve_registered_asset_reference(
            reference, base,
        ),
        None => crate::widget_render::patcher::resolve_asset_reference(reference, None),
    }?;
    let header = load_asset_metadata(&path)?;
    match key {
        "sets" => header.sets,
        "wave-names" | "wave_names" => header.wave_names,
        _ => None,
    }
    .filter(|labels| !labels.is_empty())
}

/// A tensor asset's header metadata, as the `asset-metadata` native reports
/// it: the declared fields (`None` when undeclared), the wave count, the
/// grouping and the labels (truncated to the set and wave counts).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AssetMetadata {
    pub shape: Vec<u64>,
    pub kind: Option<String>,
    pub layout: Option<String>,
    pub source: Option<String>,
    pub wave_count: usize,
    pub waves_per_set: Option<usize>,
    pub set_count: usize,
    pub sets: Option<Vec<String>>,
    pub wave_names: Option<Vec<String>>,
}

impl From<TensorAssetHeader> for AssetMetadata {
    fn from(header: TensorAssetHeader) -> Self {
        let wave_count = header.shape[1..]
            .iter()
            .try_fold(1usize, |product, dimension| {
                usize::try_from(*dimension)
                    .ok()
                    .and_then(|dimension| product.checked_mul(dimension))
            })
            .expect("validated tensor shape product");
        let waves_per_set = header
            .waves_per_set
            .and_then(|value| usize::try_from(value).ok());
        let set_count = match waves_per_set {
            Some(value) => (wave_count / value).max(1),
            // `waves_per_set` is independently optional: with no grouping declared,
            // the declared label list itself is the set count. Never truncate valid labels.
            None => header
                .sets
                .as_ref()
                .map(|sets| sets.len())
                .unwrap_or(1)
                .max(1),
        };
        let truncate = |labels: Option<Vec<String>>, limit: usize| {
            labels.map(|labels| labels.into_iter().take(limit).collect())
        };
        Self {
            shape: header.shape,
            kind: header.kind,
            layout: header.layout,
            source: header.source,
            wave_count,
            waves_per_set,
            set_count,
            sets: truncate(header.sets, set_count),
            wave_names: truncate(header.wave_names, wave_count),
        }
    }
}

impl AssetMetadata {
    /// The `asset-metadata` native's map (an undeclared field nil).
    pub fn value(&self) -> Value {
        fn cell(value: Value) -> Rc<RefCell<Value>> {
            Rc::new(RefCell::new(value))
        }
        fn list(values: impl IntoIterator<Item = Value>) -> Value {
            Value::List(values.into_iter().map(cell).collect())
        }
        fn optional_string(value: &Option<String>) -> Value {
            value.clone().map(Value::String).unwrap_or(Value::Nil)
        }
        fn optional_strings(value: &Option<Vec<String>>) -> Value {
            value
                .as_ref()
                .map(|values| list(values.iter().cloned().map(Value::String)))
                .unwrap_or(Value::Nil)
        }
        let shape = self
            .shape
            .iter()
            .map(|dimension| Value::Number(*dimension as f64));
        let fields = HashMap::from([
            ("shape".to_string(), cell(list(shape))),
            ("kind".to_string(), cell(optional_string(&self.kind))),
            ("layout".to_string(), cell(optional_string(&self.layout))),
            ("source".to_string(), cell(optional_string(&self.source))),
            (
                "wave-count".to_string(),
                cell(Value::Number(self.wave_count as f64)),
            ),
            (
                "waves-per-set".to_string(),
                cell(
                    self.waves_per_set
                        .map(|value| Value::Number(value as f64))
                        .unwrap_or(Value::Nil),
                ),
            ),
            (
                "set-count".to_string(),
                cell(Value::Number(self.set_count as f64)),
            ),
            ("sets".to_string(), cell(optional_strings(&self.sets))),
            (
                "wave-names".to_string(),
                cell(optional_strings(&self.wave_names)),
            ),
        ]);
        Value::Map(fields)
    }
}

/// Resolve an asset reference against the draft root and shared library
/// precedence, returning its metadata (`None` when missing or invalid). Lets
/// the host present selected-asset metadata without a Lisp round-trip.
pub fn asset_metadata(reference: &str, draft_root: Option<&Path>) -> Option<AssetMetadata> {
    let path = crate::widget_render::patcher::resolve_asset_reference(reference, draft_root)?;
    load_asset_metadata(&path).map(AssetMetadata::from)
}

/// [`asset_metadata`] as the `asset-metadata` native's Lisp map (Nil when
/// missing or invalid).
pub fn asset_metadata_lisp_value(reference: &str, draft_root: Option<&Path>) -> Value {
    asset_metadata(reference, draft_root).map_or(Value::Nil, |metadata| metadata.value())
}

fn asset_metadata_value(header: TensorAssetHeader) -> Value {
    AssetMetadata::from(header).value()
}

fn parse_layout_tabs(value: &Value, primary_name: &str) -> Result<Vec<LayoutTabSpec>, String> {
    let Value::List(entries) = value else {
        return Err(":tabs expects a list of (label buffer-name ...) entries".to_string());
    };
    let mut tabs = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry = entry.borrow();
        let Value::List(parts) = &*entry else {
            return Err(":tabs entries must be lists".to_string());
        };
        let Some(label) = parts.first().and_then(|value| match &*value.borrow() {
            Value::String(label) => Some(label.clone()),
            _ => None,
        }) else {
            return Err(":tabs entry label must be a string".to_string());
        };
        let Some(buffer_name) = parts.get(1).and_then(|value| match &*value.borrow() {
            Value::String(name) => Some(name.clone()),
            _ => None,
        }) else {
            return Err(":tabs entry buffer name must be a string".to_string());
        };
        let mut on_close = None;
        let mut on_select = None;
        let mut icon = None;
        let mut icon_fill = None;
        let mut option_index = 2;
        while option_index < parts.len() {
            let key = parts[option_index].borrow();
            let Value::Keyword(keyword) = &*key else {
                return Err(":tabs entry options must be keyword/value pairs".to_string());
            };
            let Some(value) = parts.get(option_index + 1) else {
                return Err(format!(":tabs entry option :{keyword} is missing a value"));
            };
            match keyword.as_str() {
                "on-close" => on_close = Some(value.borrow().clone()),
                "on-select" => on_select = Some(value.borrow().clone()),
                "icon" => {
                    icon = match &*value.borrow() {
                        Value::Nil => None,
                        Value::String(name) | Value::Symbol(name) => {
                            Some(name.clone()).filter(|name| !name.is_empty())
                        }
                        _ => return Err(":tabs entry :icon expects a defwidget name".to_string()),
                    }
                }
                "icon-fill" => {
                    icon_fill = match &*value.borrow() {
                        Value::Nil => None,
                        color => Some(crate::ui::theme::parse_color_value(color).ok_or_else(
                            || ":tabs entry :icon-fill expects a color".to_string(),
                        )?),
                    }
                }
                _ => return Err(format!("unknown :tabs entry option :{keyword}")),
            }
            option_index += 2;
        }
        tabs.push(LayoutTabSpec {
            label,
            buffer_name,
            on_close,
            on_select,
            icon,
            icon_fill,
        });
    }
    if tabs.is_empty() {
        return Err(":tabs cannot be empty".to_string());
    }
    if !tabs.iter().any(|tab| tab.buffer_name == primary_name) {
        return Err(format!(
            ":tabs for '{primary_name}' must include the primary buffer"
        ));
    }
    Ok(tabs)
}

pub(super) fn register_editor_natives(runtime: &mut Runtime) {
    crate::manual::register_manual_natives(runtime);
    runtime.register_native_with_docs(
        "bind-key",
        "(bind-key key handler)",
        "Bind a key chord string to a Lisp function.",
        |args, ctx| {
            let (Some(Value::String(key)), Some(Value::String(handler))) =
                (args.first(), args.get(1))
            else {
                return Err("bind-key expects (string string)".to_string());
            };
            ctx.bind_key(key.clone(), handler.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "status",
        "(status message)",
        "Show a message in the minibuffer.",
        |args, ctx| {
            let Some(Value::String(message)) = args.first() else {
                return Err("status expects a string".to_string());
            };
            ctx.set_status(message.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "s-expression-at-cursor",
        "(s-expression-at-cursor)",
        "Return the current s-expression as a string.",
        |_args, ctx| {
            Ok(ctx
                .current_sexp()
                .map(Value::String)
                .unwrap_or(Value::String(String::new())))
        },
    );

    runtime.register_native_with_docs(
        "asset-metadata",
        "(asset-metadata path [registered-source-root])",
        "Return a tensor asset's header metadata, or Nil when it is missing or invalid. The optional source root must have been registered by the host compiler.",
        |args, ctx| {
            let Some(Value::String(reference)) = args.first() else {
                return Err("asset-metadata expects a relative path string".to_string());
            };
            let path = match args.get(1) {
                Some(Value::String(source_root)) => {
                    crate::widget_render::patcher::resolve_registered_asset_reference(
                        reference,
                        Path::new(source_root),
                    )
                }
                Some(_) => return Err("asset-metadata base must be a path string".to_string()),
                None => {
                    let current_path = ctx.current_buffer_path();
                    let draft_root = current_path.as_deref().and_then(Path::parent);
                    crate::widget_render::patcher::resolve_asset_reference(reference, draft_root)
                }
            };
            let Some(path) = path else {
                return Ok(Value::Nil);
            };
            Ok(load_asset_metadata(&path)
                .map(asset_metadata_value)
                .unwrap_or(Value::Nil))
        },
    );

    runtime.register_native_with_docs(
        "current-buffer-text",
        "(current-buffer-text)",
        "Return the active buffer contents.",
        |_args, ctx| Ok(Value::String(ctx.current_buffer_text())),
    );

    runtime.register_native_with_docs(
        "current-buffer-name",
        "(current-buffer-name)",
        "Return the active buffer name.",
        |_args, ctx| Ok(Value::String(ctx.current_buffer_name())),
    );

    runtime.register_native_with_docs(
        "current-buffer-path",
        "(current-buffer-path)",
        "Return the active buffer path or false.",
        |_args, ctx| {
            Ok(match ctx.current_buffer_path() {
                Some(path) => Value::String(path.display().to_string()),
                None => Value::Bool(false),
            })
        },
    );

    runtime.register_native_with_docs(
        "patcher-bind-key",
        "(patcher-bind-key key command)",
        "Bind a key (editor spelling, or P-/P-S- for the platform primary modifier) to a named patch editor command. See content/ui/patcher.lisp.",
        |args, _ctx| {
            let (Some(Value::String(key)), Some(Value::String(command))) =
                (args.first(), args.get(1))
            else {
                return Err("patcher-bind-key expects (string string)".to_string());
            };
            crate::widget_render::patcher::bind_patcher_key(key, command)?;
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "patcher-unbind-key",
        "(patcher-unbind-key key)",
        "Remove a patch editor key binding.",
        |args, _ctx| {
            let Some(Value::String(key)) = args.first() else {
                return Err("patcher-unbind-key expects a key string".to_string());
            };
            crate::widget_render::patcher::unbind_patcher_key(key);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "patcher-key",
        "(patcher-key key)",
        "Run the patch editor command bound to a key against the patcher that just refused it. Returns whether a command applied.",
        |args, ctx| {
            let Some(Value::String(key)) = args.first() else {
                return Err("patcher-key expects a key string".to_string());
            };
            // A refusal nobody showed (a key the widget ran itself) is not this command's.
            crate::widget_render::patcher::take_pending_patcher_command_notice();
            let applied = crate::widget_render::patcher::run_focus_key_patcher_key(key);
            show_patcher_command_notice(ctx);
            Ok(Value::Bool(applied))
        },
    );

    runtime.register_native_with_docs(
        "patcher-command",
        "(patcher-command name)",
        "Run a named patch editor command against the patcher that last refused a key. Returns whether it applied.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("patcher-command expects a command name".to_string());
            };
            // A refusal nobody showed (a key the widget ran itself) is not this command's.
            crate::widget_render::patcher::take_pending_patcher_command_notice();
            let applied = crate::widget_render::patcher::run_focus_key_patcher_command(name);
            show_patcher_command_notice(ctx);
            Ok(Value::Bool(applied))
        },
    );

    runtime.register_native_with_docs(
        "patcher-key-for-command",
        "(patcher-key-for-command name)",
        "The first key bound to a patch editor command, or false.",
        |args, _ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("patcher-key-for-command expects a command name".to_string());
            };
            Ok(crate::widget_render::patcher::patcher_key_for_command(name)
                .map(Value::String)
                .unwrap_or(Value::Bool(false)))
        },
    );

    runtime.register_native_with_docs(
        "patcher-breadcrumb",
        "(patcher-breadcrumb [path])",
        "The patch editor breadcrumb as a list of segment strings: \"root\", the file name, then the open macro view if any. Targets the patcher for path, or else the most recently rendered patcher; empty when there is none. Not reactive by itself: read editor.open-macro alongside it.",
        |args, _ctx| {
            let path = optional_path_arg(args.first(), "patcher-breadcrumb")?;
            let segments =
                crate::widget_render::patcher::patcher_breadcrumb_segments(path.as_deref())
                    .unwrap_or_default();
            Ok(Value::List(
                segments
                    .into_iter()
                    .map(|segment| Rc::new(RefCell::new(Value::String(segment))))
                    .collect(),
            ))
        },
    );

    runtime.register_native_with_docs(
        "patcher-breadcrumb-pop!",
        "(patcher-breadcrumb-pop! depth [path])",
        "Navigate the patcher to the view that breadcrumb segment `depth` names: 0 and 1 are the root, so either leaves an open macro view the way the canvas back button does. Targets the patcher for path, or else the most recently rendered patcher. Returns whether the view changed.",
        |args, _ctx| {
            let Some(Value::Number(depth)) = args.first() else {
                return Err("patcher-breadcrumb-pop! expects a segment index".to_string());
            };
            let path = optional_path_arg(args.get(1), "patcher-breadcrumb-pop!")?;
            Ok(Value::Bool(
                crate::widget_render::patcher::pop_patcher_breadcrumb(
                    path.as_deref(),
                    depth.max(0.0) as usize,
                ),
            ))
        },
    );

    runtime.register_native_with_docs(
        "patcher-set-breadcrumb-overlay!",
        "(patcher-set-breadcrumb-overlay! enabled)",
        "Draw (true, the default) or suppress the breadcrumb and macro back button that patchers paint over their canvas; suppressed, they take no clicks either. For a host that shows the breadcrumb itself, such as the patch toolbar. A patcher's :breadcrumb-overlay prop overrides it.",
        |args, _ctx| {
            let enabled = match args.first() {
                Some(Value::Bool(enabled)) => *enabled,
                Some(Value::Nil) => false,
                _ => return Err("patcher-set-breadcrumb-overlay! expects a bool".to_string()),
            };
            crate::widget_render::patcher::set_patcher_breadcrumb_overlay(enabled);
            Ok(Value::Bool(enabled))
        },
    );

    runtime.register_native_with_docs(
        "patcher-key-label",
        "(patcher-key-label key)",
        "A key spelling such as \"s-c\" or \"C-S-z\" rendered as a menu shortcut label (⌘C, ⌃⇧Z on macOS; Ctrl+Shift+Z elsewhere).",
        |args, _ctx| {
            let Some(Value::String(key)) = args.first() else {
                return Err("patcher-key-label expects a key string".to_string());
            };
            Ok(Value::String(crate::widget_render::patcher::patcher_key_label(key)))
        },
    );

    // The patch editor's inspector (docs/patcher-workspace-spec.md §6).
    fn inspector_cell(value: Value) -> Rc<RefCell<Value>> {
        Rc::new(RefCell::new(value))
    }
    fn inspector_strings(items: &[String]) -> Value {
        Value::List(
            items
                .iter()
                .map(|item| inspector_cell(Value::String(item.clone())))
                .collect(),
        )
    }

    runtime.register_native_with_docs(
        "patcher-node-parse",
        "(patcher-node-parse text)",
        "Split patch box text into a dict: :op, :args (positional, as written), :attrs (a list of (key value), keys with their @) and :constant (the box is a number literal). Nil when the text does not parse.",
        |args, _ctx| {
            let Some(Value::String(text)) = args.first() else {
                return Err("patcher-node-parse expects box text".to_string());
            };
            let Ok(parts) = crate::widget_render::patcher::parse_node_text(text) else {
                return Ok(Value::Nil);
            };
            let attrs = Value::List(
                parts
                    .attrs
                    .iter()
                    .map(|(key, value)| inspector_cell(inspector_strings(&[key.clone(), value.clone()])))
                    .collect(),
            );
            Ok(Value::Map(HashMap::from([
                ("op".to_string(), inspector_cell(Value::String(parts.op))),
                ("args".to_string(), inspector_cell(inspector_strings(&parts.args))),
                ("attrs".to_string(), inspector_cell(attrs)),
                ("constant".to_string(), inspector_cell(Value::Bool(parts.constant))),
            ])))
        },
    );

    runtime.register_native_with_docs(
        "patcher-node-set-attr",
        "(patcher-node-set-attr text key value)",
        "Box text with attribute key (\"@min\") set to value: replaced, appended when absent, removed when value is empty. The text unchanged when it does not parse.",
        |args, _ctx| {
            let (Some(Value::String(text)), Some(Value::String(key)), Some(Value::String(value))) =
                (args.first(), args.get(1), args.get(2))
            else {
                return Err("patcher-node-set-attr expects text, key and value strings".to_string());
            };
            Ok(Value::String(
                crate::widget_render::patcher::set_node_text_attribute(text, key, value)
                    .unwrap_or_else(|_| text.clone()),
            ))
        },
    );

    runtime.register_native_with_docs(
        "patcher-operator-attributes",
        "(patcher-operator-attributes op)",
        "The attributes the dgenlisp manifest declares for operator op, each with its @.",
        |args, _ctx| {
            let Some(Value::String(op)) = args.first() else {
                return Err("patcher-operator-attributes expects an operator name".to_string());
            };
            Ok(inspector_strings(
                &crate::widget_render::patcher::operator_attribute_names(op),
            ))
        },
    );

    runtime.register_native_with_docs(
        "patcher-operator-doc",
        "(patcher-operator-doc op)",
        "Operator op's dgenlisp documentation as a dict: :summary, :signatures, and :inputs / :outputs (lists of dicts :name :kind :required :summary, in inlet order). Nil when undocumented (a macro, say).",
        |args, _ctx| {
            let Some(Value::String(op)) = args.first() else {
                return Err("patcher-operator-doc expects an operator name".to_string());
            };
            let Some(docs) = crate::widget_render::patcher::operator_documentation(op) else {
                return Ok(Value::Nil);
            };
            let ports = |ports: &[crate::widget_render::patcher::PortDocs]| {
                Value::List(
                    ports
                        .iter()
                        .map(|port| {
                            inspector_cell(Value::Map(HashMap::from([
                                ("name".to_string(), inspector_cell(Value::String(port.name.clone()))),
                                ("kind".to_string(), inspector_cell(Value::String(port.kind.clone()))),
                                ("required".to_string(), inspector_cell(Value::Bool(port.required))),
                                ("summary".to_string(), inspector_cell(Value::String(port.summary.clone()))),
                            ])))
                        })
                        .collect(),
                )
            };
            Ok(Value::Map(HashMap::from([
                ("summary".to_string(), inspector_cell(Value::String(docs.summary))),
                ("signatures".to_string(), inspector_cell(inspector_strings(&docs.signatures))),
                ("inputs".to_string(), inspector_cell(ports(&docs.inputs))),
                ("outputs".to_string(), inspector_cell(ports(&docs.outputs))),
            ])))
        },
    );

    runtime.register_native_with_docs(
        "patcher-set-node-texts",
        "(patcher-set-node-texts edits)",
        "Rewrite box texts in the open patcher as one undo step: edits is a list of (id text). Returns whether anything changed.",
        |args, _ctx| {
            let Some(Value::List(items)) = args.first() else {
                return Err("patcher-set-node-texts expects a list of (id text)".to_string());
            };
            let mut edits = Vec::new();
            for item in items {
                let Value::List(pair) = &*item.borrow() else {
                    return Err("patcher-set-node-texts expects (id text) pairs".to_string());
                };
                let (Some(id), Some(text)) = (pair.first(), pair.get(1)) else {
                    return Err("patcher-set-node-texts expects (id text) pairs".to_string());
                };
                let (Value::String(id), Value::String(text)) = (&*id.borrow(), &*text.borrow())
                else {
                    return Err("patcher-set-node-texts expects string ids and texts".to_string());
                };
                edits.push((id.clone(), text.clone()));
            }
            Ok(Value::Bool(
                crate::widget_render::patcher::set_inspected_node_texts(&edits),
            ))
        },
    );

    runtime.register_native_with_docs(
        "shortcut-platform",
        "(shortcut-platform)",
        "The platform whose primary shortcut modifier is in effect: \"macos\" or \"other\".",
        |_args, _ctx| {
            Ok(Value::String(
                if crate::ui::platform::CURRENT_SHORTCUT_PLATFORM
                    == crate::ui::platform::ShortcutPlatform::MacOS
                {
                    "macos"
                } else {
                    "other"
                }
                .to_string(),
            ))
        },
    );

    runtime.register_native_with_docs(
        "host-command",
        "(host-command name payload)",
        "Send a command to the host application.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("host-command expects a command name".to_string());
            };
            let payload = args.get(1).cloned().unwrap_or(Value::Bool(true));
            let buffer_id = ctx.current_buffer_id();
            let path = ctx.current_buffer_path();
            let source = ctx.current_buffer_text();

            match name.as_str() {
                "compile-instrument" => {
                    ctx.enqueue_command(crate::host::HostCommand::CompileInstrument {
                        source,
                        suggested_name: extract_suggested_name(&payload),
                        buffer_id: buffer_id.unwrap_or(0),
                        path,
                    });
                }
                "compile-effect" => {
                    ctx.enqueue_command(crate::host::HostCommand::CompileEffect {
                        source,
                        suggested_name: extract_suggested_name(&payload),
                        buffer_id: buffer_id.unwrap_or(0),
                        path,
                    });
                }
                _ => {
                    ctx.enqueue_command(crate::host::HostCommand::Custom {
                        name: name.clone(),
                        payload,
                    });
                }
            }
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "load-buffer",
        "(load-buffer)",
        "Load the current buffer from its path, discarding unsaved changes.",
        |_args, ctx| {
            ctx.request_load();
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "save-buffer",
        "(save-buffer)",
        "Save the current buffer.",
        |_args, ctx| {
            ctx.request_save();
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "save-buffer-as",
        "(save-buffer-as path)",
        "Save the current buffer to a new path.",
        |args, ctx| {
            let Some(Value::String(path)) = args.first() else {
                return Err("save-buffer-as expects a path string".to_string());
            };
            ctx.request_save_as(path.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "eval-selection-or-sexp",
        "(eval-selection-or-sexp)",
        "Return the selected form or current s-expression as source.",
        |_args, ctx| {
            Ok(ctx
                .current_sexp()
                .map(Value::String)
                .unwrap_or(Value::Bool(false)))
        },
    );

    runtime.register_native_with_docs(
        "eval-buffer",
        "(eval-buffer)",
        "Return the whole buffer as source for evaluation.",
        |_args, ctx| Ok(Value::String(ctx.current_buffer_text())),
    );

    runtime.register_native_with_docs(
        "reveal-widget",
        "(reveal-widget buffer-name key-substring)",
        "Scroll the tile showing BUFFER-NAME horizontally so the first widget whose \
         stable key contains KEY-SUBSTRING is in view; an empty key scrolls to the \
         start. Retries across frames until that buffer's layout carries the key.",
        |args, ctx| {
            let (Some(Value::String(buffer)), Some(Value::String(key))) =
                (args.first(), args.get(1))
            else {
                return Ok(Value::Bool(false));
            };
            ctx.request_reveal_widget(buffer.clone(), key.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "eval-current-buffer",
        "(eval-current-buffer)",
        "Evaluate the current buffer through the editor reload pipeline.",
        |_args, ctx| {
            ctx.request_eval_buffer();
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-read-only",
        "(set-read-only bool)",
        "Set the current buffer's read-only state.",
        |args, ctx| {
            let read_only = match args.first() {
                Some(Value::Bool(b)) => *b,
                Some(Value::Nil) => false,
                _ => true,
            };
            ctx.set_read_only(read_only);
            Ok(Value::Bool(read_only))
        },
    );

    runtime.register_native_with_docs(
        "toggle-read-only",
        "(toggle-read-only)",
        "Toggle the current buffer's read-only state.",
        |_args, ctx| {
            let new_val = !ctx.current_buffer_read_only();
            ctx.set_read_only(new_val);
            Ok(Value::Bool(new_val))
        },
    );

    runtime.register_native_with_docs(
        "buffer-read-only?",
        "(buffer-read-only?)",
        "Return whether the current buffer is read-only.",
        |_args, ctx| Ok(Value::Bool(ctx.current_buffer_read_only())),
    );

    runtime.register_native_with_docs(
        "define-mode",
        "(define-mode name :read-only bool :live-keys bool :on-enter fn-name :on-key fn-name :inherit parent-mode :on-save fn-name :describe fn-name)",
        "Register a named major mode. :live-keys opts the mode into host live-keyboard shortcuts; :inherit names a parent mode whose keymap, on-key handler, on-save handler, describer and live-keys opt-in apply after this mode's own. :on-save makes save-buffer call the handler (no arguments, the buffer active) instead of writing a file: a truthy result marks the buffer saved, false/nil leaves it modified. :describe names a function of the buffer's name that says what the buffer shows right now, for the agent pane: a string, or (dict :about \"one line\" :guide \"topic\"), or nil for nothing to add.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("define-mode expects a name string".to_string());
            };
            let mut read_only = false;
            let mut live_keys = false;
            let mut on_enter: Option<String> = None;
            let mut on_key: Option<String> = None;
            let mut inherit: Option<String> = None;
            let mut on_save: Option<String> = None;
            let mut describe: Option<String> = None;
            let mut i = 1;
            while i < args.len() {
                match args.get(i) {
                    Some(Value::Keyword(k)) if k == "read-only" => {
                        read_only = matches!(args.get(i + 1), Some(Value::Bool(true)));
                        i += 2;
                    }
                    Some(Value::Keyword(k)) if k == "live-keys" => {
                        live_keys = matches!(args.get(i + 1), Some(Value::Bool(true)));
                        i += 2;
                    }
                    Some(Value::Keyword(k)) if k == "on-enter" => {
                        if let Some(Value::String(fn_name)) = args.get(i + 1) {
                            on_enter = Some(fn_name.clone());
                        }
                        i += 2;
                    }
                    Some(Value::Keyword(k)) if k == "on-key" => {
                        if let Some(Value::String(fn_name)) = args.get(i + 1) {
                            on_key = Some(fn_name.clone());
                        }
                        i += 2;
                    }
                    Some(Value::Keyword(k)) if k == "on-save" => {
                        if let Some(Value::String(fn_name)) = args.get(i + 1) {
                            on_save = Some(fn_name.clone());
                        }
                        i += 2;
                    }
                    Some(Value::Keyword(k)) if k == "describe" => {
                        if let Some(Value::String(fn_name)) = args.get(i + 1) {
                            describe = Some(fn_name.clone());
                        }
                        i += 2;
                    }
                    Some(Value::Keyword(k)) if k == "inherit" => {
                        if let Some(Value::String(parent)) = args.get(i + 1) {
                            inherit = Some(parent.clone());
                        }
                        i += 2;
                    }
                    _ => i += 1,
                }
            }
            ctx.define_mode(name.clone(), read_only, live_keys, on_enter, on_key, inherit, on_save, describe);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "mode-bind-key",
        "(mode-bind-key mode-name key handler)",
        "Add a keybinding to a registered mode.",
        |args, ctx| {
            let (Some(Value::String(mode)), Some(Value::String(key)), Some(Value::String(handler))) =
                (args.first(), args.get(1), args.get(2))
            else {
                return Err("mode-bind-key expects (string string string)".to_string());
            };
            ctx.mode_bind_key(mode.clone(), key.clone(), handler.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "mode-add-completions",
        "(mode-add-completions mode-name items)",
        "Offer extra completion candidates in buffers of a registered mode (and modes inheriting it). Each item is a label string, a list (label signature doc category), or a map with :label :signature :doc :category. Re-adding a label replaces it.",
        |args, ctx| {
            let (Some(Value::String(mode)), Some(Value::List(items))) = (args.first(), args.get(1)) else {
                return Err("mode-add-completions expects a mode name and a list of items".to_string());
            };
            let text = |value: Option<&Value>| match value {
                Some(Value::String(text)) => Some(text.clone()),
                _ => None,
            };
            let mut completions = Vec::new();
            for item in items {
                let item = item.borrow();
                let (label, signature, docs, category) = match &*item {
                    Value::String(label) => (Some(label.clone()), None, None, None),
                    Value::List(parts) => {
                        let part = |index: usize| parts.get(index).map(|part| part.borrow().clone());
                        (
                            text(part(0).as_ref()),
                            text(part(1).as_ref()),
                            text(part(2).as_ref()),
                            text(part(3).as_ref()),
                        )
                    }
                    Value::Map(map) => {
                        let field = |key: &str| map.get(key).map(|value| value.borrow().clone());
                        (
                            text(field("label").as_ref()),
                            text(field("signature").as_ref()),
                            text(field("doc").as_ref()),
                            text(field("category").as_ref()),
                        )
                    }
                    _ => (None, None, None, None),
                };
                let Some(label) = label else {
                    return Err("mode-add-completions: each item needs a label string".to_string());
                };
                completions.push(crate::mode::CompletionItem {
                    label,
                    category,
                    signature,
                    docs,
                });
            }
            ctx.mode_add_completions(mode.clone(), completions);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-buffer-mode",
        "(set-buffer-mode name)",
        "Activate a named mode on the current buffer.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("set-buffer-mode expects a name string".to_string());
            };
            ctx.set_buffer_mode(name.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-buffer-mode-for",
        "(set-buffer-mode-for buffer-name mode-name)",
        "Set a named mode on a specific buffer (by name).",
        |args, ctx| {
            let (Some(Value::String(buf_name)), Some(Value::String(mode_name))) =
                (args.first(), args.get(1))
            else {
                return Err("set-buffer-mode-for expects (buffer-name mode-name)".to_string());
            };
            ctx.set_buffer_mode_for(buf_name.clone(), mode_name.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "current-buffer-mode",
        "(current-buffer-mode)",
        "Return the current buffer's mode name.",
        |_args, ctx| Ok(Value::String(ctx.current_buffer_mode())),
    );

    runtime.register_native_with_docs(
        "current-buffer-saves-itself?",
        "(current-buffer-saves-itself?)",
        "Whether the current buffer's mode (or an ancestor) declares an :on-save handler, so save-buffer commits it through that handler instead of writing a file.",
        |_args, ctx| Ok(Value::Bool(ctx.current_buffer_saves_itself())),
    );

    runtime.register_native_with_docs(
        "create-buffer",
        "(create-buffer name)",
        "Create a new scratch buffer and switch to it.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("create-buffer expects a name string".to_string());
            };
            ctx.create_buffer(name.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "switch-to-buffer",
        "(switch-to-buffer name)",
        "Switch to a buffer by name.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("switch-to-buffer expects a name string".to_string());
            };
            ctx.switch_to_buffer(name.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "buffer-list",
        "(buffer-list)",
        "Return buffer name strings ordered from most to least recently selected.",
        |_args, ctx| {
            let names = ctx.buffer_names();
            Ok(Value::List(
                names
                    .into_iter()
                    .map(|n| Rc::new(RefCell::new(Value::String(n))))
                    .collect(),
            ))
        },
    );

    runtime.register_native_with_docs(
        "buffer-info-list",
        "(buffer-info-list)",
        "Return a dict per buffer (:name :mode :path :lines :dirty :read-only), ordered from most to least recently selected.",
        |_args, ctx| {
            let cell = |v: Value| Rc::new(RefCell::new(v));
            Ok(Value::List(
                ctx.buffer_infos()
                    .into_iter()
                    .map(|info| {
                        let mut map = std::collections::HashMap::new();
                        map.insert("name".to_string(), cell(Value::String(info.name)));
                        map.insert("mode".to_string(), cell(Value::String(info.mode)));
                        map.insert(
                            "path".to_string(),
                            cell(info.path.map(Value::String).unwrap_or(Value::Nil)),
                        );
                        map.insert(
                            "lines".to_string(),
                            cell(Value::Number(info.line_count as f64)),
                        );
                        map.insert("dirty".to_string(), cell(Value::Bool(info.dirty)));
                        map.insert("read-only".to_string(), cell(Value::Bool(info.read_only)));
                        cell(Value::Map(map))
                    })
                    .collect(),
            ))
        },
    );

    runtime.register_native_with_docs(
        "view-buffers",
        "(view-buffers name)",
        "Return the buffers view `name`'s content tiles show, in tree order (not docked headers/footers), or nil when the view has no tree yet. The editor runs the \"view-tiles-changed\" hook when the showing view's list changes.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("view-buffers expects a view name".to_string());
            };
            Ok(match ctx.view_buffer_names(name) {
                Some(names) => Value::List(
                    names.into_iter().map(|n| Rc::new(RefCell::new(Value::String(n)))).collect(),
                ),
                None => Value::Nil,
            })
        },
    );

    runtime.register_native_with_docs(
        "tile-dragging?",
        "(tile-dragging?)",
        "True while a tile is being dragged (a `:drag-type \"tile\"` widget drag: a tile's header, or a tab that carries a buffer). The editor runs the \"tile-drag-changed\" hook when a drag starts and when it ends, so a script can show its drop targets only for the drag.",
        |_args, ctx| Ok(Value::Bool(ctx.tile_dragging())),
    );

    runtime.register_native_with_docs(
        "hover-info",
        "(hover-info)",
        "Return the nearest `:hover-info` string on the widget (or ancestor container) currently under the pointer across any visible tile, or nil when none matches. The editor runs `(run-hook \"hover-info-changed\" info)` whenever this value changes.",
        |_args, ctx| Ok(ctx.hover_info().map(Value::String).unwrap_or(Value::Nil)),
    );

    runtime.register_native_with_docs(
        "view-arrangement",
        "(view-arrangement name)",
        "Return view `name`'s split tree as it stands (after tiles were dragged or resized) as a layout body: a buffer name, or (:cols ratio a ratio b) / (:rows ratio a ratio b). nil when the view has no tree yet.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("view-arrangement expects a view name".to_string());
            };
            Ok(ctx.view_arrangement(name).unwrap_or(Value::Nil))
        },
    );

    runtime.register_native_with_docs(
        "visible-buffer-list",
        "(visible-buffer-list)",
        "Return the names of buffers currently shown in a tile, sorted by name.",
        |_args, ctx| {
            let names = ctx.visible_buffer_names();
            Ok(Value::List(
                names
                    .into_iter()
                    .map(|n| Rc::new(RefCell::new(Value::String(n))))
                    .collect(),
            ))
        },
    );

    runtime.register_native_with_docs(
        "set-buffer-text",
        "(set-buffer-text text)",
        "Replace the active buffer's contents.",
        |args, ctx| {
            let Some(Value::String(text)) = args.first() else {
                return Err("set-buffer-text expects a string".to_string());
            };
            ctx.set_buffer_text(text.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-buffer-text-for",
        "(set-buffer-text-for name text)",
        "Replace a named buffer's contents, creating a scratch buffer when needed.",
        |args, ctx| {
            let (Some(Value::String(name)), Some(Value::String(text))) =
                (args.first(), args.get(1))
            else {
                return Err("set-buffer-text-for expects (buffer-name text)".to_string());
            };
            ctx.set_buffer_text_for(name.clone(), text.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "append-buffer-text-for",
        "(append-buffer-text-for name text separator)",
        "Append text to a named buffer, creating a scratch buffer when needed. The separator is inserted only when the target buffer is non-empty.",
        |args, ctx| {
            let (Some(Value::String(name)), Some(Value::String(text))) = (args.first(), args.get(1))
            else {
                return Err("append-buffer-text-for expects (buffer-name text [separator])".to_string());
            };
            let separator = match args.get(2) {
                Some(Value::String(separator)) => separator.clone(),
                None => String::new(),
                _ => {
                    return Err(
                        "append-buffer-text-for separator must be a string when provided"
                            .to_string(),
                    );
                }
            };
            ctx.append_buffer_text_for(name.clone(), text.clone(), separator);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "append-buffer-lines-for",
        "(append-buffer-lines-for name lines)",
        "Append lines to a named buffer, creating a scratch buffer when needed. A blank line separates appended groups when the target buffer is non-empty.",
        |args, ctx| {
            let (Some(Value::String(name)), Some(Value::List(items))) = (args.first(), args.get(1))
            else {
                return Err("append-buffer-lines-for expects (buffer-name lines)".to_string());
            };
            let lines = items
                .iter()
                .map(|item| match &*item.borrow() {
                    Value::String(s) => s.clone(),
                    other => format_lisp_value(other),
                })
                .collect();
            ctx.append_buffer_lines_for(name.clone(), lines);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "remove-buffer-lines-for",
        "(remove-buffer-lines-for name lines)",
        "Remove exact line matches from a named buffer. Blank separators are normalized after removal.",
        |args, ctx| {
            let (Some(Value::String(name)), Some(Value::List(items))) = (args.first(), args.get(1))
            else {
                return Err("remove-buffer-lines-for expects (buffer-name lines)".to_string());
            };
            let lines = items
                .iter()
                .map(|item| match &*item.borrow() {
                    Value::String(s) => s.clone(),
                    other => format_lisp_value(other),
                })
                .collect();
            ctx.remove_buffer_lines_for(name.clone(), lines);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-buffer-lines",
        "(set-buffer-lines lines)",
        "Set the buffer contents from a list of line strings.",
        |args, ctx| {
            let Some(Value::List(items)) = args.first() else {
                return Err("set-buffer-lines expects a list".to_string());
            };
            let lines: Vec<String> = items
                .iter()
                .map(|item| match &*item.borrow() {
                    Value::String(s) => s.clone(),
                    other => format_lisp_value(other),
                })
                .collect();
            ctx.set_buffer_lines(lines);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-buffer-styles",
        "(set-buffer-styles styles)",
        "Set buffer-local text style spans from a list of maps.",
        |args, ctx| {
            let Some(Value::List(items)) = args.first() else {
                return Err("set-buffer-styles expects a list".to_string());
            };
            let mut styles = Vec::with_capacity(items.len());
            for item in items {
                let Value::Map(map) = &*item.borrow() else {
                    return Err("set-buffer-styles items must be maps".to_string());
                };
                styles.push(parse_buffer_text_style(map)?);
            }
            ctx.set_buffer_styles(styles);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "goto-line",
        "(goto-line n)",
        "Move cursor to line n (1-indexed).",
        |args, ctx| {
            let Some(Value::Number(n)) = args.first() else {
                return Err("goto-line expects a number".to_string());
            };
            ctx.goto_line(*n as usize);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "current-line-number",
        "(current-line-number)",
        "Return the current cursor line number (1-indexed).",
        |_args, ctx| Ok(Value::Number(ctx.current_line_number() as f64)),
    );

    runtime.register_native_with_docs(
        "current-line-text",
        "(current-line-text)",
        "Return the text of the current line.",
        |_args, ctx| Ok(Value::String(ctx.current_line_text())),
    );

    // ── Filesystem utilities ─────────────────────────────────────────────────

    runtime.register_native_with_docs(
        "list-directory",
        "(list-directory path)",
        "List directory entries as maps with :name, :directory, and :size keys.",
        |args, _ctx| {
            let Some(Value::String(path)) = args.first() else {
                return Err("list-directory expects a path string".to_string());
            };
            let entries = std::fs::read_dir(path).map_err(|e| format!("list-directory: {e}"))?;
            let mut result = Vec::new();
            for entry in entries {
                let entry = entry.map_err(|e| format!("list-directory: {e}"))?;
                let metadata = entry
                    .metadata()
                    .map_err(|e| format!("list-directory: {e}"))?;
                let name = entry.file_name().to_string_lossy().to_string();
                let is_dir = metadata.is_dir();
                let size = metadata.len();
                let info = describe_directory_entry(&entry.path(), &metadata, &name);
                let mut map = HashMap::new();
                map.insert(
                    "name".to_string(),
                    Rc::new(RefCell::new(Value::String(name))),
                );
                map.insert(
                    "directory".to_string(),
                    Rc::new(RefCell::new(Value::Bool(is_dir))),
                );
                map.insert(
                    "size".to_string(),
                    Rc::new(RefCell::new(Value::Number(size as f64))),
                );
                map.insert(
                    "display".to_string(),
                    Rc::new(RefCell::new(Value::String(info.display))),
                );
                map.insert(
                    "permissions".to_string(),
                    Rc::new(RefCell::new(Value::String(info.permissions))),
                );
                map.insert(
                    "links".to_string(),
                    Rc::new(RefCell::new(Value::Number(info.links as f64))),
                );
                map.insert(
                    "owner".to_string(),
                    Rc::new(RefCell::new(Value::String(info.owner))),
                );
                map.insert(
                    "group".to_string(),
                    Rc::new(RefCell::new(Value::String(info.group))),
                );
                map.insert(
                    "modified".to_string(),
                    Rc::new(RefCell::new(Value::String(info.modified))),
                );
                result.push(Rc::new(RefCell::new(Value::Map(map))));
            }
            result.sort_by(|a, b| {
                let a_name = match &*a.borrow() {
                    Value::Map(map) => map
                        .get("name")
                        .and_then(|v| match &*v.borrow() {
                            Value::String(s) => Some(s.to_ascii_lowercase()),
                            _ => None,
                        })
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                let b_name = match &*b.borrow() {
                    Value::Map(map) => map
                        .get("name")
                        .and_then(|v| match &*v.borrow() {
                            Value::String(s) => Some(s.to_ascii_lowercase()),
                            _ => None,
                        })
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                a_name.cmp(&b_name)
            });
            Ok(Value::List(result))
        },
    );

    // `list-directory` describes each entry dired-style, a `stat` process
    // per entry: code that only needs the names (a menu built on every
    // palette open) reads them here instead.
    runtime.register_native_with_docs(
        "list-directory-names",
        "(list-directory-names path)",
        "List the names of a directory's entries, sorted case-insensitively.",
        |args, _ctx| {
            let path = string_arg(&args, 0, "list-directory-names")?;
            let mut names = std::fs::read_dir(path)
                .map_err(|e| format!("list-directory-names: {e}"))?
                .map(|entry| {
                    entry
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .map_err(|e| format!("list-directory-names: {e}"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            names.sort_by_cached_key(|name| name.to_ascii_lowercase());
            Ok(Value::List(names.into_iter().map(|name| Rc::new(RefCell::new(Value::String(name)))).collect()))
        },
    );

    runtime.register_native_with_docs(
        "current-directory",
        "(current-directory)",
        "Return the current working directory as a string.",
        |_args, _ctx| {
            let cwd = std::env::current_dir().map_err(|e| format!("current-directory: {e}"))?;
            Ok(Value::String(cwd.display().to_string()))
        },
    );

    runtime.register_native_with_docs(
        "path-join",
        "(path-join a b)",
        "Join two path components.",
        |args, _ctx| {
            let (Some(Value::String(a)), Some(Value::String(b))) = (args.first(), args.get(1))
            else {
                return Err("path-join expects two strings".to_string());
            };
            let result = PathBuf::from(a).join(b);
            Ok(Value::String(result.display().to_string()))
        },
    );

    runtime.register_native_with_docs(
        "path-parent",
        "(path-parent path)",
        "Return the parent directory of a path, or nil.",
        |args, _ctx| {
            let Some(Value::String(path)) = args.first() else {
                return Err("path-parent expects a string".to_string());
            };
            Ok(match PathBuf::from(path).parent() {
                Some(parent) => Value::String(parent.display().to_string()),
                None => Value::Nil,
            })
        },
    );

    runtime.register_native_with_docs(
        "path-filename",
        "(path-filename path)",
        "Return the filename component of a path, or nil.",
        |args, _ctx| {
            let Some(Value::String(path)) = args.first() else {
                return Err("path-filename expects a string".to_string());
            };
            Ok(match PathBuf::from(path).file_name() {
                Some(name) => Value::String(name.to_string_lossy().to_string()),
                None => Value::Nil,
            })
        },
    );

    runtime.register_native_with_docs(
        "file-exists?",
        "(file-exists? path)",
        "Return true if a file or directory exists at path.",
        |args, _ctx| {
            let Some(Value::String(path)) = args.first() else {
                return Err("file-exists? expects a string".to_string());
            };
            Ok(Value::Bool(Path::new(path).exists()))
        },
    );

    runtime.register_native_with_docs(
        "directory?",
        "(directory? path)",
        "Return true if path is a directory.",
        |args, _ctx| {
            let Some(Value::String(path)) = args.first() else {
                return Err("directory? expects a string".to_string());
            };
            Ok(Value::Bool(Path::new(path).is_dir()))
        },
    );

    runtime.register_native_with_docs(
        "read-file-to-string",
        "(read-file-to-string path)",
        "Read a file's contents as a string.",
        |args, _ctx| {
            let Some(Value::String(path)) = args.first() else {
                return Err("read-file-to-string expects a string".to_string());
            };
            let contents =
                std::fs::read_to_string(path).map_err(|e| format!("read-file-to-string: {e}"))?;
            Ok(Value::String(contents))
        },
    );

    runtime.register_native_with_docs(
        "render-widget",
        "(render-widget tree)",
        "Render a widget tree in the current buffer's overlay.",
        |args, ctx| {
            let Some(tree) = args.into_iter().next() else {
                return Err("render-widget expects a widget tree value".to_string());
            };
            ctx.render_widget(tree);
            Ok(Value::Nil)
        },
    );

    runtime.register_native_with_docs(
        "render-widget-to-buffer",
        "(render-widget-to-buffer buffer-name tree)",
        "Render a widget tree in a named buffer's overlay without switching to it.",
        |args, ctx| {
            let mut args = args.into_iter();
            let Some(Value::String(name)) = args.next() else {
                return Err("render-widget-to-buffer expects a buffer name string".to_string());
            };
            let Some(tree) = args.next() else {
                return Err("render-widget-to-buffer expects a widget tree value".to_string());
            };
            ctx.render_widget_to_buffer(name, tree);
            Ok(Value::Nil)
        },
    );

    runtime.register_native_with_docs(
        "create-scratch",
        "(create-scratch name text)",
        "Create a scratch buffer with the given name and text. Does not switch to it.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("create-scratch expects (name text)".to_string());
            };
            let text = match args.get(1) {
                Some(Value::String(s)) => s.clone(),
                _ => String::new(),
            };
            ctx.create_scratch(name.clone(), text);
            Ok(Value::Bool(true))
        },
    );

    // ── Tiling / window management ──────────────────────────────────────────

    runtime.register_native_with_docs(
        "split-window-right",
        "(split-window-right &optional buffer-name)",
        "Split the current window vertically. Optionally show a specific buffer in the new tile.",
        |args, ctx| {
            let name = match args.first() {
                Some(Value::String(s)) => Some(s.clone()),
                _ => None,
            };
            ctx.split_window_right(name);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "split-window-below",
        "(split-window-below &optional buffer-name)",
        "Split the current window horizontally. Optionally show a specific buffer in the new tile.",
        |args, ctx| {
            let name = match args.first() {
                Some(Value::String(s)) => Some(s.clone()),
                _ => None,
            };
            ctx.split_window_below(name);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "delete-window",
        "(delete-window)",
        "Close the current tile (C-x 0). The buffer is not deleted.",
        |_args, ctx| {
            ctx.delete_window();
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "delete-other-windows",
        "(delete-other-windows)",
        "Close all tiles except the current one (C-x 1).",
        |_args, ctx| {
            ctx.delete_other_windows();
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "command-group",
        "(command-group name &key icon)",
        "Register a command palette section: commands whose `:group` is `name` list under a header with `icon` (a button-icon name, e.g. :save). Sections show in registration order.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("command-group expects a group name string".to_string());
            };
            let mut icon = None;
            let mut rest = args[1..].iter();
            while let Some(key) = rest.next() {
                match (key, rest.next()) {
                    (Value::Keyword(key), Some(Value::Keyword(value) | Value::String(value))) if key == "icon" => {
                        icon = Some(value.clone());
                    }
                    _ => return Err(format!("command-group: unexpected argument {key:?}")),
                }
            }
            ctx.register_command_group(name.clone(), icon);
            Ok(Value::Nil)
        },
    );

    runtime.register_native_with_docs(
        super::palette::COMMAND_PALETTE,
        "(command-palette &optional command)",
        "Open the command palette (M-x, Cmd+Shift+P): `:command` definitions by title, then every other command by name. Naming a command with `:choices` opens straight to its choice stage.",
        |args, ctx| {
            let command = match args.first() {
                Some(Value::String(name) | Value::Symbol(name)) => Some(name.clone()),
                _ => None,
            };
            ctx.open_command_palette(command);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "palette-prompt",
        "(palette-prompt title &key placeholder on-submit actions choices submit-label)",
        "Open the command palette as a text prompt titled `title` (the badge in the field). Enter with text calls `on-submit` with it; Enter on an empty field runs the highlighted entry of `actions`, a list of (dict :label \"…\" :on-select (lambda () …) [:detail \"…\"] [:icon :name] [:checked bool]). `placeholder` is shown in the empty field, e.g. the current name for a rename. With `choices`, a list of (dict :label \"…\" :value v) shown above the actions (an optional :swatch color draws a chip before the label), the highlighted row decides instead: Enter on a choice calls `on-submit` with the text (\"\" when empty) and that choice's value, Enter on an action runs it. `submit-label` (e.g. \"Save\") adds a first row with that label, the prompt's button: Enter or a click on it calls `on-submit` with the text, empty or not, and the actions run only from their own rows. Esc closes it. Example: (palette-prompt \"Rename\" :placeholder name :on-submit (lambda (text) (rename! text)) :actions (list (dict :label \"Restore Default Title\" :on-select reset!)))",
        |args, ctx| {
            let Some(Value::String(title)) = args.first() else {
                return Err("palette-prompt expects a title string".to_string());
            };
            let mut prompt = crate::runtime::PalettePrompt {
                title: title.clone(),
                placeholder: String::new(),
                on_submit: Value::Nil,
                actions: Vec::new(),
                choices: Vec::new(),
                submit_label: None,
            };
            let mut rest = args[1..].iter();
            while let Some(key) = rest.next() {
                let value = rest.next().cloned().unwrap_or(Value::Nil);
                match (key, value) {
                    (Value::Keyword(key), Value::String(text)) if key == "placeholder" => prompt.placeholder = text,
                    (Value::Keyword(key), _) if key == "placeholder" => {}
                    (Value::Keyword(key), callback) if key == "on-submit" => prompt.on_submit = callback,
                    (Value::Keyword(key), Value::List(items)) if key == "actions" => {
                        for item in items.iter() {
                            let Value::Map(map) = &*item.borrow() else { continue };
                            let label = match map.get("label").map(|v| v.borrow().clone()) {
                                Some(Value::String(label)) => label,
                                _ => continue,
                            };
                            let on_select = map.get("on-select").map(|v| v.borrow().clone()).unwrap_or(Value::Nil);
                            let detail = match map.get("detail").map(|v| v.borrow().clone()) {
                                Some(Value::String(s)) if !s.is_empty() => Some(s),
                                _ => None,
                            };
                            let icon = match map.get("icon").map(|v| v.borrow().clone()) {
                                Some(Value::String(s)) | Some(Value::Keyword(s)) if !s.is_empty() => Some(s),
                                _ => None,
                            };
                            let checked = matches!(
                                map.get("checked").map(|v| v.borrow().clone()),
                                Some(Value::Bool(true))
                            );
                            prompt.actions.push(crate::runtime::PaletteAction {
                                label,
                                on_select,
                                detail,
                                icon,
                                checked,
                            });
                        }
                    }
                    (Value::Keyword(key), Value::List(items)) if key == "choices" => {
                        for item in items.iter() {
                            let Value::Map(map) = &*item.borrow() else { continue };
                            let label = match map.get("label").map(|v| v.borrow().clone()) {
                                Some(Value::String(label)) => label,
                                _ => continue,
                            };
                            let value = map.get("value").map(|v| v.borrow().clone()).unwrap_or(Value::Nil);
                            let swatch = map
                                .get("swatch")
                                .and_then(|color| crate::theme::parse_color_value(&color.borrow()));
                            prompt.choices.push(crate::runtime::PaletteChoice { label, value, swatch });
                        }
                    }
                    (Value::Keyword(key), Value::String(label)) if key == "submit-label" => {
                        prompt.submit_label = Some(label);
                    }
                    (Value::Keyword(key), Value::Nil)
                        if key == "actions" || key == "choices" || key == "submit-label" => {}
                    (key, _) => return Err(format!("palette-prompt: unexpected argument {key:?}")),
                }
            }
            ctx.open_palette_prompt(prompt);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "other-window",
        "(other-window)",
        "Cycle focus to the next tile (C-x o).",
        |_args, ctx| {
            ctx.other_window();
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "window-titlebar-inset",
        "(window-titlebar-inset)",
        "Width in cells that the native window buttons take at the left end of the\n\
         titlebar band (0 without native chrome, or in full screen). A titlebar\n\
         buffer starts after them; add this much on its right side to centre a\n\
         control on the window.",
        |_args, _ctx| {
            Ok(Value::Number(crate::ui::window_chrome::current().leading_cols as f64))
        },
    );

    runtime.register_native_with_docs(
        "select-view",
        "(select-view name &optional spec)",
        "Show the view NAME: a whole window layout kept under a name, like a\n\
         terminal multiplexer's tab. Buffers are shared by every view; each view\n\
         keeps its own splits and tile state, and the view being left comes back\n\
         untouched. The first time, SPEC (a set-layout spec) builds it; without\n\
         one it is a single tile showing the current buffer. A SPEC for a view\n\
         that already has a layout rebuilds it. The startup view is \"main\": set-layout\n\
         always targets main, and while another view shows, the last set-layout\n\
         waits until main comes back.",
        |args, ctx| {
            let name = match args.first() {
                Some(Value::String(name)) => name.clone(),
                other => return Err(format!("select-view: expected a view name, got {other:?}")),
            };
            let spec = match args.get(1) {
                None | Some(Value::Nil) => None,
                Some(spec) => Some(parse_layout_spec(spec).map_err(|e| format!("select-view: {e}"))?),
            };
            ctx.select_view(name, spec);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "delete-view",
        "(delete-view name)",
        "Forget the view NAME and its layout. The view showing cannot be deleted.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("delete-view: expected a view name".to_string());
            };
            ctx.delete_view(name.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-titlebar",
        "(set-titlebar buffer &key height background-color corner)",
        "Show a UI buffer in the window's titlebar band, beside the native window\n\
         buttons, or clear the band with nil. :height is the band height in cells\n\
         (the native titlebar band is the floor; without native chrome it is the\n\
         strip's height). :background-color is a theme color name. With\n\
         :corner true the band only spans the tiles under the window buttons\n\
         (a sidebar column) and every other tile runs to the window's top edge,\n\
         its own top level with the buttons. The titlebar\n\
         is not a tile: it never becomes the active tile, and a focused input\n\
         widget in it sees keys first until Enter, Escape, Tab, or a click elsewhere.",
        |args, ctx| {
            let buffer = match args.first() {
                Some(Value::String(name)) => name.clone(),
                Some(Value::Nil) | None => {
                    ctx.set_titlebar(None);
                    return Ok(Value::Bool(true));
                }
                Some(other) => {
                    return Err(format!("set-titlebar: expected a buffer name or nil, got {other:?}"));
                }
            };
            let mut spec = crate::runtime::TitlebarSpec {
                buffer,
                height: 0.0,
                background_color_name: None,
                corner: false,
            };
            let mut rest = args.iter().skip(1);
            while let Some(key) = rest.next() {
                let (Value::Keyword(key), Some(value)) = (key, rest.next()) else {
                    return Err("set-titlebar: options are :keyword value pairs".to_string());
                };
                match (key.as_str(), value) {
                    ("height", Value::Number(n)) => spec.height = (*n as f32).max(0.0),
                    ("background-color", Value::Keyword(name) | Value::String(name)) => {
                        spec.background_color_name = Some(name.clone());
                    }
                    ("background-color", Value::Nil) => {}
                    ("corner", Value::Bool(on)) => spec.corner = *on,
                    ("corner", Value::Nil) => spec.corner = false,
                    _ => return Err(format!("set-titlebar: bad option :{key}")),
                }
            }
            ctx.set_titlebar(Some(spec));
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-bottom-bar",
        "(set-bottom-bar buffer &key height background-color avoid-flush)",
        "Pin a UI buffer across the bottom edge of the window, outside the split\n\
         tree (the twin of `set-titlebar`), or clear it with nil. :height is the\n\
         band height in cells (default 2.0). :background-color is a theme color\n\
         name. With :avoid-flush true, `:flush true` left/right sidebars extend\n\
         all the way to the window's bottom edge and the bottom bar spans the\n\
         space between them. Like the titlebar, the bottom bar never becomes the\n\
         active tile and stays visible across layout and panel changes.",
        |args, ctx| {
            let buffer = match args.first() {
                Some(Value::String(name)) => name.clone(),
                Some(Value::Nil) | None => {
                    ctx.set_bottom_bar(None);
                    return Ok(Value::Bool(true));
                }
                Some(other) => {
                    return Err(format!(
                        "set-bottom-bar: expected a buffer name or nil, got {other:?}"
                    ));
                }
            };
            let mut spec = crate::runtime::BottomBarSpec {
                buffer,
                height: 2.0,
                background_color_name: None,
                avoid_flush: false,
            };
            let mut rest = args.iter().skip(1);
            while let Some(key) = rest.next() {
                let (Value::Keyword(key), Some(value)) = (key, rest.next()) else {
                    return Err("set-bottom-bar: options are :keyword value pairs".to_string());
                };
                match (key.as_str(), value) {
                    ("height", Value::Number(n)) => spec.height = (*n as f32).max(0.0),
                    ("background-color", Value::Keyword(name) | Value::String(name)) => {
                        spec.background_color_name = Some(name.clone());
                    }
                    ("background-color", Value::Nil) => {}
                    ("avoid-flush", Value::Bool(b)) => spec.avoid_flush = *b,
                    _ => return Err(format!("set-bottom-bar: bad option :{key}")),
                }
            }
            ctx.set_bottom_bar(Some(spec));
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-overlay-buffer",
        "(set-overlay-buffer buffer)",
        "Mount a transparent window-level overlay UI buffer outside the split\n\
         tree (or clear it with nil). The overlay spans the full window, passes\n\
         pointer events through when no modal is open, persists across layout\n\
         and view changes, and ensures global modals render and receive input\n\
         regardless of which content buffers are currently visible.",
        |args, ctx| {
            let buffer = match args.first() {
                Some(Value::String(name)) => Some(name.clone()),
                Some(Value::Nil) | None => None,
                Some(other) => {
                    return Err(format!(
                        "set-overlay-buffer: expected a buffer name or nil, got {other:?}"
                    ));
                }
            };
            ctx.set_overlay_buffer(buffer);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-buffer-footer",
        "(set-buffer-footer buffer footer-buffer &key rows min-rows max-rows background-color)",
        "Dock a UI buffer as the footer of another: every tile showing BUFFER\n\
         gives the bottom :rows cells of its content area (inside its own\n\
         border) to FOOTER-BUFFER. The footer never scrolls with BUFFER, whose\n\
         view scrolls in the space above it. nil for FOOTER-BUFFER clears the\n\
         footer. :rows is the band height in cells, or :auto to fit the\n\
         footer's content between :min-rows and :max-rows (give the footer's\n\
         root no :height :fill, or it never shrinks).\n\
         :background-color is a theme color name. The footer is not a\n\
         tile: a click in it makes the host tile active, so keys keep going to\n\
         BUFFER; a focused input widget in it sees keys first until Enter,\n\
         Escape, Tab, or a click elsewhere. A buffer already showing in a tile\n\
         of its own is not docked.",
        |args, ctx| buffer_band_native(args, ctx, "set-buffer-footer", false),
    );

    runtime.register_native_with_docs(
        "set-buffer-header",
        "(set-buffer-header buffer header-buffer &key rows min-rows max-rows background-color)",
        "Dock a UI buffer as the header of another: `set-buffer-footer`'s twin,\n\
         in the top band of every tile showing BUFFER (under its tab strip,\n\
         inside its border). BUFFER's view scrolls beneath it. Same options;\n\
         nil for HEADER-BUFFER clears it. A buffer can have both.",
        |args, ctx| buffer_band_native(args, ctx, "set-buffer-header", true),
    );

    runtime.register_native_with_docs(
        "tile-scroll-info",
        "(tile-scroll-info buffer)",
        "Return a dict of native tile scroll and viewport metrics for BUFFER\n\
         (:scroll-left :scroll-top :viewport-width :viewport-height :content-width\n\
         :content-height :max-scroll-left :max-scroll-top :mounted), or nil when\n\
         no metrics have been recorded for BUFFER yet.",
        |args, _ctx| {
            let Some(Value::String(buffer)) = args.first() else {
                return Err("tile-scroll-info: expected a buffer name string".to_string());
            };
            let Some(metrics) = crate::ui::offscreen_surface::buffer_metrics(buffer) else {
                return Ok(Value::Nil);
            };
            let cell = |v: Value| Rc::new(RefCell::new(v));
            let mut map = std::collections::HashMap::new();
            map.insert("mounted".to_string(), cell(Value::Bool(metrics.mounted)));
            map.insert("scroll-left".to_string(), cell(Value::Number(metrics.scroll_left as f64)));
            map.insert("scroll-top".to_string(), cell(Value::Number(metrics.scroll_top as f64)));
            map.insert("viewport-width".to_string(), cell(Value::Number(metrics.viewport_width as f64)));
            map.insert("viewport-height".to_string(), cell(Value::Number(metrics.viewport_height as f64)));
            map.insert("content-width".to_string(), cell(Value::Number(metrics.content_width as f64)));
            map.insert("content-height".to_string(), cell(Value::Number(metrics.content_height as f64)));
            map.insert("max-scroll-left".to_string(), cell(Value::Number(metrics.max_scroll_left() as f64)));
            map.insert("max-scroll-top".to_string(), cell(Value::Number(metrics.max_scroll_top() as f64)));
            Ok(Value::Map(map))
        },
    );

    runtime.register_native_with_docs(
        "set-tile-scroll!",
        "(set-tile-scroll! buffer &key left top)",
        "Programmatically scroll the tile displaying BUFFER using its native\n\
         tile scroll offsets (:left and/or :top in cells), clamped to the tile's\n\
         content bounds.",
        |args, ctx| {
            let Some(Value::String(buffer)) = args.first() else {
                return Err("set-tile-scroll!: expected a buffer name string".to_string());
            };
            let mut left = None;
            let mut top = None;
            let mut rest = args.iter().skip(1);
            while let Some(key) = rest.next() {
                let (Value::Keyword(key), Some(value)) = (key, rest.next()) else {
                    return Err("set-tile-scroll!: options are :keyword value pairs".to_string());
                };
                match (key.as_str(), value) {
                    ("left", Value::Number(n)) if n.is_finite() => left = Some((*n as f32).max(0.0)),
                    ("top", Value::Number(n)) if n.is_finite() => top = Some((*n as f32).max(0.0)),
                    ("left", Value::Nil) | ("top", Value::Nil) => {}
                    _ => return Err(format!("set-tile-scroll!: bad option :{key}")),
                }
            }
            ctx.set_tile_scroll(buffer.clone(), left, top);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "scroll-group-reveal-keys!",
        "(scroll-group-reveal-keys! buffer group keys)",
        "Scroll every mounted `scroll` widget in :scroll-group GROUP within BUFFER\n\
         by the minimum distance needed to maximize the number of descendant\n\
         widgets whose :key is in KEYS that are fully visible in their own scroll\n\
         viewport. Defers until BUFFER's next layout pass if its layout is dirty.\n\
         Does nothing when all visible targets are already fully viewable.",
        |args, ctx| {
            let Some(Value::String(buffer)) = args.first() else {
                return Err(
                    "scroll-group-reveal-keys!: expected a buffer name string".to_string(),
                );
            };
            let Some(Value::String(group)) = args.get(1) else {
                return Err(
                    "scroll-group-reveal-keys!: expected a scroll-group name string".to_string(),
                );
            };
            let Some(Value::List(items)) = args.get(2) else {
                return Err(
                    "scroll-group-reveal-keys!: expected a list of widget key strings".to_string(),
                );
            };
            let mut keys = Vec::with_capacity(items.len());
            for item in items {
                if let Value::String(k) = &*item.borrow()
                    && !k.is_empty()
                {
                    keys.push(k.clone());
                }
            }
            if keys.is_empty() {
                return Ok(Value::Bool(false));
            }
            ctx.scroll_group_reveal_keys(buffer.clone(), group.clone(), keys);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-layout",
        "(set-layout spec)",
        "Set the window layout declaratively. Spec is a nested list:\n\
         (:rows ratio (:cols ratio \"buf-a\" ratio \"buf-b\" ...) ratio \"buf-c\" ...)\n\
         :rows splits horizontally (top/bottom), :cols splits vertically (left/right).\n\
         Each pane is preceded by its ratio (fraction of parent space). Add\n\
         :remember \"stable-key\" to a split to restore its last user-resized ratio\n\
         when a later set-layout rebuilds that split. :gap sets the space between\n\
         a split's panes; on the root split it is also the margin to the window\n\
         edges unless :outer-gap gives that margin separately. Add :flush true on\n\
         a :buf pane to let that tile run through the outer gap to the window\n\
         edges it touches while leaving other tiles inset. :start-height N on\n\
         a :buf pane in a :rows split of two shows it at most N rows tall,\n\
         whatever its ratio, until the split is resized.",
        |args, ctx| {
            let spec_val = args.first().ok_or("set-layout: expected spec argument")?;
            let spec = parse_layout_spec(spec_val).map_err(|e| format!("set-layout: {e}"))?;
            ctx.set_layout(spec);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-window-buffer",
        "(set-window-buffer name)",
        "Show a different buffer in the current tile.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("set-window-buffer expects a buffer name string".to_string());
            };
            ctx.set_window_buffer(name.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-window-buffer-for",
        "(set-window-buffer-for current-name new-name)",
        "Switch the buffer in the tile currently showing current-name to new-name.",
        |args, ctx| {
            let (Some(Value::String(current)), Some(Value::String(new_name))) =
                (args.first(), args.get(1))
            else {
                return Err("set-window-buffer-for expects two buffer name strings".to_string());
            };
            ctx.set_window_buffer_for(current.clone(), new_name.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "select-window-for",
        "(select-window-for name)",
        "Focus the tile currently showing buffer name (applied with the other window ops, after a set-layout queued before it). No-ops if no tile is showing it.",
        |args, ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("select-window-for expects a buffer name string".to_string());
            };
            ctx.select_window_for(name.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "set-window-tabs-for",
        "(set-window-tabs-for current-name tabs)",
        "Replace the tabs on a tile already showing current-name. No-ops if no tile is showing it. Each tab is (label buffer :on-close fn :on-select fn :icon widget-name :icon-fill color); both callbacks get (buffer tab-index), :on-select after a tab-strip click switches the tile to that tab.",
        |args, ctx| {
            let (Some(Value::String(current)), Some(tabs_value)) = (args.first(), args.get(1))
            else {
                return Err(
                    "set-window-tabs-for expects a buffer name string and tabs list".to_string(),
                );
            };
            let tabs = parse_layout_tabs(tabs_value, current)?;
            ctx.set_window_tabs_for(current.clone(), tabs);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "clear-window-tabs-for",
        "(clear-window-tabs-for current-name)",
        "Clear the tab bar on a tile already showing current-name. No-ops if no tile is showing it.",
        |args, ctx| {
            let Some(Value::String(current)) = args.first() else {
                return Err("clear-window-tabs-for expects a buffer name string".to_string());
            };
            ctx.clear_window_tabs_for(current.clone());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "window-hide-status",
        "(window-hide-status)",
        "Toggle the status bar for the current tile.",
        |_args, ctx| {
            ctx.window_hide_status();
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "resize-window",
        "(resize-window delta)",
        "Adjust the parent split ratio by delta (e.g. 0.05 or -0.05).",
        |args, ctx| {
            let Some(Value::Number(delta)) = args.first() else {
                return Err("resize-window expects a number".to_string());
            };
            ctx.resize_window(*delta);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "open-file",
        "(open-file path)",
        "Open a file into a new file-backed buffer and switch to it.",
        |args, ctx| {
            let Some(Value::String(path)) = args.first() else {
                return Err("open-file expects a path string".to_string());
            };
            ctx.open_file(path.clone());
            Ok(Value::Bool(true))
        },
    );

    // ── String utilities ─────────────────────────────────────────────────────

    runtime.register_native_with_docs(
        "string-split",
        "(string-split s separator)",
        "Split a string on a separator string into a list of strings; empty pieces are kept.",
        |args, _ctx| {
            let (Some(Value::String(text)), Some(Value::String(separator))) =
                (args.first(), args.get(1))
            else {
                return Err("string-split expects (string string)".to_string());
            };
            if separator.is_empty() {
                return Err("string-split separator must not be empty".to_string());
            }
            Ok(Value::List(
                text.split(separator.as_str())
                    .map(|piece| Rc::new(RefCell::new(Value::String(piece.to_string()))))
                    .collect(),
            ))
        },
    );

    runtime.register_native_with_docs(
        "substring",
        "(substring s start [end])",
        "Extract a substring by character index.",
        |args, _ctx| {
            let Some(Value::String(s)) = args.first() else {
                return Err("substring expects a string".to_string());
            };
            let Some(Value::Number(start)) = args.get(1) else {
                return Err("substring expects a start index".to_string());
            };
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len();
            let start = ((*start).max(0.0) as usize).min(len);
            let end = match args.get(2) {
                Some(Value::Number(e)) => ((*e).max(0.0) as usize).min(len),
                _ => len,
            };
            if end < start {
                return Ok(Value::String(String::new()));
            }
            Ok(Value::String(chars[start..end].iter().collect()))
        },
    );

    runtime.register_native_with_docs(
        "string-starts-with?",
        "(string-starts-with? s prefix)",
        "Return true if string starts with prefix.",
        |args, _ctx| {
            let (Some(Value::String(s)), Some(Value::String(prefix))) = (args.first(), args.get(1))
            else {
                return Err("string-starts-with? expects two strings".to_string());
            };
            Ok(Value::Bool(s.starts_with(prefix.as_str())))
        },
    );

    runtime.register_native_with_docs(
        "string-ends-with?",
        "(string-ends-with? s suffix)",
        "Return true if string ends with suffix.",
        |args, _ctx| {
            let (Some(Value::String(s)), Some(Value::String(suffix))) = (args.first(), args.get(1))
            else {
                return Err("string-ends-with? expects two strings".to_string());
            };
            Ok(Value::Bool(s.ends_with(suffix.as_str())))
        },
    );

    runtime.register_native_with_docs(
        "string-contains?",
        "(string-contains? s needle)",
        "Return true if string contains needle.",
        |args, _ctx| {
            let (Some(Value::String(s)), Some(Value::String(needle))) = (args.first(), args.get(1))
            else {
                return Err("string-contains? expects two strings".to_string());
            };
            Ok(Value::Bool(s.contains(needle.as_str())))
        },
    );

    runtime.register_native_with_docs(
        "string-downcase",
        "(string-downcase s)",
        "Return a lowercase copy of the string.",
        |args, _ctx| {
            let Some(Value::String(s)) = args.first() else {
                return Err("string-downcase expects a string".to_string());
            };
            Ok(Value::String(s.to_ascii_lowercase()))
        },
    );

    runtime.register_native_with_docs(
        "cycle-view-mode",
        "(cycle-view-mode)",
        "Toggle the primary view mode between ui and text. Returns the new mode name.",
        |_args, ctx| {
            ctx.cycle_view_mode();
            Ok(Value::String("cycled".to_string()))
        },
    );

    runtime.register_native_with_docs(
        "display-line-numbers-mode",
        "(display-line-numbers-mode)",
        "Toggle the line-number gutter in the current buffer.",
        |_args, ctx| {
            ctx.toggle_line_numbers();
            Ok(Value::Nil)
        },
    );

    runtime.register_native_with_docs(
        "global-display-line-numbers-mode",
        "(global-display-line-numbers-mode)",
        "Toggle line numbers in DGenLisp code buffers (on by default), clearing per-buffer toggles.",
        |_args, ctx| {
            ctx.toggle_global_line_numbers();
            Ok(Value::Nil)
        },
    );

    runtime.register_native_with_docs(
        "set-view-mode",
        "(set-view-mode mode)",
        "Set the view mode to \"ui\", \"text\", or \"both\". Returns the requested mode.",
        |args, ctx| {
            let Some(Value::String(mode)) = args.first() else {
                return Err("set-view-mode expects a mode string".to_string());
            };
            ctx.set_view_mode(mode.clone());
            Ok(Value::String(mode.clone()))
        },
    );

    runtime.register_native_with_docs(
        "view-mode",
        "(view-mode)",
        "Return the current view mode: \"both\", \"ui\", or \"text\".",
        |_args, ctx| Ok(Value::String(ctx.current_view_mode())),
    );

    runtime.register_native_with_docs(
        "set-text-zoom",
        "(set-text-zoom factor)",
        "Set the editor text zoom used by text-only/code buffers. 1.0 is the default.",
        |args, ctx| {
            let Some(Value::Number(zoom)) = args.first() else {
                return Err("set-text-zoom expects a number".to_string());
            };
            if !zoom.is_finite() {
                return Err("set-text-zoom expects a finite number".to_string());
            }
            if !((MIN_TEXT_ZOOM as f64)..=(MAX_TEXT_ZOOM as f64)).contains(zoom) {
                return Err(format!(
                    "set-text-zoom expects a number between {MIN_TEXT_ZOOM:.2} and {MAX_TEXT_ZOOM:.2}"
                ));
            }
            ctx.set_text_zoom(*zoom);
            Ok(Value::Number(*zoom))
        },
    );

    runtime.register_native_with_docs(
        "grab-pointer",
        "(grab-pointer &optional hide)",
        "From a box's :on-mouse-down or :on-drag: keep the press-drag-release in progress on the box it started on, so every further drag reaches that box's :on-drag wherever the pointer goes (as :capture-pointer does). With `hide` true the pointer also disappears immediately and moves without limit until release, then returns to where it was pressed (as :hidden-drag does). Useful when a gesture chooses at press or drag time whether to capture and hide the pointer (e.g. a plain press dials a step value while Shift/Cmd drags select across steps).",
        |args, _ctx| {
            let hide = !matches!(args.first(), None | Some(Value::Nil | Value::Bool(false)));
            crate::widget_render::request_pointer_grab(hide);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "animation-start",
        "(animation-start &optional duration)",
        "Start a one-shot shader animation: returns now on the clock shader `itime` reads, and keeps frames coming for `duration` seconds (none without it). Store the result in state a `defwidget` reads and animate on (- itime start); no reset is needed, the shader settles once the time has passed.",
        |args, _ctx| {
            let now = crate::widget_render::sdf_widget::sdf_animation_clock_now();
            match args.first() {
                Some(Value::Number(duration)) if *duration > 0.0 => {
                    crate::widget_render::sdf_widget::request_sdf_animation_until(
                        now + *duration as f32,
                    );
                }
                Some(Value::Number(_)) | None => {}
                Some(other) => {
                    return Err(format!(
                        "animation-start expects a duration in seconds, got {}",
                        format_lisp_value(other)
                    ));
                }
            }
            Ok(Value::Number(now as f64))
        },
    );

    runtime.register_native_with_docs(
        "toast",
        "(toast text &key :kind :progress)",
        "Show a bottom-right window toast. :kind is :success (default, ~1.2s), :error (~4s, dismissed by the next keypress), or :loading (animated spinner that stays until the next toast replaces it; calling again updates it in place). :progress 0..1 adds a progress bar to a :loading toast.",
        |args, ctx| {
            let Some(Value::String(text)) = args.first() else {
                return Err("toast expects a text string".to_string());
            };
            let mut kind = crate::host::ToastKind::Success;
            let mut progress = None;
            let mut i = 1;
            while i < args.len() {
                match (args.get(i), args.get(i + 1)) {
                    (Some(Value::Keyword(key)), Some(Value::Keyword(label) | Value::String(label)))
                        if key == "kind" =>
                    {
                        kind = crate::host::ToastKind::from_label(label).ok_or_else(|| {
                            format!("toast :kind must be :success, :error or :loading, got {label}")
                        })?;
                    }
                    (Some(Value::Keyword(key)), Some(Value::Number(value))) if key == "progress" => {
                        progress = Some(*value as f32);
                    }
                    (Some(other), _) => {
                        return Err(format!("toast: unexpected argument {}", format_lisp_value(other)));
                    }
                    (None, _) => {}
                }
                i += 2;
            }
            ctx.show_toast_with_progress(text.clone(), kind, progress);
            Ok(Value::Nil)
        },
    );

    runtime.register_native_with_docs(
        "text-zoom",
        "(text-zoom)",
        "Return the current editor text zoom.",
        |_args, ctx| Ok(Value::Number(ctx.text_zoom())),
    );

    runtime.register_native_with_docs(
        "set-ui-zoom",
        "(set-ui-zoom factor)",
        "Set the global UI zoom factor scaling the entire application (0.50 to 2.00; 1.0 is default).",
        |args, ctx| {
            let Some(Value::Number(zoom)) = args.first() else {
                return Err("set-ui-zoom expects a number".to_string());
            };
            if !zoom.is_finite() {
                return Err("set-ui-zoom expects a finite number".to_string());
            }
            if !((MIN_UI_ZOOM as f64)..=(MAX_UI_ZOOM as f64)).contains(zoom) {
                return Err(format!(
                    "set-ui-zoom expects a number between {MIN_UI_ZOOM:.2} and {MAX_UI_ZOOM:.2}"
                ));
            }
            ctx.set_ui_zoom(*zoom);
            Ok(Value::Number(*zoom))
        },
    );

    runtime.register_native_with_docs(
        "ui-zoom",
        "(ui-zoom)",
        "Return the current global UI zoom factor.",
        |_args, ctx| Ok(Value::Number(ctx.ui_zoom())),
    );

    runtime.register_native_with_docs(
        "ui-zoom-in",
        "(ui-zoom-in)",
        "Increase the global UI zoom by one step.",
        |_args, ctx| {
            let next = step_ui_zoom_factor(ctx.ui_zoom() as f32, 1) as f64;
            ctx.set_ui_zoom(next);
            Ok(Value::Number(next))
        },
    );

    runtime.register_native_with_docs(
        "ui-zoom-out",
        "(ui-zoom-out)",
        "Decrease the global UI zoom by one step.",
        |_args, ctx| {
            let next = step_ui_zoom_factor(ctx.ui_zoom() as f32, -1) as f64;
            ctx.set_ui_zoom(next);
            Ok(Value::Number(next))
        },
    );

    runtime.register_native_with_docs(
        "ui-zoom-reset",
        "(ui-zoom-reset)",
        "Reset the global UI zoom to 1.0 (100%).",
        |_args, ctx| {
            let next = DEFAULT_UI_ZOOM as f64;
            ctx.set_ui_zoom(next);
            Ok(Value::Number(next))
        },
    );

    runtime.register_native_with_docs(
        "string-trim",
        "(string-trim s)",
        "Remove leading and trailing whitespace.",
        |args, _ctx| {
            let Some(Value::String(s)) = args.first() else {
                return Err("string-trim expects a string".to_string());
            };
            Ok(Value::String(s.trim().to_string()))
        },
    );

    runtime.register_native_with_docs(
        "apply-theme",
        "(apply-theme map)",
        "Apply a theme from a map of field name → color entries. Only fields present in the map are updated.",
        |args, ctx| {
            let Some(Value::Map(_)) = args.first() else {
                return Err("apply-theme expects a map".to_string());
            };
            ctx.apply_theme(args.into_iter().next().unwrap());
            Ok(Value::Bool(true))
        },
    );

    register_theme_editor_natives(runtime);
    register_look_natives(runtime);
}

/// An optional path argument: absent or nil is None, a string is the path.
fn optional_path_arg(arg: Option<&Value>, native: &str) -> Result<Option<PathBuf>, String> {
    match arg {
        None | Some(Value::Nil) => Ok(None),
        Some(Value::String(path)) => Ok(Some(PathBuf::from(path))),
        Some(_) => Err(format!("{native} expects an optional path string")),
    }
}

pub(super) fn extract_suggested_name(payload: &Value) -> Option<String> {
    let Value::Map(map) = payload else {
        return None;
    };
    let value = map.get("suggested-name").or_else(|| map.get("name"))?;
    match &*value.borrow() {
        Value::String(name) if !name.is_empty() => Some(name.clone()),
        _ => None,
    }
}

struct DirectoryEntryInfo {
    display: String,
    permissions: String,
    links: u64,
    owner: String,
    group: String,
    modified: String,
}

fn describe_directory_entry(
    path: &Path,
    metadata: &std::fs::Metadata,
    name: &str,
) -> DirectoryEntryInfo {
    #[cfg(unix)]
    {
        if let Some(info) = describe_directory_entry_unix(path, metadata, name) {
            return info;
        }
    }

    let permissions = if metadata.permissions().readonly() {
        "-r--r--r--"
    } else if metadata.is_dir() {
        "drwxr-xr-x"
    } else {
        "-rw-r--r--"
    };
    let display_name = if metadata.is_dir() {
        format!("{name}/")
    } else {
        name.to_string()
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|time| time.as_secs().to_string())
        .unwrap_or_else(|| "-".to_string());
    let display = format!(
        "{permissions} {:>2} {:>6} {modified:>12} {display_name}",
        1,
        metadata.len()
    );
    DirectoryEntryInfo {
        display,
        permissions: permissions.to_string(),
        links: 1,
        owner: "-".to_string(),
        group: "-".to_string(),
        modified,
    }
}

#[cfg(unix)]
fn describe_directory_entry_unix(
    path: &Path,
    metadata: &std::fs::Metadata,
    name: &str,
) -> Option<DirectoryEntryInfo> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let display_name = if metadata.is_dir() {
        format!("{name}/")
    } else {
        name.to_string()
    };

    let stat_output = Command::new("stat")
        .args(["-f", "%Sp\t%l\t%Su\t%Sg\t%z\t%Sm", "-t", "%b %e %H:%M"])
        .arg(path)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok());

    if let Some(output) = stat_output {
        let line = output.trim_end();
        let mut parts = line.split('\t');
        let permissions = parts.next()?.to_string();
        let links = parts.next()?.parse::<u64>().ok()?;
        let owner = parts.next()?.to_string();
        let group = parts.next()?.to_string();
        let size = parts.next()?.parse::<u64>().ok()?;
        let modified = parts.next()?.to_string();
        let size_text = format_size(size);
        let display =
            format!("{permissions} {links:>2} {size_text:>6} {modified:>12} {display_name}");
        return Some(DirectoryEntryInfo {
            display,
            permissions,
            links,
            owner,
            group,
            modified,
        });
    }

    let mode = metadata.permissions().mode();
    let file_type = if metadata.is_dir() { 'd' } else { '-' };
    let permissions = format!(
        "{}{}{}{}{}{}{}{}{}{}",
        file_type,
        bit(mode, 0o400, 'r'),
        bit(mode, 0o200, 'w'),
        bit(mode, 0o100, 'x'),
        bit(mode, 0o040, 'r'),
        bit(mode, 0o020, 'w'),
        bit(mode, 0o010, 'x'),
        bit(mode, 0o004, 'r'),
        bit(mode, 0o002, 'w'),
        bit(mode, 0o001, 'x')
    );
    let links = metadata.nlink();
    let owner = metadata.uid().to_string();
    let group = metadata.gid().to_string();
    let modified = metadata.mtime().to_string();
    let size_text = format_size(metadata.size());
    let display = format!("{permissions} {links:>2} {size_text:>6} {modified:>12} {display_name}",);
    Some(DirectoryEntryInfo {
        display,
        permissions,
        links,
        owner,
        group,
        modified,
    })
}

#[cfg(unix)]
fn bit(mode: u32, flag: u32, ch: char) -> char {
    if mode & flag != 0 { ch } else { '-' }
}

fn format_size(size: u64) -> String {
    const UNITS: [&str; 5] = ["", "K", "M", "G", "T"];
    let mut value = size as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }

    if unit == 0 {
        size.to_string()
    } else if value >= 10.0 {
        format!("{value:.0}{}", UNITS[unit])
    } else {
        format!("{value:.1}{}", UNITS[unit])
    }
}

fn parse_buffer_text_style(
    map: &HashMap<String, Rc<RefCell<Value>>>,
) -> Result<BufferTextStyle, String> {
    Ok(BufferTextStyle {
        line: map.get("line").and_then(|v| match &*v.borrow() {
            Value::Number(n) if *n >= 0.0 => Some(*n as usize),
            _ => None,
        }),
        current_line: map
            .get("current-line")
            .is_some_and(|v| matches!(&*v.borrow(), Value::Bool(true))),
        start: map.get("start").and_then(|v| match &*v.borrow() {
            Value::Number(n) if *n >= 0.0 => Some(*n as usize),
            _ => None,
        }),
        end: map.get("end").and_then(|v| match &*v.borrow() {
            Value::Number(n) if *n >= 0.0 => Some(*n as usize),
            _ => None,
        }),
        full_line: map
            .get("full-line")
            .is_some_and(|v| matches!(&*v.borrow(), Value::Bool(true))),
        fg: map.get("fg").map(parse_style_color).transpose()?,
        bg: map.get("bg").map(parse_style_color).transpose()?,
        bold: map
            .get("bold")
            .is_some_and(|v| matches!(&*v.borrow(), Value::Bool(true))),
    })
}

fn parse_style_color(value: &Rc<RefCell<Value>>) -> Result<crate::backend::Color, String> {
    match &*value.borrow() {
        Value::Keyword(name) | Value::String(name) => {
            theme::named_color(name).ok_or_else(|| format!("Unknown style color '{name}'"))
        }
        _ => Err("Style colors must be keywords or strings".to_string()),
    }
}

#[cfg(test)]
mod asset_metadata_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("eseqlisp-{name}-{nonce}"));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn map_number(map: &HashMap<String, Rc<RefCell<Value>>>, key: &str) -> f64 {
        let value = map.get(key).unwrap().borrow();
        let Value::Number(value) = &*value else {
            panic!("expected numeric :{key}, got {value:?}");
        };
        *value
    }

    fn list_strings(value: &Rc<RefCell<Value>>) -> Vec<String> {
        let value = value.borrow();
        let Value::List(values) = &*value else {
            panic!("expected string list, got {value:?}");
        };
        values
            .iter()
            .map(|value| {
                let value = value.borrow();
                let Value::String(value) = &*value else {
                    panic!("expected string, got {value:?}");
                };
                value.clone()
            })
            .collect()
    }

    #[test]
    fn asset_metadata_reads_object_header_and_derives_counts() {
        let root = temp_root("asset-metadata-object");
        let path = root.join("bank.json");
        std::fs::write(
            &path,
            r#"{
                "shape": [2, 4],
                "data": [0, 1, 2, 3, 4, 5, 6, 7],
                "kind": "wavetable-bank",
                "waves_per_set": 2,
                "sets": ["A", "B"],
                "wave_names": ["a", "b", "c", "d"],
                "source": "test",
                "layout": "wave-major"
            }"#,
        )
        .unwrap();

        let mut runtime = Runtime::new();
        register_editor_natives(&mut runtime);
        runtime.shared.borrow_mut().current_buffer_path = Some(root.join("ui.lisp"));
        let Some(Value::Map(map)) = runtime
            .eval_str(r#"(asset-metadata "bank.json")"#)
            .unwrap()
        else {
            panic!("expected metadata map from Lisp native");
        };
        assert_eq!(map_number(&map, "wave-count"), 4.0);
        assert_eq!(map_number(&map, "set-count"), 2.0);
        assert_eq!(list_strings(map.get("sets").unwrap()), ["A", "B"]);
        assert_eq!(list_strings(map.get("wave-names").unwrap()).len(), 4);
        assert!(matches!(&*map.get("kind").unwrap().borrow(), Value::String(kind) if kind == "wavetable-bank"));
        assert!(
            !format_lisp_value(&Value::Map(map)).contains("0 1 2 3"),
            "asset data must not enter the returned Lisp value"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn asset_metadata_reads_only_registered_explicit_source_roots() {
        let root = temp_root("asset-metadata-registered-base");
        std::fs::write(
            root.join("bank.json"),
            r#"{"shape":[2],"data":[0,1],"sets":["A","B"]}"#,
        )
        .unwrap();
        let unregistered = temp_root("asset-metadata-unregistered-base");
        std::fs::write(
            unregistered.join("bank.json"),
            r#"{"shape":[2],"data":[0,1],"sets":["wrong"]}"#,
        )
        .unwrap();

        let registered = crate::widget_render::patcher::register_asset_source_root(&root);
        let mut runtime = Runtime::new();
        register_editor_natives(&mut runtime);
        let expression = format!(
            "(asset-metadata \"bank.json\" \"{}\")",
            registered.to_string_lossy()
        );
        assert!(matches!(runtime.eval_str(&expression).unwrap(), Some(Value::Map(_))));

        let expression = format!(
            "(asset-metadata \"bank.json\" \"{}\")",
            unregistered.to_string_lossy()
        );
        assert_eq!(runtime.eval_str(&expression).unwrap(), Some(Value::Nil));

        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(unregistered).unwrap();
    }

    #[test]
    fn asset_metadata_rejects_bare_array() {
        let root = temp_root("asset-metadata-array");
        let path = root.join("bank.json");
        std::fs::write(&path, "[0, 1, 2, 3]").unwrap();
        assert!(load_asset_metadata(&path).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn asset_metadata_returns_none_for_missing_file() {
        let root = temp_root("asset-metadata-missing");
        assert!(load_asset_metadata(&root.join("missing.json")).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn asset_metadata_clamps_advisory_names_to_derived_counts() {
        let root = temp_root("asset-metadata-clamp");
        let path = root.join("bank.json");
        std::fs::write(
            &path,
            r#"{
                "shape": [1, 5],
                "data": [0, 1, 2, 3, 4],
                "waves_per_set": 2,
                "sets": ["A", "B", "truncated remainder"],
                "wave_names": ["1", "2", "3", "4", "5", "extra"]
            }"#,
        )
        .unwrap();

        let Value::Map(map) = asset_metadata_value(load_asset_metadata(&path).unwrap()) else {
            panic!("expected metadata map");
        };
        assert_eq!(map_number(&map, "set-count"), 2.0);
        assert_eq!(list_strings(map.get("sets").unwrap()), ["A", "B"]);
        assert_eq!(list_strings(map.get("wave-names").unwrap()).len(), 5);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn asset_metadata_keeps_all_sets_when_waves_per_set_is_absent() {
        let root = temp_root("asset-metadata-sets-without-waves-per-set");
        let path = root.join("bank.json");
        std::fs::write(
            &path,
            r#"{
                "shape": [4, 2],
                "data": [0, 1, 2, 3, 4, 5, 6, 7],
                "sets": ["A", "B"]
            }"#,
        )
        .unwrap();

        let Value::Map(map) = asset_metadata_value(load_asset_metadata(&path).unwrap()) else {
            panic!("expected metadata map");
        };
        assert_eq!(map_number(&map, "set-count"), 2.0);
        assert_eq!(list_strings(map.get("sets").unwrap()), ["A", "B"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn asset_metadata_resolution_matches_dgen_local_user_factory_precedence() {
        let root = temp_root("asset-metadata-resolution");
        let draft = root.join("draft");
        let fallback = root.join("fallback");
        let user = root.join("user");
        let factory = root.join("factory");
        for tier in [&draft, &fallback, &user, &factory] {
            std::fs::create_dir_all(tier.join("waves")).unwrap();
        }
        let relative = "waves/bank.json";
        let draft_path = draft.join(relative);
        let fallback_path = fallback.join(relative);
        let user_path = user.join(relative);
        let factory_path = factory.join(relative);
        std::fs::write(&factory_path, "factory").unwrap();
        std::fs::write(&user_path, "user").unwrap();
        std::fs::write(&fallback_path, "fallback").unwrap();
        std::fs::write(&draft_path, "draft").unwrap();

        let resolve = || {
            crate::widget_render::patcher::resolve_asset_reference_with_fallback_roots(
                relative,
                Some(&draft),
                Some(&fallback),
                Some(&user),
                Some(&factory),
            )
            .unwrap()
        };
        assert_eq!(resolve(), draft_path.canonicalize().unwrap());
        std::fs::remove_file(&draft_path).unwrap();
        assert_eq!(resolve(), fallback_path.canonicalize().unwrap());
        std::fs::remove_file(&fallback_path).unwrap();
        assert_eq!(resolve(), user_path.canonicalize().unwrap());
        std::fs::remove_file(&user_path).unwrap();
        assert_eq!(resolve(), factory_path.canonicalize().unwrap());
        assert!(crate::widget_render::patcher::resolve_asset_reference_with_fallback_roots(
            factory_path.to_str().unwrap(),
            Some(&draft),
            Some(&fallback),
            Some(&user),
            Some(&factory),
        )
        .is_none());
        std::fs::remove_dir_all(root).unwrap();
    }
}

fn color_value(color: crate::backend::Color) -> Value {
    Value::List(
        [color.r, color.g, color.b, color.a]
            .into_iter()
            .map(|n| Rc::new(RefCell::new(Value::Number(((n as f64) * 1000.0).round() / 1000.0))))
            .collect(),
    )
}

fn number_args<const N: usize>(args: &[Value], native: &str) -> Result<[f32; N], String> {
    let mut out = [0.0f32; N];
    for (index, slot) in out.iter_mut().enumerate() {
        match args.get(index) {
            Some(Value::Number(n)) => *slot = *n as f32,
            _ => return Err(format!("{native} expects {N} numbers")),
        }
    }
    Ok(out)
}

fn number_list(values: &[f32]) -> Value {
    Value::List(
        values
            .iter()
            .map(|n| Rc::new(RefCell::new(Value::Number(*n as f64))))
            .collect(),
    )
}

fn string_arg<'a>(args: &'a [Value], index: usize, native: &str) -> Result<&'a str, String> {
    match args.get(index) {
        Some(Value::String(text)) => Ok(text),
        _ => Err(format!("{native} expects a string at argument {}", index + 1)),
    }
}

fn slot_key(name: &str) -> String {
    name.trim_start_matches(':').replace('_', "-")
}

/// Slot edits from a list of `(name color)` pairs (in order; a later pair
/// for the same slot wins) or a dict, keeping only parseable colors.
fn color_edits(value: Option<&Value>, native: &str) -> Result<Vec<(String, crate::backend::Color)>, String> {
    let mut edits: Vec<(String, crate::backend::Color)> = Vec::new();
    match value {
        Some(Value::List(pairs)) => {
            for pair in pairs {
                let Value::List(items) = &*pair.borrow() else {
                    return Err(format!("{native} expects (name color) pairs"));
                };
                let (Some(name), Some(color)) = (items.first(), items.get(1)) else {
                    return Err(format!("{native} expects (name color) pairs"));
                };
                let name = match &*name.borrow() {
                    Value::String(text) | Value::Keyword(text) | Value::Symbol(text) => slot_key(text),
                    _ => return Err(format!("{native}: a slot name must be a string")),
                };
                if let Some(color) = theme::parse_color_value(&color.borrow()) {
                    edits.retain(|(existing, _)| *existing != name);
                    edits.push((name, color));
                }
            }
        }
        Some(Value::Map(map)) => {
            edits = map
                .iter()
                .filter_map(|(name, value)| {
                    let color = theme::parse_color_value(&value.borrow())?;
                    Some((slot_key(name), color))
                })
                .collect();
            // HashMap order is arbitrary; appended slots land in a stable order.
            edits.sort_by(|a, b| a.0.cmp(&b.0));
        }
        _ => return Err(format!("{native} expects a list of (name color) pairs")),
    }
    Ok(edits)
}

/// Sort key for the "colors in this theme" grid: greys first (dark to
/// light), then chromatic colors by hue band and lightness.
fn swatch_order(color: crate::backend::Color) -> (u8, u8, i32) {
    let [h, s, v] = crate::widget_render::color_picker::rgb_to_hsv(color.r, color.g, color.b);
    let grey = s < 0.12 || v < 0.08;
    let band = if grey { 0 } else { 1 + ((h * 12.0).floor() as u8).min(11) };
    (u8::from(!grey), band, (v * 1000.0) as i32)
}

fn read_theme_file(path: &str, native: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{native}: {path}: {error}"))
}

/// `(group knob value)` edits, a value being a number or a colour's channels.
fn knob_edits(value: Option<&Value>, native: &str) -> Result<Vec<crate::ui::look_file::KnobEdit>, String> {
    use crate::ui::look_file::{KnobEdit, KnobValue};
    let malformed = || format!("{native} expects a list of (group knob value) edits");
    let Some(Value::List(edits)) = value else { return Err(malformed()) };
    edits
        .iter()
        .map(|edit| {
            let Value::List(parts) = &*edit.borrow() else { return Err(malformed()) };
            let [group, knob, value] = parts.as_slice() else { return Err(malformed()) };
            let (Value::String(group), Value::String(knob)) = (&*group.borrow(), &*knob.borrow()) else {
                return Err(malformed());
            };
            let value = match &*value.borrow() {
                Value::Number(number) if number.is_finite() => KnobValue::Number(*number),
                Value::List(channels) => {
                    let channels: Vec<f64> = channels
                        .iter()
                        .filter_map(|channel| match &*channel.borrow() {
                            Value::Number(number) if number.is_finite() => Some(*number),
                            _ => None,
                        })
                        .collect();
                    KnobValue::Color(channels.try_into().map_err(|_| malformed())?)
                }
                _ => return Err(malformed()),
            };
            Ok(KnobEdit { group: group.clone(), knob: knob.clone(), value })
        })
        .collect()
}

fn register_look_natives(runtime: &mut Runtime) {
    runtime.register_native_with_docs(
        "look-file-save",
        "(look-file-save path look edits)",
        "Write (group knob value) edits into the :knobs of the (deflook LOOK ...) form in the file at path, replacing only each knob's default (comments and layout are kept). A value is a number or a colour's (r g b a). Returns true, or a string saying why nothing was written.",
        |args, _ctx| {
            let path = string_arg(&args, 0, "look-file-save")?;
            let look = string_arg(&args, 1, "look-file-save")?;
            let edits = knob_edits(args.get(2), "look-file-save")?;
            let saved = std::fs::read_to_string(path)
                .map_err(|error| error.to_string())
                .and_then(|text| crate::ui::look_file::apply_knob_edits(&text, look, &edits))
                .and_then(|text| std::fs::write(path, text).map_err(|error| error.to_string()));
            Ok(match saved {
                Ok(()) => Value::Bool(true),
                Err(error) => Value::String(format!("{path}: {error}")),
            })
        },
    );
}

fn register_theme_editor_natives(runtime: &mut Runtime) {
    runtime.register_native_with_docs(
        "theme-slots",
        "(theme-slots [path])",
        "Every theme color slot in declaration order, as dicts with :name (keyword name without the colon), :color (r g b a), :widget (the widget name when the slot holds one, else nil) and :folder (the name's first dash segment when at least three slots share it, else \"general\"). With a theme file path, each row also has :in-file, true when that file sets the slot. Includes theme maps queued by apply-theme this evaluation.",
        |args, ctx| {
            let in_file: Option<std::collections::HashSet<String>> = match args.first() {
                Some(Value::String(path)) => {
                    let text = read_theme_file(path, "theme-slots")?;
                    let dict = crate::ui::theme_file::ThemeDict::scan(&text)
                        .map_err(|error| format!("theme-slots: {path}: {error}"))?;
                    Some(dict.names().into_iter().collect())
                }
                _ => None,
            };
            let theme = ctx.effective_theme();
            let slots = theme::slot_colors_in(&theme);
            let prefix = |name: &str| name.split('-').next().unwrap_or(name).to_string();
            let mut prefix_counts: HashMap<String, usize> = HashMap::new();
            for (name, _) in &slots {
                *prefix_counts.entry(prefix(name)).or_default() += 1;
            }
            let cell = |value: Value| Rc::new(RefCell::new(value));
            let rows = slots
                .into_iter()
                .map(|(name, color)| {
                    let widget = theme::named_widget_in(&theme, &name)
                        .map(Value::String)
                        .unwrap_or(Value::Nil);
                    let head = prefix(&name);
                    let folder = if prefix_counts[&head] >= 3 { head } else { "general".to_string() };
                    let mut row = HashMap::new();
                    if let Some(in_file) = &in_file {
                        row.insert("in-file".to_string(), cell(Value::Bool(in_file.contains(&name))));
                    }
                    row.insert("folder".to_string(), cell(Value::String(folder)));
                    row.insert("name".to_string(), cell(Value::String(name)));
                    row.insert("color".to_string(), cell(color_value(color)));
                    row.insert("widget".to_string(), cell(widget));
                    cell(Value::Map(row))
                })
                .collect();
            Ok(Value::List(rows))
        },
    );

    runtime.register_native_with_docs(
        "theme-file-save",
        "(theme-file-save path edits)",
        "Write (name color) pairs (or a dict of slot -> color) into the theme file at path, replacing existing values in place (comments and layout are kept) and appending slots the file does not set yet.",
        |args, _ctx| {
            let path = string_arg(&args, 0, "theme-file-save")?;
            let edits = color_edits(args.get(1), "theme-file-save")?;
            let text = read_theme_file(path, "theme-file-save")?;
            let out = crate::ui::theme_file::apply_color_edits(&text, &edits)
                .map_err(|error| format!("theme-file-save: {path}: {error}"))?;
            std::fs::write(path, out).map_err(|error| format!("theme-file-save: {path}: {error}"))?;
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "theme-file-save-as",
        "(theme-file-save-as source-path new-path def-name edits)",
        "Copy the theme file at source-path to new-path (which must not exist) with edits applied, renaming its (def NAME ...) to def-name. edits should carry every slot the copy must pin, so the new theme does not inherit from whichever theme was loaded before it.",
        |args, _ctx| {
            let source = string_arg(&args, 0, "theme-file-save-as")?;
            let target = string_arg(&args, 1, "theme-file-save-as")?;
            let def_name = string_arg(&args, 2, "theme-file-save-as")?;
            let edits = color_edits(args.get(3), "theme-file-save-as")?;
            if Path::new(target).exists() {
                return Err(format!("theme-file-save-as: {target} already exists"));
            }
            let text = read_theme_file(source, "theme-file-save-as")?;
            let text = crate::ui::theme_file::rename_theme_def(&text, def_name);
            let out = crate::ui::theme_file::apply_color_edits(&text, &edits)
                .map_err(|error| format!("theme-file-save-as: {source}: {error}"))?;
            std::fs::write(target, out)
                .map_err(|error| format!("theme-file-save-as: {target}: {error}"))?;
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "hsv->rgb",
        "(hsv->rgb h s v)",
        "Convert HSV (each 0..1) to a list (r g b), each 0..1.",
        |args, _ctx| {
            let [h, s, v] = number_args::<3>(&args, "hsv->rgb")?;
            Ok(number_list(&crate::widget_render::color_picker::hsv_to_rgb(h, s, v)))
        },
    );

    runtime.register_native_with_docs(
        "rgb->hsv",
        "(rgb->hsv r g b)",
        "Convert RGB (each 0..1) to a list (h s v), each 0..1. Grey has hue 0.",
        |args, _ctx| {
            let [r, g, b] = number_args::<3>(&args, "rgb->hsv")?;
            Ok(number_list(&crate::widget_render::color_picker::rgb_to_hsv(r, g, b)))
        },
    );

    runtime.register_native_with_docs(
        "apply-theme-slots",
        "(apply-theme-slots pairs)",
        "Apply a list of (slot-name color) pairs to the live theme, like apply-theme with computed slot names.",
        |args, ctx| {
            let edits = color_edits(args.first(), "apply-theme-slots")?;
            let map = edits
                .into_iter()
                .map(|(name, color)| (name, Rc::new(RefCell::new(color_value(color)))))
                .collect();
            ctx.apply_theme(Value::Map(map));
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "distinct-colors",
        "(distinct-colors colors)",
        "The distinct colors in a list (compared at 8-bit precision, alpha included) as (color count) pairs: greys dark to light, then by hue and lightness.",
        |args, _ctx| {
            let Some(Value::List(items)) = args.first() else {
                return Err("distinct-colors expects a list of colors".to_string());
            };
            let mut seen: Vec<(String, crate::backend::Color, usize)> = Vec::new();
            for item in items {
                let Some(color) = theme::parse_color_value(&item.borrow()) else {
                    continue;
                };
                let hex = theme::color_hex(color);
                match seen.iter_mut().find(|(key, _, _)| *key == hex) {
                    Some(entry) => entry.2 += 1,
                    None => seen.push((hex, color, 1)),
                }
            }
            seen.sort_by_key(|(_, color, _)| swatch_order(*color));
            Ok(Value::List(
                seen.into_iter()
                    .map(|(_, color, count)| {
                        Rc::new(RefCell::new(Value::List(vec![
                            Rc::new(RefCell::new(color_value(color))),
                            Rc::new(RefCell::new(Value::Number(count as f64))),
                        ])))
                    })
                    .collect(),
            ))
        },
    );

    runtime.register_native_with_docs(
        "color->hex",
        "(color->hex color)",
        "Format a color (r g b [a]) as #rrggbb, with an aa suffix when it is not opaque.",
        |args, _ctx| {
            let color = args
                .first()
                .and_then(theme::parse_color_value)
                .ok_or("color->hex expects a color")?;
            Ok(Value::String(theme::color_hex(color)))
        },
    );

    runtime.register_native_with_docs(
        "hex->color",
        "(hex->color text)",
        "Parse #rrggbb / #rrggbbaa (the # is optional) into (r g b a), or nil when it is not a hex color.",
        |args, _ctx| {
            let Some(Value::String(text)) = args.first() else {
                return Ok(Value::Nil);
            };
            let text = text.trim();
            let hex = text.strip_prefix('#').unwrap_or(text);
            if hex.is_empty() || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Ok(Value::Nil);
            }
            Ok(theme::parse_color_value(&Value::String(format!("#{hex}")))
                .map(color_value)
                .unwrap_or(Value::Nil))
        },
    );

    runtime.register_native_with_docs(
        "theme-pick-start",
        "(theme-pick-start callback)",
        "Enter inspect mode as a theme pick: hovering a widget shows the theme slots it paints with, and clicking calls (callback groups) with one dict per widget from the clicked one outward, :label and :slots (slot names). Esc cancels.",
        |args, ctx| {
            let Some(callback) = args.into_iter().next() else {
                return Err("theme-pick-start expects a callback".to_string());
            };
            ctx.start_theme_pick(callback);
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "show-in-side-pane",
        "(show-in-side-pane buffer-name)",
        "Show a buffer in the right-side pane that inspect mode opens source in, creating the pane when it is not open.",
        |args, ctx| {
            let name = string_arg(&args, 0, "show-in-side-pane")?;
            ctx.show_in_side_pane(name.to_string());
            Ok(Value::Bool(true))
        },
    );

    runtime.register_native_with_docs(
        "close-window-for",
        "(close-window-for buffer-name)",
        "Close the window showing buffer-name, unless it is the only window.",
        |args, ctx| {
            let name = string_arg(&args, 0, "close-window-for")?;
            ctx.close_window_for(name.to_string());
            Ok(Value::Bool(true))
        },
    );
}

/// Parse a `set-layout` spec (also `select-view`'s).
pub(super) fn parse_layout_spec(val: &Value) -> Result<crate::runtime::LayoutSpec, String> {
    use crate::runtime::LayoutSpec;
    match val {
        Value::String(s) => Ok(LayoutSpec::Buffer {
            name: s.clone(),
            tabs: Vec::new(),
            hide_status: false,
            borderless: false,
            flush: false,
            border_width_px: 2.0,
            border_radius_px: 0.0,
            background_color: None,
            background_color_name: None,
            min_width: None,
            min_height: None,
            max_width: None,
            max_height: None,
            start_height: None,
            collapse_threshold: None,
            on_collapse: None,
            expand_edge: None,
            expand_threshold: None,
            on_expand: None,
        }),
        Value::List(items)
            if !items.is_empty()
                && matches!(&*items[0].borrow(), Value::Keyword(k) if k == "buf") =>
        {
            // (:buf "name" :hide-status true :min-width 20 :min-height 10)
            let name = items
                .get(1)
                .and_then(|v| match &*v.borrow() {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .ok_or("(:buf ...) requires a buffer name string")?;
            let mut hide_status = false;
            let mut borderless = false;
            let mut flush = false;
            let mut border_width_px = 2.0f32;
            let mut border_radius_px = 0.0f32;
            let mut background_color = None;
            let mut background_color_name = None;
            let mut min_width: Option<f32> = None;
            let mut min_height: Option<f32> = None;
            let mut max_width: Option<f32> = None;
            let mut max_height: Option<f32> = None;
            let mut start_height: Option<f32> = None;
            let mut collapse_threshold: Option<f32> = None;
            let mut on_collapse = None;
            let mut expand_edge: Option<crate::tile::TileDropEdge> = None;
            let mut expand_threshold: Option<f32> = None;
            let mut on_expand = None;
            let mut tabs: Vec<LayoutTabSpec> = Vec::new();
            let mut i = 2;
            while i < items.len() {
                if let Value::Keyword(k) = &*items[i].borrow() {
                    let key = k.clone();
                    i += 1;
                    if i < items.len() {
                        let v = items[i].borrow();
                        match key.as_str() {
                            "hide-status" => match &*v {
                                Value::Bool(b) => hide_status = *b,
                                Value::Symbol(s) if s == "true" => hide_status = true,
                                Value::Symbol(s) if s == "false" => hide_status = false,
                                _ => {}
                            },
                            "borderless" => match &*v {
                                Value::Bool(b) => borderless = *b,
                                Value::Symbol(s) if s == "true" => borderless = true,
                                Value::Symbol(s) if s == "false" => borderless = false,
                                _ => {}
                            },
                            "flush" => match &*v {
                                Value::Bool(b) => flush = *b,
                                Value::Symbol(s) if s == "true" => flush = true,
                                Value::Symbol(s) if s == "false" => flush = false,
                                _ => {}
                            },
                            "border-radius" => {
                                if let Value::Number(n) = &*v {
                                    border_radius_px = (*n as f32).max(0.0)
                                }
                            }
                            "border-width" => {
                                if let Value::Number(n) = &*v {
                                    border_width_px = (*n as f32).max(0.0)
                                }
                            }
                            "background-color" => match &*v {
                                Value::Keyword(name) | Value::String(name) => {
                                    background_color_name = Some(name.clone());
                                }
                                _ => {
                                    background_color =
                                        crate::theme::parse_color_value(&v);
                                    background_color_name = None;
                                }
                            },
                            "min-width" => {
                                if let Value::Number(n) = &*v {
                                    min_width = Some(*n as f32)
                                }
                            }
                            "min-height" => {
                                if let Value::Number(n) = &*v {
                                    min_height = Some(*n as f32)
                                }
                            }
                            "max-width" => {
                                if let Value::Number(n) = &*v {
                                    max_width = Some(*n as f32)
                                }
                            }
                            "max-height" => {
                                if let Value::Number(n) = &*v {
                                    max_height = Some(*n as f32)
                                }
                            }
                            "start-height" => {
                                if let Value::Number(n) = &*v {
                                    start_height = Some((*n as f32).max(0.0))
                                }
                            }
                            "collapse-threshold" => {
                                if let Value::Number(n) = &*v {
                                    if !(0.0..=1.0).contains(n) {
                                        return Err(
                                            ":collapse-threshold must be between 0 and 1"
                                                .into(),
                                        );
                                    }
                                    collapse_threshold = Some(*n as f32);
                                } else {
                                    return Err(
                                        ":collapse-threshold expects a number".into(),
                                    );
                                }
                            }
                            "on-collapse" => on_collapse = Some((*v).clone()),
                            "expand-edge" => match &*v {
                                Value::Keyword(edge) | Value::String(edge) => {
                                    expand_edge = match edge.as_str() {
                                        "top" => Some(crate::tile::TileDropEdge::Top),
                                        "bottom" => Some(crate::tile::TileDropEdge::Bottom),
                                        "left" => Some(crate::tile::TileDropEdge::Left),
                                        "right" => Some(crate::tile::TileDropEdge::Right),
                                        _ => {
                                            return Err(
                                                ":expand-edge must be :top, :bottom, :left, or :right"
                                                    .into(),
                                            );
                                        }
                                    };
                                }
                                _ => {
                                    return Err(
                                        ":expand-edge expects :top, :bottom, :left, or :right"
                                            .into(),
                                    );
                                }
                            },
                            "expand-threshold" => {
                                if let Value::Number(n) = &*v {
                                    if *n <= 0.0 {
                                        return Err(":expand-threshold must be > 0".into());
                                    }
                                    expand_threshold = Some(*n as f32);
                                } else {
                                    return Err(":expand-threshold expects a number".into());
                                }
                            }
                            "on-expand" => on_expand = Some((*v).clone()),
                            "tabs" => {
                                tabs = parse_layout_tabs(&v, &name)?;
                            }
                            _ => return Err(format!("unknown :buf option :{key}")),
                        }
                    }
                }
                i += 1;
            }
            if collapse_threshold.is_some() != on_collapse.is_some() {
                return Err(
                    ":collapse-threshold and :on-collapse must be provided together"
                        .into(),
                );
            }
            let expand_count = usize::from(expand_edge.is_some())
                + usize::from(expand_threshold.is_some())
                + usize::from(on_expand.is_some());
            if expand_count != 0 && expand_count != 3 {
                return Err(
                    ":expand-edge, :expand-threshold, and :on-expand must be provided together"
                        .into(),
                );
            }
            Ok(LayoutSpec::Buffer {
                name,
                tabs,
                hide_status,
                borderless,
                flush,
                border_width_px,
                border_radius_px,
                background_color,
                background_color_name,
                min_width,
                min_height,
                max_width,
                max_height,
                start_height,
                collapse_threshold,
                on_collapse,
                expand_edge,
                expand_threshold,
                on_expand,
            })
        }
        Value::List(items) => {
            if items.is_empty() {
                return Err("empty layout spec".into());
            }
            let first = items[0].borrow();
            let dir = match &*first {
                Value::Keyword(k) if k == "rows" => "rows",
                Value::Keyword(k) if k == "cols" => "cols",
                _ => return Err("layout list must start with :rows or :cols".into()),
            };
            // Parse optional split options, then alternating ratio/spec pairs:
            // (:rows :gap 1 0.7 spec1 0.3 spec2)
            let mut panes = Vec::new();
            let mut i = 1;
            let mut gap = 0.0f32;
            let mut outer_gap = None;
            let mut remember = None;
            while i < items.len() {
                if let Value::Keyword(k) = &*items[i].borrow() {
                    let key = k.clone();
                    i += 1;
                    if i >= items.len() {
                        return Err(format!("expected value after :{key}"));
                    }
                    match key.as_str() {
                        "gap" => {
                            let gap_val = items[i].borrow();
                            match &*gap_val {
                                Value::Number(n) => gap = (*n as f32).max(0.0),
                                _ => return Err(":gap expects a number".into()),
                            }
                            i += 1;
                            continue;
                        }
                        "outer-gap" => {
                            let gap_val = items[i].borrow();
                            match &*gap_val {
                                Value::Number(n) => {
                                    outer_gap = Some((*n as f32).max(0.0))
                                }
                                _ => return Err(":outer-gap expects a number".into()),
                            }
                            i += 1;
                            continue;
                        }
                        "remember" => {
                            let remember_val = items[i].borrow();
                            match &*remember_val {
                                Value::String(key) if !key.is_empty() => {
                                    remember = Some(key.clone())
                                }
                                _ => {
                                    return Err(
                                        ":remember expects a non-empty string".into()
                                    );
                                }
                            }
                            i += 1;
                            continue;
                        }
                        _ => return Err(format!("unknown layout option :{key}")),
                    }
                }
                let ratio_val = items[i].borrow();
                let ratio = match &*ratio_val {
                    Value::Number(n) => *n as f32,
                    _ => return Err(format!("expected ratio number at position {i}")),
                };
                drop(ratio_val);
                i += 1;
                if i >= items.len() {
                    return Err("expected spec after ratio".into());
                }
                let spec = parse_layout_spec(&items[i].borrow())?;
                panes.push((ratio, spec));
                i += 1;
            }
            if panes.is_empty() {
                return Err("no panes in layout spec".into());
            }
            Ok(match dir {
                "rows" => LayoutSpec::Rows {
                    gap,
                    outer_gap,
                    remember,
                    panes,
                },
                _ => LayoutSpec::Cols {
                    gap,
                    outer_gap,
                    remember,
                    panes,
                },
            })
        }
        _ => Err("layout spec must be a string or list".into()),
    }
}

/// A patcher command that refused says why, so its key is not a dead key.
fn show_patcher_command_notice(ctx: &mut crate::runtime::NativeContext) {
    if let Some(notice) = crate::widget_render::patcher::take_pending_patcher_command_notice() {
        ctx.show_toast(notice, crate::host::ToastKind::Error);
    }
}
