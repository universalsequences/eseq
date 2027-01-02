use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use super::value_snapshot::{ValueSnapshot, SnapshotContext};

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};

use super::{
    CellBuffer, EventOutput, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetKeyEvent,
    resolve_named_color, styled_cell,
};
use crate::layout::{
    Constraints, DEFAULT_FONT_SIZE, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num,
    get_stable_widget_id,
};
use crate::vm::Value;

use super::{
    GpuPrimitive, GpuProportionalTextPrimitive, WidgetInstance, WidgetViewport, ndc_bounds,
};
use crate::backend::Color;
use crate::theme;

// ── Tree state ───────────────────────────────────────────────────────────────

/// Identity of one tree node, used to key the expanded set. Expansion is keyed
/// by identity rather than by child index so that rows inserted or removed
/// elsewhere in the tree (a new "Engines" section appearing above the
/// instrument library, say) do not shift open state onto a neighbouring folder.
type NodeIdPath = Vec<String>;

#[derive(Clone, Debug, Default, PartialEq)]
struct TreeState {
    expanded: HashSet<NodeIdPath>,
    cursor_row: usize,
    /// Identity of the row under the cursor, so the cursor can be re-resolved
    /// when rows are inserted or removed above it (see `NodeIdPath`).
    cursor_id: Option<NodeIdPath>,
    cursor_view_active: bool,
    external_selected_row: Option<usize>,
    synced_selection: Option<String>,
    synced_items_hash: Option<u64>,
}

thread_local! {
    static TREE_STATES: RefCell<HashMap<u64, TreeState>> = RefCell::new(HashMap::new());
}

fn get_tree_state(widget_id: u64) -> TreeState {
    TREE_STATES.with(|s| s.borrow().get(&widget_id).cloned().unwrap_or_default())
}

fn set_tree_state(widget_id: u64, state: TreeState) {
    // Always sync LAST_EXPANDED so measure() picks up the latest state
    update_last_known_expanded(widget_id, &state.expanded);
    let (changed, expanded_changed) = TREE_STATES.with(|s| {
        let mut states = s.borrow_mut();
        if let Some(old) = states.get(&widget_id) {
            if old == &state {
                return (false, false);
            }
            let expanded_changed = old.expanded != state.expanded;
            states.insert(widget_id, state);
            (true, expanded_changed)
        } else {
            let expanded_changed = !state.expanded.is_empty();
            states.insert(widget_id, state);
            (true, expanded_changed)
        }
    });
    if expanded_changed {
        super::bump_widget_layout_state_generation();
    }
    if changed { super::bump_widget_state_revision(widget_id); }
}

fn tree_state_key(node: &LayoutNode) -> u64 {
    node.stable_widget_id.unwrap_or(node.widget_id)
}

fn tree_state_key_from_value(node: &Value) -> Option<u64> {
    get_stable_widget_id(node)
}

// ── Flattened row ────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
struct TreeTag {
    label: String,
    color: Option<Color>,
}

#[derive(Clone, Debug)]
struct TreeRow {
    depth: usize,
    label: String,
    detail: Option<String>,
    icon: Option<f32>,
    /// A color chip drawn in the icon slot (`:swatch`, any color value),
    /// for rows that stand for a color, such as the theme editor's slots.
    swatch: Option<Color>,
    /// Trailing glyph at the row's right edge (`:status-icon`), for state
    /// such as "attached" that is not part of the item's identity.
    status_icon: Option<f32>,
    /// Count badge (`:badge`, a positive number) drawn as a small circled
    /// number at the row's right edge, after the status glyph. Zero or
    /// absent draws nothing.
    badge: Option<u32>,
    /// Trailing tag pills (`:tags`, a list of strings/keywords or maps with
    /// `:label` and optional `:color`) drawn right-aligned before the status
    /// glyph and count badge.
    tags: Vec<TreeTag>,
    /// `:compact true`: the GPU renderer draws the label at the detail's
    /// smaller size (and budgets its width to match), so a dense secondary
    /// row such as a groove instance's `<rack> · T100 V40 R0` fits a narrow
    /// sidebar. The text-cell renderer has one size and ignores it.
    compact: bool,
    has_children: bool,
    expanded: bool,
    is_header: bool,
    draggable: bool,
    drop_target: bool,
    path: Vec<usize>,
    id_path: NodeIdPath,
    item_value: Value,
}

/// Exact observation of only the visible portion of `:items` that
/// `flatten_items` reads. Collapsed `:children` lists record only their cell
/// identity and non-empty flag so thousands of hidden descendants (e.g.
/// instrument presets under collapsed rows) are never walked or cloned.
enum TreeChildrenSnapshot {
    None,
    Collapsed {
        identity: usize,
        non_empty: bool,
    },
    Expanded {
        identity: usize,
        list: TreeListSnapshot,
    },
}

enum TreeItemSnapshot {
    Map {
        identity: usize,
        fields: HashMap<String, ValueSnapshot>,
        children: TreeChildrenSnapshot,
    },
    Other(ValueSnapshot),
}

struct TreeListSnapshot {
    items: Vec<TreeItemSnapshot>,
}

impl TreeListSnapshot {
    fn capture(
        items: &Value,
        parent_id_path: &[String],
        expanded: &HashSet<NodeIdPath>,
        expand_all: bool,
        ctx: &mut SnapshotContext,
    ) -> Option<Self> {
        let Value::List(list) = items else {
            return None;
        };
        let mut snapped = Vec::with_capacity(list.len());
        for item_rc in list {
            let identity = Rc::as_ptr(item_rc) as usize;
            let item = item_rc.try_borrow().ok()?;
            match &*item {
                Value::Map(map) => {
                    let mut fields = HashMap::with_capacity(map.len());
                    let mut children_cell: Option<&Rc<RefCell<Value>>> = None;
                    for (key, cell) in map {
                        if key == "children" {
                            children_cell = Some(cell);
                        } else {
                            fields.insert(key.clone(), ValueSnapshot::capture_cell(cell, ctx)?);
                        }
                    }
                    let children = match children_cell {
                        None => TreeChildrenSnapshot::None,
                        Some(cell) => {
                            let child_identity = Rc::as_ptr(cell) as usize;
                            let child_val = cell.try_borrow().ok()?;
                            let non_empty =
                                matches!(&*child_val, Value::List(children) if !children.is_empty());
                            let is_expanded = if non_empty {
                                let label = match get_item_field(&item, "label") {
                                    Some(Value::String(s)) => Some(s),
                                    Some(other) => Some(crate::vm::format_lisp_value(&other)),
                                    None => None,
                                };
                                match label {
                                    Some(label) => {
                                        let auto_expand =
                                            expand_all && item_bool_field(&item, "auto-expand", true);
                                        if auto_expand {
                                            true
                                        } else {
                                            let mut id_path = parent_id_path.to_vec();
                                            id_path.push(item_identity(&item, &label));
                                            expanded.contains(&id_path)
                                        }
                                    }
                                    None => false,
                                }
                            } else {
                                false
                            };
                            if is_expanded {
                                let label = match get_item_field(&item, "label") {
                                    Some(Value::String(s)) => s,
                                    Some(other) => crate::vm::format_lisp_value(&other),
                                    None => String::new(),
                                };
                                let mut id_path = parent_id_path.to_vec();
                                id_path.push(item_identity(&item, &label));
                                TreeChildrenSnapshot::Expanded {
                                    identity: child_identity,
                                    list: Self::capture(&child_val, &id_path, expanded, expand_all, ctx)?,
                                }
                            } else {
                                TreeChildrenSnapshot::Collapsed {
                                    identity: child_identity,
                                    non_empty,
                                }
                            }
                        }
                    };
                    snapped.push(TreeItemSnapshot::Map {
                        identity,
                        fields,
                        children,
                    });
                }
                _ => {
                    drop(item);
                    snapped.push(TreeItemSnapshot::Other(ValueSnapshot::capture_cell(item_rc, ctx)?));
                }
            }
        }
        Some(Self { items: snapped })
    }

    fn matches(&self, items: &Value) -> bool {
        let Value::List(list) = items else {
            return false;
        };
        if self.items.len() != list.len() {
            return false;
        }
        for (old, cell) in self.items.iter().zip(list) {
            match old {
                TreeItemSnapshot::Map {
                    identity,
                    fields,
                    children,
                } => {
                    if *identity != Rc::as_ptr(cell) as usize {
                        return false;
                    }
                    let Ok(item) = cell.try_borrow() else {
                        return false;
                    };
                    let Value::Map(map) = &*item else {
                        return false;
                    };
                    let expected_len = fields.len()
                        + usize::from(!matches!(children, TreeChildrenSnapshot::None));
                    if map.len() != expected_len {
                        return false;
                    }
                    if !fields.iter().all(|(key, old_val)| {
                        map.get(key)
                            .is_some_and(|new_cell| old_val.matches_cell(new_cell))
                    }) {
                        return false;
                    }
                    match children {
                        TreeChildrenSnapshot::None => {
                            if map.contains_key("children") {
                                return false;
                            }
                        }
                        TreeChildrenSnapshot::Collapsed {
                            identity: child_id,
                            non_empty,
                        } => {
                            let Some(child_cell) = map.get("children") else {
                                return false;
                            };
                            if *child_id != Rc::as_ptr(child_cell) as usize {
                                return false;
                            }
                            let Ok(child_val) = child_cell.try_borrow() else {
                                return false;
                            };
                            let now_non_empty =
                                matches!(&*child_val, Value::List(l) if !l.is_empty());
                            if *non_empty != now_non_empty {
                                return false;
                            }
                        }
                        TreeChildrenSnapshot::Expanded {
                            identity: child_id,
                            list: child_snap,
                        } => {
                            let Some(child_cell) = map.get("children") else {
                                return false;
                            };
                            if *child_id != Rc::as_ptr(child_cell) as usize {
                                return false;
                            }
                            let Ok(child_val) = child_cell.try_borrow() else {
                                return false;
                            };
                            if !child_snap.matches(&child_val) {
                                return false;
                            }
                        }
                    }
                }
                TreeItemSnapshot::Other(snap) => {
                    if !snap.matches_cell(cell) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

struct RowCache {
    items: TreeListSnapshot,
    expanded: HashSet<NodeIdPath>,
    expand_all: bool,
    rows: Rc<Vec<TreeRow>>,
}

thread_local! {
    static ROW_CACHE: RefCell<HashMap<u64, RowCache>> = RefCell::new(HashMap::new());
}

fn cached_rows(widget_key: u64, items: &Value, expanded: &HashSet<NodeIdPath>, expand_all: bool) -> Rc<Vec<TreeRow>> {
    ROW_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(cached) = cache.get(&widget_key) {
            if cached.expand_all == expand_all && cached.expanded == *expanded && cached.items.matches(items) {
                return Rc::clone(&cached.rows);
            }
        }
        let mut rows = Vec::new();
        flatten_items(items, 0, &[], expanded, expand_all, &mut rows);
        let rows = Rc::new(rows);
        let mut snapshot = SnapshotContext::default();
        snapshot.compare_cell_identity = true;
        if let Some(items) = TreeListSnapshot::capture(items, &[], expanded, expand_all, &mut snapshot) {
            // This is a derived-data cache, never the owner of interaction
            // state. Bound storage even when generated widget IDs churn.
            if cache.len() >= 256 { cache.clear(); }
            cache.insert(widget_key, RowCache { items, expanded: expanded.clone(), expand_all, rows: Rc::clone(&rows) });
        } else {
            cache.remove(&widget_key);
        }
        rows
    })
}

fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    let char_count = text.chars().count();
    if char_count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return ".".repeat(max_chars);
    }

    let mut truncated: String = text.chars().take(max_chars - 3).collect();
    truncated.push_str("...");
    truncated
}

/// Get a keyword-keyed value from either a Map or a keyword-value list.
/// Handles both `{:label "foo"}` (Map) and `(:label "foo")` (List with alternating kw/val).
fn get_item_field(item: &Value, key: &str) -> Option<Value> {
    match item {
        Value::Map(map) => map.get(key).map(|rc| rc.borrow().clone()),
        Value::List(list) => {
            let mut i = 0;
            while i + 1 < list.len() {
                let k = list[i].borrow();
                if matches!(&*k, Value::Keyword(k) if k == key) {
                    return Some(list[i + 1].borrow().clone());
                }
                i += 2;
            }
            None
        }
        _ => None,
    }
}

fn item_string_field(item: &Value, key: &str) -> Option<String> {
    match get_item_field(item, key) {
        Some(Value::String(value)) | Some(Value::Keyword(value)) => Some(value),
        _ => None,
    }
}

fn item_bool_field(item: &Value, key: &str, default: bool) -> bool {
    match get_item_field(item, key) {
        Some(Value::Bool(value)) => value,
        _ => default,
    }
}

/// Fill color for a list-style icon, keyed by the shader glyph id from
/// `button::icon_name_value`. Every color is a theme slot so themes can
/// restyle the browser trees; folders default to Finder's sidebar blue.
fn list_icon_fill(icon: f32) -> [f32; 4] {
    let color = match icon.round() as i32 {
        0 => theme::LIST_ICON_MISC(),
        1 => theme::LIST_ICON_KIT(),
        2 => theme::LIST_ICON_SAMPLE(),
        3 => theme::LIST_ICON_INSTRUMENT(),
        4 => theme::LIST_ICON_AUDIO_FX(),
        5 => theme::LIST_ICON_MIDI_FX(),
        6 => theme::LIST_ICON_PRESET(),
        7 => theme::LIST_ICON_FOLDER(),
        8 => theme::LIST_ICON_LFO(),
        9 => theme::LIST_ICON_AUDIO_FX(),
        12 => theme::ACCENT(),
        13 => theme::LIST_ICON_PRESET(),
        14 => theme::RED(),
        27 => theme::LIST_ICON_MIDI_FX(),
        31 => theme::LIST_ICON_FOLDER(),
        32 => theme::LIST_ICON_PRESET(),
        _ => theme::LIST_ICON_MISC(),
    };
    color.to_rgba()
}

fn item_icon_value(item: &Value) -> Option<f32> {
    super::button::icon_name_value(&item_string_field(item, "icon")?)
}

fn item_status_icon_value(item: &Value) -> Option<f32> {
    super::button::icon_name_value(&item_string_field(item, "status-icon")?)
}

fn item_badge_value(item: &Value) -> Option<u32> {
    match get_item_field(item, "badge") {
        Some(Value::Number(count)) if count.is_finite() && count >= 1.0 => Some(count as u32),
        _ => None,
    }
}

fn item_tags_value(item: &Value) -> Vec<TreeTag> {
    let Some(Value::List(entries)) = get_item_field(item, "tags") else {
        return Vec::new();
    };
    let mut tags = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry = entry.borrow();
        match &*entry {
            Value::String(label) | Value::Keyword(label) if !label.is_empty() => {
                tags.push(TreeTag {
                    label: label.clone(),
                    color: None,
                });
            }
            Value::Map(_) | Value::List(_) => {
                if let Some(label) = item_string_field(&entry, "label")
                    && !label.is_empty()
                {
                    let color =
                        get_item_field(&entry, "color").and_then(|v| theme::parse_color_value(&v));
                    tags.push(TreeTag { label, color });
                }
            }
            _ => {}
        }
    }
    tags
}

