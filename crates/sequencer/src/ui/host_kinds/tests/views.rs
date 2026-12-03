//! Views built on the kinds: defwidget state, the mini-DAW example and the step grid.

use super::*;

#[test]
fn a_defwidget_with_instance_state_reads_host_kinds_and_only_repaints() {
    // kind-bindings spec §7.3: `:state (step track)` names host kinds; the
    // shader's fields become uniforms bound to the fields' slots, and a
    // singleton (`transport`) is read without being passed in.
    let mut h = Harness::new();
    h.sync();
    let renders = Rc::new(std::cell::Cell::new(0u32));
    let counter = renders.clone();
    h.editor
        .runtime_mut()
        .register_native("count-render", move |_args, _ctx| {
            counter.set(counter.get() + 1);
            Ok(Value::Nil)
        });
    h.eval(
        r#"(defwidget kinds-step-cell
             :width 4 :height 2
             :state (step track)
             :shader
             (sdf/fill (sdf/circle (+ 0.2 (* 0.3 step.playing)))
               (rgba track.color (if transport.playing 1 0.5))))
           (def t0 (track 0))
           (def s3 (nth t0.steps 3))
           (effect-buffer "*cells*"
             (do (count-render)
                 (kinds-step-cell :step s3 :track t0)))
           (def cell (kinds-step-cell :step s3 :track t0))"#,
    );
    h.show_all();
    let rendered = renders.get();
    assert!(rendered >= 1);
    let def =
        eseqlisp::widget_render::sdf_widget::sdf_widget_def("kinds-step-cell").expect("registered");
    assert_eq!(
        def.state_uniforms,
        [
            "step.playing",
            "track.color|r",
            "track.color|g",
            "track.color|b",
            "transport.playing"
        ]
    );
    let t0 = h.track_id(0);
    let s3 = h.steps_of(t0)[3];
    // Held by the widget, the live fields are observed, so the host computes them.
    assert!(h.rt().host_field_observed(s3, "playing"));
    assert!(h.rt().host_field_observed(t0, "color"));

    let uniforms = |h: &mut Harness| -> Vec<f32> {
        let Value::Map(map) = h.eval("cell") else {
            panic!("widget map");
        };
        let props: HashMap<String, Value> = map
            .iter()
            .map(|(key, value)| (key.clone(), value.borrow().clone()))
            .collect();
        def.state_uniforms
            .iter()
            .map(|name| {
                eseqlisp::widget_render::get_f32_prop(
                    &props,
                    &eseqlisp::widget_render::sdf_widget::shader_state_prop_name(name),
                    -1.0,
                )
            })
            .collect()
    };
    let Value::List(color) = h.eval("t0.color") else {
        panic!("rgb");
    };
    let color: Vec<f32> = color[1..]
        .iter()
        .map(|component| match &*component.borrow() {
            Value::Number(n) => *n as f32,
            other => panic!("component {other:?}"),
        })
        .collect();
    let before = uniforms(&mut h);
    assert_eq!(before[0], 0.0);
    assert_eq!(&before[1..4], &color[..]);
    assert_eq!(before[4], 0.0);

    // The playhead lands on step 3 while the transport plays.
    h.shared.state.transport.track_playheads[0].store(3, Ordering::Relaxed);
    h.shared
        .state
        .transport
        .playing
        .store(true, Ordering::Relaxed);
    assert!(h.sync());
    let after = uniforms(&mut h);
    assert_eq!(after[0], 1.0);
    assert_eq!(after[4], 1.0);
    h.editor.runtime_mut().run_reactive_cycle();
    assert_eq!(
        renders.get(),
        rendered,
        "instance state repaints; the view never re-renders"
    );
}

/// The mini-DAW example (kind-bindings spec §13 stage 6): the `-noui` view
/// built on eseq.kinds, `#'` and defwidget instance state.
const MINI_DAW: &str = include_str!("../../../../../../docs/examples/mini-daw.lisp");

/// The instance field `value` binds (`#'`), if it is an instance binding.
fn instance_ref(value: &Value) -> Option<(InstanceId, String)> {
    match value {
        Value::ReactiveRef {
            namespace, field, ..
        } => namespace
            .strip_prefix("%instance/")
            .map(|id| (id.parse().expect("instance id"), field.clone())),
        _ => None,
    }
}

/// The instance field a widget's `prop` binds (`#'`), if any.
pub(super) fn bound(props: &HashMap<String, Value>, prop: &str) -> Option<(InstanceId, String)> {
    props.get(prop).and_then(instance_ref)
}

/// Every binding in `tree`: an instance's as (instance id, field) in `out`,
/// any other (a legacy namespace's) as `namespace.field` in `legacy`.
pub(super) fn instance_bindings(
    tree: &Value,
    out: &mut Vec<(InstanceId, String)>,
    legacy: &mut Vec<String>,
) {
    match tree {
        Value::ReactiveRef {
            namespace, field, ..
        } => match instance_ref(tree) {
            Some(binding) => out.push(binding),
            None => legacy.push(format!("{namespace}.{field}")),
        },
        Value::Map(map) => {
            for value in map.values() {
                instance_bindings(&value.borrow(), out, legacy);
            }
        }
        Value::List(items) => {
            for item in items {
                instance_bindings(&item.borrow(), out, legacy);
            }
        }
        _ => {}
    }
}

