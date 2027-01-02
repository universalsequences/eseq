//! What an agent is trying in the running app (its `try` tool): forms
//! evaluated as module `user.try`, which stay until the user keeps them
//! (into init.lisp) or reverts them. Overrides belong to the module that
//! wrote them, so reverting removes exactly `user.try`'s.
//!
//! An outside client (one on the live endpoint) tries in a module of its
//! own, `user.try.<client>`, so each agent's forms are kept or reverted
//! apart. Throughout, `client` is that client's key, or None for the pane's
//! own agent.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use eseqlisp::Editor;
use sequencer::agent::forms::{self, TopForm};
use sequencer::agent::harness::LiveAction;

use crate::host_commands::packages::{edit_user_init, user_init_path, write_text_atomically};

pub(super) const MODULE: &str = "user.try";
const IMPORT: &str = "import";

/// What one agent is trying.
#[derive(Default)]
struct Trying {
    client: Option<String>,
    /// The tried forms, the module's source after its `(module …)` line.
    source: String,
    /// The labels of the tried forms open in a tile beside the pane.
    viewed: Vec<String>,
}

thread_local! {
    /// What each agent is trying, in the order they first tried something.
    static TRYING: RefCell<Vec<Trying>> = const { RefCell::new(Vec::new()) };
}

/// Read or change what `client` is trying.
fn with_trying<R>(client: Option<&str>, run: impl FnOnce(&mut Trying) -> R) -> R {
    TRYING.with(|trying| {
        let mut trying = trying.borrow_mut();
        let at = match trying.iter().position(|held| held.client.as_deref() == client) {
            Some(at) => at,
            None => {
                trying.push(Trying { client: client.map(str::to_string), ..Trying::default() });
                trying.len() - 1
            }
        };
        run(&mut trying[at])
    })
}

fn viewed(client: Option<&str>) -> Vec<String> {
    with_trying(client, |trying| trying.viewed.clone())
}

fn set_viewed(client: Option<&str>, labels: Vec<String>) {
    with_trying(client, |trying| trying.viewed = labels);
}

pub(super) fn tried(client: Option<&str>) -> String {
    with_trying(client, |trying| trying.source.clone())
}

fn set_tried(client: Option<&str>, source: String) {
    with_trying(client, |trying| trying.source = source);
}

/// Everything being tried, by every agent, as one source.
pub(super) fn all_tried() -> String {
    TRYING.with(|trying| trying.borrow().iter().map(|held| held.source.as_str()).collect::<Vec<_>>().join("\n"))
}

/// The outside clients that are trying something, in the order they began.
pub(super) fn outside_clients() -> Vec<String> {
    TRYING.with(|trying| {
        trying.borrow().iter().filter(|held| !held.source.trim().is_empty()).filter_map(|held| held.client.clone()).collect()
    })
}

/// The module `client`'s tried forms are evaluated as.
pub(super) fn module_of(client: Option<&str>) -> String {
    match client {
        Some(client) => format!("{MODULE}.{client}"),
        None => MODULE.to_string(),
    }
}

/// The file `client`'s module is evaluated from, so its errors name a place.
fn try_file(client: Option<&str>) -> PathBuf {
    let name = match client {
        Some(client) => format!("try-{client}.lisp"),
        None => "try.lisp".to_string(),
    };
    sequencer::app_paths::app_paths().user_data_root().join("agent").join(name)
}

fn module_source(client: Option<&str>, body: &str) -> String {
    let module = module_of(client);
    if body.trim().is_empty() {
        format!("(module {module})\n")
    } else {
        format!("(module {module})\n\n{}\n", body.trim_end())
    }
}

/// `source` with each form of `code` defined into it as `define_form` does
/// (a definition replaces the one of the same name), skipping a form
/// `source` already holds word for word, such as a repeated `(import …)`.
fn merged(module: &str, source: &str, code: &str) -> Result<String, String> {
    let new = forms::top_level_forms(code).map_err(|error| format!("the code, line {error}"))?;
    if new.is_empty() {
        return Err("the code holds no form".to_string());
    }
    let mut out = source.to_string();
    for form in &new {
        let text = &code[form.start_byte..form.end_byte];
        if form.head == "module" {
            return Err(format!("leave out `{text}`: these forms run as module {module}"));
        }
        let held = forms::top_level_forms(&out).unwrap_or_default();
        if held.iter().any(|old| &out[old.start_byte..old.end_byte] == text) {
            continue;
        }
        out = forms::define_form(&out, text)?.0;
    }
    Ok(out)
}