fn item_is_header(item: &Value) -> bool {
    matches!(item_string_field(item, "kind").as_deref(), Some("header"))
}

/// Stable identity segment for one item: the first of `:path`, `:folder`,
/// `:name`, or the label. Sibling-unique in every tree the app builds.
fn item_identity(item: &Value, label: &str) -> String {
    for key in ["path", "folder", "name"] {
        if let Some(value) = item_string_field(item, key)
            && !value.is_empty()
        {
            return format!("{key}:{value}");
        }
    }
    format!("label:{label}")
}

fn item_has_visible_label(item: &Value) -> bool {
    match item {
        Value::String(_) => true,
        Value::Map(map) => map.contains_key("label"),
        Value::List(list) => {
            let mut i = 0;
            while i + 1 < list.len() {
                if matches!(&*list[i].borrow(), Value::Keyword(k) if k == "label") {
                    return true;
                }
                i += 2;
            }
            false
        }
        _ => false,
    }
}

fn item_non_empty_children_cell(item: &Value) -> Option<Rc<RefCell<Value>>> {
    let cell = match item {
        Value::Map(map) => map.get("children").cloned(),
        Value::List(list) => {
            let mut i = 0;
            let mut found = None;
            while i + 1 < list.len() {
                if matches!(&*list[i].borrow(), Value::Keyword(k) if k == "children") {
                    found = Some(Rc::clone(&list[i + 1]));
                    break;
                }
                i += 2;
            }
            found
        }
        _ => None,
    }?;
    let has_children = matches!(&*cell.borrow(), Value::List(l) if !l.is_empty());
    has_children.then_some(cell)
}

/// Count visible rows without allocating `TreeRow`s. Flat leaves touch only
/// map lookups, so measuring a 2,000-row browser list does zero heap work.
fn count_flattened_items(
    items: &Value,
    parent_id_path: &[String],
    expanded: &HashSet<NodeIdPath>,
    expand_all: bool,
) -> usize {
    let Value::List(list) = items else { return 0 };
    let mut count = 0usize;
    for item_rc in list {
        let item = item_rc.borrow();
        if !item_has_visible_label(&item) {
            continue;
        }
        count += 1;
        let Some(children_cell) = item_non_empty_children_cell(&item) else {
            continue;
        };
        let auto_expand = expand_all && item_bool_field(&item, "auto-expand", true);
        let label = match get_item_field(&item, "label") {
            Some(Value::String(s)) => s,
            Some(other) => crate::vm::format_lisp_value(&other),
            None => match &*item {
                Value::String(s) => s.clone(),
                _ => continue,
            },
        };
        let mut id_path = parent_id_path.to_vec();
        id_path.push(item_identity(&item, &label));
        if auto_expand || expanded.contains(&id_path) {
            count += count_flattened_items(&children_cell.borrow(), &id_path, expanded, expand_all);
        }
    }
    count
}

/// Walk nested items, producing a flat list of visible rows.
/// When `expand_all` is true, all folder nodes are treated as expanded regardless
/// of the `expanded` set — used when a search filter is active so every matching
/// path is visible.
fn flatten_items(
    items: &Value,
    depth: usize,
    parent_path: &[usize],
    expanded: &HashSet<NodeIdPath>,
    expand_all: bool,
    rows: &mut Vec<TreeRow>,
) {
    flatten_items_inner(items, depth, parent_path, &[], expanded, expand_all, rows);
}

fn flatten_items_inner(
    items: &Value,
    depth: usize,
    parent_path: &[usize],
    parent_id_path: &[String],
    expanded: &HashSet<NodeIdPath>,
    expand_all: bool,
    rows: &mut Vec<TreeRow>,
) {
    let Value::List(list) = items else { return };
    for (i, item_rc) in list.iter().enumerate() {
        let item = item_rc.borrow();
        let label = match get_item_field(&item, "label") {
            Some(Value::String(s)) => s,
            Some(other) => crate::vm::format_lisp_value(&other),
            None => match &*item {
                Value::String(s) => s.clone(),
                _ => continue,
            },
        };
        let children_cell = item_non_empty_children_cell(&item);
        let has_children = children_cell.is_some();
        let is_header = item_is_header(&item);
        let detail = match get_item_field(&item, "detail") {
            Some(Value::String(s)) if !s.is_empty() => Some(s),
            Some(other) => {
                let formatted = crate::vm::format_lisp_value(&other);
                (!formatted.is_empty()).then_some(formatted)
            }
            None => None,
        };

        let mut path = parent_path.to_vec();
        path.push(i);
        let mut id_path = parent_id_path.to_vec();
        id_path.push(item_identity(&item, &label));

        // `:auto-expand false` keeps a row closed under `:expand-all` (a
        // search) until the user opens it.
        let auto_expand = expand_all && item_bool_field(&item, "auto-expand", true);
        let is_expanded = has_children && (auto_expand || expanded.contains(&id_path));
        rows.push(TreeRow {
            depth,
            label,
            detail,
            icon: item_icon_value(&item),
            swatch: get_item_field(&item, "swatch").and_then(|value| theme::parse_color_value(&value)),
            status_icon: item_status_icon_value(&item),
            badge: item_badge_value(&item),
            tags: item_tags_value(&item),
            compact: item_bool_field(&item, "compact", false),
            has_children,
            expanded: is_expanded,
            is_header,
            draggable: item_bool_field(&item, "draggable", !is_header),
            drop_target: item_bool_field(&item, "drop-target", !is_header),
            path: path.clone(),
            id_path: id_path.clone(),
            item_value: item.clone(),
        });

        if is_expanded {
            if let Some(ref cell) = children_cell {
                flatten_items_inner(
                    &cell.borrow(),
                    depth + 1,
                    &path,
                    &id_path,
                    expanded,
                    expand_all,
                    rows,
                );
            }
        }
    }
}

/// Read :expand-all from a raw Value node (measure phase).
fn get_expand_all_value(node: &Value) -> bool {
    let Value::Map(map) = node else { return false };
    match map.get("expand-all") {
        Some(rc) => matches!(&*rc.borrow(), Value::Bool(true)),
        None => false,
    }
}