/// The factory DAW, synced and rendered.
pub(super) fn distro() -> Harness {
    let mut h = Harness::with_root(UiRoot::Distro);
    h.sync();
    h.show_all();
    h.sync();
    h.show_all();
    h
}

/// Every map in a widget tree that carries `prop` (a depth-first walk).
pub(super) fn widgets_with_prop(tree: &Value, prop: &str, out: &mut Vec<HashMap<String, Value>>) {
    match tree {
        Value::Map(map) => {
            if map.contains_key(prop) {
                out.push(
                    map.iter()
                        .map(|(key, value)| (key.clone(), value.borrow().clone()))
                        .collect(),
                );
            }
            for value in map.values() {
                widgets_with_prop(&value.borrow(), prop, out);
            }
        }
        Value::List(items) => {
            for item in items {
                widgets_with_prop(&item.borrow(), prop, out);
            }
        }
        _ => {}
    }
}

/// The props of the first widget of `tree` whose (qualified) `:key` ends
/// with `suffix`.
pub(super) fn widget_keyed(tree: &Value, suffix: &str) -> Option<HashMap<String, Value>> {
    let mut keyed = Vec::new();
    widgets_with_prop(tree, "key", &mut keyed);
    keyed
        .into_iter()
        .find(|w| matches!(&w["key"], Value::String(key) if key.ends_with(suffix)))
}

/// `source` without comments: a `;` outside a string starts one, up to the
/// end of its line (string escapes included).
fn strip_lisp_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let (mut in_string, mut escaped, mut in_comment) = (false, false, false);
    for ch in source.chars() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
                out.push(ch);
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
        } else if ch == ';' {
            in_comment = true;
            continue;
        }
        out.push(ch);
    }
    out
}

/// Whether `code` has a symbol starting with `prefix` (`SEQ.` matches
/// `SEQ.steps`, not `MY-SEQ.x`).
fn has_symbol_starting_with(code: &str, prefix: &str) -> bool {
    code.match_indices(prefix).any(|(at, _)| {
        code[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !(before.is_alphanumeric() || "-_/.*+!?<>=#'".contains(before)))
    })
}

/// How many arguments the form whose arguments start `rest` has (up to its
/// closing paren).
fn form_args(rest: &str) -> usize {
    let (mut depth, mut args, mut in_arg) = (0usize, 0, false);
    for ch in rest.chars() {
        match ch {
            ')' if depth == 0 => break,
            ' ' if depth == 0 => in_arg = false,
            _ => {
                if depth == 0 && !in_arg {
                    args += 1;
                    in_arg = true;
                }
                match ch {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
            }
        }
    }
    args
}

/// The legacy reactive forms `source` uses (kind-bindings spec §13 stage
/// 8): string-key bindings, legacy namespaces read dotted, `:bindable`,
/// view state outside kinds. A ported view uses none of them.
pub(super) fn legacy_forms(source: &str) -> Vec<&'static str> {
    // Comments and string contents say nothing about the code.
    let mut code = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for ch in strip_lisp_comments(source).chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
                code.push(ch);
            }
            continue;
        }
        in_string = ch == '"';
        code.push(ch);
    }
    let flat = code.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut found: Vec<&'static str> = [
        "bind-seq",
        "bind-nth",
        "bind-graph",
        "reactive-get",
        "reactive-set",
        "reactive-value",
        ":bindable",
        "defstate",
        "(state ",
    ]
    .into_iter()
    .filter(|form| flat.contains(form))
    .collect();
    // The generic `(bind "NS" field)`; a surface's own one-argument `bind`
    // (`drum-surface/bind`) is no legacy form.
    if flat
        .match_indices("(bind ")
        .any(|(at, form)| form_args(&flat[at + form.len()..]) > 1)
    {
        let at = (found.iter()).take_while(|form| ["bind-seq", "bind-nth"].contains(form));
        found.insert(at.count(), "(bind ");
    }
    found.extend(
        [
            "SEQ.",
            "SEQV.",
            "RETRO.",
            "EXPORT.",
            "AUDIO.",
            "MIDI.",
            "AGENT.",
            "GRAPH.",
            "FACTORY_PROMOTE.",
        ]
        .into_iter()
        // `#'SEQ.x` too: the quote is no symbol character here.
        .filter(|namespace| has_symbol_starting_with(&code.replace("#'", " "), namespace)),
    );
    found
}

/// Each ported `(file, source)` uses no [`legacy_forms`] and refers its
/// kinds.
pub(super) fn assert_ported(files: &[(&str, &str)]) {
    for (file, source) in files {
        assert_eq!(legacy_forms(source), Vec::<&str>::new(), "{file}");
        assert!(
            source.contains("(import eseq.kinds :refer ("),
            "{file} refers its kinds"
        );
    }
}