fn settle(editor: &mut Editor) {
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.mark_needs_redraw();
}

/// What a form shows as in a list: `override eseq.mixer/strip-buttons`.
fn label(form: &TopForm) -> String {
    match &form.name {
        Some(name) => format!("{} {name}", form.head),
        None => form.head.clone(),
    }
}

/// Each form of `source` but its imports, with its label: a repeated one
/// (two `bind-key`s) numbered from its second on, so each row is its own.
fn labeled_forms(source: &str) -> Vec<(String, TopForm)> {
    let mut seen: Vec<String> = Vec::new();
    let forms = forms::top_level_forms(source).unwrap_or_default();
    forms
        .into_iter()
        .filter(|form| form.head != IMPORT)
        .map(|form| {
            let base = label(&form);
            let repeats = seen.iter().filter(|label| **label == base).count();
            seen.push(base.clone());
            let label = if repeats == 0 { base } else { format!("{base} #{}", repeats + 1) };
            (label, form)
        })
        .collect()
}

/// Each form of `source` but its imports, as its label and its text.
fn forms_of(source: &str) -> Vec<(String, String)> {
    labeled_forms(source)
        .into_iter()
        .map(|(label, form)| (label, source[form.start_byte..form.end_byte].to_string()))
        .collect()
}

/// One label per form of `source` but its imports.
fn labels_of(source: &str) -> Vec<String> {
    labeled_forms(source).into_iter().map(|(label, _)| label).collect()
}

/// What `client` is trying, for the pane: each form's label (imports left
/// out) and whether its code is open beside the pane.
pub(super) fn shown_forms(client: Option<&str>) -> Vec<(String, bool)> {
    let viewed = viewed(client);
    labels_of(&tried(client)).into_iter().map(|label| {
        let open = viewed.contains(&label);
        (label, open)
    }).collect()
}

/// The buffer a form `client` tried shows its code in.
fn view_buffer(client: Option<&str>, label: &str) -> String {
    match client {
        Some(client) => format!("*try {client}: {label}*"),
        None => format!("*try: {label}*"),
    }
}

/// Open the code of the form `label` that `client` tried in a tile beside
/// the pane, or close it when it is open.
pub(super) fn toggle_view(editor: &mut Editor, client: Option<&str>, label: &str) -> Result<(), String> {
    let name = view_buffer(client, label);
    let mut viewed = viewed(client);
    if editor.buffer_named_is_showing(&name) {
        close_view(editor, &name);
        viewed.retain(|open| open != label);
    } else {
        let forms = forms_of(&tried(client));
        let (_, source) = forms
            .iter()
            .find(|(form, _)| form == label)
            .ok_or_else(|| format!("`{label}` is no longer being tried"))?;
        editor.upsert_read_only_lisp_buffer(&name, source);
        if !editor.show_buffer_beside(super::PANE_BUFFER, &name) {
            return Err("Open the agent pane to see the code.".to_string());
        }
        if !viewed.iter().any(|open| open == label) {
            viewed.push(label.to_string());
        }
    }
    set_viewed(client, viewed);
    Ok(())
}

/// Close a view's tile and drop its buffer.
fn close_view(editor: &mut Editor, name: &str) {
    editor.close_tile_showing_buffer_named(name);
    editor.remove_buffer_by_name(name);
}

/// Forget the views whose tile was closed some other way (a drag, `C-x 0`),
/// so their rows show closed. Whether any was; cheap enough for every frame.
pub(super) fn forget_closed_views(editor: &Editor) -> bool {
    TRYING.with(|trying| {
        let mut forgot = false;
        for held in trying.borrow_mut().iter_mut() {
            let before = held.viewed.len();
            let client = held.client.as_deref();
            held.viewed.retain(|label| editor.buffer_named_is_showing(&view_buffer(client, label)));
            forgot |= held.viewed.len() != before;
        }
        forgot
    })
}