fn get_string_value(node: &Value, key: &str) -> Option<String> {
    let Value::Map(map) = node else { return None };
    match map.get(key) {
        Some(rc) => match &*rc.borrow() {
            Value::String(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        },
        None => None,
    }
}

/// Read :expand-all from LayoutNode props (render/event phase).
fn get_expand_all_prop(props: &HashMap<String, Value>) -> bool {
    matches!(props.get("expand-all"), Some(Value::Bool(true)))
}

/// With `:selection-follows-external true`, the highlighted row is always the
/// `:selected-path` / `:selected-label` match — clicks and drags never claim
/// the highlight (they still fire callbacks and move the keyboard cursor).
fn selection_follows_external(props: &HashMap<String, Value>) -> bool {
    matches!(
        props.get("selection-follows-external"),
        Some(Value::Bool(true))
    )
}

/// The rows `:<prefix>-key` / `:<prefix>-value` pick out: items whose
/// `<key>` field (default `name`) equals the non-empty value. Used for
/// `:current-*` (the item already in use, drawn with a quiet grey highlight
/// like Finder's unfocused selection) and `:loading-*` (the item being
/// loaded, which carries an animated spinner).
fn marked_item_value(props: &HashMap<String, Value>, prefix: &str) -> Option<(String, String)> {
    let value = get_string_prop(props, &format!("{prefix}-value")).filter(|value| !value.is_empty())?;
    let key = get_string_prop(props, &format!("{prefix}-key")).unwrap_or_else(|| "name".to_string());
    Some((key, value))
}

fn row_is_marked(row: &TreeRow, mark: Option<&(String, String)>) -> bool {
    mark.is_some_and(|(key, value)| {
        !row.is_header && item_string_field(&row.item_value, key).as_deref() == Some(value.as_str())
    })
}

/// The values in use now: `:current-value` is a string, or a list of
/// `{:value :on}` maps of which those with `:on` true (or a bound float read
/// now) count. The bound form moves the mark with a repaint, without
/// re-rendering the view that builds the items.
fn current_marks(props: &HashMap<String, Value>) -> Vec<(String, String)> {
    let Some(Value::List(entries)) = props.get("current-value") else {
        return marked_item_value(props, "current").into_iter().collect();
    };
    let key = get_string_prop(props, "current-key").unwrap_or_else(|| "name".to_string());
    entries
        .iter()
        .filter_map(|entry| {
            let entry = entry.borrow();
            let on = get_item_field(&entry, "on");
            if !super::bool_prop_value(on.as_ref(), false) {
                return None;
            }
            item_string_field(&entry, "value")
                .filter(|value| !value.is_empty())
                .map(|value| (key.clone(), value))
        })
        .collect()
}

/// With `:activate-parents true`, double-clicking a row that has children
/// fires `on-activate` like a leaf (the default reserves parent rows for
/// expand/collapse only).
fn activate_parents(props: &HashMap<String, Value>) -> bool {
    matches!(props.get("activate-parents"), Some(Value::Bool(true)))
}

/// Extract the :items prop from a raw Value node (measure phase).
fn get_items_value(node: &Value) -> Value {
    let Value::Map(map) = node else {
        return Value::Nil;
    };
    map.get("items")
        .map(|rc| rc.borrow().clone())
        .unwrap_or(Value::Nil)
}

/// Extract :items from a LayoutNode's props (render/event phase).
fn get_items_from_props(props: &HashMap<String, Value>) -> Value {
    props.get("items").cloned().unwrap_or(Value::Nil)
}

/// Convert a keyword-value list like (:label "foo" :path "/bar") to a Value::Map.
/// If already a map, returns as-is.
fn item_to_map(item: &Value) -> Value {
    match item {
        Value::Map(_) => item.clone(),
        Value::List(list) => {
            let mut map = HashMap::new();
            let mut i = 0;
            while i + 1 < list.len() {
                let k = list[i].borrow().clone();
                let v = list[i + 1].borrow().clone();
                if let Value::Keyword(key) = k {
                    map.insert(key, std::rc::Rc::new(RefCell::new(v)));
                }
                i += 2;
            }
            Value::Map(map)
        }
        _ => item.clone(),
    }
}

/// Move the cursor to `row_idx`, remembering the row's identity.
fn set_cursor_row(state: &mut TreeState, rows: &[TreeRow], row_idx: usize) {
    state.cursor_row = row_idx;
    state.cursor_id = rows.get(row_idx).map(|row| row.id_path.clone());
}

/// Toggle a tree node's expand/collapse state.
fn toggle_expand(state: &mut TreeState, path: &[String]) {
    let path_vec = path.to_vec();
    if state.expanded.contains(&path_vec) {
        state.expanded.remove(&path_vec);
    } else {
        state.expanded.insert(path_vec);
    }
}

fn get_string_prop(props: &HashMap<String, Value>, key: &str) -> Option<String> {
    match props.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn item_field_matches(item: &Value, field: &str, needle: &str) -> bool {
    match get_item_field(item, field) {
        Some(Value::String(s)) => s == needle,
        Some(other) => crate::vm::format_lisp_value(&other) == needle,
        None => field == "label" && matches!(item, Value::String(s) if s == needle),
    }
}

/// Locate an item by field value, returning its index path and identity path.
fn find_item_path_by_field(
    items: &Value,
    field: &str,
    needle: &str,
    parent_path: &[usize],
    parent_id_path: &[String],
) -> Option<(Vec<usize>, NodeIdPath)> {
    let Value::List(list) = items else {
        return None;
    };
    for (i, item_rc) in list.iter().enumerate() {
        let item = item_rc.borrow();
        let mut path = parent_path.to_vec();
        path.push(i);
        let label = match get_item_field(&item, "label") {
            Some(Value::String(s)) => s,
            Some(other) => crate::vm::format_lisp_value(&other),
            None => match &*item {
                Value::String(s) => s.clone(),
                _ => String::new(),
            },
        };
        let mut id_path = parent_id_path.to_vec();
        id_path.push(item_identity(&item, &label));

        if item_field_matches(&item, field, needle) {
            return Some((path, id_path));
        }

        if let Some(children) = get_item_field(&item, "children")
            && let Some(found) = find_item_path_by_field(&children, field, needle, &path, &id_path)
        {
            return Some(found);
        }
    }
    None
}

fn ancestor_paths(path: &[String]) -> HashSet<NodeIdPath> {
    let mut expanded = HashSet::new();
    for depth in 1..path.len() {
        expanded.insert(path[..depth].to_vec());
    }
    expanded
}

fn external_selection_key(
    props: &HashMap<String, Value>,
) -> Option<(String, &'static str, String)> {
    if let Some(path) = get_string_prop(props, "selected-path") {
        return Some((format!("path:{path}"), "path", path));
    }
    if let Some(label) = get_string_prop(props, "selected-label") {
        return Some((format!("label:{label}"), "label", label));
    }
    None
}

fn external_selection_key_from_value(node: &Value) -> Option<(String, &'static str, String)> {
    if let Some(path) = get_string_value(node, "selected-path") {
        return Some((format!("path:{path}"), "path", path));
    }
    if let Some(label) = get_string_value(node, "selected-label") {
        return Some((format!("label:{label}"), "label", label));
    }
    None
}

fn hash_tree_item_value(value: &Value, state: &mut DefaultHasher) {
    match value {
        Value::Nil => {
            0_u8.hash(state);
        }
        Value::Bool(value) => {
            1_u8.hash(state);
            value.hash(state);
        }
        Value::Number(value) => {
            2_u8.hash(state);
            value.to_bits().hash(state);
        }
        Value::String(value) => {
            3_u8.hash(state);
            value.hash(state);
        }
        Value::Keyword(value) => {
            4_u8.hash(state);
            value.hash(state);
        }
        Value::Symbol(value) => {
            5_u8.hash(state);
            value.hash(state);
        }
        Value::List(values) => {
            6_u8.hash(state);
            values.len().hash(state);
            for value in values {
                hash_tree_item_value(&value.borrow(), state);
            }
        }
        Value::Map(map) => {
            7_u8.hash(state);
            let mut keys = map.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            for key in keys {
                key.hash(state);
                if let Some(value) = map.get(key) {
                    hash_tree_item_value(&value.borrow(), state);
                }
            }
        }
        Value::Closure(index, _) | Value::Function(index) => {
            8_u8.hash(state);
            index.hash(state);
        }
        Value::NodeRef(index) => {
            9_u8.hash(state);
            index.hash(state);
        }
        Value::Instance(id) => {
            13_u8.hash(state);
            id.hash(state);
        }
        Value::ReactiveRef {
            namespace,
            field,
            index,
            kind,
            ..
        } => {
            10_u8.hash(state);
            namespace.hash(state);
            field.hash(state);
            index.hash(state);
            kind.hash(state);
        }
        Value::NativeFunction(_) | Value::HostHandle { .. } => {
            11_u8.hash(state);
        }
        Value::OverrideDispatcher(name) | Value::OverrideOriginal(name) => {
            12_u8.hash(state);
            name.hash(state);
        }
    }
}

fn tree_items_hash(items: &Value) -> u64 {
    let mut state = DefaultHasher::new();
    hash_tree_item_value(items, &mut state);
    state.finish()
}

fn sync_state_with_external_selection(
    widget_id: u64,
    items: &Value,
    props: &HashMap<String, Value>,
    expand_all: bool,
    state: &mut TreeState,
) {
    let Some((selection_key, field, needle)) = external_selection_key(props) else {
        if state.external_selected_row.is_some()
            || state.synced_selection.is_some()
            || state.synced_items_hash.is_some()
        {
            state.external_selected_row = None;
            if state.synced_selection.is_some() {
                state.cursor_view_active = false;
            }
            state.synced_selection = None;
            state.synced_items_hash = None;
            set_tree_state(widget_id, state.clone());
        }
        return;
    };
    let original_state = state.clone();
    let items_hash = tree_items_hash(items);
    if state.synced_selection.as_deref() == Some(selection_key.as_str())
        && state.synced_items_hash == Some(items_hash)
    {
        return;
    }

    state.external_selected_row = None;
    state.cursor_view_active = false;
    // An item can be listed twice (a sample in two packs). The row the cursor
    // is on wins when it matches, so clicking the second copy does not select,
    // unfold and scroll to the first.
    let cursor_match = state.cursor_id.as_ref().and_then(|cursor_id| {
        cached_rows(widget_id, items, &state.expanded, expand_all)
            .iter()
            .find(|row| &row.id_path == cursor_id)
            .filter(|row| item_field_matches(&row.item_value, field, &needle))
            .map(|row| (row.path.clone(), row.id_path.clone()))
    });
    if let Some((path, id_path)) =
        cursor_match.or_else(|| find_item_path_by_field(items, field, &needle, &[], &[]))
    {
        if !expand_all {
            state.expanded.extend(ancestor_paths(&id_path));
        }
        let rows = cached_rows(widget_id, items, &state.expanded, expand_all);
        if let Some(row_idx) = rows.iter().position(|row| row.path == path) {
            if row_is_interactive(&rows[row_idx]) {
                state.external_selected_row = Some(row_idx);
                set_cursor_row(state, &rows, row_idx);
            }
        }
    }
    state.synced_selection = Some(selection_key);
    state.synced_items_hash = Some(items_hash);
    if *state != original_state {
        set_tree_state(widget_id, state.clone());
    }
}

fn row_is_interactive(row: &TreeRow) -> bool {
    !row.is_header
}

/// `:activate-parent true`: a row with children that is still an item of
/// its own (an instrument above its presets). It drags, Enter and
/// double-click activate it, and only a click on its chevron expands it.
fn row_is_item_parent(row: &TreeRow) -> bool {
    row.has_children && item_bool_field(&row.item_value, "activate-parent", false)
}

/// Rows with children that act only as folders.
fn row_is_folder(row: &TreeRow) -> bool {
    row.has_children && !row_is_item_parent(row)
}

fn first_interactive_row(rows: &[TreeRow]) -> Option<usize> {
    rows.iter().position(row_is_interactive)
}

fn next_interactive_row(rows: &[TreeRow], current: usize) -> Option<usize> {
    rows.iter()
        .enumerate()
        .skip(current.saturating_add(1))
        .find_map(|(idx, row)| row_is_interactive(row).then_some(idx))
}

fn previous_interactive_row(rows: &[TreeRow], current: usize) -> Option<usize> {
    rows.iter()
        .enumerate()
        .take(current)
        .rev()
        .find_map(|(idx, row)| row_is_interactive(row).then_some(idx))
}

fn nearest_interactive_row(rows: &[TreeRow], current: usize) -> Option<usize> {
    if rows.is_empty() {
        return None;
    }
    if let Some(row) = rows.get(current)
        && row_is_interactive(row)
    {
        return Some(current);
    }
    next_interactive_row(rows, current)
        .or_else(|| previous_interactive_row(rows, current))
        .or_else(|| first_interactive_row(rows))
}

fn normalize_state_for_visible_rows(widget_id: u64, state: &mut TreeState, rows: &[TreeRow]) {
    if rows.is_empty() {
        return;
    }

    let original_state = state.clone();
    // Rows above the cursor may have appeared or vanished since the cursor was
    // placed: follow the row's identity rather than its old index.
    if let Some(cursor_id) = &state.cursor_id
        && rows.get(state.cursor_row).map(|row| &row.id_path) != Some(cursor_id)
        && let Some(row_idx) = rows.iter().position(|row| &row.id_path == cursor_id)
    {
        state.cursor_row = row_idx;
    }
    state.cursor_row = state.cursor_row.min(rows.len() - 1);
    if matches!(state.external_selected_row, Some(row) if row >= rows.len() || !row_is_interactive(&rows[row]))
    {
        state.external_selected_row = None;
    }
    if let Some(row) = nearest_interactive_row(rows, state.cursor_row) {
        state.cursor_row = row;
    }
    state.cursor_id = rows.get(state.cursor_row).map(|row| row.id_path.clone());

    if *state != original_state {
        set_tree_state(widget_id, state.clone());
    }
}

pub(crate) fn selection_view_hint(node: &LayoutNode) -> Option<(String, usize, f32)> {
    if node.widget_type != "tree" {
        return None;
    }

    let items = get_items_from_props(&node.props);
    let expand_all = get_expand_all_prop(&node.props);
    let widget_key = tree_state_key(node);
    let mut state = get_tree_state(widget_key);
    sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
    let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);
    if rows.is_empty() {
        return None;
    }
    normalize_state_for_visible_rows(widget_key, &mut state, &rows);
    let selection_key = state.synced_selection.clone()?;
    let selected_row = if state.cursor_view_active && !selection_follows_external(&node.props) {
        state.cursor_row
    } else {
        state.external_selected_row?
    };
    let view_key = format!(
        "{selection_key}:items:{}:row:{}",
        state.synced_items_hash.unwrap_or(0),
        selected_row
    );
    Some((view_key, selected_row, row_height_from_props(&node.props)))
}

/// The row a scroll container keeps still when the tree's rows change: the
/// cursor row (the one the user last clicked or moved to), by identity and
/// current index, with the row height and whether `:expand-all` is on.
pub(crate) fn scroll_anchor(node: &LayoutNode) -> Option<(Vec<String>, usize, f32, bool)> {
    if node.widget_type != "tree" {
        return None;
    }
    let items = get_items_from_props(&node.props);
    let expand_all = get_expand_all_prop(&node.props);
    let widget_key = tree_state_key(node);
    let mut state = get_tree_state(widget_key);
    sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
    let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);
    if rows.is_empty() {
        return None;
    }
    // Follows the cursor's identity to its new index when rows moved.
    normalize_state_for_visible_rows(widget_key, &mut state, &rows);
    let id = state.cursor_id.clone()?;
    Some((id, state.cursor_row, row_height_from_props(&node.props), expand_all))
}

pub(crate) fn current_content_height(node: &LayoutNode) -> Option<f32> {
    if node.widget_type != "tree" {
        return None;
    }

    let items = get_items_from_props(&node.props);
    let expand_all = get_expand_all_prop(&node.props);
    let widget_key = tree_state_key(node);
    let mut state = get_tree_state(widget_key);
    sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
    let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);
    Some(rows.len() as f32 * row_height_from_props(&node.props))
}

/// Build an action map for event dispatch.
/// Converts the item to a proper map so Lisp `(get item :label)` works.
fn make_action_value(action: &str, item: &Value) -> Value {
    let mut map = HashMap::new();
    map.insert(
        "action".to_string(),
        std::rc::Rc::new(RefCell::new(Value::String(action.to_string()))),
    );
    map.insert(
        "item".to_string(),
        std::rc::Rc::new(RefCell::new(item_to_map(item))),
    );
    Value::Map(map)
}

fn make_drag_value(drag_type: &str, item: &Value) -> Value {
    let mut map = HashMap::new();
    map.insert(
        "kind".to_string(),
        std::rc::Rc::new(RefCell::new(Value::String("widget-drag".to_string()))),
    );
    map.insert(
        "drag-type".to_string(),
        std::rc::Rc::new(RefCell::new(Value::String(drag_type.to_string()))),
    );
    map.insert(
        "payload".to_string(),
        std::rc::Rc::new(RefCell::new(item_to_map(item))),
    );
    Value::Map(map)
}

pub(crate) fn tree_drop_info(
    node: &LayoutNode,
    drag_type: &str,
    payload: Value,
    local_col: f32,
    local_row: f32,
) -> Value {
    let items = get_items_from_props(&node.props);
    let expand_all = get_expand_all_prop(&node.props);
    let widget_key = tree_state_key(node);
    let mut state = get_tree_state(widget_key);
    sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
    let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);

    let rh = row_height_from_props(&node.props);
    let row_relative = super::scroll::event_content_row(local_row) - node.rect.row;
    let target = if row_relative >= 0.0 {
        rows.get((row_relative / rh).floor() as usize)
            .filter(|row| row.drop_target)
            .map(|row| item_to_map(&row.item_value))
            .unwrap_or(Value::Nil)
    } else {
        Value::Nil
    };

    let mut info = HashMap::new();
    info.insert(
        "type".to_string(),
        std::rc::Rc::new(RefCell::new(Value::String("drop".to_string()))),
    );
    info.insert(
        "x".to_string(),
        std::rc::Rc::new(RefCell::new(Value::Number(local_col as f64))),
    );
    info.insert(
        "y".to_string(),
        std::rc::Rc::new(RefCell::new(Value::Number(local_row as f64))),
    );
    info.insert(
        "drag-type".to_string(),
        std::rc::Rc::new(RefCell::new(Value::String(drag_type.to_string()))),
    );
    info.insert(
        "payload".to_string(),
        std::rc::Rc::new(RefCell::new(payload)),
    );
    info.insert("target".to_string(), std::rc::Rc::new(RefCell::new(target)));
    Value::Map(info)
}

// ── Widget definition ────────────────────────────────────────────────────────

pub struct TreeWidget;
pub struct TreeRowBgWidget;

pub static TREE_WIDGET: TreeWidget = TreeWidget;
pub static TREE_ROW_BG_WIDGET: TreeRowBgWidget = TreeRowBgWidget;