/// Every `ui.lisp` under `dir` (recursively: package versions included).
fn ui_lisp_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    files_under(dir, &|path| path.file_name().is_some_and(|name| name == "ui.lisp"), out);
}

#[test]
fn factory_device_uis_use_no_legacy_binding_forms() {
    // eseq-0l17.21: the factory instrument, effect and MIDI effect UIs read
    // params through the eseq.effects custom-UI vocabulary, values as
    // values (§8), with no `:bindable`. Their per-scope `defstate` lists are
    // Lisp view state, not reactive bindings, and stay.
    let content = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content");
    let mut files = Vec::new();
    for dir in ["instruments", "effects", "midi-fx"] {
        ui_lisp_files(&content.join(dir), &mut files);
    }
    assert!(
        files.len() > 50,
        "found only {} factory ui.lisp files",
        files.len()
    );
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        let found: Vec<_> = legacy_forms(&source)
            .into_iter()
            .filter(|form| *form != "defstate")
            .collect();
        assert_eq!(found, Vec::<&str>::new(), "{}", file.display());
    }
}

/// Every file under `dir` (recursively) whose name `keep` accepts.
fn files_under(
    dir: &std::path::Path,
    keep: &dyn Fn(&std::path::Path) -> bool,
    out: &mut Vec<std::path::PathBuf>,
) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, keep, out);
        } else if keep(&path) {
            out.push(path);
        }
    }
}

#[test]
fn the_lisp_corpus_uses_no_legacy_binding_forms() {
    // eseq-0l17.80: the legacy binding forms are gone from the language
    // (`bind*`, `reactive-get`/`-set` and the SEQ/SEQV/EXPORT/AGENT
    // namespaces are compile errors; `:bindable` and `reactive-value` warn),
    // so no shipped, example, tool or test Lisp may use one: all of
    // content/, the eseqlisp and docs examples, tools/, the dev instrument
    // fixtures' UIs and the capture fixtures. A `defstate` / `(state …)`
    // cell is Lisp view state, not a reactive binding; THEME, MIDI
    // (midi_dispatch.rs) and SAMPLE_BROWSER are still-registered host
    // namespaces (`legacy_forms` flags only MIDI of those).
    const ALLOWED: [&str; 3] = ["defstate", "(state ", "MIDI."];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let is_lisp = |path: &std::path::Path| path.extension().is_some_and(|ext| ext == "lisp");
    let mut counts = Vec::new();
    let mut files = Vec::new();
    for dir in [
        "../../content",
        "../eseqlisp/examples",
        "../../docs/examples",
        "../../tools",
        "ui/capture-fixtures",
    ] {
        let before = files.len();
        files_under(&root.join(dir), &is_lisp, &mut files);
        counts.push((dir, files.len() - before));
    }
    let before = files.len();
    ui_lisp_files(&root.join("tests/fixtures"), &mut files);
    counts.push(("tests/fixtures (ui.lisp)", files.len() - before));
    assert!(
        counts.iter().all(|(_, count)| *count > 0) && files.len() > 800,
        "too few corpus files: {counts:?}"
    );
    let offenders: Vec<String> = files
        .iter()
        .filter_map(|file| {
            let source = std::fs::read_to_string(file).unwrap();
            let found: Vec<_> = legacy_forms(&source)
                .into_iter()
                .filter(|form| !ALLOWED.contains(form))
                .collect();
            (!found.is_empty()).then(|| format!("{}: {found:?}", file.display()))
        })
        .collect();
    assert!(offenders.is_empty(), "legacy binding forms:\n{}", offenders.join("\n"));
}

