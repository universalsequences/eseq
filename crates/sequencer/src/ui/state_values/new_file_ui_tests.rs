//! The "Save as Module" form (content/ui/new-file.lisp), which an untitled
//! eseqlisp file's save opens.

use super::*;
use eseqlisp::layout::LayoutNode;

fn collect<'a>(node: &'a LayoutNode, out: &mut Vec<&'a LayoutNode>) {
    out.push(node);
    for child in &node.children {
        collect(child, out);
    }
}

fn eval(editor: &mut eseqlisp::Editor, form: &str) -> Value {
    editor
        .runtime_mut()
        .eval_str(form)
        .unwrap_or_else(|error| panic!("{form}: {error:?}"))
        .unwrap_or(Value::Nil)
}

fn dialog_layout(editor: &mut eseqlisp::Editor) -> std::sync::Arc<LayoutNode> {
    // The form is mounted by eseq.file-dialogs in the step-panel buffers.
    let sequencer_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*sequencer*")
        .expect("sequencer buffer")
        .id;
    editor.set_active_buffer(sequencer_id);
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    if let Some(status) = editor.runtime_mut().take_status_message() {
        panic!("status after refresh: {status}");
    }
    editor.set_layout_viewport(160, 60);
    let layout = editor.widget_layout().expect("sequencer layout");
    assert_finite_layout_tree(&layout);
    layout
}

fn keyed<'a>(nodes: &[&'a LayoutNode], key: &str) -> Vec<&'a LayoutNode> {
    nodes
        .iter()
        .copied()
        .filter(|node| matches!(node.props.get("key"), Some(Value::String(found)) if found.ends_with(key)))
        .collect()
}

#[test]
fn the_save_as_module_form_offers_the_local_folders_and_shows_the_hosts_preview() {
    let mut editor = full_grid_editor_for_scroll_tests();
    // Saving a buffer with no file asks the host for this form.
    editor.set_pathless_save_handler(Some(crate::host_commands::new_file::SAVE_HANDLER.to_string()));
    let id = editor.create_scratch_buffer("untitled-1", "(module untitled-1)\n", eseqlisp::BufferMode::ESeqLisp);
    editor.set_active_buffer(id);
    eval(&mut editor, "(save-buffer)");
    editor.refresh_runtime_side_effects();
    let asked = editor.drain_host_commands();
    assert!(
        asked.iter().any(|command| matches!(command,
            eseqlisp::HostCommand::Custom { name, .. } if name == "save-as-module-open")),
        "save asks where the module goes: {asked:?}"
    );
    eval(&mut editor, "(eseq.new-file/open \"untitled-1\" (list \"aqua\" \"my\"))");
    eval(&mut editor, "(eseq.new-file/set-preview \"/local/my/glow.lisp    (module my.glow)\")");
    eval(&mut editor, "(eseq.new-file/fail \"my.glow already exists\")");
    let layout = dialog_layout(&mut editor);
    let mut nodes = Vec::new();
    collect(&layout, &mut nodes);

    for input in ["folder", "name"] {
        let found: Vec<_> = keyed(&nodes, input).into_iter().filter(|node| node.widget_type == "text-input").collect();
        assert_eq!(found.len(), 1, "one {input} input");
        assert!(found[0].rect.width > 10.0 && found[0].rect.height > 0.0, "{input}: {:?}", found[0].rect);
    }
    assert_eq!(keyed(&nodes, "folder-aqua").len(), 1);
    assert_eq!(keyed(&nodes, "folder-my").len(), 1, "the chosen folder is a chip too");
    let texts: Vec<String> = nodes
        .iter()
        .filter(|node| node.widget_type == "label")
        .filter_map(|node| match node.props.get("text") {
            Some(Value::String(text)) => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|text| text.contains("(module my.glow)")), "{texts:?}");
    assert!(texts.iter().any(|text| text == "my.glow already exists"), "{texts:?}");

    eval(&mut editor, "(eseq.new-file/close)");
    eval(&mut editor, "(def new-file-form eseq.new-file/save-form)");
    assert_eq!(eval(&mut editor, "new-file-form.open"), Value::Bool(false));
}