const INDENT_CELLS: f32 = 1.5;
/// Width of a row's disclosure chevron hit zone, from its indent.
const CHEVRON_HIT_CELLS: f32 = 2.0;
const LABEL_APPROX_CHAR_WIDTH: f32 = 0.62;
const DETAIL_APPROX_CHAR_WIDTH: f32 = 0.56;
const LABEL_DETAIL_GAP: f32 = 1.2;
const TAG_FALLBACK_CHAR_WIDTH: f32 = 0.56;
const TAG_PAD_X: f32 = 1.2;
const TAG_MIN_WIDTH: f32 = 2.0;
const TAG_GAP: f32 = 0.4;
const TAG_MIN_LABEL_CELLS: f32 = 10.0;
const TAG_CORNER_RADIUS_PX: f32 = 4.5;
const TAG_BORDER_WIDTH_PX: f32 = 0.75;

#[derive(Clone, Debug)]
struct TreeAsciiAdvances {
    cell_w_bits: u32,
    ui_scale_bits: u32,
    /// Advances in layout cells for ASCII 32..=126.
    advances: [f32; 95],
}

thread_local! {
    /// Cached proportional character advances (in layout cells) per font size
    /// so tree badges and detail text size cleanly to their real rendered
    /// width without per-row measurement during layout.
    static TREE_TEXT_ADVANCES: RefCell<HashMap<u32, TreeAsciiAdvances>> =
        RefCell::new(HashMap::new());
}

fn tag_pill_font_size(tree_font_size: f32) -> f32 {
    (tree_font_size * 0.72).clamp(8.0, 9.5)
}

fn cache_tree_font_advances(font_size: f32, ctx: &MeasureCtx<'_>) {
    let Some(measurer) = ctx.text_measurer else {
        return;
    };
    let cell_w = ctx.cell_w.max(1.0);
    let cell_w_bits = cell_w.to_bits();
    let ui_scale_bits = super::ui_px_scale().to_bits();
    let font_bits = font_size.to_bits();
    TREE_TEXT_ADVANCES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(existing) = cache.get(&font_bits)
            && existing.cell_w_bits == cell_w_bits
            && existing.ui_scale_bits == ui_scale_bits
        {
            return;
        }
        let mut advances = [0.0; 95];
        for (idx, slot) in advances.iter_mut().enumerate() {
            let ch = (idx as u8 + 32) as char;
            *slot = measurer.char_advance_px(ch, font_size) / cell_w;
        }
        if cache.len() >= 32 {
            cache.clear();
        }
        cache.insert(
            font_bits,
            TreeAsciiAdvances {
                cell_w_bits,
                ui_scale_bits,
                advances,
            },
        );
    });
}

fn measured_tree_text_cells(
    text: &str,
    font_size: f32,
    cell_w: f32,
    fallback_char_w: f32,
) -> f32 {
    let cell_w_bits = cell_w.max(1.0).to_bits();
    let ui_scale_bits = super::ui_px_scale().to_bits();
    let font_bits = font_size.to_bits();
    TREE_TEXT_ADVANCES.with(|cache| {
        let cache = cache.borrow();
        if let Some(table) = cache.get(&font_bits)
            && table.cell_w_bits == cell_w_bits
            && table.ui_scale_bits == ui_scale_bits
        {
            return text
                .chars()
                .map(|ch| {
                    let code = ch as u32;
                    if (32..=126).contains(&code) {
                        table.advances[(code - 32) as usize]
                    } else {
                        fallback_char_w
                    }
                })
                .sum();
        }
        text.chars().count() as f32 * fallback_char_w
    })
}

fn normalized_badge_radius(rect: Rect, viewport: WidgetViewport, radius_px: f32) -> f32 {
    if radius_px <= 0.0 {
        return 0.001;
    }
    let radius_px = super::ui_design_px(radius_px);
    let px_h = (rect.height * viewport.cell_h).max(1.0);
    ((radius_px * 2.0) / px_h).clamp(0.001, 0.5)
}

struct LaidOutTag {
    label: String,
    color: Option<Color>,
    col: f32,
    width: f32,
}

fn tag_pill_width(label: &str, pill_font_size: f32, cell_w: f32) -> f32 {
    let text_w = measured_tree_text_cells(label, pill_font_size, cell_w, TAG_FALLBACK_CHAR_WIDTH);
    (text_w + TAG_PAD_X).max(TAG_MIN_WIDTH)
}

/// Lay out trailing tag badges right-aligned against `right_edge` within
/// `available_width`. When not every tag fits, keeps as many leading tags as
/// fit alongside a `+N` overflow badge (or just `+N` if only that fits).
/// Returns the placed badges in left-to-right order and the total width they
/// occupy (including leading separation when non-empty).
fn layout_row_tags(
    tags: &[TreeTag],
    right_edge: f32,
    available_width: f32,
    pill_font_size: f32,
    cell_w: f32,
) -> (Vec<LaidOutTag>, f32) {
    if tags.is_empty() || available_width <= 0.0 {
        return (Vec::new(), 0.0);
    }

    let widths: Vec<f32> = tags
        .iter()
        .map(|t| tag_pill_width(&t.label, pill_font_size, cell_w))
        .collect();
    let total_all: f32 = widths.iter().sum::<f32>() + TAG_GAP * (tags.len().saturating_sub(1) as f32);

    let (chosen_count, overflow_label): (usize, Option<String>) = if total_all <= available_width {
        (tags.len(), None)
    } else {
        let mut best = None;
        for keep in (0..tags.len()).rev() {
            let overflow = format!("+{}", tags.len() - keep);
            let overflow_w = tag_pill_width(&overflow, pill_font_size, cell_w);
            let prefix_w: f32 = widths[..keep].iter().sum();
            let gaps = TAG_GAP * (keep as f32);
            if prefix_w + gaps + overflow_w <= available_width {
                best = Some((keep, Some(overflow)));
                break;
            }
        }
        match best {
            Some(found) => found,
            None => return (Vec::new(), 0.0),
        }
    };

    let mut items: Vec<(String, Option<Color>, f32)> = Vec::with_capacity(
        chosen_count + usize::from(overflow_label.is_some()),
    );
    for i in 0..chosen_count {
        items.push((tags[i].label.clone(), tags[i].color, widths[i]));
    }
    if let Some(overflow) = overflow_label {
        let w = tag_pill_width(&overflow, pill_font_size, cell_w);
        items.push((overflow, None, w));
    }

    let total_width: f32 =
        items.iter().map(|(_, _, w)| *w).sum::<f32>() + TAG_GAP * (items.len().saturating_sub(1) as f32);
    let mut col = right_edge - total_width;
    let mut placed = Vec::with_capacity(items.len());
    for (label, color, width) in items {
        placed.push(LaidOutTag {
            label,
            color,
            col,
            width,
        });
        col += width + TAG_GAP;
    }

    (placed, total_width + 0.5)
}
/// Label size of a `:compact true` row, relative to the tree's font: the
/// detail's size.
const COMPACT_LABEL_SCALE: f32 = 0.82;

/// The `:on-right-click` payload for a tree: the generic pointer event
/// (`:x`, `:y`, modifier flags, `:phase "right-click"`) plus the hit row as
/// `:item`, or `nil` below the last row. The cursor moves to the row so the
/// menu visibly belongs to it. `map_mouse_event` calls this in place of the
/// plain pointer info so the tree keeps the same `:on-right-click` contract
/// as every other widget.
pub(crate) fn tree_context_menu_info(
    node: &LayoutNode,
    modifiers: KeyModifiers,
    local_col: f32,
    local_row: f32,
) -> Value {
    let items = get_items_from_props(&node.props);
    let expand_all = get_expand_all_prop(&node.props);
    let widget_key = tree_state_key(node);
    let mut state = get_tree_state(widget_key);
    sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
    let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);

    let rh = row_height_from_props(&node.props);
    let row_relative = super::scroll::event_content_row(local_row) - node.rect.row;
    let hit = if row_relative >= 0.0 {
        let row_idx = (row_relative / rh).floor() as usize;
        rows.get(row_idx)
            .filter(|row| row_is_interactive(row))
            .map(|row| (row.item_value.clone(), row_idx))
    } else {
        None
    };
    let info = super::pointer_event_info("right-click", modifiers, node, local_col, local_row);
    let Value::Map(mut info) = info else {
        return info;
    };
    let item_value = match hit {
        Some((item, row_idx)) => {
            set_cursor_row(&mut state, &rows, row_idx);
            state.cursor_view_active = true;
            set_tree_state(widget_key, state);
            item_to_map(&item)
        }
        None => Value::Nil,
    };
    info.insert("item".to_string(), std::rc::Rc::new(RefCell::new(item_value)));
    Value::Map(info)
}