#[test]
fn mini_daw_example_has_no_string_key_bindings() {
    let code = strip_lisp_comments(MINI_DAW);
    assert!(
        !code.contains("No project on this line;"),
        "strings survive stripping"
    );
    let flat = code.split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(legacy_forms(MINI_DAW), Vec::<&str>::new(), "mini-daw.lisp");
    for forbidden in ["with-color", "tr-r", "tr-g", "tr-b", "b01", ":key (str "] {
        assert!(
            !flat.contains(forbidden),
            "mini-daw.lisp uses {forbidden:?}"
        );
    }
    assert!(has_symbol_starting_with("(len SEQ.steps)", "SEQ."));
    assert!(!has_symbol_starting_with("(len MY-SEQ.steps)", "SEQ."));
    // Keys: none bound twice, none of the step keys sgi/bind-step-keys binds.
    let bound: Vec<&str> = flat
        .split("(bind-key \"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    let unique: HashSet<&str> = bound.iter().copied().collect();
    assert_eq!(unique.len(), bound.len(), "a key bound twice: {bound:?}");
    for step_key in ["ESC", "C-a", "s-a", "BS"] {
        assert!(
            !unique.contains(step_key),
            "{step_key} is sgi/bind-step-keys'"
        );
    }
    assert!(flat.contains("(sgi/bind-step-keys)"));
    assert!(flat.contains("(import eseq.kinds :refer ("));
}

impl Harness {
    /// A buffer's widget tree and its revision.
    pub(super) fn buffer_tree(&self, name: &str) -> (Value, u64) {
        let buffer = self
            .editor
            .buffers
            .iter()
            .find(|buffer| buffer.name == name)
            .unwrap_or_else(|| panic!("{name} exists"));
        (
            buffer
                .widget_tree
                .clone()
                .unwrap_or_else(|| panic!("{name} rendered")),
            buffer.widget_tree_revision,
        )
    }

    /// Load the mini-DAW example and render it.
    fn load_mini_daw(&mut self) {
        self.sync();
        self.editor
            .runtime_mut()
            .eval_str(MINI_DAW)
            .unwrap_or_else(|error| panic!("mini-daw.lisp: {error:?}"));
        self.sync();
        self.show_all();
        self.sync();
        self.show_all();
    }
}

/// A smoke check for a view file under development: loads the file named by
/// `ESEQ_VIEW` into a project with a few tracks, renders every buffer it
/// defines (`ESEQ_VIEW_BUFFERS`, comma-separated) and fails on any UI error in
/// them. Run by hand:
/// `ESEQ_VIEW=path ESEQ_VIEW_BUFFERS='*fx*,*mixer*' cargo test … -- --ignored smoke_view_file`.
#[test]
#[ignore]
fn smoke_view_file() {
    let path = std::env::var("ESEQ_VIEW").expect("ESEQ_VIEW names the view file");
    let source = std::fs::read_to_string(&path).expect("the view file reads");
    let mut h = Harness::new();
    h.app.graph_controller().add_blank_sampler_track().expect("add a sampler track");
    h.shared.current_track.store(0, Ordering::Relaxed);
    h.sync();
    h.editor
        .runtime_mut()
        .eval_str(&source)
        .unwrap_or_else(|error| {
            let detail = h.editor.runtime_mut().take_source_load_errors();
            panic!("{path}: {error:?} {detail:?}")
        });
    for _ in 0..2 {
        h.sync();
        h.show_all();
    }
    let buffers = std::env::var("ESEQ_VIEW_BUFFERS").unwrap_or_default();
    let mut failures = Vec::new();
    for name in buffers.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        let (tree, _) = h.buffer_tree(name);
        let text = format!("{tree:?}");
        for (at, _) in text.match_indices("UI error") {
            let end = text[at..].find('"').map_or(text.len(), |i| at + i);
            failures.push(format!("{name}: {}", &text[at..end.min(at + 300)]));
        }
        println!("{name}: rendered ({} bytes of tree)", text.len());
    }
    assert!(failures.is_empty(), "UI errors:\n{}", failures.join("\n"));
}

#[test]
fn mini_daw_example_renders_through_kinds_and_only_repaints_on_playback() {
    let mut h = Harness::new();
    h.load_mini_daw();
    // Turn a step on through the kinds' :set path.
    h.eval("(let ((t0 (first (tracks)))) (let ((s0 (first t0.steps))) (do (set! s0.active true) nil)))");
    h.drain();
    h.sync();
    h.show_all();
    h.sync();
    h.show_all();

    let step_def =
        eseqlisp::widget_render::sdf_widget::sdf_widget_def("daw-step").expect("daw-step");
    assert_eq!(
        step_def.state_uniforms,
        [
            "seed",
            "step.active",
            "step.selected",
            "step.playing",
            "transport.playing",
            "track.color|r",
            "track.color|g",
            "track.color|b",
        ]
    );
    let active = eseqlisp::widget_render::sdf_widget::shader_state_prop_name("step.active");
    let playing = eseqlisp::widget_render::sdf_widget::shader_state_prop_name("step.playing");
    let (sequencer, revision) = h.buffer_tree("*sequencer*");
    let mut cells = Vec::new();
    widgets_with_prop(&sequencer, &active, &mut cells);
    let shown = match h.eval("(reduce |n t| (+ n (len t.steps)) 0 (tracks))") {
        Value::Number(n) => n as usize,
        other => panic!("step count {other:?}"),
    };
    assert!(shown >= 32, "two 16-step tracks, got {shown}");
    assert_eq!(cells.len(), shown, "one step cell per step instance");
    for cell in &cells {
        assert!(
            matches!(cell.get(&active), Some(Value::ReactiveRef { .. })),
            "step.active is bound to the step instance"
        );
    }
    let first = eseqlisp::widget_render::get_f32_prop(&cells[0], &active, -1.0);
    assert_eq!(first, 1.0, "the step turned on through set! shows");
    // The mixer binds through the track instance: the mute button reads
    // muted and audible, the fader audible.
    let shader_prop = eseqlisp::widget_render::sdf_widget::shader_state_prop_name;
    let mut mutes = Vec::new();
    widgets_with_prop(&sequencer, &shader_prop("track.muted"), &mut mutes);
    assert_eq!(mutes.len(), 2, "a mute button per track");
    let mut audible = Vec::new();
    widgets_with_prop(&sequencer, &shader_prop("track.audible"), &mut audible);
    assert_eq!(audible.len(), 4, "a mute button and a fader per track");
    // The top tile shows the bank and scene pills.
    let (fx, _) = h.buffer_tree("*fx*");
    let mut pills = Vec::new();
    widgets_with_prop(&fx, "queued", &mut pills);
    assert!(pills.len() >= 2, "a bank pill and a scene pill");

    // The playhead lands on step 3 while the transport plays: the cell's
    // binding follows, and the view never re-renders.
    h.shared.state.transport.track_playheads[0].store(3, Ordering::Relaxed);
    h.shared
        .state
        .transport
        .playing
        .store(true, Ordering::Relaxed);
    assert!(h.sync());
    h.show_all();
    let cell3 = &cells[3];
    assert_eq!(
        eseqlisp::widget_render::get_f32_prop(cell3, &playing, -1.0),
        1.0
    );
    h.editor.refresh_runtime_side_effects();
    assert_eq!(
        h.buffer_tree("*sequencer*").1,
        revision,
        "playback only repaints"
    );

    // Control: view state read by value (the scene menu opening)
    // re-renders its buffer, which the revision shows.
    let fx_revision = h.buffer_tree("*fx*").1;
    h.eval("(do (set! scene-menu.open true) nil)");
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    assert_ne!(
        h.buffer_tree("*fx*").1,
        fx_revision,
        "a by-value read re-renders"
    );
}

