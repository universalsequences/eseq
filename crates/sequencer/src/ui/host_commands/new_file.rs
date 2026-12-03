//! "New eseqlisp File" and "Save as Module…" (content/ui/new-file.lisp).
//!
//! A new file is a buffer with no path, shown as a source tab next to Seq.
//! It declares a module of its own (`untitled-N`), so what it defines and
//! overrides stays out of the factory namespace and can be switched off as
//! one. Saving asks for a folder and a name in the local packages
//! (`~/.eseq.d/packages/local/`), writes the module there under that name
//! and reopens it as the file; overrides the untitled module installed are
//! switched off and, if it had been evaluated, the saved module is evaluated
//! in its place.

use super::packages::{self, CreateTarget};
use crate::edit_sessions::escape_lisp_string;
use crate::*;

pub(super) const COMMANDS: &[&str] = &[
    "new-lisp-file",
    "save-as-module-open",
    "save-as-module-preview",
    "save-as-module",
];

/// The editor's save handler for a buffer with no file: opens the form.
pub(crate) const SAVE_HANDLER: &str = "eseq.new-file/save";
const UNTITLED: &str = "untitled-";

fn new_file_text(module: &str) -> String {
    format!(
        "(module {module})\n\n; C-x C-e evaluates the form at the cursor, C-x C-b the whole file.\n; C-x C-s saves it as a module in your local packages.\n;\n; To draw in place of an existing buffer, name it (a tile's name is in its\n; status line):\n;   (effect-buffer \"*mixer*\" (label \"hello\"))\n; Restore Buffer in the command palette, or closing this file, puts it back.\n\n"
    )
}