/// Bring `client`'s open views in line with what it tries: refill each with
/// its form's current code and close those whose form is gone.
fn sync_views(editor: &mut Editor, client: Option<&str>) {
    forget_closed_views(editor);
    let before = viewed(client);
    if before.is_empty() {
        return;
    }
    let forms = forms_of(&tried(client));
    let mut kept = Vec::new();
    for label in before {
        let name = view_buffer(client, &label);
        match forms.iter().find(|(form, _)| *form == label) {
            Some((_, source)) => {
                if editor.read_buffer_text(&name).as_deref() != Some(source.as_str()) {
                    editor.upsert_read_only_lisp_buffer(&name, source);
                }
                kept.push(label);
            }
            None => close_view(editor, &name),
        }
    }
    set_viewed(client, kept);
}

/// Run one of the live tool calls of `client`.
pub(super) fn serve(editor: &mut Editor, client: Option<&str>, action: &LiveAction) -> Result<String, String> {
    match action {
        LiveAction::Try(code) => try_forms(editor, client, &try_file(client), code),
        LiveAction::Keep => keep(editor, client, &try_file(client), &user_init_path()),
        LiveAction::Look { .. } | LiveAction::WhatDraws { .. } => {
            if cfg!(target_os = "macos") {
                Err("There is no window to look at here.".to_string())
            } else {
                Err("eseq cannot take an image of its window on this system yet: that is macOS only.".to_string())
            }
        }
        LiveAction::ReadBuffer { buffer, from, to } => super::context::read_buffer(editor, buffer, *from, *to),
        LiveAction::ViewState { buffer } => super::context::view_state(editor, buffer),
        LiveAction::EditDsp { .. } => Err("edit_dsp is served by the pane".to_string()),
        LiveAction::ReadPatch { buffer } => super::dsp_edit::read_patch(editor, buffer.as_deref()),
        LiveAction::EditPatch { .. } => Err("edit_patch is served by the pane".to_string()),
        LiveAction::ReadUi | LiveAction::EditUi { .. } => {
            Err("UI authoring tools are served by the app".to_string())
        }
        LiveAction::Project(_) => Err("project tools are served by the app".to_string()),
        LiveAction::LispTools => super::lisp_tools::specs(editor),
        LiveAction::LispTool { name, input } => super::lisp_tools::call(editor, name, input),
        LiveAction::DgenValues { buffer, names, track, inputs } => {
            super::context::dgen_values_live(editor, buffer, names, *track, inputs)
        }
    }
}

/// Evaluate `code` in the running app for `client`, from `file`, with what
/// it tried before; a failure leaves the app as it was and returns the errors.
pub(super) fn try_forms(editor: &mut Editor, client: Option<&str>, file: &Path, code: &str) -> Result<String, String> {
    let next = merged(&module_of(client), &tried(client), code)?;
    let source = module_source(client, &next);
    write_text_atomically(file, &source)?;
    let report = editor.runtime_mut().eval_source_transactional(Some(file.to_path_buf()), &source, Vec::new());
    if !report.success {
        write_text_atomically(file, &module_source(client, &tried(client)))?;
        return Err(format!("Nothing changed; the forms failed:\n{}", report.diagnostics.join("\n")));
    }
    set_tried(client, next);
    sync_views(editor, client);
    settle(editor);
    Ok(format!(
        "The app now shows: {}. The user can Keep it (into init.lisp) or Revert it from the pane; \
         tell them what to look at.",
        labels_of(&tried(client)).join(", ")
    ))
}

/// Take the overrides of `client`'s module off and forget its tried forms.
fn clear(editor: &mut Editor, client: Option<&str>, file: &Path) -> Vec<String> {
    let targets = editor.runtime_mut().remove_module_overrides(&module_of(client));
    set_tried(client, String::new());
    sync_views(editor, client);
    let _ = write_text_atomically(file, &module_source(client, ""));
    settle(editor);
    targets
}

fn nothing_tried() -> Result<String, String> {
    Err("Nothing is being tried.".to_string())
}