impl WidgetDefinition for TreeWidget {
    fn names(&self) -> &'static [&'static str] {
        &["tree"]
    }

    fn doc(&self) -> &'static str {
        "A collapsible, keyboard-navigable list built from data, not children: a browser, a \
file list, a preset library. :items is a list of items, each a map or plist with \
:label and optionally :children (a list of items, which makes it a folder), :detail \
(secondary text after the label), :icon, :status-icon, :badge (a count), :tags (a list \
of tag strings or {:label :color} maps rendered as trailing pills), :swatch (a \
colour chip) or :kind \"header\" (a section label that cannot be clicked); a bare \
string is a label. Rows are :row-height tall (default 1.25, at least 1). The tree \
keeps folder open state itself, keyed by each item's :path, :folder, :name or label; \
:expand-all true opens everything (for a search filter) except items with :auto-expand \
false. An item with children and :activate-parent true is an item as well as a \
folder (an instrument above its presets): it drags, double-click and Enter activate \
it, and only a click on its chevron opens it. Every row callback receives \
the item as a map: :on-select on clicking a leaf, :on-toggle on clicking a folder \
(which also toggles it), :on-activate on double-click or Enter on a leaf (folders \
too with :activate-parents true), :on-modified-activate on Cmd, Shift or Ctrl+Enter, \
:on-cursor-change when the arrow keys move the cursor. :on-right-click (ctrl+click \
too) receives the pointer event map with the row's item as :item (nil below the last \
row). :selected-path or :selected-label (strings) highlight and reveal the row whose \
:path or label matches; :selection-follows-external true stops clicks from moving \
that highlight. :current-value (matched against the field named by :current-key, \
default name) marks the item in use; a list of {:value :on} maps marks every one \
whose :on is true, which may be a binding (#'t.selected) so the mark moves without \
a re-render. :loading-value (with :loading-key) shows a \
spinner on one. Drag and drop: :drag-type \"t\" makes leaves draggable with the item \
as payload (an item's own :drag-type wins, :draggable false opts one out); :on-drop \
with :drop-types accepts drops and receives a map with :drag-type, :payload and \
:target (the item under the pointer, or nil). Its natural height is every visible \
row, so put it in a scroll, which keeps the selected row in view. Example: (scroll \
:width :fill :flex 1 (tree :items files :selected-path current :on-activate (lambda \
(item) (open-file (get item :path)))))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "items",
            "width",
            "height",
            "font-size",
            "row-height",
            "expand-all",
            "selected-path",
            "selected-label",
            "selection-follows-external",
            "activate-parents",
            "detail-yields",
            "current-value",
            "current-key",
            "loading-value",
            "loading-key",
            "drag-type",
            "drop-types",
            "on-select",
            "on-toggle",
            "on-activate",
            "on-modified-activate",
            "on-cursor-change",
            "on-right-click",
            "on-drop",
            "row-bg-alt",
            "selected-bg",
            "current-bg",
            "folder-color",
            "file-color",
            "chevron-color",
            "detail-color",
            "tag-bg",
            "tag-color",
        ]
    }

    fn fragment_shader(
        &self,
        _widget_type: &str,
        backend: super::ShaderBackend,
    ) -> Option<&'static str> {
        TREE_CHEVRON_SHADER.source(backend)
    }

    fn wants_animation_frames(&self, node: &LayoutNode) -> bool {
        marked_item_value(&node.props, "loading").is_some()
    }

    fn animation_frame_policy(&self) -> super::AnimationFramePolicy {
        super::AnimationFramePolicy::LayoutStatic
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &[
            "items",
            "width",
            "height",
            "font-size",
            "row-height",
            "selected-path",
            "selected-label",
        ]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let items = get_items_value(node);
        let expand_all = get_expand_all_value(node);
        // widget_id isn't available during measure, but stable widget IDs are.
        // Use the tree-local cached expansion set so sibling trees do not
        // contaminate each other's measured content height.
        let mut expanded = get_last_known_expanded(tree_state_key_from_value(node));
        if !expand_all
            && let Some((_, field, needle)) = external_selection_key_from_value(node)
            && let Some((_, id_path)) = find_item_path_by_field(&items, field, &needle, &[], &[])
        {
            expanded.extend(ancestor_paths(&id_path));
        }
        let row_count = count_flattened_items(&items, &[], &expanded, expand_all);

        let rh = row_height_from_value(node);
        let font_size = get_prop_num(node, "font-size")
            .map(f64_to_f32)
            .unwrap_or(DEFAULT_FONT_SIZE);
        cache_tree_font_advances(tag_pill_font_size(font_size), _ctx);
        cache_tree_font_advances(font_size * 0.82, _ctx);

        let width = get_prop_num(node, "width")
            .map(f64_to_f32)
            .unwrap_or_else(|| {
                if constraints.max_width < f32::MAX {
                    constraints.max_width
                } else {
                    40.0
                }
            });
        let height = get_prop_num(node, "height")
            .map(f64_to_f32)
            .unwrap_or(row_count as f32 * rh);

        Some(Size { width, height })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let items = get_items_from_props(props);
        let expand_all = get_expand_all_prop(props);
        let mut expanded = get_last_known_expanded(None);
        if !expand_all
            && let Some((_, field, needle)) = external_selection_key(props)
            && let Some((_, id_path)) = find_item_path_by_field(&items, field, &needle, &[], &[])
        {
            expanded.extend(ancestor_paths(&id_path));
        }
        let mut rows = Vec::new();
        flatten_items(&items, 0, &[], &expanded, expand_all, &mut rows);
        let detail_yields = matches!(props.get("detail-yields"), Some(Value::Bool(true)));

        let fg = crate::backend::Color {
            r: 0.88,
            g: 0.88,
            b: 0.88,
            a: 1.0,
        };
        let dim = crate::backend::Color {
            r: 0.5,
            g: 0.5,
            b: 0.5,
            a: 1.0,
        };
        let detail_color = resolve_named_color(
            props,
            "detail-color",
            crate::backend::Color {
                r: 0.45,
                g: 0.70,
                b: 0.90,
                a: 1.0,
            },
        );

        for (i, row) in rows.iter().enumerate() {
            let r = rect.row.round() as u16 + i as u16;
            if r >= rect.row.round() as u16 + rect.height.round() as u16 {
                break;
            }
            let indent = row.depth as u16 * 2;
            let col_start = rect.col.round() as u16 + indent;

            // Disclosure triangle
            if row.has_children {
                let tri = if row.expanded { '▼' } else { '▶' };
                buf.set(r, col_start, styled_cell(tri, dim, None));
            }

            // Label
            let label_col = col_start + 2;
            let color = if row.has_children { fg } else { dim };
            let right_edge = rect.col.round() as u16 + rect.width.round() as u16;
            let detail = row.detail.as_ref().filter(|detail| {
                !detail_yields
                    || label_col as usize + row.label.chars().count() + detail.chars().count() + 3
                        <= right_edge as usize
            });
            let detail_width = detail
                .map(|detail| detail.chars().count() as u16)
                .unwrap_or(0);
            let label_right_edge =
                if detail_width > 0 && detail_width + 2 < rect.width.round() as u16 {
                    right_edge.saturating_sub(detail_width + 3)
                } else {
                    right_edge
                };
            let label_chars = label_right_edge.saturating_sub(label_col) as usize;
            let label = truncate_with_ellipsis(&row.label, label_chars);
            for (j, ch) in label.chars().enumerate() {
                let c = label_col + j as u16;
                if c >= label_right_edge {
                    break;
                }
                buf.set(r, c, styled_cell(ch, color, None));
            }

            if let Some(detail) = detail {
                if detail_width + 1 < rect.width.round() as u16 {
                    let detail_col = right_edge.saturating_sub(detail_width + 1);
                    for (j, ch) in detail.chars().enumerate() {
                        let c = detail_col + j as u16;
                        if c >= right_edge {
                            break;
                        }
                        buf.set(r, c, styled_cell(ch, detail_color, None));
                    }
                }
            }
        }
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        _local_col: f32,
        local_row: f32,
        _drag_start: Option<(f32, f32)>,
        _gesture: Option<&Value>,
        _modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        // macOS convention: ctrl+click is a right-click synonym (some
        // terminals swallow the right button). Only when the tree opts in via
        // :on-right-click; a plain right-click is routed generically by
        // `map_mouse_event` through `tree_context_menu_info`.
        if matches!(mouse_kind, MouseEventKind::Down(MouseButton::Left))
            && _modifiers.contains(KeyModifiers::CONTROL)
            && node.props.contains_key("on-right-click")
        {
            return MouseEventOutcome::Dispatch(WidgetEvent::ContextMenu(
                tree_context_menu_info(node, _modifiers, _local_col, local_row),
            ));
        }
        if !matches!(mouse_kind, MouseEventKind::Down(MouseButton::Left)) {
            return MouseEventOutcome::Consume;
        }

        let items = get_items_from_props(&node.props);
        let expand_all = get_expand_all_prop(&node.props);
        let widget_key = tree_state_key(node);
        let mut state = get_tree_state(widget_key);
        sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
        let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);

        let rh = row_height_from_props(&node.props);

        let row_relative = super::scroll::event_content_row(local_row) - node.rect.row;
        let row_idx = (row_relative / rh).floor() as usize;
        if row_idx >= rows.len() {
            return MouseEventOutcome::Consume;
        }

        let row = &rows[row_idx];
        if !row_is_interactive(row) {
            return MouseEventOutcome::Consume;
        }

        let on_chevron = {
            let x = _local_col - node.rect.col - row.depth as f32 * INDENT_CELLS;
            (0.0..CHEVRON_HIT_CELLS).contains(&x)
        };
        if row_is_folder(row) || (row.has_children && on_chevron) {
            toggle_expand(&mut state, &row.id_path);
            set_cursor_row(&mut state, &rows, row_idx);
            state.cursor_view_active = true;
            set_tree_state(widget_key, state);
            MouseEventOutcome::Dispatch(WidgetEvent::Custom(make_action_value(
                "toggle",
                &row.item_value,
            )))
        } else {
            set_cursor_row(&mut state, &rows, row_idx);
            state.cursor_view_active = true;
            set_tree_state(widget_key, state);
            MouseEventOutcome::Dispatch(WidgetEvent::Custom(make_action_value(
                "select",
                &row.item_value,
            )))
        }
    }

    fn begin_gesture(
        &self,
        node: &LayoutNode,
        _local_col: f32,
        local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<Value> {
        let drag_type = get_string_prop(&node.props, "drag-type")?;
        let items = get_items_from_props(&node.props);
        let expand_all = get_expand_all_prop(&node.props);
        let widget_key = tree_state_key(node);
        let mut state = get_tree_state(widget_key);
        sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
        let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);

        let rh = row_height_from_props(&node.props);
        let row_relative = super::scroll::event_content_row(local_row) - node.rect.row;
        let row_idx = (row_relative / rh).floor() as usize;
        let row = rows.get(row_idx)?;
        if row_is_folder(row) || !row.draggable {
            return None;
        }
        let drag_type = item_string_field(&row.item_value, "drag-type").unwrap_or(drag_type);
        Some(make_drag_value(&drag_type, &row.item_value))
    }

    fn key_event(&self, node: &LayoutNode, key: WidgetKeyEvent) -> Option<WidgetEvent> {
        let items = get_items_from_props(&node.props);
        let expand_all = get_expand_all_prop(&node.props);
        let widget_key = tree_state_key(node);
        let mut state = get_tree_state(widget_key);
        sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
        let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);
        normalize_state_for_visible_rows(widget_key, &mut state, &rows);
        if first_interactive_row(&rows).is_none() {
            return None;
        }

        match key.code {
            KeyCode::Up => {
                let Some(row_idx) = previous_interactive_row(&rows, state.cursor_row) else {
                    return None;
                };
                set_cursor_row(&mut state, &rows, row_idx);
                state.cursor_view_active = true;
                let row = rows[state.cursor_row].clone();
                set_tree_state(widget_key, state);
                Some(WidgetEvent::Custom(make_action_value(
                    "cursor-change",
                    &row.item_value,
                )))
            }
            KeyCode::Down => {
                let Some(row_idx) = next_interactive_row(&rows, state.cursor_row) else {
                    return None;
                };
                set_cursor_row(&mut state, &rows, row_idx);
                state.cursor_view_active = true;
                let row = rows[state.cursor_row].clone();
                set_tree_state(widget_key, state);
                Some(WidgetEvent::Custom(make_action_value(
                    "cursor-change",
                    &row.item_value,
                )))
            }
            KeyCode::Right => {
                let row = &rows[state.cursor_row.min(rows.len() - 1)];
                if row.has_children && !row.expanded {
                    toggle_expand(&mut state, &row.id_path);
                    state.cursor_view_active = true;
                    let row = row.clone();
                    set_tree_state(widget_key, state);
                    Some(WidgetEvent::Custom(make_action_value(
                        "cursor-change",
                        &row.item_value,
                    )))
                } else if row.has_children && row.expanded {
                    // Move to first child
                    let Some(row_idx) = next_interactive_row(&rows, state.cursor_row) else {
                        return None;
                    };
                    set_cursor_row(&mut state, &rows, row_idx);
                    state.cursor_view_active = true;
                    let row = rows[state.cursor_row].clone();
                    set_tree_state(widget_key, state);
                    Some(WidgetEvent::Custom(make_action_value(
                        "cursor-change",
                        &row.item_value,
                    )))
                } else {
                    None
                }
            }
            KeyCode::Left => {
                let row = &rows[state.cursor_row.min(rows.len() - 1)];
                if row.has_children && row.expanded {
                    toggle_expand(&mut state, &row.id_path);
                    state.cursor_view_active = true;
                    let row = row.clone();
                    set_tree_state(widget_key, state);
                    Some(WidgetEvent::Custom(make_action_value(
                        "cursor-change",
                        &row.item_value,
                    )))
                } else if row.depth > 0 {
                    // Move to parent
                    let parent_path: Vec<usize> = row.path[..row.path.len() - 1].to_vec();
                    if let Some(parent_idx) = rows.iter().position(|r| r.path == parent_path) {
                        set_cursor_row(&mut state, &rows, parent_idx);
                        state.cursor_view_active = true;
                        let row = rows[parent_idx].clone();
                        set_tree_state(widget_key, state);
                        Some(WidgetEvent::Custom(make_action_value(
                            "cursor-change",
                            &row.item_value,
                        )))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            KeyCode::Enter => {
                let row = &rows[state.cursor_row.min(rows.len() - 1)];
                if row_is_folder(row) {
                    toggle_expand(&mut state, &row.id_path);
                    state.cursor_view_active = true;
                    set_tree_state(widget_key, state);
                    Some(WidgetEvent::Custom(make_action_value(
                        "toggle",
                        &row.item_value,
                    )))
                } else if key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::SUPER)
                    && !key.modifiers.contains(KeyModifiers::ALT)
                {
                    set_tree_state(widget_key, state);
                    Some(WidgetEvent::Custom(make_action_value(
                        "modified-activate",
                        &row.item_value,
                    )))
                } else {
                    set_tree_state(widget_key, state);
                    Some(WidgetEvent::Custom(make_action_value(
                        "activate",
                        &row.item_value,
                    )))
                }
            }
            _ => None,
        }
    }

    fn double_click_event(
        &self,
        node: &LayoutNode,
        _local_col: f32,
        local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<WidgetEvent> {
        let items = get_items_from_props(&node.props);
        let expand_all = get_expand_all_prop(&node.props);
        let widget_key = tree_state_key(node);
        let mut state = get_tree_state(widget_key);
        sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
        let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);

        let rh = row_height_from_props(&node.props);
        let row_relative = super::scroll::event_content_row(local_row) - node.rect.row;
        let row_idx = (row_relative / rh).floor() as usize;
        let row = rows.get(row_idx)?;
        if !row_is_interactive(row) {
            return None;
        }
        if row_is_folder(row) && !activate_parents(&node.props) {
            return None;
        }
        set_cursor_row(&mut state, &rows, row_idx);
        state.cursor_view_active = true;
        set_tree_state(widget_key, state);
        Some(WidgetEvent::Custom(make_action_value(
            "activate",
            &row.item_value,
        )))
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let WidgetEvent::Custom(ref action) = event else {
            return None;
        };
        // Nil means just redraw (key nav, internal toggle)
        if matches!(action, Value::Nil) {
            return None;
        }

        let Value::Map(action_map) = action else {
            return None;
        };
        let action_type = action_map
            .get("action")
            .map(|rc| {
                let v = rc.borrow();
                match &*v {
                    Value::String(s) => s.clone(),
                    _ => String::new(),
                }
            })
            .unwrap_or_default();
        let item = action_map
            .get("item")
            .map(|rc| rc.borrow().clone())
            .unwrap_or(Value::Nil);

        let callback_key = match action_type.as_str() {
            "toggle" => "on-toggle",
            "select" => "on-select",
            "activate" => "on-activate",
            "modified-activate" => "on-modified-activate",
            "cursor-change" => "on-cursor-change",
            _ => return None,
        };

        let callback = node
            .props
            .get(callback_key)
            .filter(|v| !matches!(v, Value::Nil | Value::Bool(false)))
            .cloned();

        let cb = callback?;
        Some(EventOutput {
            callback: cb,
            args: vec![item],
        })
    }

    fn culls_to_visible_rows(&self) -> bool {
        true
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        _viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let items = get_items_from_props(&node.props);
        let expand_all = get_expand_all_prop(&node.props);
        let widget_key = tree_state_key(node);
        let mut state = get_tree_state(widget_key);
        sync_state_with_external_selection(widget_key, &items, &node.props, expand_all, &mut state);
        let rows = cached_rows(widget_key, &items, &state.expanded, expand_all);
        normalize_state_for_visible_rows(widget_key, &mut state, &rows);

        // Update the last-known expanded state for measure() to use
        update_last_known_expanded(widget_key, &state.expanded);

        let font_size = node
            .props
            .get("font-size")
            .and_then(|v| match v {
                Value::Number(n) => Some(*n as f32),
                _ => None,
            })
            .unwrap_or(DEFAULT_FONT_SIZE);

        let rh = row_height_from_props(&node.props);

        let bg_alt = resolve_named_color(&node.props, "row-bg-alt", theme::TREE_ROW_ALT_BG());
        let selected_bg = resolve_named_color(&node.props, "selected-bg", theme::WIDGET_FOCUS_BG());
        let current_marks = current_marks(&node.props);
        let loading_mark = marked_item_value(&node.props, "loading");
        let current_bg = resolve_named_color(&node.props, "current-bg", {
            let muted = theme::FG_MUTED();
            Color { a: 0.30, ..muted }
        });
        let folder_fg = resolve_named_color(&node.props, "folder-color", theme::FG());
        let fg = theme::FG();
        // Leaves read at full foreground like folders (Finder does not dim
        // files); `:file-color` still overrides per tree.
        let file_fg = resolve_named_color(&node.props, "file-color", fg);
        let chevron_fg = theme::FG_MUTED();
        let default_chevron = Color {
            r: (chevron_fg.r + fg.r) * 0.5,
            g: (chevron_fg.g + fg.g) * 0.5,
            b: (chevron_fg.b + fg.b) * 0.5,
            a: 1.0,
        };
        let triangle_fg = resolve_named_color(&node.props, "chevron-color", default_chevron);
        let detail_fg = resolve_named_color(&node.props, "detail-color", theme::STATUS_ACCENT());
        let detail_yields = matches!(node.props.get("detail-yields"), Some(Value::Bool(true)));
        let custom_tag_bg = node
            .props
            .contains_key("tag-bg")
            .then(|| resolve_named_color(&node.props, "tag-bg", theme::FG_MUTED()));
        let tag_tint_default = resolve_named_color(&node.props, "tag-color", theme::FG_MUTED());
        let pill_font_size = tag_pill_font_size(font_size);
        let detail_font_size = font_size * 0.82;

        let mut prims = Vec::new();
        let (start_idx, end_idx) = match super::current_scroll_cull_band() {
            Some((band_top, band_bottom)) if rh > 0.0 => {
                let first = ((band_top - node.rect.row) / rh).floor().max(0.0) as usize;
                let last = ((band_bottom - node.rect.row) / rh).ceil().max(0.0) as usize;
                (first.min(rows.len()), last.min(rows.len()))
            }
            _ => (0, rows.len()),
        };

        for (i, row) in rows.iter().enumerate().take(end_idx).skip(start_idx) {
            let y = node.rect.row + i as f32 * rh;

            // Row background — only draw the alternate stripe. The other rows
            // are left as the underlying panel background.
            let is_interactive = row_is_interactive(row);
            let raw_selected =
                if state.cursor_view_active && !selection_follows_external(&node.props) {
                    state.cursor_row == i
                } else {
                    state.external_selected_row == Some(i)
                };
            let is_selected = is_interactive && raw_selected;
            // The keyboard/click selection keeps the accent; the in-use row
            // shows grey only while the selection is elsewhere.
            let is_current = is_interactive && !is_selected
                && current_marks.iter().any(|mark| row_is_marked(row, Some(mark)));
            let is_loading = row_is_marked(row, loading_mark.as_ref());
            let show_bg = is_interactive && (is_selected || is_current || i % 2 == 1);
            if show_bg {
                let bg = if is_selected {
                    selected_bg
                } else if is_current {
                    current_bg
                } else {
                    bg_alt
                };
                let row_inset = 0.15; // horizontal inset for rounded rect
                let row_rect = Rect {
                    row: y,
                    col: node.rect.col + row_inset,
                    width: node.rect.width - row_inset * 2.0,
                    height: rh,
                };
                let (ndc_min, ndc_max) = ndc_bounds(row_rect, _viewport);
                let px_w = row_rect.width * _viewport.cell_w;
                let px_h = row_rect.height * _viewport.cell_h;
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "tree-row".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t: 0.0,
                        orientation: 0.0,
                        itime: _viewport.time_seconds,
                        uniform_a: [0.0; 4],
                        uniform_b: [0.0; 4],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: [bg.r, bg.g, bg.b, bg.a],
                        color_b: [0.0; 4],
                        color_c: [0.0, 0.0, 1.0, 1.0],
                        color_d: [0.0; 4],
                        corner_radius: 0.0,
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: true,
                });
            }

            let indent = row.depth as f32 * INDENT_CELLS;
            let x = node.rect.col + indent + 0.5; // small left margin

            // Disclosure chevron (SDF rendered)
            if row.has_children {
                let chevron_h = rh * 0.85;
                let chevron_w = chevron_h * 1.8; // wider to give horizontal room
                let chevron_rect = Rect {
                    row: y + (rh - chevron_h) * 0.5,
                    col: x - 0.2,
                    width: chevron_w,
                    height: chevron_h,
                };
                let (ndc_min, ndc_max) = ndc_bounds(chevron_rect, _viewport);
                let px_w = chevron_rect.width * _viewport.cell_w;
                let px_h = chevron_rect.height * _viewport.cell_h;
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "tree".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t: if row.expanded { 1.0 } else { 0.0 },
                        orientation: 0.0,
                        itime: _viewport.time_seconds,
                        uniform_a: [0.0; 4],
                        uniform_b: [0.0; 4],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: [triangle_fg.r, triangle_fg.g, triangle_fg.b, triangle_fg.a],
                        color_b: [0.0; 4],
                        color_c: [0.0, 0.0, 1.0, 1.0],
                        color_d: [0.0; 4],
                        corner_radius: 0.0,
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: false,
                });
            }

            // Label text (transparent bg — row Rect already handles background)
            // Offset down slightly to vertically center text in the row
            let text_y = y + (rh - 1.0) * 0.5;
            let icon_height = (rh * 0.92).min(1.15);
            let cell_aspect = if _viewport.cell_w > 0.0 {
                _viewport.cell_h / _viewport.cell_w
            } else {
                1.0
            };
            let icon_width = (icon_height * cell_aspect).max(icon_height);
            let icon_col = x + 1.55;
            let label_x = if row.is_header {
                x + 0.8
            } else if row.icon.is_some() || row.swatch.is_some() {
                icon_col + icon_width + 0.55
            } else {
                x + 2.2
            };
            let fg = if row.is_header {
                theme::FG_MUTED()
            } else if row_is_folder(row) {
                folder_fg
            } else {
                file_fg
            };
            let fg = theme::list_row_fg(is_selected, fg);
            let transparent = Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
            if let Some(swatch) = row.swatch {
                // A square chip (in pixels) with a hairline border so dark
                // and transparent colors still read against the row.
                let side_h = icon_height * 0.82;
                let side_w = side_h * cell_aspect;
                let chip = Rect {
                    row: y + (rh - side_h) * 0.5,
                    col: icon_col + (icon_width - side_w) * 0.5,
                    width: side_w,
                    height: side_h,
                };
                let line_w = super::ui_design_px(1.0) / _viewport.cell_w.max(1.0);
                let line_h = super::ui_design_px(1.0) / _viewport.cell_h.max(1.0);
                prims.push(GpuPrimitive::Rect(super::GpuRectPrimitive {
                    rect: chip,
                    color: theme::BORDER_INACTIVE(),
                }));
                prims.push(GpuPrimitive::Rect(super::GpuRectPrimitive {
                    rect: Rect {
                        row: chip.row + line_h,
                        col: chip.col + line_w,
                        width: (chip.width - 2.0 * line_w).max(0.0),
                        height: (chip.height - 2.0 * line_h).max(0.0),
                    },
                    color: swatch,
                }));
            }
            if let Some(icon) = row.icon {
                let icon_rect = Rect {
                    row: y + (rh - icon_height) * 0.5 - 0.08,
                    col: icon_col,
                    width: icon_width + 0.12,
                    height: icon_height + 0.12,
                };
                let (ndc_min, ndc_max) = ndc_bounds(icon_rect, _viewport);
                let px_w = icon_rect.width * _viewport.cell_w;
                let px_h = icon_rect.height * _viewport.cell_h;
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "button-icon".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t: icon,
                        orientation: 0.0,
                        itime: _viewport.time_seconds,
                        // Filled list style: solid colored silhouettes with
                        // details cut out in the theme's detail tone.
                        uniform_a: [1.0, 0.0, 0.0, 0.0],
                        uniform_b: [0.0; 4],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: theme::LIST_ICON_DETAIL().to_rgba(),
                        // Lift the fill on the selected row so a blue folder
                        // does not sink into the blue selection accent.
                        color_b: if is_selected {
                            let [r, g, b, a] = list_icon_fill(icon);
                            [r + (1.0 - r) * 0.30, g + (1.0 - g) * 0.30, b + (1.0 - b) * 0.30, a]
                        } else {
                            list_icon_fill(icon)
                        },
                        color_c: [0.0; 4],
                        color_d: [0.0; 4],
                        corner_radius: 0.0,
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: false,
                });
            }
            // Trailing count badge hugs the right edge, the status glyph
            // sits just before it, and the detail text, when present, moves
            // left to make room for both.
            let badge_layout = row.badge.map(|count| {
                let text = count.to_string();
                let height = (rh * 0.78).min(0.95);
                // A circle for one digit (square in pixels), a pill beyond.
                let circle = height * cell_aspect.max(1.0);
                let width = circle.max(
                    text.chars().count() as f32 * DETAIL_APPROX_CHAR_WIDTH * 0.9 + height,
                );
                (text, width, height)
            });
            let badge_width = badge_layout
                .as_ref()
                .map(|(_, width, _)| width + 0.45)
                .unwrap_or(0.0);
            if let Some((text, width, height)) = &badge_layout {
                let badge_rect = Rect {
                    row: y + (rh - height) * 0.5,
                    col: node.rect.col + node.rect.width - width - 0.8,
                    width: *width,
                    height: *height,
                };
                let (ndc_min, ndc_max) = ndc_bounds(badge_rect, _viewport);
                let px_w = badge_rect.width * _viewport.cell_w;
                let px_h = badge_rect.height * _viewport.cell_h;
                let muted = theme::FG_MUTED();
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "box".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t: 0.0,
                        orientation: 0.0,
                        itime: _viewport.time_seconds,
                        uniform_a: [0.0; 4],
                        uniform_b: [0.0; 4],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: [muted.r, muted.g, muted.b, 0.32],
                        color_b: [0.0; 4],
                        color_c: [0.0; 4],
                        color_d: [0.0; 4],
                        // Fully rounded: the shader clamps to the half height.
                        corner_radius: 1.0,
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: false,
                });
                prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                    row: y + (rh - 1.0) * 0.5,
                    col: badge_rect.col,
                    align_width: badge_rect.width,
                    h_align: 0.5,
                    text: text.clone(),
                    font_size: font_size * 0.78,
                    scale: 1.0,
                    fg: theme::FG(),
                    bg: Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 },
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                }));
            }
            let status_width = if row.status_icon.is_some() || is_loading {
                icon_width + 0.6
            } else {
                0.0
            } + badge_width;
            if is_loading {
                // The loading spinner takes the status glyph's slot.
                let (cell_w, cell_h) = (_viewport.cell_w, _viewport.cell_h);
                let cx = (node.rect.col + node.rect.width - 0.9 - badge_width - icon_width * 0.5) * cell_w;
                let cy = (y + rh * 0.5) * cell_h;
                let ring = (rh * cell_h * 0.30).min(icon_width * cell_w * 0.5);
                let accent = theme::ACCENT();
                for dot in crate::backend::spinner_dots(cx, cy, ring, _viewport.time_seconds) {
                    let dot_rect = Rect {
                        row: (dot.y - dot.d / 2.0) / cell_h,
                        col: (dot.x - dot.d / 2.0) / cell_w,
                        width: dot.d / cell_w,
                        height: dot.d / cell_h,
                    };
                    let (ndc_min, ndc_max) = ndc_bounds(dot_rect, _viewport);
                    prims.push(GpuPrimitive::WidgetInstance {
                        widget_type: "box".to_string(),
                        instance: WidgetInstance {
                            ndc_min,
                            ndc_max,
                            value_t: 0.0,
                            orientation: 0.0,
                            itime: _viewport.time_seconds,
                            uniform_a: [0.0; 4],
                            uniform_b: [0.0; 4],
                            uniform_c: [0.0; 4],
                            uniform_d: [0.0; 4],
                            color_a: [accent.r, accent.g, accent.b, dot.intensity],
                            color_b: [0.0; 4],
                            color_c: [0.0; 4],
                            color_d: [0.0; 4],
                            corner_radius: 1.0,
                            pixel_aspect: 1.0,
                        },
                        is_background: false,
                    });
                }
            } else if let Some(icon) = row.status_icon {
                let icon_rect = Rect {
                    row: y + (rh - icon_height) * 0.5 - 0.08,
                    col: node.rect.col + node.rect.width - icon_width - 0.9 - badge_width,
                    width: icon_width + 0.12,
                    height: icon_height + 0.12,
                };
                let (ndc_min, ndc_max) = ndc_bounds(icon_rect, _viewport);
                let px_w = icon_rect.width * _viewport.cell_w;
                let px_h = icon_rect.height * _viewport.cell_h;
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "button-icon".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t: icon,
                        orientation: 0.0,
                        itime: _viewport.time_seconds,
                        uniform_a: [1.0, 0.0, 0.0, 0.0],
                        uniform_b: [0.0; 4],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: theme::LIST_ICON_DETAIL().to_rgba(),
                        color_b: list_icon_fill(icon),
                        color_c: [0.0; 4],
                        color_d: [0.0; 4],
                        corner_radius: 0.0,
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: false,
                });
            }
            let (label_font_scale, label_char_width) = if row.compact {
                (COMPACT_LABEL_SCALE, LABEL_APPROX_CHAR_WIDTH * COMPACT_LABEL_SCALE)
            } else {
                (1.0, LABEL_APPROX_CHAR_WIDTH)
            };
            let tags_right_edge = node.rect.col + node.rect.width - 0.8 - status_width;
            let reserved_label_w =
                (row.label.chars().count() as f32 * label_char_width).min(TAG_MIN_LABEL_CELLS);
            let tags_available =
                (tags_right_edge - label_x - LABEL_DETAIL_GAP - reserved_label_w).max(0.0);
            let (placed_tags, tags_width) = layout_row_tags(
                &row.tags,
                tags_right_edge,
                tags_available,
                pill_font_size,
                _viewport.cell_w,
            );
            if !placed_tags.is_empty() {
                let pill_h = (rh * 0.72).min(0.88);
                let bw_px = super::ui_design_px(TAG_BORDER_WIDTH_PX);
                let inset_x = bw_px / _viewport.cell_w.max(1.0);
                let inset_y = bw_px / _viewport.cell_h.max(1.0);
                let inner_radius_px = (TAG_CORNER_RADIUS_PX - TAG_BORDER_WIDTH_PX).max(0.0);
                let push_badge_rect = |prims: &mut Vec<GpuPrimitive>,
                                       rect: Rect,
                                       color_a: [f32; 4],
                                       radius_px: f32| {
                    let (ndc_min, ndc_max) = ndc_bounds(rect, _viewport);
                    let px_w = rect.width * _viewport.cell_w;
                    let px_h = rect.height * _viewport.cell_h;
                    prims.push(GpuPrimitive::WidgetInstance {
                        widget_type: "box".to_string(),
                        instance: WidgetInstance {
                            ndc_min,
                            ndc_max,
                            value_t: 0.0,
                            orientation: 0.0,
                            itime: _viewport.time_seconds,
                            uniform_a: [0.0; 4],
                            uniform_b: [0.0; 4],
                            uniform_c: [0.0; 4],
                            uniform_d: [0.0; 4],
                            color_a,
                            color_b: [0.0; 4],
                            color_c: [0.0; 4],
                            color_d: [0.0; 4],
                            corner_radius: normalized_badge_radius(rect, _viewport, radius_px),
                            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                        },
                        is_background: false,
                    });
                };
                for tag in &placed_tags {
                    let pill_rect = Rect {
                        row: y + (rh - pill_h) * 0.5,
                        col: tag.col,
                        width: tag.width,
                        height: pill_h,
                    };
                    let inner_rect = Rect {
                        row: pill_rect.row + inset_y,
                        col: pill_rect.col + inset_x,
                        width: (pill_rect.width - inset_x * 2.0).max(0.0),
                        height: (pill_rect.height - inset_y * 2.0).max(0.0),
                    };
                    let tint = tag.color.unwrap_or(tag_tint_default);
                    let border_rgba = match tag.color {
                        Some(c) => [c.r, c.g, c.b, if is_selected { 0.48 } else { 0.34 }],
                        None if is_selected => [1.0, 1.0, 1.0, 0.36],
                        None => [tint.r, tint.g, tint.b, 0.30],
                    };
                    let fill_rgba = match tag.color {
                        Some(c) => [c.r, c.g, c.b, if is_selected { 0.22 } else { 0.14 }],
                        None if is_selected => [1.0, 1.0, 1.0, 0.14],
                        None => match custom_tag_bg {
                            Some(bg) => [bg.r, bg.g, bg.b, bg.a],
                            None => [tint.r, tint.g, tint.b, 0.14],
                        },
                    };
                    let text_color = match tag.color {
                        Some(c) => theme::list_row_fg(is_selected, Color { a: 0.96, ..c }),
                        None => theme::list_row_fg(is_selected, Color { a: 0.86, ..fg }),
                    };
                    // Match `sound-pill` (effect-panels.lisp): crisp rounded
                    // hairline border with subtle dark-tinted interior fill.
                    push_badge_rect(&mut prims, pill_rect, border_rgba, TAG_CORNER_RADIUS_PX);
                    push_badge_rect(&mut prims, inner_rect, fill_rgba, inner_radius_px);
                    prims.push(GpuPrimitive::ProportionalText(
                        GpuProportionalTextPrimitive {
                            row: text_y,
                            col: pill_rect.col,
                            align_width: pill_rect.width,
                            h_align: 0.5,
                            text: tag.label.clone(),
                            font_size: pill_font_size,
                            scale: 1.0,
                            fg: text_color,
                            bg: transparent,
                            face: crate::ui::glyph_atlas::TextFace::Regular,
                            fade_width: 0.0,
                        },
                    ));
                }
            }
            let trailing_width = status_width + tags_width;
            let detail_layout = row
                .detail
                .as_ref()
                .map(|detail| {
                    let detail_width = measured_tree_text_cells(
                        detail,
                        detail_font_size,
                        _viewport.cell_w,
                        DETAIL_APPROX_CHAR_WIDTH,
                    )
                    .max(1.0);
                    let detail_col =
                        node.rect.col + node.rect.width - detail_width - 0.9 - trailing_width;
                    (detail, detail_width, detail_col)
                })
                // `:detail-yields true`: the label wins a narrow row, the
                // detail showing only when the whole label still fits.
                .filter(|(_, _, detail_col)| {
                    !detail_yields
                        || row.label.chars().count() as f32 * label_char_width
                            <= detail_col - label_x - LABEL_DETAIL_GAP
                });
            let label_available_width = detail_layout
                .as_ref()
                .map(|(_, _, detail_col)| detail_col - label_x - LABEL_DETAIL_GAP)
                .unwrap_or(node.rect.col + node.rect.width - label_x - 0.9 - trailing_width)
                .max(0.0);
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: text_y,
                    col: label_x,
                    align_width: 0.0,
                    h_align: 0.0,
                    text: row.label.clone(),
                    font_size: if row.is_header {
                        (font_size * 0.82).min(10.0)
                    } else {
                        font_size * label_font_scale
                    },
                    scale: 1.0,
                    fg,
                    bg: transparent,
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    // A label too long for its row fades out at the edge.
                    fade_width: label_available_width,
                },
            ));

            if let Some((detail, detail_width, detail_col)) = detail_layout {
                if detail_col > label_x {
                    prims.push(GpuPrimitive::ProportionalText(
                        GpuProportionalTextPrimitive {
                            row: text_y,
                            col: detail_col,
                            align_width: detail_width,
                            h_align: 1.0,
                            text: detail.to_string(),
                            font_size: font_size * 0.82,
                            scale: 1.0,
                            fg: theme::list_row_fg(is_selected, detail_fg),
                            bg: transparent,
                            face: crate::ui::glyph_atlas::TextFace::Regular,
                            fade_width: 0.0,
                        },
                    ));
                }
            }
        }

        prims
    }
}