/// Whether any map in `tree` has a string `prop` containing `needle`.
pub(super) fn tree_has_string_prop(tree: &Value, prop: &str, needle: &str) -> bool {
    let mut found = Vec::new();
    widgets_with_prop(tree, prop, &mut found);
    found
        .iter()
        .any(|map| matches!(map.get(prop), Some(Value::String(s)) if s.contains(needle)))
}

#[test]
fn mini_daw_opens_the_selected_tracks_instrument_panel_in_the_top_tile() {
    let mut h = Harness::new();
    // A third track with an instrument (a new project's tracks have none),
    // selected.
    h.app.graph_controller().add_blank_sampler_track().expect("add a sampler track");
    h.shared.current_track.store(2, Ordering::Relaxed);
    h.load_mini_daw();
    // The panel lays out from the kinds (eseq.effects.panel-data).
    h.sync();
    h.show_all();
    assert_eq!(h.eval("(eseq.effects/device-panel nil)"), Value::Nil);
    h.eval("(let ((t2 (nth (tracks) 2))) (do (set! view.open-device (first t2.devices)) nil))");
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    assert_ne!(
        h.eval("(eseq.effects/device-panel view.open-device)"),
        Value::Nil
    );
    assert_ne!(
        h.eval("(eseq.effects/device-panel-body view.open-device)"),
        Value::Nil
    );
    let (fx, _) = h.buffer_tree("*fx*");
    assert!(
        tree_has_string_prop(&fx, "background", "daw-panel-frame"),
        "the framed panel shows"
    );
    // A sampler track's panel body is the sampler's own (its waveform row),
    // as the factory instrument panel picks it, not the generic synth UI.
    assert!(
        tree_has_string_prop(&fx, "debug-name", "sampler-waveform-row"),
        "the factory sampler body shows: {fx:?}"
    );
    let mut pills = Vec::new();
    widgets_with_prop(&fx, "queued", &mut pills);
    assert!(pills.is_empty(), "the panel replaces the scenes");
    // A device on a track that is not selected has no panel.
    h.shared.current_track.store(0, Ordering::Relaxed);
    h.sync();
    assert_eq!(
        h.eval("(eseq.effects/device-panel view.open-device)"),
        Value::Nil
    );
}

#[test]
fn importing_step_grid_interactions_binds_no_keys() {
    let bindings = |h: &Harness, key: &str| h.rt().global_key_binding(key);
    let mut h = Harness::new();
    h.eval("(import eseq.step-grid-interactions :as sgi)");
    for key in ["C-a", ".", "s-a", "BS"] {
        assert_eq!(bindings(&h, key), None, "{key} bound by the import");
    }
    assert_eq!(
        h.eval("(module-loaded? \"eseq.sequencer\")"),
        Value::Bool(false)
    );
    h.eval("(eseq.step-grid-interactions/bind-step-keys)");
    for key in ["ESC", "C-a", "s-a", "BS"] {
        assert!(
            bindings(&h, key)
                .is_some_and(|handler| handler.starts_with("eseq.step-grid-interactions/")),
            "{key}: {:?}",
            bindings(&h, key)
        );
    }
    // The DAW root binds the global ones itself.
    let h = Harness::with_root(UiRoot::Distro);
    assert_eq!(
        bindings(&h, "C-a").as_deref(),
        Some("eseq.step-grid-interactions/seq-global-select-all")
    );
    assert_eq!(
        bindings(&h, ".").as_deref(),
        Some("eseq.step-grid-interactions/seq-global-toggle-record")
    );
}