/// Undo what `client` is trying. Overrides go; anything else the forms did
/// (a key binding, a theme change) stays until the app restarts.
pub(super) fn revert(editor: &mut Editor, client: Option<&str>, file: &Path) -> Result<String, String> {
    let source = tried(client);
    if source.trim().is_empty() {
        return nothing_tried();
    }
    let others: Vec<String> = forms::top_level_forms(&source)
        .unwrap_or_default()
        .iter()
        .filter(|form| form.head != IMPORT && !forms::is_defining(&form.head))
        .map(label)
        .collect();
    let targets = clear(editor, client, file);
    let mut message = if targets.is_empty() {
        "Reverted what was tried.".to_string()
    } else {
        format!("Reverted: {} back to stock.", targets.join(", "))
    };
    if !others.is_empty() {
        message.push_str(&format!(" ({} stays until the app restarts.)", others.join(", ")));
    }
    Ok(message)
}

/// `source` with each `defcustom` the user tweaked in the pane declared
/// with the value they left it at, so what is kept is what they saw.
fn with_tweaked_defaults(editor: &mut Editor, client: Option<&str>, source: &str) -> Result<String, String> {
    let prefix = format!("{}/", module_of(client));
    let tweaked: Vec<(String, String)> = crate::host_commands::customize::changed_knobs(editor, &prefix)?
        .into_iter()
        .filter_map(|(name, literal)| Some((name.strip_prefix(&prefix)?.to_string(), literal)))
        .collect();
    let mut out = source.to_string();
    for (name, literal) in tweaked {
        let held = forms::top_level_forms(&out).unwrap_or_default();
        let Some(form) = held.iter().find(|form| form.head == "defcustom" && form.name.as_deref() == Some(&name)) else {
            continue;
        };
        if let Some(text) = forms::with_item_replaced(&out[form.start_byte..form.end_byte], 2, &literal) {
            out = forms::define_form(&out, &text)?.0;
        }
    }
    Ok(out)
}

/// Add the forms `client` tried to the user init at `init` and reload it,
/// then drop its module: the init's overrides take over.
pub(super) fn keep(editor: &mut Editor, client: Option<&str>, file: &Path, init: &Path) -> Result<String, String> {
    let source = tried(client);
    if source.trim().is_empty() {
        return nothing_tried();
    }
    let source = with_tweaked_defaults(editor, client, &source)?;
    edit_user_init(editor, init, |before| {
        merged(&module_of(client), if before.trim().is_empty() { "(module user.init)\n" } else { before }, &source)
    })?;
    clear(editor, client, file);
    Ok(format!("Kept in init.lisp: {}.", labels_of(&source).join(", ")))
}

/// The pane's Keep and Revert, of what `client` tried.
pub(super) fn keep_in_init(editor: &mut Editor, client: Option<&str>) -> Result<String, String> {
    keep(editor, client, &try_file(client), &user_init_path())
}