// ── Helpers for measure/render coordination ──────────────────────────────────

// Since measure() doesn't have the transient widget_id, cache expansion by the
// stable widget ID embedded in the widget value. A fallback is kept for callers
// without stable IDs (for example simple TUI tests).

thread_local! {
    static LAST_EXPANDED: RefCell<HashMap<u64, HashSet<NodeIdPath>>> =
        RefCell::new(HashMap::new());
    static LAST_EXPANDED_FALLBACK: RefCell<Option<HashSet<NodeIdPath>>> =
        const { RefCell::new(None) };
}

fn get_last_known_expanded(widget_key: Option<u64>) -> HashSet<NodeIdPath> {
    if let Some(widget_key) = widget_key {
        return LAST_EXPANDED
            .with(|cell| cell.borrow().get(&widget_key).cloned().unwrap_or_default());
    }
    LAST_EXPANDED_FALLBACK.with(|cell| cell.borrow().clone().unwrap_or_default())
}

fn update_last_known_expanded(widget_key: u64, expanded: &HashSet<NodeIdPath>) {
    LAST_EXPANDED.with(|cell| {
        cell.borrow_mut().insert(widget_key, expanded.clone());
    });
    LAST_EXPANDED_FALLBACK.with(|cell| {
        *cell.borrow_mut() = Some(expanded.clone());
    });
}