/// A rack's panel layout (its folded slot list, macros and device) is part
/// of the views state the project saves, and the host's project reset,
/// which follows the views restore, installs it.
#[test]
fn rack_panel_layouts_are_saved_with_the_views_and_survive_the_project_reset() {
    let mut h = distro();
    let layout = |h: &mut Harness| {
        let value = h.eval(
            "(let ((inst (dict :track-id \"7\"))) \
               (list (eseq.effects.state/rack-panel-slot-list-open inst) \
                     (eseq.effects.state/rack-panel-macros-open inst) \
                     (eseq.effects.state/rack-panel-selected-chain-open inst)))",
        );
        eseqlisp::vm::format_lisp_value(&value)
    };
    let defaults = layout(&mut h);
    h.eval("(eseq.effects.state/rack-panel-set-view \"7\" false true true)");
    let folded = layout(&mut h);
    assert_ne!(folded, defaults);
    let saved = h.eval("(eseq.views/saved-state)");
    let printed = eseqlisp::vm::format_lisp_value(&saved);

    // Another project: nothing saved, so the defaults.
    h.eval("(eseq.views/restore-state nil)");
    h.eval("(eseq.effects.state/reset-rack-panel-views!)");
    assert_eq!(layout(&mut h), defaults);

    // The saved project again, as the file gives it back.
    h.eval(&format!("(eseq.views/restore-state '{printed})"));
    h.eval("(eseq.effects.state/reset-rack-panel-views!)");
    assert_eq!(layout(&mut h), folded);

    // A file from before layouts were kept still restores its views.
    h.eval("(eseq.views/restore-state (list 1 (list) (list) (list) (list) (list) 0))");
    h.eval("(eseq.effects.state/reset-rack-panel-views!)");
    assert_eq!(layout(&mut h), defaults);
}

/// Closing a tile with its own header's close button takes only that tile
/// away: the header goes with it and no other tile draws it. (The press is
/// routed to the header, which closes its host mid-event; the editor then
/// has to hand activity to a content tile with that tile's own widgets.)
#[test]
fn a_tile_closed_from_its_header_leaves_the_other_tiles_their_own_widgets() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    fn find<'a>(node: &'a eseqlisp::layout::LayoutNode, ty: &str) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if node.widget_type == ty {
            return Some(node);
        }
        node.children.iter().find_map(|child| find(child, ty))
    }
    // Each content tile's buffer, and whether it draws a tile header.
    let tiles = |h: &Harness| -> Vec<(String, bool)> {
        (h.editor.tile_root.content_leaf_ids().into_iter())
            .map(|id| {
                let buffer = &h.editor.buffers[h.editor.tile_root.find_leaf(id).unwrap().buffer_idx];
                (buffer.name.clone(), format!("{:?}", buffer.widget_tree).contains("surface-header"))
            })
            .collect()
    };
    let settle = |h: &mut Harness| {
        for _ in 0..3 {
            h.drain();
            h.sync();
            h.show_all();
            h.editor.update_tile_rects(200, 60);
            let _ = eseqlisp::ui::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
        }
    };
    let mut h = distro();
    h.eval(
        "(setopt eseq.seq-layout/transport-row false) (setopt eseq.seq-layout/titlebar-corner true)
         (setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)",
    );
    settle(&mut h);
    h.eval(
        "(eseq.views/add-view \"x\" \"X\" (list :rows 0.5 \"*sequencer*\" 0.5 \"*mixer*\"))
         (eseq.views/show-view \"x\")",
    );
    settle(&mut h);
    let before = tiles(&h);
    assert!(before.iter().any(|(name, _)| name == "*mixer*"), "{before:?}");

    let host = (h.editor.tile_root.content_leaf_ids().into_iter())
        .find(|id| h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name == "*mixer*")
        .unwrap();
    let header = h.editor.tile_root.header_of(host).expect("the mixer tile's header");
    let rect = h.editor.tile_rect(header).unwrap();
    let layout = h.editor.tile_root.find_leaf(header).unwrap().cached_layout.clone().expect("laid out");
    let icon = find(&layout, "header-close-icon").expect("the close button").rect;
    let (col, row) = (rect.col + icon.col + icon.width * 0.5, rect.row + icon.row + icon.height * 0.5);
    for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
        let event = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
        h.editor.handle_tiled_mouse_precise(event, col, row, 0);
        settle(&mut h);
    }

    let after = tiles(&h);
    let expected: Vec<(String, bool)> = (before.iter())
        .filter(|(name, _)| name != "*mixer*")
        .map(|(name, _)| (name.clone(), false))
        .collect();
    assert_eq!(after, expected, "the mixer tile alone is gone, and no tile draws a header as its content");
    let bands: Vec<&str> = (h.editor.tile_root.footers.iter())
        .map(|band| h.editor.buffers[band.leaf.buffer_idx].name.as_str())
        .collect();
    assert!(!bands.iter().any(|name| name.contains("*mixer*")), "{bands:?}");
}