pub(super) fn revert_tried(editor: &mut Editor, client: Option<&str>) -> Result<String, String> {
    revert(editor, client, &try_file(client))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eseqlisp::{EditorConfig, Runtime};

    fn greeting(editor: &mut Editor) -> String {
        let value = editor.runtime_mut().eval_str("(demo.panel/greet)").unwrap().unwrap();
        editor.runtime().format_value(&value)
    }

    #[test]
    fn an_outside_client_tries_in_its_own_module_kept_and_reverted_apart() {
        let dir = tempfile::tempdir().unwrap();
        let (pane, codex, init) = (dir.path().join("try.lisp"), dir.path().join("try-codex.lisp"), dir.path().join("init.lisp"));
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        let panel = "(module demo.panel)\n(export greet part)\n(def greet () \"hi\")\n(def part () \"bass\")\n";
        let report = editor.runtime_mut().eval_source_transactional(Some(dir.path().join("panel.lisp")), panel, Vec::new());
        assert!(report.success, "{:?}", report.diagnostics);
        let part = |editor: &mut Editor| {
            let value = editor.runtime_mut().eval_str("(demo.panel/part)").unwrap().unwrap();
            editor.runtime().format_value(&value)
        };

        try_forms(&mut editor, None, &pane, "(override demo.panel/greet () \"yo\")").unwrap();
        try_forms(&mut editor, Some("codex"), &codex, "(override demo.panel/part () \"lead\")").unwrap();
        assert_eq!((greeting(&mut editor), part(&mut editor)), ("\"yo\"".to_string(), "\"lead\"".to_string()));
        assert!(std::fs::read_to_string(&codex).unwrap().starts_with("(module user.try.codex)\n"));
        assert!(std::fs::read_to_string(&pane).unwrap().starts_with("(module user.try)\n"));
        assert_eq!(shown_forms(None), [("override demo.panel/greet".to_string(), false)]);
        assert_eq!(shown_forms(Some("codex")), [("override demo.panel/part".to_string(), false)]);
        assert_eq!(outside_clients(), ["codex"]);
        assert!(all_tried().contains("greet") && all_tried().contains("part"));
        let refused = try_forms(&mut editor, Some("codex"), &codex, "(module mine)").unwrap_err();
        assert!(refused.contains("user.try.codex"), "{refused}");

        // Each opens its own code beside the pane.
        assert_eq!(view_buffer(Some("codex"), "override demo.panel/part"), "*try codex: override demo.panel/part*");
        assert!(toggle_view(&mut editor, Some("codex"), "override demo.panel/greet").is_err(), "that form is the pane's");

        // Reverting the pane's agent leaves the client's override on.
        revert(&mut editor, None, &pane).unwrap();
        assert_eq!((greeting(&mut editor), part(&mut editor)), ("\"hi\"".to_string(), "\"lead\"".to_string()));
        assert_eq!(outside_clients(), ["codex"]);

        // Keeping the client's forms leaves the pane's agent's being tried.
        try_forms(&mut editor, None, &pane, "(override demo.panel/greet () \"yo\")").unwrap();
        let kept = keep(&mut editor, Some("codex"), &codex, &init).unwrap();
        assert_eq!(kept, "Kept in init.lisp: override demo.panel/part.");
        assert_eq!(std::fs::read_to_string(&init).unwrap(), "(module user.init)\n\n(override demo.panel/part () \"lead\")\n");
        assert_eq!((greeting(&mut editor), part(&mut editor)), ("\"yo\"".to_string(), "\"lead\"".to_string()));
        assert!(outside_clients().is_empty());
        assert_eq!(shown_forms(None).len(), 1);
        assert!(revert(&mut editor, Some("codex"), &codex).is_err(), "nothing of the client's is left to revert");
    }

    #[test]
    fn a_tried_override_shows_until_reverted_or_kept_in_init() {
        let dir = std::env::temp_dir().join(format!("eseq-tried-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("try.lisp");
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        let panel = "(module demo.panel)\n(export greet)\n(def greet () \"hi\")\n";
        let report = editor.runtime_mut().eval_source_transactional(Some(dir.join("panel.lisp")), panel, Vec::new());
        assert!(report.success, "{:?}", report.diagnostics);
        assert_eq!(greeting(&mut editor), "\"hi\"");

        // A failed try changes nothing.
        assert!(try_forms(&mut editor, None, &file, "(override demo.panel/greet () (undefined-thing))\n(def").is_err());
        assert!(tried(None).is_empty());

        try_forms(&mut editor, None, &file, "(override demo.panel/greet () \"yo\")").unwrap();
        assert_eq!(greeting(&mut editor), "\"yo\"");
        // A second try replaces the override rather than stacking.
        let shown = try_forms(&mut editor, None, &file, "(override demo.panel/greet :around (original) (str (original) \"!\"))").unwrap();
        assert!(shown.contains("override demo.panel/greet"), "{shown}");
        assert_eq!(greeting(&mut editor), "\"hi!\"");

        let reverted = revert(&mut editor, None, &file).unwrap();
        assert_eq!(reverted, "Reverted: demo.panel/greet back to stock.");
        assert_eq!(greeting(&mut editor), "\"hi\"");
        assert!(revert(&mut editor, None, &file).is_err(), "nothing left to revert");

        // Kept: the override joins what init already holds.
        let init = dir.join("init.lisp");
        std::fs::write(&init, "(module user.init)\n\n(def x 0)\n").unwrap();
        try_forms(&mut editor, None, &file, "(override demo.panel/greet () \"kept\")").unwrap();
        let kept = keep(&mut editor, None, &file, &init).unwrap();
        assert_eq!(kept, "Kept in init.lisp: override demo.panel/greet.");
        assert_eq!(greeting(&mut editor), "\"kept\"");
        assert!(tried(None).is_empty());
        let saved = std::fs::read_to_string(&init).unwrap();
        assert_eq!(saved, "(module user.init)\n\n(def x 0)\n\n(override demo.panel/greet () \"kept\")\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tried_knob_is_kept_at_the_value_the_user_left_it() {
        let dir = std::env::temp_dir().join(format!("eseq-tried-knob-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, init) = (dir.join("try.lisp"), dir.join("init.lisp"));
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        try_forms(&mut editor, None, &file, "(defcustom grain 0.5 :type :number :doc \"Grain.\" :min 0 :max 1)\n(defcustom tint 0.2 :type :number :doc \"Tint.\")").unwrap();
        editor.runtime_mut().eval_str("(setopt-by-name \"user.try/grain\" 0.8)").unwrap();
        editor.runtime_mut().run_reactive_cycle();

        keep(&mut editor, None, &file, &init).unwrap();
        let saved = std::fs::read_to_string(&init).unwrap();
        assert!(saved.contains("(defcustom grain 0.8 :type :number :doc \"Grain.\" :min 0 :max 1)"), "{saved}");
        assert!(saved.contains("(defcustom tint 0.2 :type"), "an untouched knob keeps its default: {saved}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tried_form_opens_beside_the_pane_and_follows_later_tries() {
        let dir = std::env::temp_dir().join(format!("eseq-tried-view-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("try.lisp");
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.open_scratch_buffer(super::super::PANE_BUFFER, "");
        try_forms(&mut editor, None, &file, "(def shade 1)").unwrap();
        let name = view_buffer(None, "def shade");

        toggle_view(&mut editor, None, "def shade").unwrap();
        assert!(editor.buffer_named_is_showing(&name));
        assert_eq!(shown_forms(None), [("def shade".to_string(), true)]);
        // A later try of the same name refills the open view.
        try_forms(&mut editor, None, &file, "(def shade 2)").unwrap();
        assert_eq!(editor.read_buffer_text(&name).as_deref(), Some("(def shade 2)"));

        // Clicking again closes it; a tile closed another way is forgotten.
        toggle_view(&mut editor, None, "def shade").unwrap();
        assert!(!editor.buffer_named_is_showing(&name));
        assert_eq!(shown_forms(None), [("def shade".to_string(), false)]);
        toggle_view(&mut editor, None, "def shade").unwrap();
        editor.close_tile_showing_buffer_named(&name);
        assert!(forget_closed_views(&editor));
        assert_eq!(shown_forms(None), [("def shade".to_string(), false)]);

        // Revert closes what is open.
        toggle_view(&mut editor, None, "def shade").unwrap();
        revert(&mut editor, None, &file).unwrap();
        assert!(!editor.buffer_named_is_showing(&name));
        assert!(toggle_view(&mut editor, None, "def shade").is_err(), "nothing tried to show");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tried_forms_replace_by_name_and_skip_repeats() {
        let first = merged(MODULE, "", "(import eseq.mixer)\n(override eseq.mixer/a () 1)").unwrap();
        let second = merged(MODULE, &first, "(import eseq.mixer)\n(override eseq.mixer/a () 2)\n(bind-key \"C-c m\" \"x\")").unwrap();
        assert_eq!(second, "(import eseq.mixer)\n\n(override eseq.mixer/a () 2)\n\n(bind-key \"C-c m\" \"x\")\n");
        assert_eq!(labels_of(&second), ["override eseq.mixer/a", "bind-key"]);
        let keys = merged(MODULE, "", "(bind-key \"C-c a\" \"x\")\n(bind-key \"C-c b\" \"y\")").unwrap();
        assert_eq!(labels_of(&keys), ["bind-key", "bind-key #2"], "each repeat is its own row");
        assert_eq!(forms_of(&keys)[1].1, "(bind-key \"C-c b\" \"y\")");
        assert_eq!(forms_of(&second)[0].1, "(override eseq.mixer/a () 2)", "a form shows as written");
        assert!(merged(MODULE, "", "(module x)").is_err(), "the module is user.try's");
        assert!(merged(MODULE, "", "(def").is_err());
    }
}