// ── Row background widget ────────────────────────────────────────────────────

impl WidgetDefinition for TreeRowBgWidget {
    fn names(&self) -> &'static [&'static str] {
        &["tree-row"]
    }

    fn doc(&self) -> &'static str {
        "Internal: the rounded row-highlight shader the tree widget draws its rows with. It \
is not meant to be written in Lisp and lays out nothing; use tree with :items \
instead."
    }

    fn measure(
        &self,
        _node: &Value,
        _children: &[&Value],
        _constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        None
    }

    fn fragment_shader(
        &self,
        _widget_type: &str,
        backend: super::ShaderBackend,
    ) -> Option<&'static str> {
        super::ROUNDED_RECT_SHADER.source(backend)
    }
}

// ── Metal shaders ────────────────────────────────────────────────────────────

const TREE_CHEVRON_SHADER: super::ShaderSources = super::ShaderSources::both(
    r#"
fragment float4 widget_frag(WidgetVaryings in [[stage_in]])
{
    float2 uv = in.uv;
    float expanded = in.value_t;
    float4 col = in.color_a;

    // Aspect-corrected coordinates: x in [-a, a], y in [-1, 1]
    float a = in.aspect;
    float2 p = float2((uv.x - 0.5) * 2.0 * a, (uv.y - 0.5) * 2.0);
    // Finder-sized disclosure: about half the box, thin stroke.
    p *= 1.85;

    // Right chevron ">" — endpoints in aspect-corrected space
    float2 r_pt = float2(0.25 * a, 0.0);
    float2 r_a = float2(-0.25 * a, -0.5);
    float2 r_b = float2(-0.25 * a, 0.5);

    // Down chevron "v" — endpoints in aspect-corrected space
    float2 d_pt = float2(0.0, 0.3);
    float2 d_a = float2(-0.55 * a, -0.3);
    float2 d_b = float2(0.55 * a, -0.3);

    // Interpolate between right and down chevron
    float s = expanded;
    float2 pt = r_pt * (1.0 - s) + d_pt * s;
    float2 arm_a = r_a * (1.0 - s) + d_a * s;
    float2 arm_b = r_b * (1.0 - s) + d_b * s;

    // SDF for two line segments (arm_a -> pt, pt -> arm_b)
    float2 pa1 = p - arm_a;
    float2 ba1 = pt - arm_a;
    float h1 = clamp(dot(pa1, ba1) / dot(ba1, ba1), 0.0, 1.0);
    float seg1 = length(pa1 - ba1 * h1);

    float2 pa2 = p - pt;
    float2 ba2 = arm_b - pt;
    float h2 = clamp(dot(pa2, ba2) / dot(ba2, ba2), 0.0, 1.0);
    float seg2 = length(pa2 - ba2 * h2);

    float d = min(seg1, seg2);

    // Stroke width + anti-aliasing
    float stroke = 0.19;
    float edge = fwidth(d) * 1.2;
    float mask = smoothstep(stroke + edge, stroke - edge, d);

    if (mask < 0.002) { discard_fragment(); }

    return float4(col.rgb, col.a * mask);
}
"#,
    super::wgsl::TREE_CHEVRON_SHADER,
);

fn row_height_from_value(node: &Value) -> f32 {
    get_prop_num(node, "row-height")
        .map(f64_to_f32)
        .unwrap_or(DEFAULT_ROW_HEIGHT)
        .max(MIN_ROW_HEIGHT)
}

fn row_height_from_props(props: &HashMap<String, Value>) -> f32 {
    match props.get("row-height") {
        Some(Value::Number(n)) => (*n as f32).max(MIN_ROW_HEIGHT),
        _ => DEFAULT_ROW_HEIGHT,
    }
}

const DEFAULT_ROW_HEIGHT: f32 = 1.25;
const MIN_ROW_HEIGHT: f32 = 1.0;