/// With the views rail the patch editor is a tab of its own: its rail column
/// shows the editor's toolbar over the macros in place of the browser, Main keeps the sequencer, the
/// transport's panel toggles drive the tab's panels only while it shows, the
/// tab is not saved with the project, and leaving the editor takes it away.
#[test]
fn the_patch_editor_is_a_tab_with_the_macros_as_its_sidebar() {
    let tiles = |h: &Harness| -> Vec<String> {
        (h.editor.tile_root.content_leaf_ids().into_iter())
            .map(|id| h.editor.buffers[h.editor.tile_root.find_leaf(id).unwrap().buffer_idx].name.clone())
            .collect()
    };
    let has = |tiles: &[String], name: &str| tiles.iter().any(|tile| tile == name);
    // A view switch lands with the editor's side effects, not in the eval.
    let run = |h: &mut Harness, source: &str| {
        h.eval(source);
        for _ in 0..3 {
            h.drain();
            h.sync();
            h.show_all();
            h.editor.update_tile_rects(200, 60);
            let _ = eseqlisp::ui::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
        }
    };
    let mut h = distro();
    run(&mut h, "(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    run(&mut h, "(effect-buffer \"*instrument-patcher:test*\" (label \"canvas\"))");
    // The agent pane was open beside Main when the editor opened.
    run(&mut h, "(eseq.agent-pane/agent-pane-open)");
    assert!(has(&tiles(&h), "*agent-pane*"));
    run(&mut h, "(eseq.seq-layout/apply-instrument-patcher-layout \"*instrument-patcher:test*\")");

    assert_eq!(h.editor.current_view(), "patch");
    let patch = tiles(&h);
    for shown in ["*patch-macros*", "*instrument-patcher:test*", "*patch-mixer*", "*fx*"] {
        assert!(has(&patch, shown), "{shown} missing from the patch tab: {patch:?}");
    }
    // The agent pane opens beside the patch, as it does beside Main: from
    // the canvas, `/`, "agent pane", Enter.
    {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let canvas = (h.editor.tile_root.content_leaf_ids().into_iter())
            .find(|id| {
                h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name
                    == "*instrument-patcher:test*"
            })
            .expect("the canvas tile");
        h.editor.switch_active_tile(canvas);
        h.editor.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        assert!(h.editor.palette_is_open(), "`/` opens the palette from the canvas");
        for ch in "agent pane".chars() {
            h.editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        h.editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        run(&mut h, "nil");
    }
    let with_agent = tiles(&h);
    assert!(has(&with_agent, "*agent-pane*"), "{with_agent:?} view={}", h.editor.current_view());
    assert_eq!(h.editor.current_view(), "patch");
    // It stays through what the session does while you patch: the host
    // re-applying the layout, a panel toggled, a refresh.
    for step in [
        "(eseq.seq-layout/apply-instrument-patcher-layout \"*instrument-patcher:test*\")",
        "(eseq.seq-layout/refresh-current-layout)",
        "(eseq.seq-panels/seq-toggle-mixer-panel)",
        "(eseq.seq-panels/seq-toggle-mixer-panel)",
        "(eseq.seq-layout/refresh-current-layout)",
    ] {
        run(&mut h, step);
        let now = tiles(&h);
        assert!(has(&now, "*agent-pane*"), "after {step}: {now:?}");
        assert!(has(&now, "*patch-macros*") && has(&now, "*fx*"), "after {step}: {now:?}");
    }
    run(&mut h, "(eseq.agent-pane/agent-pane-close)");
    let closed = tiles(&h);
    assert!(!has(&closed, "*agent-pane*"), "{closed:?}");
    // No inspector tile beside the device panel: a selection shows at the
    // foot of the sidebar, and only while there is one.
    assert!(!has(&patch, "*patch-inspector*"), "{patch:?}");
    let sidebar_tree = |h: &Harness| {
        (h.editor.buffers.iter())
            .find(|buffer| buffer.name == "*patch-macros*")
            .and_then(|buffer| buffer.widget_tree.as_ref())
            .map(|tree| format!("{tree:?}"))
            .expect("the sidebar's widget tree")
    };
    assert!(!sidebar_tree(&h).contains("Host-visible scalar parameter"));
    run(
        &mut h,
        "(present-fixture \"editor\" (dict :selected-node-ids (list \"n1\") :selected-node-texts (list \"param mix @min 0 @max 1\")))",
    );
    assert!(sidebar_tree(&h).contains("Host-visible scalar parameter"));
    run(&mut h, "(present-fixture \"editor\" (dict :selected-node-ids (list) :selected-node-texts (list)))");
    assert!(!sidebar_tree(&h).contains("Host-visible scalar parameter"));
    // No toolbar row over the canvas: its controls head the sidebar.
    assert!(!has(&patch, "*patch-toolbar*"), "{patch:?}");
    // `/` opens the command palette from the canvas and from the sidebar.
    for buffer in ["*instrument-patcher:test*", "*patch-macros*"] {
        assert_eq!(
            h.editor.buffer_mode_keybinding(
                buffer,
                crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Char('/'),
                    crossterm::event::KeyModifiers::NONE,
                ),
            ),
            Some("eseq.sequencer-keys/open-command-palette"),
            "{buffer}"
        );
    }
    let sidebar = (h.editor.buffers.iter())
        .find(|buffer| buffer.name == "*patch-macros*")
        .and_then(|buffer| buffer.widget_tree.as_ref())
        .map(|tree| format!("{tree:?}"))
        .expect("the sidebar's widget tree");
    for control in ["Save", "Done"] {
        assert!(sidebar.contains(control), "the sidebar carries the toolbar's {control}");
    }
    assert!(!has(&patch, "*samples*"), "the macros replace the browser: {patch:?}");
    assert_eq!(
        patch.iter().filter(|tile| *tile == "*patch-macros*").count(),
        1,
        "one sidebar: {patch:?}"
    );
    let saved = eseqlisp::vm::format_lisp_value(&h.eval("(eseq.views/saved-state)"));
    assert!(!saved.contains("patch"), "the patch tab is the session's, not the project's: {saved}");

    // A panel toggle on the tab hides the tab's strip.
    run(&mut h, "(eseq.seq-panels/seq-toggle-mixer-panel)");
    assert!(!has(&tiles(&h), "*patch-mixer*"));
    run(&mut h, "(eseq.seq-panels/seq-toggle-mixer-panel)");
    assert!(has(&tiles(&h), "*patch-mixer*"));

    // With the sidebar hidden the toolbar row is back over the canvas (Save
    // and Done would be gone with the sidebar otherwise), and leaves again.
    run(&mut h, "(eseq.seq-layout/toggle-views-rail)");
    let hidden = tiles(&h);
    assert!(has(&hidden, "*patch-toolbar*") && !has(&hidden, "*patch-macros*"), "{hidden:?}");
    assert!(has(&hidden, "*patch-inspector*"), "the inspector is a tile again: {hidden:?}");
    run(&mut h, "(eseq.seq-layout/toggle-views-rail)");
    let shown = tiles(&h);
    assert!(!has(&shown, "*patch-toolbar*") && has(&shown, "*patch-macros*"), "{shown:?}");

    // Main still holds the sequencer and the browser, and its toggles are its own.
    run(&mut h, "(eseq.views/show-view \"main\")");
    let main = tiles(&h);
    assert!(has(&main, "*sequencer*") && has(&main, "*samples*"), "{main:?}");
    assert!(!has(&main, "*patch-macros*"), "{main:?}");
    assert!(matches!(h.eval("(eseq.seq-panels/seq-patcher-layout?)"), Value::Bool(false) | Value::Nil));

    // Leaving the editor closes the tab.
    run(&mut h, "(eseq.views/show-view \"patch\")");
    run(&mut h, "(eseq.seq-panels/seq-restore-instrument-patcher-layout)");
    assert_eq!(h.editor.current_view(), "main");
    assert!(matches!(h.eval("(eseq.views/view-listed? \"patch\")"), Value::Bool(false) | Value::Nil));
    let main = tiles(&h);
    assert!(has(&main, "*sequencer*") && has(&main, "*samples*"), "{main:?}");
    // Nothing of the tab is left for the project to save.
    let saved = eseqlisp::vm::format_lisp_value(&h.eval("(eseq.views/saved-state)"));
    assert!(!saved.contains("patch"), "the closed patch tab left something saved: {saved}");
}

/// "Show Generated DGenLisp" and "Show Generated C" open the open patch's
/// code in read-only panes on the patch tab, and close them when run again.
#[test]
fn the_patch_editors_generated_code_opens_in_read_only_panes() {
    let shown = |h: &Harness| -> Vec<String> {
        (h.editor.tile_root.content_leaf_ids().into_iter())
            .map(|id| h.editor.buffers[h.editor.tile_root.find_leaf(id).unwrap().buffer_idx].name.clone())
            .collect()
    };
    let run = |h: &mut Harness, source: &str| {
        h.eval(source);
        for _ in 0..3 {
            h.drain();
            h.sync();
            h.show_all();
            h.editor.update_tile_rects(200, 60);
            let _ = eseqlisp::ui::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
        }
    };
    let mut h = distro();
    run(&mut h, "(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    run(&mut h, "(host-command \"enter-new-instrument-editor\" (dict))");
    assert_eq!(h.editor.current_view(), "patch", "{:?}", shown(&h));

    run(&mut h, "(eseq.patch-toolbar/show-generated-c)");
    let tiles = shown(&h);
    assert!(tiles.iter().any(|name| name == "*generated-c*"), "{tiles:?}");
    let c = (h.editor.buffers.iter()).find(|buffer| buffer.name == "*generated-c*").expect("the C buffer");
    assert_eq!(c.mode, eseqlisp::BufferMode::C, "the C highlights as C");
    assert!(c.read_only);
    let text = c.lines.join("\n");
    assert!(text.contains("process"), "the compiler's C: {}", &text[..text.len().min(200)]);

    run(&mut h, "(eseq.patch-toolbar/show-generated-dgenlisp)");
    let tiles = shown(&h);
    let lisp = (tiles.iter()).find(|name| name.contains("emitted") || name.contains("source")).cloned();
    assert!(lisp.is_some(), "the DGenLisp pane: {tiles:?}");
    assert!(tiles.iter().any(|name| name == "*generated-c*"), "both are up: {tiles:?}");
    assert_eq!(h.editor.current_view(), "patch");

    // Run again: each closes.
    run(&mut h, "(eseq.patch-toolbar/show-generated-c)");
    assert!(!shown(&h).iter().any(|name| name == "*generated-c*"), "{:?}", shown(&h));
}