fn mixer_labels(editor: &mut eseqlisp::Editor) -> Vec<String> {
    let id = editor.buffers.iter().find(|buffer| buffer.name == "*mixer*").expect("mixer buffer").id;
    editor.set_active_buffer(id);
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.set_layout_viewport(160, 40);
    let layout = editor.widget_layout().expect("mixer layout");
    let mut nodes = Vec::new();
    collect(&layout, &mut nodes);
    nodes
        .iter()
        .filter(|node| node.widget_type == "label")
        .filter_map(|node| match node.props.get("text") {
            Some(Value::String(text)) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// An experiment's plain `effect-buffer` on a factory buffer's name draws in
/// its place, through the factory view's own updates, until the buffer is
/// restored.
#[test]
fn an_effect_buffer_on_the_mixers_name_replaces_the_mixer_until_restored() {
    let mut editor = full_grid_editor_for_scroll_tests();
    let factory = mixer_labels(&mut editor);
    assert!(factory.iter().any(|text| text == "Drop sounds here"), "the factory mixer: {factory:?}");

    eval(
        &mut editor,
        "(module untitled-1)\n(effect-buffer \"*mixer*\" (v-stack (label \"my visuals\")))",
    );
    assert_eq!(mixer_labels(&mut editor), vec!["my visuals".to_string()]);
    // Something the factory mixer reads changes: it must not draw over the experiment.
    eval(&mut editor, "(setopt eseq.mixer/track-strip-width 9)");
    assert_eq!(mixer_labels(&mut editor), vec!["my visuals".to_string()]);
    assert_eq!(
        eval(&mut editor, "(get (nth (eseq.application-menus/replaced-buffer-choices) 0) :label)"),
        Value::String("*mixer*   (replaced by untitled-1)".into()),
        "the palette names the buffer it would restore"
    );
    // Switching the experiment's module off (Customize, closing the file)
    // hands the buffer back without dropping the claim.
    eval(&mut editor, "(disable-module-overrides untitled-1)");
    assert!(mixer_labels(&mut editor).iter().any(|text| text == "Drop sounds here"));
    eval(&mut editor, "(enable-module-overrides untitled-1)");
    assert_eq!(mixer_labels(&mut editor), vec!["my visuals".to_string()]);
    // A key can flip one buffer between the two; it stays restorable.
    assert_eq!(eval(&mut editor, "(toggle-buffer \"*mixer*\")"), Value::Bool(false));
    assert!(mixer_labels(&mut editor).iter().any(|text| text == "Drop sounds here"));
    assert_eq!(eval(&mut editor, "(len (replaced-buffers))"), Value::Number(1.0));
    assert_eq!(eval(&mut editor, "(toggle-buffer \"*mixer*\")"), Value::Bool(true));
    assert_eq!(mixer_labels(&mut editor), vec!["my visuals".to_string()]);
    assert_eq!(eval(&mut editor, "(toggle-buffer \"*transport*\")"), Value::Nil, "nothing replaced it");
    // Bound to a key from the experiment's own module.
    eval(
        &mut editor,
        "(module untitled-1)\n(def flip () (toggle-buffer \"*mixer*\"))\n(bind-key \"C-c v\" \"untitled-1/flip\")",
    );
    editor.refresh_runtime_side_effects();
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    for _ in 0..2 {
        editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        editor.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    }
    assert_eq!(mixer_labels(&mut editor), vec!["my visuals".to_string()], "two presses: there and back");
    editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE));
    assert!(mixer_labels(&mut editor).iter().any(|text| text == "Drop sounds here"), "one more press: the mixer");
    eval(&mut editor, "(toggle-buffer \"*mixer*\")");

    eval(&mut editor, "(eseq.application-menus/restore-buffer-view \"*mixer*\")");
    let restored = mixer_labels(&mut editor);
    assert!(restored.iter().any(|text| text == "Drop sounds here"), "the mixer is back: {restored:?}");
    assert!(!restored.iter().any(|text| text == "my visuals"), "{restored:?}");
    assert_eq!(eval(&mut editor, "(len (replaced-buffers))"), Value::Number(0.0));
}