#[cfg(test)]
mod expansion_identity_tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn flattened_rows_reuse_exact_inputs_and_refresh_shared_cell_edits_and_expansion() {
        let items = list(vec![item("Folder", "folder", vec![item("Child", "instrument", vec![])])]);
        let expanded = HashSet::new();
        let first = cached_rows(89001, &items, &expanded, false);
        assert_eq!(first.len(), 1);
        assert!(Rc::ptr_eq(&first, &cached_rows(89001, &items, &expanded, false)));
        let opened = cached_rows(89001, &items, &expanded, true);
        assert_eq!(opened.len(), 2);
        let Value::List(cells) = &items else { unreachable!() };
        let Value::Map(folder) = &*cells[0].borrow() else { unreachable!() };
        *folder["label"].borrow_mut() = Value::String("Renamed".into());
        let edited = cached_rows(89001, &items, &expanded, true);
        assert!(!Rc::ptr_eq(&opened, &edited));
        assert_eq!(edited[0].label, "Renamed");
        assert_eq!(opened[0].label, "Folder");
    }

    #[test]
    fn equal_replacement_items_refresh_the_cells_passed_to_callbacks() {
        let old = list(vec![item("Same", "instrument", vec![])]);
        let new = list(vec![item("Same", "instrument", vec![])]);
        let expanded = HashSet::new();
        let before = cached_rows(89002, &old, &expanded, false);
        let after = cached_rows(89002, &new, &expanded, false);
        assert!(!Rc::ptr_eq(&before, &after));
        let Value::Map(row) = &after[0].item_value else { panic!("row item"); };
        let Value::List(items) = &new else { panic!("items"); };
        let Value::Map(current) = &*items[0].borrow() else { panic!("current item"); };
        assert!(Rc::ptr_eq(&row["label"], &current["label"]));
    }

    fn item(label: &str, kind: &str, children: Vec<Value>) -> Value {
        let mut map = HashMap::new();
        let put = |map: &mut HashMap<String, Rc<RefCell<Value>>>, k: &str, v: Value| {
            map.insert(k.to_string(), Rc::new(RefCell::new(v)));
        };
        put(&mut map, "label", Value::String(label.to_string()));
        put(&mut map, "kind", Value::String(kind.to_string()));
        if kind == "folder" {
            put(&mut map, "folder", Value::String(label.to_string()));
        }
        if !children.is_empty() {
            let list = children
                .into_iter()
                .map(|c| Rc::new(RefCell::new(c)))
                .collect();
            put(&mut map, "children", Value::List(list));
        }
        Value::Map(map)
    }

    fn list(items: Vec<Value>) -> Value {
        Value::List(
            items
                .into_iter()
                .map(|v| Rc::new(RefCell::new(v)))
                .collect(),
        )
    }

    fn library() -> Vec<Value> {
        vec![
            item("Library", "header", vec![]),
            item(
                "emulations",
                "folder",
                vec![item("md-hat", "instrument", vec![])],
            ),
            item(
                "factory",
                "folder",
                vec![item("digiwave", "instrument", vec![])],
            ),
        ]
    }

    fn open_folders(rows: &[TreeRow]) -> Vec<String> {
        rows.iter()
            .filter(|r| r.has_children && r.expanded)
            .map(|r| r.label.clone())
            .collect()
    }

    #[test]
    fn expansion_survives_rows_inserted_above_the_folder() {
        let mut state = TreeState::default();

        // Open "factory" while there is no Engines section.
        let mut rows = Vec::new();
        flatten_items(&list(library()), 0, &[], &state.expanded, false, &mut rows);
        let factory = rows.iter().find(|r| r.label == "factory").unwrap();
        toggle_expand(&mut state, &factory.id_path);

        // Loading an instrument prepends an Engines header + engine row.
        let mut with_engines = vec![
            item("Engines", "header", vec![]),
            item("digiwave", "instrument", vec![]),
        ];
        with_engines.extend(library());
        let mut rows = Vec::new();
        flatten_items(
            &list(with_engines),
            0,
            &[],
            &state.expanded,
            false,
            &mut rows,
        );

        assert_eq!(open_folders(&rows), vec!["factory".to_string()]);
        assert!(rows.iter().any(|r| r.label == "digiwave" && r.depth == 1));
    }

    #[test]
    fn cursor_follows_the_clicked_row_when_rows_are_inserted_above() {
        let mut state = TreeState::default();
        let mut rows = Vec::new();
        flatten_items(&list(library()), 0, &[], &state.expanded, false, &mut rows);
        let factory = rows.iter().find(|r| r.label == "factory").unwrap();
        toggle_expand(&mut state, &factory.id_path);
        let mut rows = Vec::new();
        flatten_items(&list(library()), 0, &[], &state.expanded, false, &mut rows);
        let digiwave_idx = rows.iter().position(|r| r.label == "digiwave").unwrap();
        set_cursor_row(&mut state, &rows, digiwave_idx);

        // Loading the instrument prepends an Engines section; the cursor
        // must stay on the row that was clicked, not on its old index.
        let mut with_engines = vec![
            item("Engines", "header", vec![]),
            item("digiwave", "instrument", vec![]),
        ];
        with_engines.extend(library());
        let mut rows = Vec::new();
        flatten_items(
            &list(with_engines),
            0,
            &[],
            &state.expanded,
            false,
            &mut rows,
        );
        normalize_state_for_visible_rows(0, &mut state, &rows);

        let cursor = &rows[state.cursor_row];
        assert_eq!(cursor.label, "digiwave");
        assert_eq!(
            cursor.depth, 1,
            "cursor should stay on the library copy, not the engine row"
        );
    }

    #[test]
    fn badge_reads_positive_counts_and_draws_a_circled_number() {
        let mut with_badge = item("mod", "module", vec![]);
        let mut zero = item("none", "module", vec![]);
        for (value, count) in [(&mut with_badge, 3.0), (&mut zero, 0.0)] {
            let Value::Map(map) = value else { unreachable!() };
            map.insert("badge".into(), Rc::new(RefCell::new(Value::Number(count))));
            map.insert("status-icon".into(), Rc::new(RefCell::new(Value::Keyword("check".into()))));
        }
        let mut rows = Vec::new();
        flatten_items(&list(vec![with_badge, zero]), 0, &[], &HashSet::new(), false, &mut rows);
        assert_eq!(rows[0].badge, Some(3));
        assert_eq!(rows[1].badge, None, "no badge at zero");

        let mut props = HashMap::new();
        props.insert("items".to_string(), list(vec![{
            let mut row = item("mod", "module", vec![]);
            let Value::Map(map) = &mut row else { unreachable!() };
            map.insert("badge".into(), Rc::new(RefCell::new(Value::Number(12.0))));
            row
        }]));
        let node = LayoutNode {
            widget_id: 89003,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "tree".to_string(),
            rect: Rect { row: 0.0, col: 0.0, width: 30.0, height: 5.0 },
            props,
            children: Vec::new(),
            focusable: true,
            animation: Default::default(),
        };
        let viewport = WidgetViewport {
            vp_w: 240.0,
            vp_h: 80.0,
            cell_w: 8.0,
            cell_h: 16.0,
            scroll_top: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 5.0,
            inherited_hover: false,
            time_seconds: 0.0,
            scroll_left: 0.0,
        };
        let prims = TREE_WIDGET.build_primitives("tree", &node, viewport);
        assert!(prims.iter().any(|prim| matches!(prim,
            GpuPrimitive::ProportionalText(text) if text.text == "12")),
            "the badge draws its count");
        assert!(prims.iter().any(|prim| matches!(prim,
            GpuPrimitive::WidgetInstance { widget_type, .. } if widget_type == "box")),
            "inside a round chip");
    }

    #[test]
    fn current_row_is_grey_and_loading_row_spins() {
        let mut props = HashMap::new();
        props.insert(
            "items".to_string(),
            list(vec![item("melt", "instrument", vec![]), item("triton", "instrument", vec![])]),
        );
        props.insert("current-key".to_string(), Value::String("label".to_string()));
        props.insert("current-value".to_string(), Value::String("melt".to_string()));
        props.insert("loading-key".to_string(), Value::String("label".to_string()));
        props.insert("loading-value".to_string(), Value::String("triton".to_string()));
        let node = LayoutNode {
            widget_id: 89004,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "tree".to_string(),
            rect: Rect { row: 0.0, col: 0.0, width: 30.0, height: 5.0 },
            props,
            children: Vec::new(),
            focusable: true,
            animation: Default::default(),
        };
        assert!(TREE_WIDGET.wants_animation_frames(&node), "a loading row animates the tree");
        let viewport = |time_seconds| WidgetViewport {
            vp_w: 240.0,
            vp_h: 80.0,
            cell_w: 8.0,
            cell_h: 16.0,
            scroll_top: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 5.0,
            inherited_hover: false,
            time_seconds,
            scroll_left: 0.0,
        };
        let dots = |prims: &[GpuPrimitive]| -> Vec<[f32; 4]> {
            prims
                .iter()
                .filter_map(|prim| match prim {
                    GpuPrimitive::WidgetInstance { widget_type, instance, .. } if widget_type == "box" => {
                        Some(instance.color_a)
                    }
                    _ => None,
                })
                .collect()
        };
        let prims = TREE_WIDGET.build_primitives("tree", &node, viewport(0.0));
        // Row 0 is the cursor row (blue); the grey mark shows once the
        // selection moves off it, so only the stripe/cursor rows paint here.
        let row_bgs = prims
            .iter()
            .filter(|prim| matches!(prim, GpuPrimitive::WidgetInstance { widget_type, .. } if widget_type == "tree-row"))
            .count();
        assert!(row_bgs >= 1);
        let first = dots(&prims);
        assert_eq!(first.len(), crate::backend::TOAST_SPINNER_DOTS, "one spinner on the loading row");
        let later = dots(&TREE_WIDGET.build_primitives("tree", &node, viewport(0.3)));
        assert_ne!(first, later, "the spinner advances with time");

        let mut idle = node.clone();
        idle.props.remove("loading-value");
        assert!(!TREE_WIDGET.wants_animation_frames(&idle));
        assert!(dots(&TREE_WIDGET.build_primitives("tree", &idle, viewport(0.0))).is_empty());
    }

    #[test]
    fn current_value_list_marks_the_entries_that_are_on_now() {
        let slots = crate::reactive::ReactiveBindingStore::default();
        let mark = |value: &str, on: Value| {
            let cell = |value| std::rc::Rc::new(RefCell::new(value));
            Value::Map(HashMap::from([
                ("value".to_string(), cell(Value::String(value.to_string()))),
                ("on".to_string(), cell(on)),
            ]))
        };
        let bound = slots.seeded_float_ref("TRACK", "selected", 0.0);
        let props = HashMap::from([
            ("current-key".to_string(), Value::String("label".to_string())),
            (
                "current-value".to_string(),
                list(vec![mark("melt", bound), mark("triton", Value::Bool(false))]),
            ),
        ]);
        assert!(current_marks(&props).is_empty());
        slots.write_float("TRACK", "selected", 1.0);
        assert_eq!(current_marks(&props), [("label".to_string(), "melt".to_string())]);
    }

    #[test]
    fn external_selection_expands_ancestors_by_identity() {
        let items = list(library());
        let (path, id_path) =
            find_item_path_by_field(&items, "label", "digiwave", &[], &[]).unwrap();
        assert_eq!(path, vec![2, 0]);
        let expanded = ancestor_paths(&id_path);
        let mut rows = Vec::new();
        flatten_items(&items, 0, &[], &expanded, false, &mut rows);
        assert_eq!(open_folders(&rows), vec!["factory".to_string()]);
    }

    #[test]
    fn count_flattened_items_matches_flatten_items_for_nested_and_flat_trees() {
        let nested = list(library());
        for expand_all in [false, true] {
            let mut empty = HashSet::new();
            let mut rows = Vec::new();
            flatten_items(&nested, 0, &[], &empty, expand_all, &mut rows);
            assert_eq!(count_flattened_items(&nested, &[], &empty, expand_all), rows.len());

            if let Some((_, id_path)) = find_item_path_by_field(&nested, "label", "digiwave", &[], &[]) {
                empty.extend(ancestor_paths(&id_path));
                rows.clear();
                flatten_items(&nested, 0, &[], &empty, expand_all, &mut rows);
                assert_eq!(count_flattened_items(&nested, &[], &empty, expand_all), rows.len());
            }
        }

        // Large flat list (like the 2,000-row sample browser).
        let flat = list((0..2000).map(|i| item(&format!("Sample {i}"), "sample", vec![])).collect());
        let empty = HashSet::new();
        assert_eq!(count_flattened_items(&flat, &[], &empty, true), 2000);
        assert_eq!(count_flattened_items(&flat, &[], &empty, false), 2000);
    }

    #[test]
    fn row_tag_pills_render_and_overflow_cleanly_on_narrow_rows() {
        let cell = |v: Value| Rc::new(RefCell::new(v));
        let mut row_map = HashMap::new();
        row_map.insert("label".to_string(), cell(Value::String("bow-contact".to_string())));
        row_map.insert("name".to_string(), cell(Value::String("bow-contact".to_string())));
        row_map.insert(
            "tags".to_string(),
            cell(list(vec![
                Value::String("modal".to_string()),
                Value::String("physical".to_string()),
                Value::String("synth".to_string()),
            ])),
        );
        let items = list(vec![Value::Map(row_map)]);
        let viewport = WidgetViewport {
            vp_w: 640.0,
            vp_h: 384.0,
            cell_w: 8.0,
            cell_h: 16.0,
            scroll_top: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 24.0,
            inherited_hover: false,
            time_seconds: 0.0,
            scroll_left: 0.0,
        };
        let make_node = |width: f32| LayoutNode {
            widget_id: 9001,
            stable_widget_id: Some(9001),
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "tree".to_string(),
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width,
                height: 4.0,
            },
            props: HashMap::from([("items".to_string(), items.clone())]),
            children: vec![],
            focusable: false,
            animation: Default::default(),
        };

        // Wide row fits all three tags as bordered badges (outer border + inset fill + text each).
        let wide_prims = TREE_WIDGET.build_primitives("tree", &make_node(48.0), viewport);
        let wide_pills: Vec<&str> = wide_prims
            .iter()
            .filter_map(|p| match p {
                GpuPrimitive::ProportionalText(t) if t.h_align == 0.5 => Some(t.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(wide_pills, vec!["modal", "physical", "synth"]);
        let wide_boxes = wide_prims
            .iter()
            .filter(|p| matches!(p, GpuPrimitive::WidgetInstance { widget_type, .. } if widget_type == "box"))
            .count();
        assert_eq!(wide_boxes, 6);

        // Narrow row keeps leading tag(s) and collapses the remainder into +N.
        let narrow_prims = TREE_WIDGET.build_primitives("tree", &make_node(20.0), viewport);
        let narrow_pills: Vec<&str> = narrow_prims
            .iter()
            .filter_map(|p| match p {
                GpuPrimitive::ProportionalText(t) if t.h_align == 0.5 => Some(t.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(narrow_pills, vec!["modal", "+2"]);

        // Very narrow row drops tag pills altogether so the label keeps room.
        let tiny_prims = TREE_WIDGET.build_primitives("tree", &make_node(11.0), viewport);
        let tiny_pills = tiny_prims
            .iter()
            .filter(|p| matches!(p, GpuPrimitive::ProportionalText(t) if t.h_align == 0.5))
            .count();
        assert_eq!(tiny_pills, 0);
    }
}