/// The dotted module name `folder` and `name` spell: `my/sketches` + `glow`
/// is `my.sketches.glow`.
fn module_input(folder: &str, name: &str) -> String {
    let name = name.trim();
    let name = name.strip_suffix(".lisp").unwrap_or(name);
    let folder: Vec<&str> = folder
        .split(['/', '.'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect();
    if folder.is_empty() { name.to_string() } else { format!("{}.{name}", folder.join(".")) }
}

/// The module and file `folder` + `name` name under `root`.
fn target(root: &Path, folder: &str, name: &str) -> Result<(String, PathBuf), String> {
    if name.trim().is_empty() {
        return Err("Type a module name".to_string());
    }
    match packages::create_target(root, &module_input(folder, name))? {
        CreateTarget::Module { name, path } => Ok((name, path)),
        CreateTarget::Directory(_) => Err("Type a module name, not a folder".to_string()),
    }
}

/// `source` declaring `module`: its `(module …)` renamed (with the untitled
/// module's own qualified names), or one added.
fn source_as_module(source: &str, module: &str) -> String {
    match sequencer::agent::forms::declared_module(source) {
        Some(old) => {
            let renamed = source.replacen(&format!("(module {old})"), &format!("(module {module})"), 1);
            if old.starts_with(UNTITLED) {
                renamed.replace(&format!("{old}/"), &format!("{module}/"))
            } else {
                renamed
            }
        }
        None => format!("(module {module})\n\n{source}"),
    }
}

/// The folders of the local packages, as the form's choices.
fn local_folders(root: &Path) -> Vec<String> {
    let mut folders: Vec<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .collect();
    folders.sort();
    folders
}

fn eval_form(editor: &mut Editor, form: &str) {
    if let Err(error) = editor.runtime_mut().eval_str(form) {
        editor.show_transient_message(format!("{form}: {error:?}"));
    }
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.mark_needs_redraw();
}

fn new_file(editor: &mut Editor) -> Result<String, String> {
    // Never a name this session has used: a closed file's module stays
    // switched off, and a new file must not inherit that.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    let name = std::iter::repeat_with(|| NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
        .map(|index| format!("{UNTITLED}{index}"))
        .find(|name| !editor.buffers.iter().any(|buffer| &buffer.name == name))
        .expect("an unused untitled name");
    editor.create_scratch_buffer(&name, &new_file_text(&name), BufferMode::ESeqLisp);
    packages::register_source_tab(editor, &name, &name)
}

/// An untitled file's tab is closing: what it replaced or took over goes
/// back (its module's overrides and buffer views are switched off).
pub(super) fn release_untitled(editor: &mut Editor, buffer_name: &str) {
    let Some(buffer) = editor.buffers.iter().find(|buffer| buffer.name == buffer_name) else { return };
    if buffer.path.is_some() || !buffer_name.starts_with(UNTITLED) {
        return;
    }
    if let Some(module) = sequencer::agent::forms::declared_module(&buffer.text()) {
        let _ = editor.runtime_mut().eval_str(&format!(
            "(__set-module-overrides-enabled \"{}\" false)",
            escape_lisp_string(&module)
        ));
    }
}

/// Write buffer `buffer_name` as module `folder` + `name` of the local
/// packages and reopen it as that file. Returns the module's name.
fn save_as_module(
    editor: &mut Editor,
    root: &Path,
    buffer_name: &str,
    folder: &str,
    name: &str,
) -> Result<String, String> {
    let (module, path) = target(root, folder, name)?;
    let source = editor
        .read_buffer_text(buffer_name)
        .ok_or_else(|| format!("{buffer_name} is no longer open"))?;
    if path.exists() {
        return Err(format!("{module} already exists"));
    }
    let untitled = sequencer::agent::forms::declared_module(&source)
        .filter(|old| old.starts_with(UNTITLED) && *old != module);
    let was_evaluated = untitled.as_ref().is_some_and(|old| {
        matches!(
            editor.runtime_mut().eval_str(&format!("(module-loaded? \"{}\")", escape_lisp_string(old))),
            Ok(Some(Value::Bool(true)))
        )
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Could not create '{}': {error}", parent.display()))?;
    }
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| format!("Could not create '{}': {error}", path.display()))?;
        file.write_all(source_as_module(&source, &module).as_bytes())
            .map_err(|error| format!("Could not write '{}': {error}", path.display()))?;
    }
    // The file holds the text now: the untitled buffer and what it installed go.
    if let Some(buffer) = editor.buffers.iter_mut().find(|buffer| buffer.name == buffer_name) {
        buffer.dirty = false;
    }
    release_untitled(editor, buffer_name);
    packages::close_source_tab(editor, buffer_name);
    sequencer::app_paths::invalidate_package_catalog_cache();
    let opened = packages::open_source_tab(editor, &path, &packages::source_tab_label(&path), false)?;
    if was_evaluated {
        editor.evaluate_buffer_named(&opened);
    }
    Ok(module)
}

pub(super) fn handle(
    name: &str,
    payload: Value,
    _app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let root = sequencer::app_paths::app_paths().local_modules_dir();
    let field = |key: &str| extract_string_from_payload(&payload, key).unwrap_or_default();
    match name {
        "new-lisp-file" => {
            if let Err(error) = new_file(editor) {
                editor.show_transient_message(error);
            }
            editor.refresh_runtime_side_effects();
            editor.mark_needs_redraw();
        }
        "save-as-module-open" => {
            let folders: String = local_folders(&root)
                .iter()
                .map(|folder| format!(" \"{}\"", escape_lisp_string(folder)))
                .collect();
            // A modal only receives pointer input through the active tile.
            super::file_menu::activate_dialog_tile(editor);
            eval_form(
                editor,
                &format!("(eseq.new-file/open \"{}\" (list{folders}))", escape_lisp_string(&field("buffer"))),
            );
        }
        "save-as-module-preview" => {
            let preview = match target(&root, &field("folder"), &field("name")) {
                Ok((module, path)) if path.exists() => format!("{module} already exists"),
                Ok((module, path)) => format!("{}    (module {module})", path.display()),
                Err(error) => error,
            };
            eval_form(editor, &format!("(eseq.new-file/set-preview \"{}\")", escape_lisp_string(&preview)));
        }
        "save-as-module" => {
            match save_as_module(editor, &root, &field("buffer"), &field("folder"), &field("name")) {
                Ok(module) => {
                    eval_form(editor, "(eseq.new-file/close)");
                    editor.show_transient_message(format!("Saved {module} to your local packages"));
                    packages::refresh_package_listings(editor, ctx);
                }
                Err(error) => {
                    eval_form(editor, &format!("(eseq.new-file/fail \"{}\")", escape_lisp_string(&error)));
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_and_a_name_spell_a_local_module() {
        let root = Path::new("/local");
        assert_eq!(
            target(root, "my/sketches", "glow.lisp"),
            Ok(("my.sketches.glow".to_string(), PathBuf::from("/local/my/sketches/glow.lisp")))
        );
        assert_eq!(target(root, "", "glow"), Ok(("my.glow".to_string(), PathBuf::from("/local/my/glow.lisp"))));
        assert_eq!(target(root, " alez.viz ", "faces").unwrap().0, "alez.viz.faces");
        assert!(target(root, "my", "  ").is_err());
        assert!(target(root, "my", "two words").is_err());
        assert!(target(root, "my", "sub/").is_err());
    }

    #[test]
    fn saving_renames_the_untitled_module_and_its_own_qualified_names() {
        let source = "(module untitled-2)\n\n(defmacro twice (x) `(+ ,x ,x))\n(def f () (untitled-2/twice 1))\n";
        assert_eq!(
            source_as_module(source, "my.glow"),
            "(module my.glow)\n\n(defmacro twice (x) `(+ ,x ,x))\n(def f () (my.glow/twice 1))\n"
        );
        // A header the user wrote is renamed alone; no header gets one.
        assert_eq!(source_as_module("(module mine)\n(mine/f)", "my.glow"), "(module my.glow)\n(mine/f)");
        assert_eq!(source_as_module("(def x 1)\n", "my.glow"), "(module my.glow)\n\n(def x 1)\n");
    }

    fn editor_with_step_tabs() -> Editor {
        let mut editor = Editor::new(Runtime::new(), eseqlisp::EditorConfig::default());
        let ui_dir = sequencer::app_paths::app_paths().ui_dir();
        for file in ["seq-core-state.lisp", "seq-step-tabs.lisp"] {
            let source = std::fs::read_to_string(ui_dir.join(file)).expect(file);
            editor.runtime_mut().eval_str(&source).unwrap_or_else(|error| panic!("load {file}: {error:?}"));
        }
        // The layout hub is an event-time dependency of tab selection.
        editor
            .runtime_mut()
            .register_native("eseq.seq-layout/refresh-current-layout", |_args, _ctx| Ok(Value::Nil));
        editor
    }

    fn shown(editor: &mut Editor) -> Option<Value> {
        editor.runtime_mut().eval_str("(t.factory/seam)").unwrap()
    }

    /// The whole route: an untitled file overrides a factory function live,
    /// and saving it leaves the override standing under the saved module.
    #[test]
    fn an_untitled_file_is_evaluated_then_saved_as_a_local_module() {
        let root = std::env::temp_dir().join(format!("eseq-new-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("t")).unwrap();
        std::fs::write(
            root.join("t/factory.lisp"),
            "(module t.factory)\n(export seam)\n(def seam () \"factory\")\n",
        )
        .unwrap();
        let mut editor = editor_with_step_tabs();
        editor
            .runtime_mut()
            .set_scoped_module_load_path(vec![eseqlisp::ModuleLoadRoot { path: root.clone(), module_prefix: None }]);
        editor.runtime_mut().eval_str("(import t.factory)").unwrap();

        let buffer = new_file(&mut editor).unwrap();
        let opened = editor.buffers.iter().find(|candidate| candidate.name == buffer).unwrap();
        assert!(opened.path.is_none() && !opened.read_only);
        assert_eq!(opened.mode, BufferMode::ESeqLisp, "an ordinary source buffer: vim keys, completion");
        assert!(opened.text().starts_with(&format!("(module {buffer})\n")));
        assert_ne!(new_file(&mut editor).unwrap(), buffer, "a second file takes another name");

        let source = format!("(module {buffer})\n(import t.factory)\n(export word)\n(def word () \"mine\")\n(override t.factory/seam () ({buffer}/word))\n");
        editor.replace_buffer_text_undoable(&buffer, &source);
        assert!(editor.evaluate_buffer_named(&buffer));
        assert_eq!(shown(&mut editor), Some(Value::String("mine".into())));

        assert!(save_as_module(&mut editor, &root, &buffer, "t", "factory").is_err(), "a taken name is refused");
        assert_eq!(save_as_module(&mut editor, &root, &buffer, "my/sketches", "glow"), Ok("my.sketches.glow".to_string()));
        let path = root.join("my/sketches/glow.lisp");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            source.replace(&buffer, "my.sketches.glow")
        );
        assert!(!editor.buffers.iter().any(|candidate| candidate.name == buffer), "the untitled buffer is gone");
        let saved = editor.buffers.iter().find(|candidate| candidate.path.as_ref() == Some(&path)).expect("the file is open");
        assert!(!saved.read_only && !saved.dirty);

        // The saved module stands in for the untitled one.
        assert_eq!(shown(&mut editor), Some(Value::String("mine".into())));
        let modules = editor.runtime().override_modules();
        assert_eq!(modules.get(&buffer), Some(&false), "{modules:?}");
        assert_eq!(modules.get("my.sketches.glow"), Some(&true), "{modules:?}");
        std::fs::remove_dir_all(root).unwrap();
    }
}
