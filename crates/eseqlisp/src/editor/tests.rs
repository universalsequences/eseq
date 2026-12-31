#[test]
fn ctrl_char_keys_are_normalized_to_lowercase() {
    let key = KeyEvent::new(KeyCode::Char('C'), KeyModifiers::CONTROL);
    assert_eq!(key_str(key), "C-c");
}

#[test]
fn key_names_distinguish_shifted_control_and_super_shortcuts() {
    assert_eq!(
        key_str(KeyEvent::new(
            KeyCode::Char('C'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        )),
        "C-S-c"
    );
    assert_eq!(
        key_str(KeyEvent::new(KeyCode::Char('C'), KeyModifiers::SUPER)),
        "s-c"
    );
    assert_eq!(
        key_str(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT)),
        "S-UP"
    );
}

#[test]
fn ctrl_c_ctrl_c_binding_enqueues_host_command() {
    let init = r#"
            (def compile-current ()
              (host-command "compile-current" (dict :source (current-buffer-text))))
            (bind-key "C-c C-c" "compile-current")
        "#;
    let runtime = Runtime::with_init_source(init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "(+ 1 2)");

    editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));

    let commands = editor.drain_host_commands();
    assert_eq!(commands.len(), 1);
    assert!(matches!(
        &commands[0],
        HostCommand::Custom { name, .. } if name == "compile-current"
    ));
}

/// A buffer with no file reports that it saves itself once a pathless save
/// handler is set, so File > Save routes where save-buffer does.
#[test]
fn a_pathless_buffer_saves_itself_once_a_pathless_save_handler_is_set() {
    let mut editor = Editor::new(Runtime::with_init_source(""), EditorConfig::default());
    editor.open_scratch_buffer("*untitled*", "");
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.runtime_mut().eval_str("(current-buffer-saves-itself?)"), Ok(Some(Value::Bool(false))));

    editor.set_pathless_save_handler(Some("save-untitled".to_string()));
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.runtime_mut().eval_str("(current-buffer-saves-itself?)"), Ok(Some(Value::Bool(true))));

    // A UI-only view has no file either, but saving from it means the project.
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.runtime_mut().eval_str("(current-buffer-saves-itself?)"), Ok(Some(Value::Bool(false))));
}

/// `define-mode … :on-save`: save-buffer (the builtin, the native and a
/// mode-bound chord) commits through the handler instead of a file write; a
/// truthy result marks the buffer saved, false leaves it modified. The mode's
/// `C-c C-c` chord outranks the global one.
#[test]
fn mode_on_save_handler_owns_save_and_its_chord_outranks_the_global_one() {
    let init = r#"
            (def committed "")
            (def accept false)
            (def global-chord "")
            (def commit ()
              (do (set! committed (current-buffer-text)) accept))
            (def global-cc () (set! global-chord "ran"))
            (bind-key "C-c C-c" "global-cc")
            (define-mode "commit-mode" :on-save "commit")
            (mode-bind-key "commit-mode" "C-c C-c" "save-buffer")
        "#;
    let runtime = Runtime::with_init_source(init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*commit*", "");
    editor.runtime_mut().eval_str("(set-buffer-mode \"commit-mode\")").unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(
        editor.runtime_mut().eval_str("(current-buffer-saves-itself?)"),
        Ok(Some(Value::Bool(true)))
    );

    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert!(editor.active_buffer().dirty);

    // Rejected: the handler ran on the buffer text, the buffer stays modified.
    editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(editor.runtime_mut().eval_str("committed"), Ok(Some(Value::String("x".into()))));
    assert_eq!(editor.runtime_mut().eval_str("global-chord"), Ok(Some(Value::String(String::new()))));
    assert!(editor.active_buffer().dirty);
    assert!(editor.active_buffer().path.is_none(), "no file write, no save-as prompt");

    // Accepted through the builtin: saved.
    editor.runtime_mut().eval_str("(set! accept true)").unwrap();
    editor.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    editor.run_command("save-buffer");
    assert_eq!(editor.runtime_mut().eval_str("committed"), Ok(Some(Value::String("xy".into()))));
    assert!(!editor.active_buffer().dirty);

    // And through the native.
    editor.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
    editor.runtime_mut().eval_str("(save-buffer)").unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.runtime_mut().eval_str("committed"), Ok(Some(Value::String("xyz".into()))));
    assert!(!editor.active_buffer().dirty);

    // Other buffers keep the global chord.
    editor.open_scratch_buffer("*plain*", "");
    editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(editor.runtime_mut().eval_str("global-chord"), Ok(Some(Value::String("ran".into()))));
}

/// An `:on-save` handler that itself calls `(save-buffer)` runs once per save
/// instead of recursing through the follow-up side-effect pass.
#[test]
fn mode_on_save_handler_calling_save_buffer_does_not_recurse() {
    let init = r#"
            (def calls 0)
            (def commit ()
              (do (set! calls (+ calls 1)) (save-buffer) true))
            (define-mode "resave-mode" :on-save "commit")
        "#;
    let runtime = Runtime::with_init_source(init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*resave*", "");
    editor.runtime_mut().eval_str("(set-buffer-mode \"resave-mode\")").unwrap();
    editor.refresh_runtime_side_effects();

    editor.run_command("save-buffer");
    assert_eq!(editor.runtime_mut().eval_str("calls"), Ok(Some(Value::Number(1.0))));

    editor.runtime_mut().eval_str("(save-buffer)").unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.runtime_mut().eval_str("calls"), Ok(Some(Value::Number(2.0))));
}

#[test]
fn lisp_key_handler_source_context_tracks_buffer_revisions_and_switches() {
    let init = r#"
        (def capture-source ()
          (host-command "capture-source" (current-buffer-text)))
        (bind-key "C-k" "capture-source")
    "#;
    let mut editor = Editor::new(
        Runtime::new(),
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*first*", "first");

    let capture = |editor: &mut Editor| {
        editor.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        let command = editor
            .drain_host_commands()
            .into_iter()
            .next()
            .expect("capture-source command");
        match command {
            HostCommand::Custom {
                name,
                payload: Value::String(source),
            } => {
                assert_eq!(name, "capture-source");
                source
            }
            other => panic!("unexpected source capture command: {other:?}"),
        }
    };

    assert_eq!(capture(&mut editor), "first");
    editor.active_buffer_mut().set_text("first revised");
    assert_eq!(capture(&mut editor), "first revised");
    editor.open_scratch_buffer("*second*", "second");
    assert_eq!(capture(&mut editor), "second");
}

#[test]
fn focused_text_input_survives_on_change_rerender() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def query (state ""))
            (effect
              (box :width 24 :height 3
                (text-input
                  :key "search-input"
                  :width 20
                  :value query
                  :on-change |v| (set! query v))))
            "#,
        )
        .expect("build text input");
    editor.refresh_runtime_side_effects();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(30, 8);

    let layout = editor.widget_layout().expect("layout");
    let input = super::find_layout_node_by_stable_key(layout.as_ref(), "search-input")
        .expect("search input");
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            input.rect.col as u16,
            input.rect.row as u16,
        ),
        0,
        0,
        30,
        8,
        input.rect.col + 1.0,
        input.rect.row + 0.5,
    );
    let focused_before = editor.focused_widget_id().expect("input should focus");

    editor.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
    editor.runtime.current_layout = None;
    editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));

    assert_eq!(
        editor.runtime_mut().eval_str("query"),
        Ok(Some(Value::String("pi".to_string())))
    );
    assert_eq!(
        editor.focused_widget_id(),
        Some(focused_before),
        "text input focus should survive the on-change widget-tree refresh"
    );
}

#[test]
fn a_widget_on_hover_hears_the_pointer_enter_and_leave() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def hovered (state ""))
            (effect
              (v-stack :width 24 :height 6
                (label "one" :key "one" :width 10 :on-hover |over| (set! hovered (if over "one" "")))
                (label "two" :key "two" :width 10 :on-hover |over| (if over (set! hovered "two") nil))))
            "#,
        )
        .expect("build labels");
    editor.refresh_runtime_side_effects();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(30, 8);
    let hover = |editor: &mut Editor, key: Option<&str>| {
        let layout = editor.widget_layout().expect("layout");
        let (col, row) = match key {
            Some(key) => {
                let node = super::find_layout_node_by_stable_key(layout.as_ref(), key).expect("label");
                (node.rect.col + 1.0, node.rect.row + 0.5)
            }
            None => (28.0, 7.5),
        };
        editor.handle_mouse_precise(mouse_event(MouseEventKind::Moved, col as u16, row as u16), 0, 0, 30, 8, col, row);
        editor.runtime_mut().eval_str("hovered").unwrap()
    };
    assert_eq!(hover(&mut editor, Some("one")), Some(Value::String("one".into())));
    assert_eq!(hover(&mut editor, Some("one")), Some(Value::String("one".into())), "moving within it is no new enter");
    // Leaving one (it clears) comes before entering two (it sets).
    assert_eq!(hover(&mut editor, Some("two")), Some(Value::String("two".into())));
    assert_eq!(hover(&mut editor, None), Some(Value::String("two".into())), "two ignores its leave");
    assert_eq!(hover(&mut editor, Some("one")), Some(Value::String("one".into())));
    assert_eq!(hover(&mut editor, None), Some(Value::String("".into())));
}

#[test]
fn remapped_focus_after_relayout_does_not_reselect_all() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def name (state "Track"))
            (effect
              (box :width 24 :height 3
                (text-input
                  :key "rename-input"
                  :width 20
                  :value name
                  :select-all-on-focus true
                  :on-change |v| (set! name v))))
            "#,
        )
        .expect("build rename fixture");
    editor.refresh_runtime_side_effects();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(30, 8);
    editor.widget_layout().expect("rename layout");
    assert!(editor.focus_widget_by_stable_key("rename-input", Some("text-input")));

    // Select-all-on-focus: the first keystroke replaces the whole name.
    editor.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert_eq!(
        editor.runtime_mut().eval_str("name"),
        Ok(Some(Value::String("l".to_string())))
    );

    // A relayout can hand the focused input a fresh widget_id; the post-layout
    // remap then re-focuses the same logical widget under the new id. That
    // must not re-apply select-all (it would make the next keystroke replace
    // what was just typed) and must carry the caret to the new id.
    let layout = editor.widget_layout().expect("layout after first keystroke");
    let mut remapped = super::find_layout_node_by_stable_key(layout.as_ref(), "rename-input")
        .expect("rename input after keystroke")
        .clone();
    remapped.widget_id += 101;
    editor.set_focused_widget(remapped);

    editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(
        editor.runtime_mut().eval_str("name"),
        Ok(Some(Value::String("lu".to_string()))),
        "remapped focus must keep the caret at the end, not re-select the typed text"
    );
}

#[test]
fn text_input_auto_focus_submit_and_blur_callbacks_drive_inline_edit_lifecycle() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.runtime_mut().eval_str(
        r#"
        (def editing (state true))
        (def submitted (state false))
        (def cancelled (state false))
        (def blurred (state false))
        (effect
          (box :width 24 :height 4
            (if editing
              (text-input :key "rename-input" :width 20 :value "Track"
                :auto-focus true :select-all-on-focus true
                :on-submit (lambda () (do (set! submitted true) (set! editing false)))
                :on-cancel (lambda () (do (set! cancelled true) (set! editing false)))
                :on-blur (lambda () (set! blurred true)))
              (label "done"))))
        "#,
    ).expect("build inline edit fixture");
    editor.refresh_runtime_side_effects();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(30, 8);
    editor.widget_layout().expect("inline edit layout");
    assert!(editor.focused_widget_id().is_some(), "auto-focus should focus the input");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(editor.runtime_mut().eval_str("cancelled"), Ok(Some(Value::Bool(true))));

    editor.runtime_mut().eval_str("(set! editing true)").unwrap();
    editor.refresh_runtime_side_effects();
    editor.widget_layout().expect("submit edit layout");
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(editor.runtime_mut().eval_str("submitted"), Ok(Some(Value::Bool(true))));

    editor.runtime_mut().eval_str("(set! editing true)").unwrap();
    editor.refresh_runtime_side_effects();
    let layout = editor.widget_layout().expect("rebuilt inline edit layout");
    let input = super::find_layout_node_by_stable_key(layout.as_ref(), "rename-input")
        .expect("rebuilt rename input");
    editor.focus_widget_by_stable_key("rename-input", Some("text-input"));
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 25, 3),
        0,
        0,
        30,
        8,
        input.rect.col + input.rect.width + 2.0,
        input.rect.row + input.rect.height + 1.0,
    );
    assert_eq!(editor.runtime_mut().eval_str("blurred"), Ok(Some(Value::Bool(true))));
}

#[test]
fn default_window_split_bindings_survive_runtime_sync() {
    let runtime = Runtime::with_init_source("(bind-key \"C-c C-c\" \"ignore\")");
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(+ 1 2)");

    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));

    assert_eq!(editor.tile_root.leaf_count(), 2);
}

#[test]
fn ctrl_x_ctrl_f_opens_find_file_minibuffer() {
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let runtime = Runtime::with_init_source(&init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );

    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));

    assert_eq!(editor.minibuffer_prompt().as_deref(), Some("Find file: "));
}

#[test]
fn find_file_minibuffer_opens_existing_file() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let dir = std::env::temp_dir().join(format!(
        "eseqlisp-find-file-open-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("open-me.lisp");
    std::fs::write(&path, "(+ 1 2)\n").unwrap();

    editor.minibuffer_input = Some(super::MinibufferMode::FindFile {
        input: path.display().to_string(),
        selected: 0,
    });
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().path.as_ref(), Some(&path));
    assert_eq!(editor.active_buffer().text(), "(+ 1 2)\n");
}

#[test]
fn find_file_minibuffer_creates_new_file_backed_buffer() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let dir = std::env::temp_dir().join(format!(
        "eseqlisp-find-file-create-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("new-file.lisp");

    editor.minibuffer_input = Some(super::MinibufferMode::FindFile {
        input: path.display().to_string(),
        selected: 0,
    });
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().path.as_ref(), Some(&path));
    assert_eq!(editor.active_buffer().text(), "");
    assert!(!path.exists(), "opening a new file should not write it yet");
}

#[test]
fn find_file_tab_completes_input_in_place() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let dir = std::env::temp_dir().join(format!(
        "eseqlisp-find-file-complete-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("font-demo.lisp");
    std::fs::write(&path, "(demo)\n").unwrap();
    editor.active_buffer_mut().path = Some(dir.join("anchor.lisp"));

    editor.minibuffer_input = Some(super::MinibufferMode::FindFile {
        input: "f".to_string(),
        selected: 0,
    });
    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

    assert_eq!(
        editor.minibuffer_prompt().as_deref(),
        Some("Find file: font-demo.lisp  [font-demo.lisp]")
    );
}

fn hot_reload_temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "{name}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn widget_label_text(value: &Value) -> Option<String> {
    match value {
        Value::Map(map) => {
            if map
                .get("type")
                .is_some_and(|value| matches!(&*value.borrow(), Value::Keyword(kind) | Value::String(kind) if kind == "label"))
            {
                if let Some(text) = map.get("text") {
                    if let Value::String(text) = &*text.borrow() {
                        return Some(text.clone());
                    }
                }
            }
            map.get("children")
                .and_then(|children| match &*children.borrow() {
                    Value::List(children) => children
                        .iter()
                        .find_map(|child| widget_label_text(&child.borrow())),
                    _ => None,
                })
        }
        _ => None,
    }
}

fn widget_has_label_text(value: &Value, expected: &str) -> bool {
    match value {
        Value::Map(map) => {
            let is_matching_label = map
                .get("type")
                .is_some_and(|value| matches!(&*value.borrow(), Value::Keyword(kind) | Value::String(kind) if kind == "label"))
                && map.get("text").is_some_and(
                    |text| matches!(&*text.borrow(), Value::String(text) if text == expected),
                );
            is_matching_label
                || map
                    .get("children")
                    .is_some_and(|children| match &*children.borrow() {
                        Value::List(children) => children
                            .iter()
                            .any(|child| widget_has_label_text(&child.borrow(), expected)),
                        _ => false,
                    })
        }
        _ => false,
    }
}

fn layout_label_node<'a>(
    node: &'a crate::layout::LayoutNode,
    text: &str,
) -> Option<&'a crate::layout::LayoutNode> {
    if matches!(node.props.get("text"), Some(Value::String(value)) if value == text) {
        return Some(node);
    }
    node.children
        .iter()
        .find_map(|child| layout_label_node(child, text))
}

#[test]
fn hot_reload_root_load_uses_dirty_child_overlay() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-root-overlay");
    let root = dir.join("root.lisp");
    let child = dir.join("child.lisp");
    std::fs::write(
        &root,
        r#"(load "child.lisp")
(effect-buffer "*hot*" (label hot-label))"#,
    )
    .unwrap();
    std::fs::write(&child, r#"(def hot-label "disk")"#).unwrap();

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_or_create_file_buffer(&root).unwrap();
    editor
        .create_file_buffer(&child, BufferMode::ESeqLisp)
        .unwrap();
    let child_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&child))
        .unwrap();
    editor.buffers[child_idx].set_text(r#"(def hot-label "dirty")"#);
    editor.buffers[child_idx].dirty = true;

    let source = editor.active_buffer().text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &source, overlays);
    assert!(report.success, "reload failed: {:?}", report.diagnostics);
    editor.process_lisp_reload_report(report);

    let hot = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot*")
        .expect("hot buffer");
    assert_eq!(
        hot.widget_tree
            .as_ref()
            .and_then(widget_label_text)
            .as_deref(),
        Some("dirty")
    );
    let hot_id = hot.id;
    editor.set_active_buffer(hot_id);
    editor.update_tile_rects(80, 20);
    let layout = editor
        .runtime
        .current_layout
        .as_ref()
        .expect("hot reload should produce a visible layout");
    let label = layout_label_node(layout, "dirty").expect("dirty label should be measured");
    assert!(
        label.rect.width.is_finite()
            && label.rect.height.is_finite()
            && label.rect.width > 0.0
            && label.rect.height > 0.0,
        "hot reload label should have a finite nonzero rect, got {:?}",
        label.rect
    );
}


#[test]
fn failed_interactive_import_does_not_poison_later_transactional_reloads() {
    let dir = hot_reload_temp_dir("eseqlisp-stale-import-error");
    let root = dir.join("root.lisp");
    let source = "(def stale-import-probe 1)";
    std::fs::write(&root, source).unwrap();

    let mut runtime = Runtime::new();
    // An interactive eval of a missing module returns its message as the
    // value and leaves the load error queued.
    runtime.eval_str("(import no.such.module)").unwrap();

    for attempt in 0..2 {
        let report = runtime.eval_source_transactional(Some(root.clone()), source, Vec::new());
        assert!(
            report.success,
            "reload {attempt} inherited a stale import error: {:?}",
            report.diagnostics
        );
    }

    // A path-based eval still fails on its own missing import.
    let report = runtime.eval_source_transactional(
        Some(root.clone()),
        "(import no.such.module)",
        Vec::new(),
    );
    assert!(!report.success);
    let report = runtime.eval_source_transactional(Some(root.clone()), source, Vec::new());
    assert!(report.success, "rollback re-queued the error: {:?}", report.diagnostics);
}
#[test]
fn hot_reload_replaces_module_graph_children_on_successful_root_eval() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-graph-edges");
    let root = dir.join("root.lisp");
    let child = dir.join("child.lisp");
    std::fs::write(
        &root,
        r#"(load "child.lisp")
(effect-buffer "*hot-graph*" (label graph-label))"#,
    )
    .unwrap();
    std::fs::write(&child, r#"(def graph-label "child")"#).unwrap();

    let mut runtime = Runtime::new();
    let source = std::fs::read_to_string(&root).unwrap();
    let report = runtime.eval_source_transactional(Some(root.clone()), &source, Vec::new());
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );

    std::fs::write(
        &root,
        r#"(def graph-label "root")
(effect-buffer "*hot-graph*" (label graph-label))"#,
    )
    .unwrap();
    let source = std::fs::read_to_string(&root).unwrap();
    let report = runtime.eval_source_transactional(Some(root.clone()), &source, Vec::new());
    assert!(
        report.success,
        "root reload without child failed: {:?}",
        report.diagnostics
    );

    std::fs::write(&child, r#"(def graph-label "leaf")"#).unwrap();
    let report = runtime.reload_paths_transactional(vec![child.clone()], Vec::new());
    let canonical_child = std::fs::canonicalize(&child).unwrap();
    assert!(
        report.success,
        "leaf reload after root stopped loading it failed: {:?}",
        report.diagnostics
    );
    assert_eq!(
        report.evaluated_path.as_deref(),
        Some(canonical_child.as_path()),
        "stale graph edges must not escalate a detached leaf reload back to the old root"
    );
}

#[test]
fn hot_reload_reevaluates_imported_children_from_the_owner_root() {
    // Module spec §4/§11 q4. Editing a child re-evaluates its *owner root*
    // (`reload_paths_transactional` → `owner_root_for`), and after
    // eseq-mods.9 the root reaches its children through `import`, not
    // `load`. Import is load-once, so without a per-reload reset the root
    // re-eval would skip every child and the edit would silently not land —
    // the whole ui/ tree would stop hot-reloading.
    let dir = hot_reload_temp_dir("eseqlisp-hot-import-child");
    let root = dir.join("root.lisp");
    let child = dir.join("hot-import-child.lisp");
    std::fs::write(
        &root,
        r#"(import hot-import-child)
(effect-buffer "*hot-import*" (label (hot-import-child/child-label)))"#,
    )
    .unwrap();
    std::fs::write(
        &child,
        "(module hot-import-child)\n(def child-label () \"before\")",
    )
    .unwrap();

    let mut runtime = Runtime::new();
    let source = std::fs::read_to_string(&root).unwrap();
    let report = runtime.eval_source_transactional(Some(root.clone()), &source, Vec::new());
    assert!(
        report.success,
        "initial root eval failed: {:?}",
        report.diagnostics
    );
    assert_eq!(
        runtime.eval_str("(hot-import-child/child-label)"),
        Ok(Some(Value::String("before".to_string())))
    );

    std::fs::write(
        &child,
        "(module hot-import-child)\n(def child-label () \"after\")",
    )
    .unwrap();
    let report = runtime.reload_paths_transactional(vec![child.clone()], Vec::new());
    assert!(
        report.success,
        "child reload failed: {:?}",
        report.diagnostics
    );
    assert_eq!(
        runtime.eval_str("(hot-import-child/child-label)"),
        Ok(Some(Value::String("after".to_string()))),
        "re-evaluating the root must re-import the edited child, not skip it"
    );
}

#[test]
fn hot_reload_active_named_buffer_syncs_active_tile_layout_cache() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-active-layout-sync");
    let root = dir.join("root.lisp");
    std::fs::write(&root, r#"(effect-buffer "*hot-active*" (label "before"))"#).unwrap();

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(80, 20);
    let source = std::fs::read_to_string(&root).unwrap();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &source, Vec::new());
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let hot_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-active*")
        .expect("hot-active buffer")
        .id;
    editor.set_active_buffer(hot_id);
    editor.update_tile_rects(80, 20);
    editor.sync_layout_to_active_leaf();
    let active_layout = editor
        .active_leaf()
        .cached_layout
        .as_deref()
        .expect("active tile should have an initial cached layout");
    assert!(layout_label_node(active_layout, "before").is_some());

    std::fs::write(&root, r#"(effect-buffer "*hot-active*" (label "after"))"#).unwrap();
    let report = editor
        .runtime_mut()
        .reload_paths_transactional(vec![root], Vec::new());
    assert!(
        report.success,
        "hot reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let active_layout = editor
        .active_leaf()
        .cached_layout
        .as_deref()
        .expect("active tile should keep a cached layout after hot reload");
    assert!(
        layout_label_node(active_layout, "after").is_some(),
        "active tile cache should reflect the hot-reloaded runtime layout without a buffer switch"
    );
}

#[test]
fn hot_reload_active_named_buffer_does_not_auto_focus_first_widget() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-active-no-autofocus");
    let root = dir.join("root.lisp");
    std::fs::write(
        &root,
        r#"(effect-buffer "*hot-focus*"
  (v-stack
    (dropdown
      :value "main"
      :options (list "main" "Bus B")
      :width 10
      :height 1.2
      :font-size 10)
    (label "after-dropdown")))
(define-mode "hot-focus-mode" :read-only true)
(set-buffer-mode-for "*hot-focus*" "hot-focus-mode")"#,
    )
    .unwrap();

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(80, 20);
    let source = std::fs::read_to_string(&root).unwrap();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &source, Vec::new());
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let hot_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-focus*")
        .expect("hot-focus buffer")
        .id;
    editor.set_active_buffer(hot_id);
    editor.update_tile_rects(80, 20);
    editor.sync_layout_to_active_leaf();
    assert_eq!(
        editor.focused_widget_id(),
        None,
        "activating a read-only UI buffer must not invent dropdown focus"
    );

    std::fs::write(
        &root,
        r#"(effect-buffer "*hot-focus*"
  (v-stack
    (dropdown
      :value "main"
      :options (list "main" "Bus B")
      :width 10
      :height 1.2
      :font-size 10)
    (label "after-reload")))
(define-mode "hot-focus-mode" :read-only true)
(set-buffer-mode-for "*hot-focus*" "hot-focus-mode")"#,
    )
    .unwrap();
    let report = editor
        .runtime_mut()
        .reload_paths_transactional(vec![root], Vec::new());
    assert!(
        report.success,
        "hot reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    assert_eq!(
        editor.focused_widget_id(),
        None,
        "hot reload must not focus the first dropdown when no widget was focused before"
    );
}

#[test]
fn hot_reload_leaf_eval_rerenders_owner_root_and_rolls_back_bad_source() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-leaf");
    let root = dir.join("root.lisp");
    let child = dir.join("child.lisp");
    std::fs::write(
        &root,
        r#"(load "child.lisp")
(effect-buffer "*hot-leaf*" (label hot-label))"#,
    )
    .unwrap();
    std::fs::write(&child, r#"(def hot-label "disk")"#).unwrap();

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_or_create_file_buffer(&root).unwrap();
    editor
        .create_file_buffer(&child, BufferMode::ESeqLisp)
        .unwrap();
    let root_source = editor.active_buffer().text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &root_source, overlays);
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let child_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&child))
        .unwrap();
    editor.buffers[child_idx].set_text(r#"(def hot-label "leaf")"#);
    editor.buffers[child_idx].dirty = true;
    let leaf_source = editor.buffers[child_idx].text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(child.clone()), &leaf_source, overlays);
    assert!(
        report.success,
        "leaf reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);
    let hot_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*hot-leaf*")
        .unwrap();
    assert_eq!(
        editor.buffers[hot_idx]
            .widget_tree
            .as_ref()
            .and_then(widget_label_text)
            .as_deref(),
        Some("leaf")
    );

    editor.buffers[child_idx].set_text(r#"(def hot-label "#);
    editor.buffers[child_idx].dirty = true;
    let bad_source = editor.buffers[child_idx].text();
    let overlays = editor.snapshot_file_backed_sources();
    let report = editor
        .runtime_mut()
        .eval_source_transactional(Some(child), &bad_source, overlays);
    assert!(!report.success, "bad leaf reload should fail");
    editor.process_lisp_reload_report(report);
    assert_eq!(
        editor.buffers[hot_idx]
            .widget_tree
            .as_ref()
            .and_then(widget_label_text)
            .as_deref(),
        Some("leaf"),
        "failed reload must leave the last rendered tree committed"
    );
}

#[test]
fn hot_reload_effect_buffer_body_update_survives_dependency_rerender() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-effect-body");
    let root = dir.join("root.lisp");
    let child = dir.join("child.lisp");
    std::fs::write(&root, r#"(load "child.lisp")"#).unwrap();
    std::fs::write(
        &child,
        r#"(def hot-label "old")
(effect-buffer "*hot-body*" (label hot-label))"#,
    )
    .unwrap();

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_or_create_file_buffer(&root).unwrap();
    editor
        .create_file_buffer(&child, BufferMode::ESeqLisp)
        .unwrap();
    let root_source = editor.active_buffer().text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &root_source, overlays);
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let child_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&child))
        .unwrap();
    editor.buffers[child_idx].set_text(
        r#"(def hot-label "new")
(effect-buffer "*hot-body*"
  (v-stack
    (label hot-label)
    (label "body-new")))"#,
    );
    editor.buffers[child_idx].dirty = true;
    let leaf_source = editor.buffers[child_idx].text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(child), &leaf_source, overlays);
    assert!(
        report.success,
        "body reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let hot = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-body*")
        .expect("hot-body buffer");
    assert!(
        hot.widget_tree
            .as_ref()
            .is_some_and(|tree| widget_has_label_text(tree, "body-new")),
        "dependency rerender must keep widgets from the reloaded effect-buffer body, not the stale chunk"
    );
}

#[test]
fn hot_reload_effect_buffer_keeps_reactive_dependencies_after_body_reload() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-effect-reactive-deps");
    let root = dir.join("root.lisp");
    let child = dir.join("child.lisp");
    std::fs::write(&root, r#"(load "child.lisp")"#).unwrap();
    std::fs::write(
        &child,
        r#"(effect-buffer "*hot-reactive*" (label (fmt "count: {}" APP.count)))"#,
    )
    .unwrap();

    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("count", Value::Number(1.0))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_or_create_file_buffer(&root).unwrap();
    editor
        .create_file_buffer(&child, BufferMode::ESeqLisp)
        .unwrap();
    let root_source = editor.active_buffer().text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &root_source, overlays);
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let child_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&child))
        .unwrap();
    editor.buffers[child_idx].set_text(
        r#"(effect-buffer "*hot-reactive*"
  (v-stack
    (label (fmt "count: {}" APP.count))
    (label "after-reload")))"#,
    );
    editor.buffers[child_idx].dirty = true;
    let leaf_source = editor.buffers[child_idx].text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(child), &leaf_source, overlays);
    assert!(
        report.success,
        "effect body reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    // Hidden named buffers defer reactive reruns (eseq-md1n.4); present the
    // target in a second tile so the reload keeps its live-update contract.
    let hot_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*hot-reactive*")
        .expect("hot-reactive buffer");
    editor.split_active_tile(SplitDir::Vertical, hot_idx);

    let outcome = editor
        .runtime_mut()
        .set_reactive("APP", "count", Value::Number(2.0));
    assert!(
        outcome.effects_dirty,
        "reloaded effect-buffer should stay subscribed to APP.count"
    );
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let hot = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-reactive*")
        .expect("hot-reactive buffer");
    assert!(
        hot.widget_tree
            .as_ref()
            .is_some_and(|tree| widget_has_label_text(tree, "count: 2")),
        "reactive update should rerender the hot-reloaded effect-buffer body"
    );
    assert!(
        hot.widget_tree
            .as_ref()
            .is_some_and(|tree| widget_has_label_text(tree, "after-reload")),
        "reactive rerender should preserve widgets introduced by the hot-reloaded body"
    );
}

#[test]
fn hot_reload_effect_buffer_keeps_subtree_reactive_dependencies_after_body_reload() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-subtree-reactive-deps");
    let root = dir.join("root.lisp");
    let child = dir.join("child.lisp");
    std::fs::write(&root, r#"(load "child.lisp")"#).unwrap();
    std::fs::write(
        &child,
        r#"(effect-buffer "*hot-subtree-reactive*"
  (v-stack
    (subtree :key "row"
      (label (fmt "count: {}" APP.count)))))"#,
    )
    .unwrap();

    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("count", Value::Number(1.0))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_or_create_file_buffer(&root).unwrap();
    editor
        .create_file_buffer(&child, BufferMode::ESeqLisp)
        .unwrap();
    let root_source = editor.active_buffer().text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &root_source, overlays);
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let child_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&child))
        .unwrap();
    editor.buffers[child_idx].set_text(
        r#"(effect-buffer "*hot-subtree-reactive*"
  (v-stack
    (subtree :key "row"
      (v-stack
        (label (fmt "count: {}" APP.count))
        (label "subtree-after-reload")))))"#,
    );
    editor.buffers[child_idx].dirty = true;
    let leaf_source = editor.buffers[child_idx].text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(child), &leaf_source, overlays);
    assert!(
        report.success,
        "subtree body reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    // Hidden named buffers defer reactive reruns (eseq-md1n.4); present the
    // target in a second tile so the reload keeps its live-update contract.
    let hot_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*hot-subtree-reactive*")
        .expect("hot-subtree-reactive buffer");
    editor.split_active_tile(SplitDir::Vertical, hot_idx);

    let outcome = editor
        .runtime_mut()
        .set_reactive("APP", "count", Value::Number(2.0));
    assert!(
        outcome.effects_dirty,
        "reloaded subtree should stay subscribed to APP.count"
    );
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let hot = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-subtree-reactive*")
        .expect("hot-subtree-reactive buffer");
    assert!(
        hot.widget_tree
            .as_ref()
            .is_some_and(|tree| widget_has_label_text(tree, "count: 2")),
        "reactive update should rerender the hot-reloaded subtree"
    );
    assert!(
        hot.widget_tree
            .as_ref()
            .is_some_and(|tree| widget_has_label_text(tree, "subtree-after-reload")),
        "subtree reactive rerender should preserve widgets introduced by hot reload"
    );
}

#[test]
fn hot_reload_replaces_module_subtree_effects_instead_of_accumulating_them() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-subtree-effect-count");
    let root = dir.join("root.lisp");
    let child = dir.join("child.lisp");
    std::fs::write(&root, r#"(load "child.lisp")"#).unwrap();
    std::fs::write(
        &child,
        r#"(effect-buffer "*hot-subtree-count*"
  (v-stack
    (subtree :key "row"
      (label (fmt "count: {}" APP.count)))))"#,
    )
    .unwrap();

    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("count", Value::Number(1.0))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_or_create_file_buffer(&root).unwrap();
    editor
        .create_file_buffer(&child, BufferMode::ESeqLisp)
        .unwrap();
    let child_module = std::fs::canonicalize(&child).unwrap_or_else(|_| child.clone());

    let root_source = editor.active_buffer().text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &root_source, overlays);
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);
    assert_eq!(
        editor
            .runtime()
            .debug_effect_count_for_module(&child_module),
        2,
        "initial child module should own one top-level effect and one subtree effect"
    );

    let hot_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-subtree-count*")
        .map(|buffer| buffer.id)
        .expect("hot-subtree-count buffer");
    editor.set_active_buffer(hot_id);

    let child_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&child))
        .unwrap();
    for revision in 0..3 {
        editor.buffers[child_idx].set_text(&format!(
            r#"(effect-buffer "*hot-subtree-count*"
  (v-stack
    (subtree :key "row"
      (v-stack
        (label (fmt "count: {{}}" APP.count))
        (label "reload-{revision}")))))"#
        ));
        editor.buffers[child_idx].dirty = true;
        let leaf_source = editor.buffers[child_idx].text();
        let overlays = editor.snapshot_file_backed_sources();
        let report = editor.runtime_mut().eval_source_transactional(
            Some(child.clone()),
            &leaf_source,
            overlays,
        );
        assert!(
            report.success,
            "child reload {revision} failed: {:?}",
            report.diagnostics
        );
        editor.process_lisp_reload_report(report);
        assert_eq!(
            editor
                .runtime()
                .debug_effect_count_for_module(&child_module),
            2,
            "reload {revision} should replace stale child subtree effects, not accumulate them"
        );
    }

    let outcome = editor
        .runtime_mut()
        .set_reactive("APP", "count", Value::Number(2.0));
    assert!(
        outcome.effects_dirty,
        "remaining subtree effect should stay subscribed to APP.count"
    );
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    let tree = editor
        .runtime
        .current_widget_tree()
        .expect("active hot-subtree-count tree");
    assert!(
        widget_has_label_text(&tree, "reload-2"),
        "reactive rerender should use the latest reloaded subtree body"
    );
}

#[test]
fn hot_reload_active_effect_buffer_updates_after_reactive_change() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-active-reactive");
    let root = dir.join("root.lisp");
    let child = dir.join("child.lisp");
    std::fs::write(&root, r#"(load "child.lisp")"#).unwrap();
    std::fs::write(
        &child,
        r#"(effect-buffer "*hot-active-reactive*"
  (v-stack
    (subtree :key "row"
      (label (fmt "count: {}" APP.count)))))"#,
    )
    .unwrap();

    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("count", Value::Number(1.0))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_or_create_file_buffer(&root).unwrap();
    editor
        .create_file_buffer(&child, BufferMode::ESeqLisp)
        .unwrap();
    let root_source = editor.active_buffer().text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &root_source, overlays);
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let hot_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-active-reactive*")
        .map(|buffer| buffer.id)
        .expect("hot-active-reactive buffer");
    editor.set_active_buffer(hot_id);

    let child_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&child))
        .unwrap();
    editor.buffers[child_idx].set_text(
        r#"(effect-buffer "*hot-active-reactive*"
  (v-stack
    (subtree :key "row"
      (v-stack
        (label (fmt "count: {}" APP.count))
        (label "active-after-reload")))))"#,
    );
    editor.buffers[child_idx].dirty = true;
    let leaf_source = editor.buffers[child_idx].text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(child), &leaf_source, overlays);
    assert!(
        report.success,
        "active body reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);
    editor.set_active_buffer(hot_id);

    let outcome = editor
        .runtime_mut()
        .set_reactive("APP", "count", Value::Number(2.0));
    assert!(
        outcome.effects_dirty,
        "active reloaded subtree should stay subscribed to APP.count"
    );
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let tree = editor
        .runtime
        .current_widget_tree()
        .expect("active hot buffer tree");
    assert!(
        widget_has_label_text(&tree, "count: 2"),
        "active visible runtime tree should update after reactive change"
    );
    assert!(
        widget_has_label_text(&tree, "active-after-reload"),
        "active visible runtime tree should keep hot-reloaded body widgets"
    );
}

#[test]
fn hot_reload_active_effect_buffer_keeps_selection_and_button_state_reactive() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-active-selection-state");
    let root = dir.join("root.lisp");
    let child = dir.join("child.lisp");
    std::fs::write(&root, r#"(load "child.lisp")"#).unwrap();
    std::fs::write(
        &child,
        r#"(effect-buffer "*hot-selection*"
  (v-stack
    (subtree :key "track-0"
      (v-stack
        (label (if (= APP.selected 0) "track-0-selected" "track-0-idle"))
        (label (if APP.muted "track-0-muted" "track-0-unmuted"))))
    (subtree :key "track-1"
      (label (if (= APP.selected 1) "track-1-selected" "track-1-idle")))))"#,
    )
    .unwrap();

    let mut runtime = Runtime::new();
    runtime.register_reactive(
        "APP",
        vec![
            ("selected", Value::Number(0.0)),
            ("muted", Value::Bool(false)),
        ],
        true,
    );
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_or_create_file_buffer(&root).unwrap();
    editor
        .create_file_buffer(&child, BufferMode::ESeqLisp)
        .unwrap();
    let root_source = editor.active_buffer().text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &root_source, overlays);
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    let hot_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-selection*")
        .map(|buffer| buffer.id)
        .expect("hot-selection buffer");
    editor.set_active_buffer(hot_id);

    let child_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&child))
        .unwrap();
    editor.buffers[child_idx].set_text(
        r#"(effect-buffer "*hot-selection*"
  (v-stack
    (subtree :key "track-0"
      (v-stack
        (label (if (= APP.selected 0) "track-0-selected" "track-0-idle"))
        (label (if APP.muted "track-0-muted" "track-0-unmuted"))
        (label "after-reload")))
    (subtree :key "track-1"
      (label (if (= APP.selected 1) "track-1-selected" "track-1-idle")))))"#,
    );
    editor.buffers[child_idx].dirty = true;
    let leaf_source = editor.buffers[child_idx].text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(child), &leaf_source, overlays);
    assert!(
        report.success,
        "active selection reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);
    editor.set_active_buffer(hot_id);

    editor
        .runtime_mut()
        .set_reactive("APP", "selected", Value::Number(1.0));
    editor
        .runtime_mut()
        .set_reactive("APP", "muted", Value::Bool(true));
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let tree = editor
        .runtime
        .current_widget_tree()
        .expect("active hot-selection tree");
    assert!(
        widget_has_label_text(&tree, "track-1-selected"),
        "active selection subtree should update after hot reload"
    );
    assert!(
        widget_has_label_text(&tree, "track-0-muted"),
        "active button-style subtree should update after hot reload"
    );
    assert!(
        widget_has_label_text(&tree, "after-reload"),
        "reactive update should preserve hot-reloaded subtree body"
    );
}

#[test]
fn hot_reload_preserves_existing_defstate_values() {
    let dir = hot_reload_temp_dir("eseqlisp-hot-defstate");
    let root = dir.join("root.lisp");
    std::fs::write(
        &root,
        r#"(defstate hot-state "initial")
(effect-buffer "*hot-state*" (label hot-state))"#,
    )
    .unwrap();

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_or_create_file_buffer(&root).unwrap();
    let source = editor.active_buffer().text();
    let overlays = editor.snapshot_file_backed_sources();
    let report =
        editor
            .runtime_mut()
            .eval_source_transactional(Some(root.clone()), &source, overlays);
    assert!(
        report.success,
        "initial reload failed: {:?}",
        report.diagnostics
    );
    editor.process_lisp_reload_report(report);

    editor
        .runtime
        .eval_str(r#"(set! hot-state "changed")"#)
        .unwrap();
    editor.runtime.run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let root_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&root))
        .unwrap();
    editor.buffers[root_idx].set_text(
        r#"(defstate hot-state "new-initial")
(effect-buffer "*hot-state*" (label hot-state))"#,
    );
    editor.buffers[root_idx].dirty = true;
    let source = editor.buffers[root_idx].text();
    let overlays = editor.snapshot_file_backed_sources();
    let report = editor
        .runtime_mut()
        .eval_source_transactional(Some(root), &source, overlays);
    assert!(report.success, "reload failed: {:?}", report.diagnostics);
    editor.process_lisp_reload_report(report);

    let hot = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-state*")
        .expect("hot-state buffer");
    assert_eq!(
        hot.widget_tree
            .as_ref()
            .and_then(widget_label_text)
            .as_deref(),
        Some("changed")
    );
    // Direct programmatic reloads bypass the interactive authoring path, so no
    // AuthoringTransactionBegin/End pair should be emitted; the pair is the
    // responsibility of `evaluate_buffer_transactional` and is covered by
    // `eval_current_buffer_native_uses_transactional_reload`.
    let commands = editor.drain_host_commands();
    assert!(
        commands.iter().all(|command| !matches!(
            command,
            crate::host::HostCommand::AuthoringTransactionBegin { .. }
                | crate::host::HostCommand::AuthoringTransactionEnd { .. }
        )),
        "programmatic hot reload should not emit authoring transaction markers"
    );
}

#[test]
fn eval_current_buffer_native_uses_transactional_reload() {
    let dir = hot_reload_temp_dir("eseqlisp-eval-current-buffer");
    let root = dir.join("root.lisp");
    std::fs::write(
        &root,
        r#"(defstate hot-state "initial")
(effect-buffer "*hot-state*" (label hot-state))"#,
    )
    .unwrap();

    let init = r#"
        (bind-key "C-x C-b" "eval-current-buffer")
    "#;
    let mut editor = Editor::new(
        Runtime::new(),
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.open_or_create_file_buffer(&root).unwrap();
    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));

    editor
        .runtime
        .eval_str(r#"(set! hot-state "changed")"#)
        .unwrap();
    editor.runtime.run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let root_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.path.as_ref() == Some(&root))
        .unwrap();
    editor.buffers[root_idx].set_text(
        r#"(defstate hot-state "new-initial")
(effect-buffer "*hot-state*" (label hot-state))"#,
    );
    editor.buffers[root_idx].dirty = true;
    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));

    let hot = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*hot-state*")
        .expect("hot-state buffer");
    assert_eq!(
        hot.widget_tree
            .as_ref()
            .and_then(widget_label_text)
            .as_deref(),
        Some("changed")
    );
}

#[test]
fn dragging_vertical_tile_border_updates_split_ratio() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(+ 1 2)");
    editor.split_active_tile(SplitDir::Vertical, 0);
    editor.update_tile_rects(100, 40);

    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 50, 10),
        50.0,
        10.0,
        1,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 70, 10),
        70.0,
        10.0,
        1,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 70, 10),
        70.0,
        10.0,
        1,
    );

    let super::TileNode::Split(split) = &editor.tile_root.content else {
        panic!("expected root split");
    };
    assert!(
        (split.ratio - 0.7).abs() < 0.05,
        "ratio was {}",
        split.ratio
    );
}

#[test]
fn hovering_vertical_tile_border_uses_horizontal_resize_cursor() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(+ 1 2)");
    editor.split_active_tile(SplitDir::Vertical, 0);
    editor.update_tile_rects(100, 40);

    editor.handle_tiled_mouse_precise(mouse_event(MouseEventKind::Moved, 50, 10), 50.0, 10.0, 1);

    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::EwResize
    );

    editor.handle_tiled_mouse_precise(mouse_event(MouseEventKind::Moved, 2, 10), 2.0, 10.0, 1);

    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::Default
    );
}

#[test]
fn dragging_horizontal_tile_border_updates_split_ratio() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(+ 1 2)");
    editor.split_active_tile(SplitDir::Horizontal, 0);
    editor.update_tile_rects(80, 40);

    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 20, 19),
        20.0,
        19.0,
        1,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 20, 8),
        20.0,
        8.0,
        1,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 20, 8),
        20.0,
        8.0,
        1,
    );

    let super::TileNode::Split(split) = &editor.tile_root.content else {
        panic!("expected root split");
    };
    assert!(
        (split.ratio - (8.0 / 39.0)).abs() < 0.05,
        "ratio was {}",
        split.ratio
    );
}

#[test]
fn hovering_horizontal_tile_border_uses_vertical_resize_cursor() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(+ 1 2)");
    editor.split_active_tile(SplitDir::Horizontal, 0);
    editor.update_tile_rects(80, 40);

    editor.handle_tiled_mouse_precise(mouse_event(MouseEventKind::Moved, 20, 19), 20.0, 19.0, 1);

    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::NsResize
    );
}

#[test]
fn hover_scroll_switches_focus_to_hovered_tile() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*left*", &vec!["left"; 40].join("\n"));
    let right_tile = editor
        .split_active_tile(SplitDir::Vertical, editor.active_buffer_idx())
        .expect("split should create a second tile");
    editor.switch_active_tile(right_tile);
    editor.open_scratch_buffer("*right*", &vec!["right"; 40].join("\n"));

    let left_tile = editor.tile_root.leaf_ids()[0];
    editor.switch_active_tile(left_tile);
    editor.update_tile_rects(90, 30);

    let right_rect = editor.tile_rect(right_tile).expect("right tile rect");
    let hover_col = right_rect.col + 2.0;
    let hover_row = right_rect.row + 2.0;

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::ScrollDown,
            hover_col as u16,
            hover_row as u16,
        ),
        hover_col,
        hover_row,
        1,
    );

    let left_buffer_idx = editor
        .tile_root
        .find_leaf(left_tile)
        .expect("left tile")
        .buffer_idx;
    let right_buffer_idx = editor
        .tile_root
        .find_leaf(right_tile)
        .expect("right tile")
        .buffer_idx;

    assert_eq!(
        editor.active_tile, right_tile,
        "hover scroll should focus hovered tile"
    );
    assert_eq!(editor.buffers[left_buffer_idx].scroll_top, 0);
    assert_eq!(editor.buffers[right_buffer_idx].scroll_top, 3);
}

#[test]
fn clicking_inactive_tile_uses_target_tile_viewport_for_hit_testing() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*left*", "(label :text \"left\")");
    let right_tile = editor
        .split_active_tile(SplitDir::Vertical, editor.active_buffer_idx())
        .expect("split should create a second tile");

    editor.switch_active_tile(right_tile);
    editor
        .runtime
        .eval_str(
            r#"
                (def enabled (state true))
                (effect
                  (toggle :bind enabled))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(8, 4);
    editor.switch_active_tile(editor.tile_root.leaf_ids()[0]);
    editor.update_tile_rects(90, 30);

    let right_rect = editor.tile_rect(right_tile).expect("right tile rect");
    let (content_col, content_row, _, _) = editor
        .tile_content_area(right_tile, 1)
        .expect("right tile content area");
    let precise_col = (right_rect.col + 1.5).max(content_col as f32);
    let precise_row = (right_rect.row + 1.5).max(content_row as f32);

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            precise_col.floor() as u16,
            precise_row.floor() as u16,
        ),
        precise_col,
        precise_row,
        1,
    );

    assert_eq!(
        editor.active_tile, right_tile,
        "click should select hovered tile"
    );
    assert_eq!(
        editor.runtime.eval_str("enabled").unwrap(),
        Some(Value::Bool(false)),
        "first click in newly selected tile should hit the widget under the pointer"
    );
}

/// A `:filterable` dropdown takes typed text while open, space included
/// (which otherwise falls through to keybindings), and Enter picks the first
/// match; its footer is picked like an option.
#[test]
fn filterable_dropdown_types_into_its_filter_and_enter_picks_the_first_match() {
    fn find_dropdown(node: &crate::layout::LayoutNode) -> Option<&crate::layout::LayoutNode> {
        if node.widget_type == "dropdown" {
            return Some(node);
        }
        node.children.iter().find_map(find_dropdown)
    }
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def picked (state ""))
            (effect
              (v-stack
                (dropdown :value "No groove"
                  :options '("No groove" "Factory" "MPC 16 Swing 54%" "MPC 16 Swing 66%")
                  :headers '(1)
                  :filterable true
                  :footer "Extract…"
                  :width 20
                  :on-change (lambda (v) (set! picked v)))))
            "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 20);
    let dropdown = editor
        .runtime
        .current_layout
        .as_ref()
        .and_then(|layout| find_dropdown(layout))
        .expect("dropdown")
        .clone();
    let col = dropdown.rect.col + dropdown.rect.width * 0.5;
    let row = dropdown.rect.row + dropdown.rect.height * 0.5;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_mouse_precise(
            mouse_event(kind, col.floor() as u16, row.floor() as u16),
            0,
            0,
            30,
            20,
            col,
            row,
        );
    }
    assert!(crate::widget_render::dropdown::is_dropdown_open(dropdown.widget_id));
    for ch in "swing 66".chars() {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        editor.runtime.eval_str("picked").unwrap(),
        Some(Value::String("MPC 16 Swing 66%".into())),
        "the typed filter (with its space) narrowed the list to one match"
    );
    assert!(!crate::widget_render::dropdown::is_dropdown_open(dropdown.widget_id));
}

/// `:on-highlight` previews each row Up/Down lands on; Esc after a preview
/// calls `:on-cancel`, a pick does not, and a menu nothing previewed in
/// cancels nothing.
#[test]
fn dropdown_highlight_previews_and_cancel_fires_only_after_an_abandoned_preview() {
    fn find_dropdown(node: &crate::layout::LayoutNode) -> Option<&crate::layout::LayoutNode> {
        if node.widget_type == "dropdown" {
            return Some(node);
        }
        node.children.iter().find_map(find_dropdown)
    }
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def picked (state ""))
            (def shown (state ""))
            (def cancels (state 0))
            (effect
              (v-stack
                (dropdown :value "Acid"
                  :options '("Acid" "Bell" "Pad")
                  :footer "Save Preset…"
                  :width 20
                  :on-highlight (lambda (v) (set! shown v))
                  :on-cancel (lambda () (set! cancels (+ cancels 1)))
                  :on-change (lambda (v) (set! picked v)))))
            "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 20);
    let dropdown = editor
        .runtime
        .current_layout
        .as_ref()
        .and_then(|layout| find_dropdown(layout))
        .expect("dropdown")
        .clone();
    let col = dropdown.rect.col + dropdown.rect.width * 0.5;
    let row = dropdown.rect.row + dropdown.rect.height * 0.5;
    let open = |editor: &mut Editor| {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            editor.handle_mouse_precise(
                mouse_event(kind, col.floor() as u16, row.floor() as u16),
                0,
                0,
                30,
                20,
                col,
                row,
            );
        }
        assert!(crate::widget_render::dropdown::is_dropdown_open(dropdown.widget_id));
    };
    let key = |editor: &mut Editor, code| editor.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    let get = |editor: &mut Editor, name: &str| editor.runtime.eval_str(name).unwrap();

    open(&mut editor);
    key(&mut editor, KeyCode::Esc);
    assert_eq!(get(&mut editor, "cancels"), Some(Value::Number(0.0)), "nothing previewed");

    open(&mut editor);
    key(&mut editor, KeyCode::Down);
    assert_eq!(get(&mut editor, "shown"), Some(Value::String("Bell".into())));
    key(&mut editor, KeyCode::Down);
    assert_eq!(get(&mut editor, "shown"), Some(Value::String("Pad".into())));
    key(&mut editor, KeyCode::Down);
    assert_eq!(
        get(&mut editor, "shown"),
        Some(Value::String("Pad".into())),
        "the footer action is not previewed"
    );
    key(&mut editor, KeyCode::Esc);
    assert_eq!(get(&mut editor, "cancels"), Some(Value::Number(1.0)));
    assert_eq!(get(&mut editor, "picked"), Some(Value::String(String::new())));

    open(&mut editor);
    key(&mut editor, KeyCode::Down);
    key(&mut editor, KeyCode::Enter);
    assert_eq!(get(&mut editor, "picked"), Some(Value::String("Bell".into())));
    assert_eq!(get(&mut editor, "cancels"), Some(Value::Number(1.0)), "a pick keeps the preview");
}

/// A `:filterable` menu-button (an add-something trigger with no selected
/// value) takes typed text the same way a filterable dropdown does.
#[test]
fn filterable_menu_button_types_into_its_filter_and_enter_picks_the_first_match() {
    fn find_menu_button(node: &crate::layout::LayoutNode) -> Option<&crate::layout::LayoutNode> {
        if node.widget_type == "menu-button" {
            return Some(node);
        }
        node.children.iter().find_map(find_menu_button)
    }
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def picked (state ""))
            (effect
              (v-stack
                (menu-button :icon "+ add"
                  :options '("prob" "reset" "rand" "grab")
                  :filterable true
                  :width 20
                  :on-change (lambda (v) (set! picked v)))))
            "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 20);
    let button = editor
        .runtime
        .current_layout
        .as_ref()
        .and_then(|layout| find_menu_button(layout))
        .expect("menu-button")
        .clone();
    let col = button.rect.col + button.rect.width * 0.5;
    let row = button.rect.row + button.rect.height * 0.5;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_mouse_precise(
            mouse_event(kind, col.floor() as u16, row.floor() as u16),
            0,
            0,
            30,
            20,
            col,
            row,
        );
    }
    assert!(crate::widget_render::dropdown::is_dropdown_open(button.widget_id));
    for ch in "gr".chars() {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        editor.runtime.eval_str("picked").unwrap(),
        Some(Value::String("grab".into())),
        "typing narrowed the menu to one row and Enter picked it"
    );
    assert!(!crate::widget_render::dropdown::is_dropdown_open(button.widget_id));
}

#[test]
fn first_click_opens_an_unfocused_conditionally_replaced_dropdown() {
    fn find_dropdown(node: &crate::layout::LayoutNode) -> Option<&crate::layout::LayoutNode> {
        if node.widget_type == "dropdown" {
            return Some(node);
        }
        node.children.iter().find_map(find_dropdown)
    }

    fn click(editor: &mut Editor, dropdown: &crate::layout::LayoutNode) {
        let col = dropdown.rect.col + dropdown.rect.width * 0.5;
        let row = dropdown.rect.row + dropdown.rect.height * 0.5;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            editor.handle_mouse_precise(
                mouse_event(kind, col.floor() as u16, row.floor() as u16),
                0,
                0,
                30,
                10,
                col,
                row,
            );
        }
    }

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def dropdown-page (state 0))
            (effect
              (v-stack
                (if (= dropdown-page 0)
                  (subtree :key "synth-dropdown"
                    (dropdown :value "main" :options '("main" "alt")))
                  (subtree :key "mods-dropdown"
                    (dropdown :value "off" :options '("off" "lfo" "env"))))))
            "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 10);

    let old_dropdown = editor
        .runtime
        .current_layout
        .as_ref()
        .and_then(|layout| find_dropdown(layout))
        .expect("initial dropdown")
        .clone();
    click(&mut editor, &old_dropdown);
    assert!(crate::widget_render::dropdown::is_dropdown_open(
        old_dropdown.widget_id
    ));

    editor.runtime_mut().eval_str("(set! dropdown-page 1)").unwrap();
    crate::widget_render::clear_overlay();
    editor.clear_focused_widget();
    let mods_dropdown = editor
        .runtime
        .current_layout
        .as_ref()
        .and_then(|layout| find_dropdown(layout))
        .expect("conditionally shown mods dropdown")
        .clone();
    assert_eq!(
        mods_dropdown.widget_id, old_dropdown.widget_id,
        "the regression requires conditional subtrees to reuse a layout-local widget ID"
    );
    assert_ne!(
        mods_dropdown.subtree_root_id, old_dropdown.subtree_root_id,
        "the replacement dropdowns must retain distinct stable subtree identities"
    );

    click(&mut editor, &mods_dropdown);

    assert_eq!(editor.focused_widget_id(), Some(mods_dropdown.widget_id));
    assert!(
        crate::widget_render::dropdown::is_dropdown_open(mods_dropdown.widget_id),
        "one click must both focus and open a newly shown dropdown instead of closing stale state"
    );
}

#[test]
fn dropdown_outside_click_blurs_trigger_and_another_trigger_opens_immediately() {
    fn click(editor: &mut Editor, node: &crate::layout::LayoutNode) {
        let col = node.rect.col + node.rect.width * 0.5;
        let row = node.rect.row + node.rect.height * 0.5;
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            editor.handle_mouse_precise(
                mouse_event(kind, col.floor() as u16, row.floor() as u16),
                0,
                0,
                30,
                12,
                col,
                row,
            );
        }
    }

    fn register_open_dropdown(editor: &Editor) {
        let layout = editor.runtime.current_layout.as_deref().expect("dropdown layout");
        let _ = crate::widget_render::collect_gpu_primitives(
            layout,
            crate::widget_render::WidgetViewport {
                cell_w: 10.0,
                cell_h: 20.0,
                vp_w: 300.0,
                vp_h: 240.0,
                time_seconds: 0.0,
                focused_widget_id: editor.focused_widget_id(),
                focused_branch: false,
                overlay_viewport_bottom: 12.0,
                scroll_top: 0.0,
                scroll_left: 0.0,
                inherited_hover: false,
            },
            0.0,
            12,
        );
    }

    let _overlay_guard = OverlayClearGuard;
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect
              (v-stack :gap 4
                (dropdown :key "outside-click-first"
                  :width 8 :options '("one" "two") :value "one")
                (dropdown :key "outside-click-second"
                  :width 8 :options '("alpha" "beta") :value "alpha")))
            "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 12);

    let layout = editor.runtime.current_layout.as_ref().expect("dropdown layout");
    let first = super::find_layout_node_by_stable_key(layout, "outside-click-first")
        .expect("first dropdown")
        .clone();
    let second = super::find_layout_node_by_stable_key(layout, "outside-click-second")
        .expect("second dropdown")
        .clone();

    click(&mut editor, &first);
    register_open_dropdown(&editor);
    assert_eq!(editor.focused_widget_id(), Some(first.widget_id));

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 25, 10),
        0,
        0,
        30,
        12,
        25.0,
        10.0,
    );
    assert!(!crate::widget_render::dropdown::is_dropdown_open(first.widget_id));
    assert_eq!(
        editor.focused_widget_id(),
        None,
        "an outside click must blur the dropdown trigger it closes"
    );

    click(&mut editor, &first);
    register_open_dropdown(&editor);
    click(&mut editor, &first);
    assert!(!crate::widget_render::dropdown::is_dropdown_open(first.widget_id));
    assert_eq!(
        editor.focused_widget_id(),
        Some(first.widget_id),
        "clicking the open dropdown's own trigger should close it without blurring it"
    );

    click(&mut editor, &first);
    register_open_dropdown(&editor);
    click(&mut editor, &second);
    assert!(!crate::widget_render::dropdown::is_dropdown_open(first.widget_id));
    assert_eq!(editor.focused_widget_id(), Some(second.widget_id));
    assert!(
        crate::widget_render::dropdown::is_dropdown_open(second.widget_id),
        "the click that closes the first dropdown must open the second dropdown"
    );

    crate::widget_render::dropdown::close_dropdown(second.widget_id);
}

#[test]
fn ctrl_a_moves_to_start_of_line() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abcdef");
    editor.active_buffer_mut().cursor = (0, 4);

    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().cursor, (0, 0));
}

#[test]
fn ctrl_e_moves_to_end_of_line() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abcdef");
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().cursor, (0, 6));
}

#[test]
fn ctrl_f_moves_forward_one_page() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let text = (0..20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    editor.open_scratch_buffer("*test*", &text);
    editor.set_layout_viewport(20, 6);
    editor.active_buffer_mut().cursor = (2, 2);

    editor.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().cursor, (8, 2));
    assert_eq!(editor.active_buffer().scroll_top, 6);
}

#[test]
fn ctrl_b_moves_backward_one_page() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let text = (0..20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    editor.open_scratch_buffer("*test*", &text);
    editor.set_layout_viewport(20, 6);
    editor.active_buffer_mut().cursor = (14, 2);
    editor.active_buffer_mut().scroll_top = 12;

    editor.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().cursor, (8, 2));
    assert_eq!(editor.active_buffer().scroll_top, 6);
}

#[test]
fn ctrl_l_recenters_cursor_without_moving_it() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let text = (0..20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    editor.open_scratch_buffer("*test*", &text);
    editor.set_layout_viewport(20, 6);
    editor.active_buffer_mut().cursor = (10, 2);
    editor.active_buffer_mut().scroll_top = 0;

    editor.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().cursor, (10, 2));
    assert_eq!(editor.active_buffer().scroll_top, 7);
}

#[test]
fn mouse_scroll_does_not_move_cursor_or_snap_back_on_render() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let text = (0..20)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    editor.open_scratch_buffer("*test*", &text);
    editor.set_layout_viewport(20, 6);
    editor.active_buffer_mut().cursor = (0, 0);

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollDown, 1, 1), 1, 1, 20, 6);

    assert_eq!(editor.active_buffer().cursor, (0, 0));
    assert_eq!(editor.active_buffer().scroll_top, 3);

    let _frame = crate::ui::frame::build_render_frame(&mut editor, 20, 6);

    assert_eq!(editor.active_buffer().cursor, (0, 0));
    assert_eq!(editor.active_buffer().scroll_top, 3);
}

#[test]
fn ctrl_s_opens_incremental_search_in_minibuffer() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha beta");

    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));

    assert_eq!(editor.minibuffer_prompt().as_deref(), Some("I-search: "));
}

#[test]
fn incremental_search_moves_cursor_and_ctrl_s_repeats_forward() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha beta alpha beta");

    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().cursor, (0, 0));

    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert_eq!(editor.active_buffer().cursor, (0, 11));

    editor.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert_eq!(editor.active_buffer().cursor, (0, 0));
}

#[test]
fn incremental_search_scrolls_to_match() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let text = (0..20)
        .map(|i| {
            if i == 12 {
                "needle".to_string()
            } else {
                format!("line {i}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    editor.open_scratch_buffer("*test*", &text);
    editor.set_layout_viewport(20, 6);

    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    for c in "needle".chars() {
        editor.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }

    assert_eq!(editor.active_buffer().cursor, (12, 0));
    assert_eq!(editor.active_buffer().scroll_top, 7);
}

#[test]
fn search_escape_restores_original_cursor() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha beta alpha");
    editor.active_buffer_mut().cursor = (0, 7);

    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().cursor, (0, 11));

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().cursor, (0, 7));
    assert_eq!(editor.minibuffer_prompt(), None);
}

#[test]
fn search_arrow_key_exits_search_mode_and_allows_normal_editing() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha beta alpha");

    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().cursor, (0, 11));
    assert_eq!(
        editor.minibuffer_prompt().as_deref(),
        Some("I-search: alpha")
    );

    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().cursor, (0, 12));
    assert_eq!(editor.minibuffer_prompt(), None);

    editor.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "alpha beta azlpha");
}

#[test]
fn search_enter_exits_search_mode_without_editing_buffer() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha beta alpha");

    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));

    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().cursor, (0, 11));
    assert_eq!(editor.active_buffer().text(), "alpha beta alpha");
    assert_eq!(editor.minibuffer_prompt(), None);

    editor.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "alpha beta zalpha");
}

#[test]
fn search_mouse_click_that_moves_cursor_exits_search_mode() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha beta\ngamma delta");

    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    for c in "delta".chars() {
        editor.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(editor.active_buffer().cursor, (1, 6));
    assert!(editor.minibuffer_prompt().is_some());

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 3, 1),
        1,
        1,
        20,
        10,
    );

    assert_eq!(editor.active_buffer().cursor, (0, 2));
    assert_eq!(editor.minibuffer_prompt(), None);
}

#[test]
fn search_mouse_scroll_exits_search_mode() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "one\ntwo\nthree\nfour\nfive");

    editor.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    for c in "five".chars() {
        editor.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(editor.active_buffer().cursor, (4, 0));
    assert!(editor.minibuffer_prompt().is_some());

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollDown, 1, 1), 1, 1, 20, 3);

    assert_eq!(editor.minibuffer_prompt(), None);
}

#[test]
fn meta_period_jumps_to_definition_and_meta_comma_returns() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let defs_id = editor.open_scratch_buffer("*defs*", "(def target 42)\n(def other 9)");
    let callsite_id = editor.open_scratch_buffer("*main*", "(target)");
    editor.set_active_buffer(callsite_id);
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT));

    assert_eq!(editor.active_buffer().id, defs_id);
    assert_eq!(editor.active_buffer().cursor, (0, 5));

    editor.handle_key(KeyEvent::new(KeyCode::Char(','), KeyModifiers::ALT));

    assert_eq!(editor.active_buffer().id, callsite_id);
    assert_eq!(editor.active_buffer().cursor, (0, 1));
}

#[test]
fn meta_period_opens_definition_from_workspace_file() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let dir = std::env::temp_dir().join(format!(
        "eseqlisp-goto-definition-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let defs_path = dir.join("defs.lisp");
    let main_path = dir.join("main.lisp");
    std::fs::write(&defs_path, "(def remote-target 99)\n").unwrap();
    std::fs::write(&main_path, "(remote-target)\n").unwrap();

    editor.open_file_buffer(&main_path).unwrap();
    editor.active_buffer_mut().cursor = (0, 2);

    editor.handle_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT));

    assert_eq!(editor.active_buffer().path.as_ref(), Some(&defs_path));
    assert_eq!(editor.active_buffer().cursor, (0, 5));
}

#[test]
fn meta_period_and_meta_comma_jump_to_and_back_from_definition() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let defs_id = editor.open_scratch_buffer("*defs*", "(def target 42)");
    let callsite_id = editor.open_scratch_buffer("*main*", "(target)");
    editor.set_active_buffer(callsite_id);
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT));

    assert_eq!(editor.active_buffer().id, defs_id);
    assert_eq!(editor.active_buffer().cursor, (0, 5));

    editor.handle_key(KeyEvent::new(KeyCode::Char(','), KeyModifiers::ALT));

    assert_eq!(editor.active_buffer().id, callsite_id);
    assert_eq!(editor.active_buffer().cursor, (0, 1));
}

#[test]
fn ctrl_left_moves_to_previous_word() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc def ghi");
    editor.active_buffer_mut().cursor = (0, 10);

    editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().cursor, (0, 8));
}

#[test]
fn ctrl_right_moves_to_next_word() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc def ghi");
    editor.active_buffer_mut().cursor = (0, 0);

    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().cursor, (0, 3));
}

#[test]
fn alt_left_moves_to_previous_word() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc def ghi");
    editor.active_buffer_mut().cursor = (0, 10);

    editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));

    assert_eq!(editor.active_buffer().cursor, (0, 8));
}

#[test]
fn alt_right_moves_to_next_word() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc def ghi");
    editor.active_buffer_mut().cursor = (0, 0);

    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));

    assert_eq!(editor.active_buffer().cursor, (0, 3));
}

#[test]
fn ctrl_w_deletes_previous_word() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc def ghi");
    editor.active_buffer_mut().cursor = (0, 8);

    editor.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().text(), "abc ghi");
    assert_eq!(editor.active_buffer().cursor, (0, 4));
}

#[test]
fn ctrl_w_kills_active_region() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc def ghi");
    editor.active_buffer_mut().cursor = (0, 0);

    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().text(), " def ghi");
    assert_eq!(editor.active_buffer().cursor, (0, 0));
    assert!(editor.active_region_range().is_none());
}

#[test]
fn backspace_deletes_active_region() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc def");
    editor.active_buffer_mut().cursor = (0, 0);

    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), " def");
    assert_eq!(editor.active_buffer().cursor, (0, 0));
    assert!(editor.active_region_range().is_none());
}

#[test]
fn alt_w_copies_region_and_ctrl_y_yanks_it() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc def");
    editor.active_buffer_mut().cursor = (0, 0);

    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::ALT));
    editor.active_buffer_mut().cursor = (0, 7);
    editor.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().text(), "abc defabc");
}

#[test]
fn platform_copy_shortcuts_copy_region_to_system_clipboard() {
    for modifiers in crate::ui::platform::primary_clipboard_key_modifiers() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor.set_test_clipboard("");
        editor.open_scratch_buffer("*test*", "abc def");
        editor.active_buffer_mut().cursor = (0, 0);

        editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Char('c'), modifiers));

        assert_eq!(editor.test_clipboard(), Some("abc"), "modifiers: {modifiers:?}");
        assert_eq!(editor.active_buffer().text(), "abc def");
        assert_eq!(editor.active_region_range(), Some(((0, 0), (0, 3))));
    }
}

#[test]
fn platform_paste_shortcuts_replace_region_from_system_clipboard() {
    for modifiers in crate::ui::platform::primary_clipboard_key_modifiers() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor.set_test_clipboard("XYZ");
        editor.open_scratch_buffer("*test*", "abc def");
        editor.active_buffer_mut().cursor = (0, 0);

        editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Char('v'), modifiers));

        assert_eq!(editor.active_buffer().text(), "XYZ def", "modifiers: {modifiers:?}");
        assert_eq!(editor.active_buffer().cursor, (0, 3));
        assert!(editor.active_region_range().is_none());
    }
}

#[test]
fn platform_copy_shortcuts_copy_region_in_text_only_mode() {
    for modifiers in crate::ui::platform::primary_clipboard_key_modifiers() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor.set_test_clipboard("");
        editor.open_scratch_buffer("*test*", "abc def");
        editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
        editor.active_buffer_mut().cursor = (0, 0);

        editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Char('c'), modifiers));

        assert_eq!(editor.test_clipboard(), Some("abc"), "modifiers: {modifiers:?}");
        assert_eq!(editor.active_buffer().text(), "abc def");
        assert_eq!(editor.active_region_range(), Some(((0, 0), (0, 3))));
    }
}

#[test]
fn platform_paste_shortcuts_replace_region_in_text_only_mode() {
    for modifiers in crate::ui::platform::primary_clipboard_key_modifiers() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor.set_test_clipboard("XYZ");
        editor.open_scratch_buffer("*test*", "abc def");
        editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
        editor.active_buffer_mut().cursor = (0, 0);

        editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        editor.handle_key(KeyEvent::new(KeyCode::Char('v'), modifiers));

        assert_eq!(editor.active_buffer().text(), "XYZ def", "modifiers: {modifiers:?}");
        assert_eq!(editor.active_buffer().cursor, (0, 3));
        assert!(editor.active_region_range().is_none());
    }
}

#[test]
fn typing_clears_active_mark() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc");
    editor.active_buffer_mut().cursor = (0, 0);

    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(editor.active_region_range().is_some());

    editor.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
    assert!(editor.active_region_range().is_none());
}

#[test]
fn vim_mode_starts_in_normal_and_does_not_insert_plain_keys() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc");

    editor.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "abc");
    assert_eq!(editor.vim_input_mode, VimInputMode::Normal);
}

#[test]
fn space_is_a_leader_in_vim_normal_mode_and_still_types_in_insert_mode() {
    let mut editor = Editor::new(
        Runtime::new(),
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor
        .runtime_mut()
        .eval_str("(def leader-hits 0) (def leader () (set! leader-hits (+ leader-hits 1))) (bind-key \"SPC /\" \"leader\")")
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.open_scratch_buffer("*test*", "abc");
    let hits = |editor: &mut Editor| editor.runtime_mut().eval_str("leader-hits").unwrap();

    // Normal mode: SPC then / runs the binding and types nothing.
    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    assert_eq!(hits(&mut editor), Some(Value::Number(1.0)));
    assert_eq!(editor.active_buffer().text(), "abc");

    // Insert mode: a space and a slash are text, and no chord opens.
    editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), " /abc");
    assert_eq!(hits(&mut editor), Some(Value::Number(1.0)));
}

#[test]
fn vim_insert_mode_accepts_text_and_escape_returns_to_normal() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc");
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::SHIFT));
    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "aZbc");
    assert_eq!(editor.vim_input_mode, VimInputMode::Normal);
}

#[test]
fn vim_escape_is_never_a_chord_prefix() {
    let mut editor = Editor::new(
        Runtime::new(),
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "");
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);

    editor.handle_key(key(KeyCode::Char('i')));
    editor.handle_key(key(KeyCode::Char('a')));
    editor.handle_key(key(KeyCode::Esc));
    // A second, redundant Escape in normal mode must not arm an "ESC …"
    // chord that eats the following command key.
    editor.handle_key(key(KeyCode::Esc));
    editor.handle_key(key(KeyCode::Char('i')));
    assert_eq!(editor.vim_input_mode, VimInputMode::Insert);
    assert!(editor.pending_key.is_none());
    editor.handle_key(key(KeyCode::Char('b')));
    editor.handle_key(key(KeyCode::Esc));
    editor.handle_key(key(KeyCode::Char('a')));
    editor.handle_key(key(KeyCode::Char('c')));
    let mut typed: Vec<char> = editor.active_buffer().text().chars().collect();
    typed.sort();
    assert_eq!(typed, vec!['a', 'b', 'c'], "every key after Escape reached Vim");
}

#[test]
fn vim_normal_mode_supports_basic_motions() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc def\nxyz");

    editor.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().cursor, (0, 4));

    editor.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().cursor, (0, 0));

    editor.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().cursor, (1, 0));

    editor.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().cursor, (0, 0));
}

#[test]
fn vim_gd_jumps_to_definition() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    let defs_id = editor.open_scratch_buffer("*defs*", "(def target 42)");
    let callsite_id = editor.open_scratch_buffer("*main*", "(target)");
    editor.set_active_buffer(callsite_id);
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().id, defs_id);
    assert_eq!(editor.active_buffer().cursor, (0, 5));
    assert_eq!(editor.vim_input_mode, VimInputMode::Normal);
}

#[test]
fn vim_normal_mode_accepts_shifted_motions_without_inserting() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc\ndef");

    editor.handle_key(KeyEvent::new(KeyCode::Char('$'), KeyModifiers::SHIFT));
    assert_eq!(editor.active_buffer().text(), "abc\ndef");
    assert_eq!(editor.active_buffer().cursor, (0, 3));

    editor.handle_key(KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT));
    assert_eq!(editor.active_buffer().text(), "abc\ndef");
    assert_eq!(editor.active_buffer().cursor, (1, 2));
}

#[test]
fn vim_dd_and_p_are_linewise() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "one\ntwo\nthree");
    editor.active_buffer_mut().cursor = (1, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "one\nthree");
    assert_eq!(editor.active_buffer().cursor, (1, 1));

    editor.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "one\nthree\ntwo");
    assert_eq!(editor.active_buffer().cursor, (2, 0));
}

#[test]
fn vim_delete_line_operator_accepts_count_between_keys() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "one\ntwo\nthree\nfour");
    editor.active_buffer_mut().cursor = (1, 0);

    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "one\nfour");
    assert_eq!(editor.active_buffer().cursor, (1, 0));
}

#[test]
fn vim_yank_line_operator_accepts_count_between_keys() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "one\ntwo\nthree\nfour");
    editor.active_buffer_mut().cursor = (1, 0);

    editor.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));

    assert_eq!(
        editor.active_buffer().text(),
        "one\ntwo\ntwo\nthree\nthree\nfour"
    );
    assert_eq!(editor.active_buffer().cursor, (2, 0));
}

#[test]
fn vim_delete_word_operator_accepts_count_between_keys() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "one two three four");

    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "three four");
    assert_eq!(editor.active_buffer().cursor, (0, 0));
}

#[test]
fn vim_dollar_operator_deletes_to_line_end_and_is_undoable() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "one two\nthree");
    editor.active_buffer_mut().cursor = (0, 4);

    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('$'), KeyModifiers::SHIFT));

    assert_eq!(editor.active_buffer().text(), "one \nthree");
    assert_eq!(editor.active_buffer().cursor, (0, 4));

    editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "one two\nthree");
    assert_eq!(editor.active_buffer().cursor, (0, 4));
}

#[test]
fn vim_y_yanks_active_selection() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc def");
    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));

    editor.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    editor.active_buffer_mut().cursor = (0, 7);
    editor.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "abc defabc");
    assert!(editor.active_region_range().is_none());
}

#[test]
fn vim_d_deletes_active_selection() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc def");
    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));

    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), " def");
    assert_eq!(editor.active_buffer().cursor, (0, 0));
    assert!(editor.active_region_range().is_none());
}

#[test]
fn vim_r_replaces_character_under_cursor() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc");
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "axc");
    assert_eq!(editor.active_buffer().cursor, (0, 1));
    assert_eq!(editor.vim_input_mode, VimInputMode::Normal);
}

#[test]
fn vim_r_accepts_shifted_replacement_character() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc");
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT));

    assert_eq!(editor.active_buffer().text(), "aXc");
    assert_eq!(editor.active_buffer().cursor, (0, 1));
}

#[test]
fn vim_escape_clears_selection_before_changing_mode() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc");
    editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(editor.active_region_range().is_some());

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    assert!(editor.active_region_range().is_none());
    assert_eq!(editor.vim_input_mode, VimInputMode::Insert);
}

#[test]
fn vim_undo_and_redo_restore_text_edits() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "abc");
    editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::SHIFT));
    assert_eq!(editor.active_buffer().text(), "Zabc");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "abc");

    editor.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
    assert_eq!(editor.active_buffer().text(), "Zabc");
}

#[test]
fn undo_and_redo_preserve_viewport_when_restored_cursor_is_visible() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    let source = (0..80)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    editor.open_scratch_buffer("*test*", &source);
    editor.set_layout_viewport(20, 10);
    editor.active_buffer_mut().cursor = (45, 0);
    editor.active_buffer_mut().scroll_top = 40;

    editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::SHIFT));
    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), source);
    assert_eq!(editor.active_buffer().scroll_top, 40);

    editor.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().lines[45], "Xline 45");
    assert_eq!(editor.active_buffer().scroll_top, 40);
}

#[test]
fn plain_typing_coalesces_into_one_undo_snapshot() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "");

    editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    for ch in ['a', 'b', 'c'] {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert_eq!(editor.active_buffer().text(), "abc");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "");
}

#[test]
fn cursor_movement_starts_a_new_typing_undo_group() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "");

    editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "ba");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "a");
    editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "");
}

#[test]
fn ctrl_k_deletes_rest_of_line() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc def ghi");
    editor.active_buffer_mut().cursor = (0, 4);

    editor.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().text(), "abc ");
    assert_eq!(editor.active_buffer().cursor, (0, 4));
}

/// `mode-add-completions`: a mode's own names (with signature and docs) are
/// offered in its buffers, and only there.
#[test]
fn mode_completions_are_offered_only_in_that_modes_buffers() {
    let init = r#"
            (define-mode "ctx-mode")
            (mode-add-completions "ctx-mode"
              (list (list "$phase" "$phase" "bar position 0..1" "context")
                    (dict :label "xpose!" :signature "(xpose! st)" :doc "add semitones")))
        "#;
    let runtime = Runtime::with_init_source(init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*ctx*", "");
    editor.runtime_mut().eval_str("(set-buffer-mode \"ctx-mode\")").unwrap();
    editor.refresh_runtime_side_effects();
    for ch in ['(', '+', ' ', '$', 'p'] {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let state = editor.completion_state().expect("completion open");
    let item = state.items.iter().find(|item| item.label == "$phase").expect("$phase offered");
    assert_eq!(item.docs.as_deref(), Some("bar position 0..1"));
    assert_eq!(item.category.as_deref(), Some("context"));
    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "(+ $phase)");

    editor.open_scratch_buffer("*plain*", "");
    for ch in ['(', 'x', 'p', 'o'] {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    assert!(
        editor
            .completion_state()
            .is_none_or(|state| state.items.iter().all(|item| item.label != "xpose!")),
        "other buffers do not see the mode's names"
    );
}

/// Redefining a mode (a Lisp hot reload re-runs its `define-mode`) updates
/// its declared fields but keeps the completions and key bindings other code
/// registered on it; nothing would re-run a lazy registration after a reload.
#[test]
fn mode_redefinition_keeps_completions_and_bindings() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"(define-mode "redef-mode")
               (mode-bind-key "redef-mode" "C-c C-c" "save-buffer")
               (mode-add-completions "redef-mode" (list (list "$beat" "$beat" "beats" "context")))"#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor
        .runtime_mut()
        .eval_str(r#"(define-mode "redef-mode" :on-save "commit")"#)
        .unwrap();
    editor.refresh_runtime_side_effects();

    let mode = editor.mode_registry.get("redef-mode").expect("mode");
    assert_eq!(mode.on_save.as_deref(), Some("commit"), "the redefinition applies");
    assert!(mode.completions.iter().any(|item| item.label == "$beat"), "completions survive");
    assert_eq!(mode.keybindings.get("C-c C-c").map(String::as_str), Some("save-buffer"), "bindings survive");

    editor.open_scratch_buffer("*redef*", "");
    editor.runtime_mut().eval_str("(set-buffer-mode \"redef-mode\")").unwrap();
    editor.refresh_runtime_side_effects();
    for ch in ['(', '+', ' ', '$', 'b'] {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    let state = editor.completion_state().expect("completion open");
    assert!(state.items.iter().any(|item| item.label == "$beat"), "offered after the redefinition");
}

#[test]
fn tab_accepts_completion_from_runtime_symbols() {
    let mut runtime = Runtime::new();
    runtime.register_native("seq-step", |_args, _ctx| Ok(Value::Bool(true)));
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(seq");
    editor.active_buffer_mut().cursor = (0, 4);

    editor.handle_key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE));

    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "(seq-step");
}

#[test]
fn shader_completion_in_defwidget_includes_macros_and_native_forms() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let source = "(defwidget xyz\n  :width 2 :height 2\n  :state (playing)\n  :paint-margin 0.4\n  :shader\n  (sdf";
    editor.open_scratch_buffer("*shader*", source);
    editor.active_buffer_mut().cursor = (5, "  (sdf".len());
    editor.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));

    let completion = editor.completion_state().expect("SDF completion");
    for name in [
        "sdf/layer", "sdf/fill", "sdf/paint", "sdf/region", "sdf/stroke",
        "sdf/ellipse", "sdf/stroke-px", "sdf/rounded-rect", "sdf/scale",
        "sdf/disclosure-right",
    ] {
        let item = completion.items.iter().find(|item| item.label == name)
            .unwrap_or_else(|| panic!("missing {name}"));
        assert!(item.signature.is_some(), "missing signature for {name}");
    }

    for (prefix, suffix, expected, signature) in [
        ("sdf/la", 'y', "sdf/layer", "(sdf/layer shape ...)"),
        ("sdf/rounded-", 'r', "sdf/rounded-rect", "(sdf/rounded-rect w h r)"),
        ("sdf/disclosure-", 'r', "sdf/disclosure-right", "(sdf/disclosure-right)"),
    ] {
        let source = format!("(defwidget xyz :shader ({prefix}");
        editor.open_scratch_buffer("*accept-shader*", &source);
        editor.active_buffer_mut().cursor = (0, source.len());
        editor.handle_key(KeyEvent::new(KeyCode::Char(suffix), KeyModifiers::NONE));
        let completion = editor.completion_state().expect("shader prefix completion");
        assert_eq!(completion.items.len(), 1);
        assert_eq!(completion.items[0].signature.as_deref(), Some(signature));
        editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(editor.active_buffer().text(), format!("(defwidget xyz :shader ({expected}"));
    }
}

#[test]
fn shader_completion_keywords_follow_defwidget_and_nested_material_context() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    for (source, keywords) in [
        ("(defwidget xyz\n  :width 2 :height 2\n  :state (playing)\n  ",
            &[":width", ":height", ":state", ":paint-margin", ":shader", ":animates"][..]),
        ("(defwidget xyz :shader (sdf/fill (sdf/rounded-rect width width 0.06)\n  (material ",
            &[":color", ":shadow", ":lighting"][..]),
        ("(defwidget xyz :shader (sdf/fill (sdf/circle 1)\n  (material :color (rgba 1 1 1 1) :shadow (shadow ",
            &[":color", ":blur", ":offset", ":spread"][..]),
        ("(defwidget xyz :shader (sdf/fill (sdf/circle 1)\n  (material :color :accent :lighting (lighting ",
            &[":edge-min", ":edge-max", ":eps", ":light", ":shininess", ":bump"][..]),
    ] {
        editor.open_scratch_buffer("*shader-keywords*", source);
        let row = editor.active_buffer().lines.len() - 1;
        let col = editor.active_buffer().lines[row].len();
        editor.active_buffer_mut().cursor = (row, col);
        editor.handle_key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));
        let completion = editor.completion_state()
            .unwrap_or_else(|| panic!("missing keyword completion in {source}"));
        let mut actual = completion.items.iter().map(|item| item.label.as_str()).collect::<Vec<_>>();
        let mut expected = keywords.to_vec();
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(actual, expected, "keyword context in {source}");
    }

    let source = "(defwidget xyz :state (playing) :paint-";
    editor.open_scratch_buffer("*accept-keyword*", source);
    editor.active_buffer_mut().cursor = (0, source.len());
    editor.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "(defwidget xyz :state (playing) :paint-margin");
}

#[test]
fn highlighting_reuses_unchanged_text_and_invalidates_each_input() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*highlight-cache*", "(new-symbol 1)\n; second line");
    let first = editor.active_highlight_spans_for_visible(0, 1);
    editor.active_buffer_mut().cursor = (0, 2);
    assert!(Rc::ptr_eq(&first, &editor.active_highlight_spans_for_visible(0, 1)),
        "cursor movement must not retokenize text");
    editor.runtime_mut().eval_str("(def new-symbol 42)").unwrap();
    let defined = editor.active_highlight_spans_for_visible(0, 1);
    assert!(!Rc::ptr_eq(&first, &defined));
    assert_ne!(first, defined, "evaluating a definition updates token classification");
    let vocabulary = editor.active_leaf().highlight_cache.as_ref().unwrap().vocabulary.clone();
    let scrolled = editor.active_highlight_spans_for_visible(1, 1);
    assert!(Rc::ptr_eq(&vocabulary, &editor.active_leaf().highlight_cache.as_ref().unwrap().vocabulary));
    assert_ne!(defined, scrolled);
    editor.active_buffer_mut().set_text("; edited\n; second line");
    let edited = editor.active_highlight_spans_for_visible(0, 1);
    assert_ne!(defined, edited);
    editor.active_buffer_mut().mode = BufferMode::DGenLisp;
    let mode = editor.active_highlight_spans_for_visible(0, 1);
    assert!(!Rc::ptr_eq(&edited, &mode));
    editor.open_scratch_buffer("*other-highlight*", "42");
    assert_ne!(mode, editor.active_highlight_spans_for_visible(0, 1));
    assert!(editor.active_highlight_spans_for_visible(usize::MAX, 2).is_empty());
}

#[test]
#[ignore = "manual release timing; compares identical visible text against the uncached path"]
fn unchanged_highlighting_performance_probe() {
    use std::time::Instant;
    use crate::mode::highlight_lines;
    let mut runtime = Runtime::new();
    for i in 0..4000 { runtime.eval_str(&format!("(def benchmark-symbol-{i} {i})")).unwrap(); }
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*highlight-probe*", &"(benchmark-symbol-2000 12)\n".repeat(200));
    editor.active_highlight_spans_for_visible(0, 50);
    let start = Instant::now();
    for _ in 0..500 {
        let symbols = editor.runtime_mut().completion_symbols().as_ref().clone();
        let buffer = editor.active_buffer();
        std::hint::black_box(highlight_lines(&buffer.mode, buffer.lines[..50].iter(), &symbols, buffer));
    }
    let uncached = start.elapsed();
    let start = Instant::now();
    for _ in 0..500 { std::hint::black_box(editor.active_highlight_spans_for_visible(0, 50)); }
    eprintln!("highlight probe: 500 frames uncached={uncached:?} cached={:?}", start.elapsed());
}

#[test]
fn evaluated_symbols_refresh_active_and_inactive_text_frames_and_gpu_keys() {
    for inactive in [false, true] {
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.open_scratch_buffer("*highlight-target*", "(future-highlight-symbol 1)");
        let target_buffer = editor.active_buffer_idx();
        if inactive {
            editor.open_scratch_buffer("*other*", "");
            editor.split_active_tile(crate::tile::SplitDir::Vertical, target_buffer).unwrap();
        }
        let observe = |editor: &mut Editor| {
            let tiled = crate::ui::frame::build_tiled_render_frame_borderless(editor, 100, 20);
            let frame = tiled.tiles.iter().find(|tile| tile.frame.buffer_name == "*highlight-target*").unwrap();
            assert_eq!(frame.is_active, !inactive);
            (frame.frame.text_cache_key, frame.frame.lines.iter().flatten().map(|cell| cell.style).collect::<Vec<_>>())
        };
        let first = observe(&mut editor);
        assert_eq!(first, observe(&mut editor));
        editor.runtime_mut().eval_str("(def future-highlight-symbol 42)").unwrap();
        let evaluated = observe(&mut editor);
        assert_ne!(first.0, evaluated.0, "GPU text cache must observe symbol changes");
        assert_ne!(first.1, evaluated.1, "visible token colors must update");
    }
}

#[test]
fn def_header_docs_reach_completion_and_clear_on_redefinition() {
    let mut runtime = Runtime::new();
    runtime.completion_metadata();
    runtime
        .eval_str(
            r#"(def palette-pick (theme)
                 :doc "Pick a theme.
Second line."
                 :command "Change Theme"
                 (str "picked " theme))"#,
        )
        .unwrap();
    let metadata = &runtime.completion_metadata()["palette-pick"];
    assert_eq!(metadata.signature, "(palette-pick theme)");
    assert_eq!(metadata.docs, "Pick a theme.\nSecond line.");
    let header = runtime.definition_header("palette-pick").expect("header");
    assert_eq!(header.command.as_deref(), Some("Change Theme"));
    // The header compiles to nothing: the body still runs and returns.
    assert_eq!(
        runtime.eval_str(r#"(palette-pick "dark")"#).unwrap(),
        Some(Value::String("picked dark".into()))
    );

    runtime.eval_str("(def palette-pick (theme) theme)").unwrap();
    assert!(runtime.definition_header("palette-pick").is_none());
    assert!(!runtime.completion_metadata().contains_key("palette-pick"));

    runtime.eval_str(r#"(module palette-demo)
(def pick () :doc "Module pick." 1)"#).unwrap();
    assert_eq!(runtime.completion_metadata()["palette-demo/pick"].docs, "Module pick.");
    assert!(runtime.definition_header("palette-demo/pick").is_some());
}

#[test]
fn redefining_a_documented_function_as_a_value_drops_its_header() {
    let mut runtime = Runtime::new();
    runtime.eval_str(r#"(def doc-then-value () :doc "Doc." 1)"#).unwrap();
    assert!(runtime.definition_header("doc-then-value").is_some());
    runtime.eval_str("(def doc-then-value 3)").unwrap();
    assert!(runtime.definition_header("doc-then-value").is_none());
    assert!(!runtime.completion_metadata().contains_key("doc-then-value"));
}

#[test]
fn mx_is_the_minibuffer_prompt_not_the_palette() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.runtime_mut().eval_str(r#"(def zz-thing () :command "Alpha Thing" 1) (def aa-plain () 3)"#).unwrap();
    let candidates = editor.collect_mx_candidates();
    let mut sorted = candidates.clone();
    sorted.sort();
    assert_eq!(candidates, sorted, "plain sorted names, commands not hoisted");
    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT));
    assert!(editor.palette_frame().is_none(), "M-x does not open the palette");
    assert_eq!(editor.minibuffer_prompt().as_deref(), Some("M-x "));
}

#[test]
fn def_header_errors_fail_the_load() {
    let mut runtime = Runtime::new();
    assert!(runtime.eval_str("(def bad-doc () :doc 3 (+ 1 2))").is_err());
}

#[test]
fn describe_function_shows_header_in_help_buffer() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"(def add-instrument (instrument-type)
                 :doc "Add a track playing an instrument."
                 :command "Add Instrument"
                 :choices instrument-choices
                 instrument-type)"#,
        )
        .unwrap();
    editor.describe_function("add-instrument");
    let buffer = editor.active_buffer();
    assert_eq!(buffer.name, "*Help*");
    assert!(buffer.read_only);
    assert_eq!(
        buffer.text(),
        "(add-instrument instrument-type)\n\nAdd a track playing an instrument.\n\n\
         Command: Add Instrument\nChoice: Instrument Type\n"
    );
    assert!(editor.collect_mx_candidates().iter().any(|name| name == "describe-function"));
}

#[test]
fn macro_completion_refreshes_names_and_signatures_after_evaluation() {
    let mut runtime = Runtime::new();
    // Populate both caches before adding macros from another source buffer.
    runtime.completion_symbols();
    runtime.completion_metadata();
    runtime.eval_str("(defmacro completion-wrap (value &rest body) `(do ,value ,@body))").unwrap();
    assert!(runtime.completion_symbols().iter().any(|name| name == "completion-wrap"));
    assert_eq!(runtime.completion_metadata()["completion-wrap"].signature,
        "(completion-wrap value &rest body)");

    runtime.eval_str("(defmacro completion-wrap (value) value)").unwrap();
    assert_eq!(runtime.completion_metadata()["completion-wrap"].signature,
        "(completion-wrap value)");

    runtime.eval_str("(module completion-demo)\n(defmacro wrap (value) value)").unwrap();
    assert!(runtime.completion_symbols().iter().any(|name| name == "completion-demo/wrap"));
    assert_eq!(runtime.completion_metadata()["completion-demo/wrap"].signature,
        "(completion-demo/wrap value)");
}

#[test]
fn import_completion_discovers_all_configured_roots_and_accepts_dotted_names() {
    let dir = hot_reload_temp_dir("eseqlisp-import-completion");
    let user = dir.join("user");
    let package = dir.join("package");
    let factory = dir.join("factory");
    std::fs::create_dir_all(user.join("local")).unwrap();
    std::fs::create_dir_all(&package).unwrap();
    std::fs::create_dir_all(factory.join("ui")).unwrap();
    std::fs::write(
        user.join("local/tools.lisp"),
        "(module local.tools)\n(export tool)\n(def tool 1)",
    )
    .unwrap();
    std::fs::write(
        package.join("core.lisp"),
        "(module alez.jaki.core)\n(export core)\n(def core 1)",
    )
    .unwrap();
    std::fs::write(
        package.join("surface.lisp"),
        "(module alez.jaki.surface)\n(export surface)\n(def surface 1)",
    )
    .unwrap();
    std::fs::write(
        factory.join("ui/mixer.lisp"),
        "(module eseq.mixer)\n(export mixer)\n(def mixer 1)",
    )
    .unwrap();

    let mut runtime = Runtime::new();
    runtime.set_scoped_module_load_path(vec![
        crate::ModuleLoadRoot { path: user, module_prefix: None },
        crate::ModuleLoadRoot {
            path: package.clone(),
            module_prefix: Some("alez.jaki".to_string()),
        },
        crate::ModuleLoadRoot { path: factory, module_prefix: None },
    ]);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(import");
    editor.active_buffer_mut().cursor = (0, "(import".len());

    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    let labels = editor
        .completion_state()
        .expect("empty import completion")
        .items
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>();
    assert!(labels.contains(&"alez.jaki"));
    assert!(labels.contains(&"alez.jaki.core"));
    assert!(labels.contains(&"alez.jaki.surface"));
    assert!(labels.contains(&"local.tools"));
    assert!(labels.contains(&"eseq.mixer"));

    // The filesystem walk is cached: changing the root does not alter the
    // popup on each subsequent keystroke.
    std::fs::remove_file(package.join("core.lisp")).unwrap();
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(
        editor
            .completion_state()
            .expect("cached package completion")
            .items
            .iter()
            .any(|item| item.label == "alez.jaki.core")
    );

    editor.open_scratch_buffer("*accept*", "(import alez.jaki.c");
    editor.active_buffer_mut().cursor = (0, "(import alez.jaki.c".len());
    editor.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "(import alez.jaki.core");

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn tab_accepts_contextual_box_keyword_completion() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(box :back");
    editor.active_buffer_mut().cursor = (0, "(box :back".len());

    editor.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "(box :background");
}

#[test]
fn typing_bare_colon_opens_box_keyword_completion() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(box ");
    editor.active_buffer_mut().cursor = (0, "(box ".len());

    editor.handle_key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));

    let completion = editor.completion_state().expect("box keyword completion");
    assert!(completion.items.iter().any(|item| item.label == ":background"));
    assert!(completion.items.iter().any(|item| item.label == ":on-click"));
}

#[test]
fn bare_colon_opens_keyword_completion_for_common_widget_families() {
    for (form, expected_keyword) in [
        ("button", ":on-click"),
        ("slider", ":on-change"),
        ("hslider", ":haptic-value"),
        ("vslider", ":origin"),
        ("number-picker", ":decimals"),
        ("dropdown", ":options"),
        ("menu-button", ":options"),
        ("select", ":options"),
        ("v-stack", ":justify"),
        ("h-stack", ":justify"),
        ("label", ":font-size"),
        ("text-input", ":placeholder"),
        ("textbox", ":max-lines"),
    ] {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        let source = format!("({form} ");
        editor.open_scratch_buffer("*test*", &source);
        editor.active_buffer_mut().cursor = (0, source.len());

        editor.handle_key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE));

        let completion = editor
            .completion_state()
            .unwrap_or_else(|| panic!("{form} keyword completion"));
        assert!(
            completion.items.iter().any(|item| item.label == expected_keyword),
            "{form} should offer {expected_keyword}"
        );
    }
}

#[test]
fn widget_aliases_share_canonical_keyword_metadata() {
    let runtime = Runtime::new();
    let metadata = runtime.symbol_metadata();

    assert_eq!(metadata["slider"].keyword_args, metadata["hslider"].keyword_args);
    assert_eq!(metadata["dropdown"].keyword_args, metadata["menu-button"].keyword_args);
    assert_eq!(metadata["dropdown"].keyword_args, metadata["select"].keyword_args);
}

#[test]
fn vim_normal_mode_tab_still_accepts_completion() {
    let mut runtime = Runtime::new();
    runtime.register_native("seq-step", |_args, _ctx| Ok(Value::Bool(true)));
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            vim_mode: true,
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "(seq-");
    editor.active_buffer_mut().cursor = (0, 5);

    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "(seq-step");
}

#[test]
fn tab_indents_current_line_when_no_completion_matches() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(if test\n:4t)");
    editor.active_buffer_mut().cursor = (1, 0);

    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "(if test\n  :4t)");
    assert_eq!(editor.active_buffer().cursor, (1, 2));
}

#[test]
fn enter_inserts_lisp_indentation() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(if test)");
    editor.active_buffer_mut().cursor = (0, 8);

    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "(if test\n  )");
    assert_eq!(editor.active_buffer().cursor, (1, 2));
}

#[test]
fn scratch_mode_defaults_to_eseqlisp() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer_with_mode("*dsp*", "(param freq 440)", BufferMode::DGenLisp);

    assert_eq!(editor.active_buffer().mode, BufferMode::DGenLisp);
}

#[test]
fn valid_patcher_payload_updates_read_only_emitted_source_buffer() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let path = "/tmp/eseq/example/dsp.lisp";
    let source = "(def out (out 1 0))";
    let payload = Value::Map(HashMap::from([
        (
            "status".to_string(),
            Rc::new(RefCell::new(Value::Keyword("valid".to_string()))),
        ),
        (
            "path".to_string(),
            Rc::new(RefCell::new(Value::String(path.to_string()))),
        ),
        (
            "source".to_string(),
            Rc::new(RefCell::new(Value::String(source.to_string()))),
        ),
    ]));

    let id = editor
        .sync_patcher_emitted_source_buffer(&[payload])
        .expect("valid patcher payload should create emitted source buffer");
    let buffer = editor
        .buffers
        .iter()
        .find(|buffer| buffer.id == id)
        .expect("emitted source buffer");

    assert_eq!(
        buffer.name,
        crate::widget_render::patcher::emitted_source_buffer_name(path)
    );
    assert_eq!(buffer.text(), source);
    assert_eq!(buffer.mode, BufferMode::DGenLisp);
    assert!(buffer.read_only);
    assert!(!buffer.dirty);
}

#[test]
fn tab_from_patcher_buffer_toggles_emitted_source_split() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let path = temp_file_path("patcher-source-split-toggle");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();
    let path = path.to_string_lossy().to_string();
    let patcher_id = editor.open_scratch_buffer("*patcher*", "");
    let patcher_tree = Value::Map(HashMap::from([
        (
            "type".to_string(),
            Rc::new(RefCell::new(Value::String("patcher".to_string()))),
        ),
        (
            "path".to_string(),
            Rc::new(RefCell::new(Value::String(path.clone()))),
        ),
    ]));
    editor
        .active_buffer_mut()
        .set_widget_tree(Some(patcher_tree), Some(patcher_id));
    let emitted_id = editor.upsert_read_only_scratch_buffer_with_mode(
        &crate::widget_render::patcher::emitted_source_buffer_name(&path),
        "(def out (out 1 0))",
        BufferMode::DGenLisp,
    );
    assert_ne!(patcher_id, emitted_id);
    editor.set_active_buffer(patcher_id);
    assert_eq!(editor.active_buffer().id, patcher_id);
    assert!(editor.patcher_source_tab_available());

    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().id, patcher_id);
    assert_eq!(editor.tile_root.leaf_count(), 2);
    assert!(
        editor.tile_root.leaf_ids().into_iter().any(|tile_id| {
            editor
                .tile_root
                .find_leaf(tile_id)
                .and_then(|leaf| editor.buffers.get(leaf.buffer_idx))
                .is_some_and(|buffer| buffer.id == emitted_id)
        }),
        "source buffer should be visible in a sibling tile"
    );

    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().id, patcher_id);
    assert_eq!(editor.tile_root.leaf_count(), 1);
}

#[test]
fn tab_from_split_patcher_source_tile_hides_source_and_returns_to_patcher() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let path = temp_file_path("patcher-source-split-hide-from-source");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();
    let path = path.to_string_lossy().to_string();
    let patcher_id = editor.open_scratch_buffer("*patcher*", "");
    editor.set_layout_viewport(40, 12);
    editor
        .runtime
        .eval_str(&format!(
            r#"
                (effect
                  (patcher
                    :height 10
                    :intent :effect
                    :path "{}"))
                "#,
            path
        ))
        .unwrap();
    editor.set_layout_viewport(40, 12);

    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(editor.tile_root.leaf_count(), 2);

    let emitted_name = crate::widget_render::patcher::emitted_source_buffer_name(&path);
    let source_tile = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|tile_id| {
            editor
                .tile_root
                .find_leaf(*tile_id)
                .and_then(|leaf| editor.buffers.get(leaf.buffer_idx))
                .is_some_and(|buffer| buffer.name == emitted_name)
        })
        .expect("source tile should be visible");
    editor.switch_active_tile(source_tile);
    assert_eq!(editor.active_buffer().name, emitted_name);

    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().id, patcher_id);
    assert_eq!(editor.tile_root.leaf_count(), 1);
}

#[test]
fn upsert_patcher_emitted_source_buffer_preserves_active_buffer() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let path = temp_file_path("patcher-host-toggle");
    editor.open_scratch_buffer("*instrument-patcher:test*", "");
    let other_id = editor.open_scratch_buffer("*samples*", "");

    let source_buffer_name = editor
        .upsert_patcher_emitted_source_buffer(
            "*instrument-patcher:test*",
            &path,
            "(def out (out 1 0))",
        )
        .expect("upsert should create emitted source buffer");

    assert_eq!(editor.active_buffer().id, other_id);
    assert_eq!(
        source_buffer_name,
        crate::widget_render::patcher::emitted_source_buffer_name(&path.to_string_lossy())
    );
    let source_buffer = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == source_buffer_name)
        .expect("source buffer");
    assert!(source_buffer.read_only);
}

#[test]
fn cursor_movement_closes_completion_popup() {
    let mut runtime = Runtime::new();
    runtime.register_native("seq-step", |_args, _ctx| Ok(Value::Bool(true)));
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(seq");
    editor.active_buffer_mut().cursor = (0, 4);

    editor.handle_key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE));
    assert!(editor.completion_state().is_some());

    editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    assert!(editor.completion_state().is_none());
}

#[test]
fn key_release_does_not_close_completion_popup() {
    let mut runtime = Runtime::new();
    runtime.register_native("seq-step", |_args, _ctx| Ok(Value::Bool(true)));
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(seq");
    editor.active_buffer_mut().cursor = (0, 4);

    editor.handle_key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE));
    assert!(editor.completion_state().is_some());

    editor.handle_key(KeyEvent {
        code: KeyCode::Char('-'),
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Release,
        state: KeyEventState::NONE,
    });

    assert_eq!(editor.active_buffer().text(), "(seq-");
    assert!(editor.completion_state().is_some());
}

#[test]
fn typing_exact_special_form_keeps_completion_popup_open() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(");
    editor.active_buffer_mut().cursor = (0, 1);

    for ch in ['d', 'e', 'f'] {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }

    assert_eq!(editor.active_buffer().text(), "(def");
    assert!(editor.completion_state().is_some());
    assert!(
        editor
            .completion_state()
            .unwrap()
            .items
            .iter()
            .any(|item| item.label == "def")
    );
}

#[test]
fn no_op_runtime_side_effect_refresh_keeps_completion_popup_open() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(");
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
    assert!(editor.completion_state().is_some());

    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().text(), "(de");
    assert!(editor.completion_state().is_some());
}

#[test]
fn no_op_runtime_side_effect_refresh_does_not_resync_committed_widget_snapshot() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def level (state 0))
            (effect
              (hslider :min 0 :max 1 :value level :on-change |v| (set! level v)))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    assert!(editor.active_buffer().committed_ui_snapshot.is_some());

    let widget_tree_revision = editor.active_buffer().widget_tree_revision;
    let committed_ui_revision = editor.active_buffer().committed_ui_revision;
    editor.refresh_runtime_side_effects();

    assert_eq!(
        editor.active_buffer().widget_tree_revision,
        widget_tree_revision
    );
    assert_eq!(
        editor.active_buffer().committed_ui_revision,
        committed_ui_revision
    );
}

#[test]
fn completion_scrolls_to_keep_selection_visible() {
    let mut runtime = Runtime::new();
    for name in [
        "seq-a", "seq-b", "seq-c", "seq-d", "seq-e", "seq-f", "seq-g", "seq-h", "seq-i",
    ] {
        runtime.register_native(name, |_args, _ctx| Ok(Value::Bool(true)));
    }
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(seq");
    editor.active_buffer_mut().cursor = (0, 4);

    editor.handle_key(KeyEvent::new(KeyCode::Char('-'), KeyModifiers::NONE));
    for _ in 0..8 {
        editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }

    let completion = editor.completion_state().unwrap();
    assert_eq!(completion.selected, 8);
    assert_eq!(completion.scroll, 1);
}

#[test]
fn tab_accepts_dotted_completion_from_runtime_maps() {
    let mut runtime = Runtime::new();
    let mut fields = HashMap::new();
    fields.insert(
        "feedback".to_string(),
        Rc::new(RefCell::new(Value::Number(0.0))),
    );
    runtime.set_global_value("MODUM_DELAY", Value::Map(fields));
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(MODUM_DELAY.");
    editor.active_buffer_mut().cursor = (0, "(MODUM_DELAY.".len());

    editor.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));

    editor.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().text(), "(MODUM_DELAY.feedback");
}

#[test]
fn map_results_are_shown_in_minibuffer() {
    let init = r#"
            (def eval-sexp ()
              (eval (s-expression-at-cursor)))
            (bind-key "C-x C-e" "eval-sexp")
        "#;
    let mut runtime = Runtime::new();
    runtime.register_native("return-map", |_args, _ctx| {
        let mut map = HashMap::new();
        map.insert(
            "step".to_string(),
            Rc::new(RefCell::new(Value::Number(1.0))),
        );
        Ok(Value::Map(map))
    });
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "(return-map)");
    editor.active_buffer_mut().cursor = (0, "(return-map)".len());

    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));

    let minibuffer = editor.minibuffer.unwrap_or_default();
    assert!(minibuffer.contains("step"));
}

#[test]
fn eval_updates_after_buffer_contents_change() {
    let init = r#"
            (def eval-sexp ()
              (eval (s-expression-at-cursor)))
            (bind-key "C-x C-e" "eval-sexp")
        "#;
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer("*test*", "(+ 5 10)");
    editor.active_buffer_mut().cursor = (0, "(+ 5 10)".len());

    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
    assert_eq!(editor.minibuffer.as_deref(), Some("15"));

    editor.active_buffer_mut().set_text("(+ 100 100)");
    editor.active_buffer_mut().cursor = (0, "(+ 100 100)".len());

    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
    assert_eq!(editor.minibuffer.as_deref(), Some("200"));
}

#[test]
fn load_buffer_reloads_active_file_from_disk() {
    let path = temp_file_path("load-buffer");
    fs::write(&path, "(+ 1 2)\n").unwrap();

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_file_buffer(&path).unwrap();
    editor.active_buffer_mut().cursor = (0, 0);
    editor.active_buffer_mut().insert_char(';');
    assert!(editor.active_buffer().dirty);

    editor.runtime_mut().eval_str("(load-buffer)").unwrap();
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().text(), "(+ 1 2)\n");
    assert!(!editor.active_buffer().dirty);
    let expected = format!("Loaded {}", path.display());
    assert_eq!(editor.minibuffer.as_deref(), Some(expected.as_str()));

    let _ = fs::remove_file(path);
}

#[test]
fn load_buffer_errors_for_non_file_backed_buffer() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*test*", "(+ 1 2)");

    editor.runtime_mut().eval_str("(load-buffer)").unwrap();
    editor.refresh_runtime_side_effects();

    let minibuffer = editor.minibuffer.unwrap_or_default();
    assert!(minibuffer.contains("buffer is not file-backed"));
}

#[test]
fn movement_clears_minibuffer_message() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc");
    editor.minibuffer = Some("15".to_string());
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));

    assert_eq!(editor.minibuffer, None);
}

#[test]
fn transient_minibuffer_message_expires_without_input() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());

    editor.show_transient_message("view: text");
    editor.minibuffer_expires_at =
        Some(std::time::Instant::now() - std::time::Duration::from_millis(1));
    editor.clear_needs_redraw();

    editor.update_timers();

    assert_eq!(editor.minibuffer, None);
    assert!(editor.needs_redraw());
}

#[test]
fn buffer_saved_host_event_shows_success_toast_that_expires_without_input() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let buffer_id = editor.active_buffer().id;

    editor.handle_host_event(crate::host::HostEvent::BufferSaved {
        buffer_id,
        path: std::path::PathBuf::from("/tmp/songs/demo.lisp"),
    });

    // The minibuffer keeps its full-path message; the toast is additive.
    assert_eq!(editor.minibuffer.as_deref(), Some("Saved /tmp/songs/demo.lisp"));
    let toast = editor.toast().expect("save toast");
    assert_eq!(toast.message, "Saved demo.lisp");
    assert_eq!(toast.kind, crate::host::ToastKind::Success);
    let frame = crate::frame::build_tiled_render_frame_borderless(&mut editor, 80, 24);
    assert_eq!(
        frame.toast,
        Some(crate::backend::ToastFrame {
            message: "Saved demo.lisp".to_string(),
            kind: crate::host::ToastKind::Success,
            action_label: None,
            closable: false,
            progress: None,
            elapsed_s: 0.0,
        })
    );

    // A success toast survives unrelated keys and clears on its own timer.
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(editor.toast().is_some());
    editor.toast.as_mut().unwrap().expires_at = Some(
        std::time::Instant::now() - std::time::Duration::from_millis(1));
    editor.clear_needs_redraw();
    editor.update_timers();
    assert!(editor.toast().is_none());
    assert!(editor.needs_redraw(), "expiry must request the frame that erases the toast");
    let frame = crate::frame::build_tiled_render_frame_borderless(&mut editor, 80, 24);
    assert_eq!(frame.toast, None);
}

#[test]
fn sticky_toast_action_and_close_are_clickable_and_never_expire() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    fn click(editor: &mut Editor, col: f32, row: f32) {
        for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
            let mouse = MouseEvent { kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE };
            editor.handle_tiled_mouse_precise(mouse, col, row, 0);
        }
    }
    let reveal = crate::host::HostCommand::Custom {
        name: "reveal-path".to_string(),
        payload: crate::Value::String("/tmp/take.wav".to_string()),
    };
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.show_sticky_toast(
        "Saved take.wav",
        crate::host::ToastKind::Success,
        Some(crate::editor::ToastAction { label: "Show in Finder".to_string(), command: reveal.clone() }),
    );
    let frame = crate::frame::build_tiled_render_frame_borderless(&mut editor, 120, 40);
    let toast = frame.toast.expect("sticky toast frame");
    assert_eq!(toast.action_label.as_deref(), Some("Show in Finder"));
    assert!(toast.closable);
    let place = crate::backend::toast_placement(&toast, 120, 40).unwrap();
    let row = place.text_row as f32 + 0.5;

    // No timer and no keypress clears it.
    editor.toast.as_mut().unwrap().expires_at = None;
    editor.update_timers();
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(editor.toast().is_some());

    // A click on the panel body is swallowed but keeps the toast.
    editor.drain_host_commands();
    click(&mut editor, place.icon_col as f32 + 0.5, row);
    assert!(editor.toast().is_some());
    assert!(editor.drain_host_commands().is_empty());

    // The link queues its command and dismisses.
    click(&mut editor, place.action_col.unwrap() as f32 + 0.5, row);
    assert!(editor.toast().is_none());
    assert_eq!(editor.drain_host_commands(), vec![reveal.clone()]);

    // The close button dismisses without running the action.
    editor.show_sticky_toast("Saved take.wav", crate::host::ToastKind::Success,
        Some(crate::editor::ToastAction { label: "Show in Finder".to_string(), command: reveal }));
    crate::frame::build_tiled_render_frame_borderless(&mut editor, 120, 40);
    click(&mut editor, place.close_col.unwrap() as f32 + 0.5, row);
    assert!(editor.toast().is_none());
    assert!(editor.drain_host_commands().is_empty());
}

#[test]
fn loading_toast_updates_in_place_animates_and_passes_clicks_through() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.show_loading_toast("Loading demo", Some(0.1));
    let started = editor.toast.as_ref().unwrap().started_at;
    editor.show_loading_toast("Loading demo · track 2/4", Some(0.5));
    let toast = editor.toast().expect("loading toast");
    assert_eq!(toast.message, "Loading demo · track 2/4");
    assert_eq!(toast.progress, Some(0.5));
    assert_eq!(toast.started_at, started, "an update must not restart the spinner");

    let frame = crate::frame::build_tiled_render_frame_borderless(&mut editor, 120, 40)
        .toast
        .expect("loading toast frame");
    assert_eq!(frame.kind, crate::host::ToastKind::Loading);
    assert_eq!(frame.progress, Some(0.5));
    assert!(!frame.closable, "loading toasts have no close button");
    assert!(editor.toast_animating());

    // Keys and timers leave it up; the spinner keeps requesting frames.
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.toast.as_mut().unwrap().started_at -= std::time::Duration::from_millis(100);
    editor.clear_needs_redraw();
    editor.update_timers();
    assert!(editor.toast().is_some());
    assert!(editor.needs_redraw(), "the spinner must request its next frame");

    // A click on the panel reaches the tile underneath.
    let place = crate::backend::toast_placement(&frame, 120, 40).unwrap();
    let (col, row) = (place.text_col as f32 + 0.5, place.text_row as f32 + 0.5);
    let mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col as u16,
        row: row as u16,
        modifiers: KeyModifiers::NONE,
    };
    assert!(!editor.handle_toast_mouse(mouse, col, row));

    // A result toast replaces it; dismiss_loading_toast then leaves that alone.
    editor.show_toast("Loaded demo", crate::host::ToastKind::Success);
    editor.dismiss_loading_toast();
    assert_eq!(editor.toast().map(|toast| toast.kind), Some(crate::host::ToastKind::Success));
    assert!(!editor.toast_animating());
}

#[test]
fn save_buffer_command_and_native_show_save_toasts() {
    let dir = hot_reload_temp_dir("eseqlisp-save-buffer-toast");
    let path = dir.join("demo.lisp");
    std::fs::write(&path, "(+ 1 2)\n").unwrap();
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_file_buffer(&path).unwrap();

    // The `save-buffer` builtin (Ctrl+S).
    editor.run_command("save-buffer");
    let toast = editor.toast().expect("save-buffer toast");
    assert_eq!(toast.message, "Saved demo.lisp");
    assert_eq!(toast.kind, crate::host::ToastKind::Success);

    // The `(save-buffer)` native, drained from the runtime.
    editor.dismiss_toast();
    editor.runtime_mut().eval_str("(save-buffer)").unwrap();
    editor.refresh_runtime_side_effects();
    let toast = editor.toast().expect("(save-buffer) toast");
    assert_eq!(toast.message, "Saved demo.lisp");
    assert_eq!(toast.kind, crate::host::ToastKind::Success);

    // A failed write surfaces as an error toast, not only the hidden minibuffer.
    editor.dismiss_toast();
    let blocked = dir.join("not-a-dir").join("demo.lisp");
    std::fs::write(dir.join("not-a-dir"), "").unwrap();
    editor.active_buffer_mut().set_path(blocked);
    editor.run_command("save-buffer");
    let toast = editor.toast().expect("save failure toast");
    assert!(toast.message.starts_with("Save failed: "), "{}", toast.message);
    assert_eq!(toast.kind, crate::host::ToastKind::Error);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn error_toast_lingers_until_the_next_keypress() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());

    editor.show_toast("Save failed: disk full", crate::host::ToastKind::Error);
    editor.update_timers();
    assert_eq!(editor.toast().map(|toast| toast.kind), Some(crate::host::ToastKind::Error));

    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(editor.toast().is_none());
}

#[test]
fn toast_native_queues_a_window_toast() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());

    editor.runtime_mut().eval_str("(toast \"Exported kit\")").unwrap();
    editor.refresh_runtime_side_effects();
    let toast = editor.toast().expect("toast from Lisp");
    assert_eq!(toast.message, "Exported kit");
    assert_eq!(toast.kind, crate::host::ToastKind::Success);

    editor.runtime_mut().eval_str("(toast \"Export failed\" :kind :error)").unwrap();
    editor.refresh_runtime_side_effects();
    let toast = editor.toast().expect("error toast from Lisp");
    assert_eq!(toast.message, "Export failed");
    assert_eq!(toast.kind, crate::host::ToastKind::Error);

    // An unknown :kind is rejected rather than rendered as success.
    let _ = editor.runtime_mut().eval_str("(toast \"x\" :kind :warning)");
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.toast().map(|toast| toast.message.as_str()), Some("Export failed"));

    editor.runtime_mut().eval_str("(toast \"Rendering\" :kind :loading :progress 0.4)").unwrap();
    editor.refresh_runtime_side_effects();
    let toast = editor.toast().expect("loading toast from Lisp");
    assert_eq!(toast.kind, crate::host::ToastKind::Loading);
    assert_eq!(toast.progress, Some(0.4));
}

#[test]
fn quit_does_not_prompt_for_dirty_scratch_buffer() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc");
    editor.active_buffer_mut().insert_char('x');

    editor.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));

    assert!(editor.should_quit());
    assert_eq!(editor.prompt_text(), None);
}

#[test]
fn quit_prompt_allows_discard_for_dirty_file_buffer() {
    let path = temp_file_path("quit-discard");
    fs::write(&path, "abc\n").unwrap();

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_file_buffer(&path).unwrap();
    editor.active_buffer_mut().insert_char('x');

    editor.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    assert!(editor.prompt_text().is_some());
    assert!(!editor.should_quit());

    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));

    assert!(editor.should_quit());
    assert_eq!(editor.prompt_text(), None);

    let _ = fs::remove_file(path);
}

#[test]
fn mouse_click_moves_cursor_in_text_view() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha\nbravo");

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 3, 2),
        1,
        1,
        20,
        10,
    );

    assert_eq!(editor.active_buffer().cursor, (1, 2));
}

#[test]
fn mouse_drag_selects_text_region() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha");

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 1),
        1,
        1,
        20,
        10,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 5, 1),
        1,
        1,
        20,
        10,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 5, 1),
        1,
        1,
        20,
        10,
    );

    assert_eq!(editor.active_buffer().cursor, (0, 4));
    assert_eq!(editor.active_region_range(), Some(((0, 1), (0, 4))));
}

#[test]
fn mouse_click_clears_existing_mark() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha");
    editor.active_buffer_mut().cursor = (0, 1);

    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(editor.active_region_range(), Some(((0, 1), (0, 2))));

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 4, 1),
        1,
        1,
        20,
        10,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 4, 1),
        1,
        1,
        20,
        10,
    );

    assert_eq!(editor.active_buffer().cursor, (0, 3));
    assert!(editor.active_region_range().is_none());
}

#[test]
fn read_only_buffers_allow_keyboard_cursor_movement() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha\nbravo");
    editor.active_buffer_mut().cursor = (0, 2);
    editor.active_buffer_mut().read_only = true;

    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));

    assert_eq!(editor.active_buffer().cursor, (1, 0));
}

#[test]
fn read_only_buffers_show_text_cursor() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "alpha");
    editor.active_buffer_mut().cursor = (0, 2);
    editor.active_buffer_mut().read_only = true;

    let frame = crate::frame::build_render_frame(&mut editor, 20, 10);

    assert_eq!(frame.cursor, Some((0, 2)));
}

#[test]
fn mouse_drag_updates_slider_via_on_change_callback() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 6);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0))
                (effect
                  (hslider
                    :min 0
                    :max 100
                    :value level
                    :on-change |v| (set! level v)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(20, 6);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 9, 1),
        1,
        1,
        20,
        6,
    );

    let value = editor.runtime.eval_str("level").unwrap().unwrap();
    match value {
        Value::Number(n) => assert_eq!(n, 0.0),
        _ => panic!("expected numeric slider state"),
    }

    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );

    let value = editor.runtime.eval_str("level").unwrap().unwrap();
    match value {
        Value::Number(n) => assert!(n > 90.0),
        _ => panic!("expected numeric slider state"),
    }
}

#[test]
fn slider_drag_continues_after_pointer_leaves_slider_bounds() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 6);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0))
                (effect
                  (hslider
                    :min 0
                    :max 100
                    :value level
                    :on-change |v| (set! level v)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(20, 6);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 9, 1),
        1,
        1,
        20,
        6,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 16, 3),
        1,
        1,
        20,
        6,
    );

    let value = editor.runtime.eval_str("level").unwrap().unwrap();
    match value {
        Value::Number(n) => assert!(
            n > 90.0,
            "expected off-row drag to keep editing slider, got {n}"
        ),
        _ => panic!("expected numeric slider state"),
    }
}

#[test]
fn knob_drag_stays_bound_after_callback_reorders_layout() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(24, 6);
    editor
        .runtime
        .eval_str(
            r#"
                (def selected (state 0))
                (def algo (state 0))
                (def xy (state 0))
                (def algo-knob ()
                  (subtree :key "algo-knob"
                    (knob-number
                      :label "algo" :min 0 :max 10 :value algo :width 4 :height 2
                      :on-change |v| (do (set! selected 1) (set! algo v)))))
                (def xy-knob ()
                  (subtree :key "xy-knob"
                    (knob-number
                      :label "x/y" :min 0 :max 10 :value xy :width 4 :height 2
                      :on-change |v| (set! xy v))))
                (effect
                  (if (= selected 0)
                    (h-stack :gap 0 (algo-knob) (xy-knob))
                    (h-stack :gap 0 (xy-knob) (algo-knob))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(24, 6);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 2),
        1,
        1,
        24,
        6,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 2, 1),
        1,
        1,
        24,
        6,
    );
    let _ = crate::frame::build_render_frame(&mut editor, 24, 6);
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 2, 0),
        1,
        1,
        24,
        6,
    );
    let frame = crate::frame::build_render_frame(&mut editor, 24, 6);

    let algo_value = editor.runtime.eval_str("algo").unwrap().unwrap();
    let xy_value = editor.runtime.eval_str("xy").unwrap().unwrap();
    match (algo_value, xy_value) {
        (Value::Number(algo), Value::Number(xy)) => {
            assert!(algo > 0.0, "expected captured algo knob to keep dragging");
            assert_eq!(xy, 0.0, "drag retargeted to x/y after layout changed");
        }
        _ => panic!("expected numeric knob states"),
    }

    fn find_label_for_id(node: &crate::layout::LayoutNode, id: u64) -> Option<String> {
        if node.widget_id == id {
            return node.props.get("label").and_then(|value| match value {
                Value::String(label) => Some(label.clone()),
                _ => None,
            });
        }
        node.children
            .iter()
            .find_map(|child| find_label_for_id(child, id))
    }

    let focused_id = frame.focused_widget_id.expect("focused widget");
    let layout = frame.widget_layout.expect("widget layout");
    assert_eq!(
        find_label_for_id(&layout, focused_id).as_deref(),
        Some("algo"),
        "focus retargeted after layout changed"
    );
}

#[test]
fn mouse_drag_updates_slider_via_bind_shorthand() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 6);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0))
                (effect
                  (hslider
                    :min 0
                    :max 100
                    :bind level))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(20, 6);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );

    let value = editor.runtime.eval_str("level").unwrap().unwrap();
    match value {
        Value::Number(n) => assert!(n > 90.0),
        _ => panic!("expected numeric slider state"),
    }
}

#[test]
fn mouse_drag_updates_matrix_via_bind_shorthand() {
    fn find_widget<'a>(
        node: &'a crate::layout::LayoutNode,
        widget_type: &str,
    ) -> Option<&'a crate::layout::LayoutNode> {
        if node.widget_type == widget_type {
            return Some(node);
        }
        node.children
            .iter()
            .find_map(|child| find_widget(child, widget_type))
    }

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(12, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def weights (state (list (list 0 0.25) (list 0.5 0.75))))
                (effect
                  (matrix
                    :rows 2
                    :cols 2
                    :min 0
                    :max 1
                    :width 4
                    :height 4
                    :bind weights))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(12, 8);

    let layout = editor.runtime.current_layout.as_ref().expect("layout");
    let matrix = find_widget(layout, "matrix").expect("matrix layout node");
    assert!(matrix.rect.width > 0.0 && matrix.rect.height > 0.0);
    assert!(matrix.rect.width.is_finite() && matrix.rect.height.is_finite());

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 4, 2),
        1,
        1,
        12,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 4, 1),
        1,
        1,
        12,
        8,
    );

    let value = editor.runtime.eval_str("weights").unwrap().unwrap();
    let Value::List(rows) = value else {
        panic!("expected matrix rows");
    };
    let Value::List(first_row) = &*rows[0].borrow() else {
        panic!("expected first matrix row");
    };
    assert_eq!(*first_row[0].borrow(), Value::Number(0.0));
    assert_eq!(*first_row[1].borrow(), Value::Number(0.75));
}

#[test]
fn mouse_drag_updates_matrix_via_on_change() {
    fn find_widget<'a>(
        node: &'a crate::layout::LayoutNode,
        widget_type: &str,
    ) -> Option<&'a crate::layout::LayoutNode> {
        if node.widget_type == widget_type {
            return Some(node);
        }
        node.children
            .iter()
            .find_map(|child| find_widget(child, widget_type))
    }

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(12, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def weights (state (list (list 0 0.25) (list 0.5 0.75))))
                (effect
                  (matrix
                    :rows 2
                    :cols 2
                    :min 0
                    :max 1
                    :width 4
                    :height 4
                    :value weights
                    :on-change (lambda (next-weights)
                      (set! weights next-weights))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(12, 8);

    let layout = editor.runtime.current_layout.as_ref().expect("layout");
    let matrix = find_widget(layout, "matrix").expect("matrix layout node");
    assert!(matrix.rect.width > 0.0 && matrix.rect.height > 0.0);
    assert!(matrix.rect.width.is_finite() && matrix.rect.height.is_finite());

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 4, 2),
        1,
        1,
        12,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 4, 1),
        1,
        1,
        12,
        8,
    );

    let value = editor.runtime.eval_str("weights").unwrap().unwrap();
    let Value::List(rows) = value else {
        panic!("expected matrix rows");
    };
    let Value::List(first_row) = &*rows[0].borrow() else {
        panic!("expected first matrix row");
    };
    assert_eq!(*first_row[0].borrow(), Value::Number(0.0));
    assert_eq!(*first_row[1].borrow(), Value::Number(0.75));
}

#[test]
fn widget_mouse_hit_testing_ignores_layout_aspect_scaling() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_aspect(2.35);
    editor.set_layout_viewport(24, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0))
                (effect
                  (v-stack
                    (label :text "a")
                    (label :text "b")
                    (label :text "c")
                    (hslider
                      :min 0
                      :max 100
                      :bind level)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(24, 10);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 12, 3),
        0,
        0,
        24,
        10,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 15, 3),
        0,
        0,
        24,
        10,
    );

    let value = editor.runtime.eval_str("level").unwrap().unwrap();
    match value {
        Value::Number(n) => assert!(
            n > 80.0,
            "expected drag on visual slider row to hit, got {n}"
        ),
        _ => panic!("expected numeric slider state"),
    }
}

#[test]
fn widget_mouse_hit_testing_does_not_trigger_from_aspect_shifted_row() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_aspect(2.35);
    editor.set_layout_viewport(24, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0))
                (effect
                  (v-stack
                    (label :text "a")
                    (label :text "b")
                    (label :text "c")
                    (hslider
                      :min 0
                      :max 100
                      :bind level)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(24, 10);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 15, 7),
        0,
        0,
        24,
        10,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 15, 7),
        0,
        0,
        24,
        10,
    );

    let value = editor.runtime.eval_str("level").unwrap().unwrap();
    match value {
        Value::Number(n) => assert_eq!(n, 0.0),
        _ => panic!("expected numeric slider state"),
    }
}

#[test]
fn tree_mouse_hit_testing_keeps_lower_row_edge_on_same_item() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(24, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def picked (state ""))
                (effect
                  (tree
                    :items '(
                      (:label "one")
                      (:label "two")
                      (:label "three"))
                    :on-select (lambda (item) (set! picked (get item :label)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(24, 10);

    let layout = editor.widget_layout().expect("tree layout");
    assert_eq!(layout.widget_type, "tree");
    let row_height = layout.rect.height / 3.0;
    let click_row = layout.rect.row + row_height * 0.92;

    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            layout.rect.col as u16,
            click_row as u16,
        ),
        0,
        0,
        24,
        10,
        layout.rect.col + 1.0,
        click_row,
    );

    let value = editor.runtime.eval_str("picked").unwrap().unwrap();
    assert_eq!(value, Value::String("one".to_string()));
}

#[test]
fn tree_row_height_prop_controls_hit_testing() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(24, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def picked (state ""))
                (effect
                  (tree
                    :row-height 2.0
                    :items '(
                      (:label "one")
                      (:label "two"))
                    :on-select (lambda (item) (set! picked (get item :label)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(24, 10);

    let layout = editor.widget_layout().expect("tree layout");
    assert_eq!(layout.rect.height, 4.0);

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        0,
        0,
        24,
        10,
        layout.rect.col + 1.0,
        layout.rect.row + 1.7,
    );

    let value = editor.runtime.eval_str("picked").unwrap().unwrap();
    assert_eq!(value, Value::String("one".to_string()));
}

#[test]
fn tree_click_cursor_and_activate_have_separate_callbacks() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def selected (state ""))
                (def highlighted (state ""))
                (def activated (state ""))
                (effect
                  (tree
                    :focusable true
                    :items '(
                      (:label "one" :path "/one.wav")
                      (:label "two" :path "/two.wav"))
                    :on-select (lambda (item) (set! selected (get item :label)))
                    :on-cursor-change (lambda (item) (set! highlighted (get item :label)))
                    :on-activate (lambda (item) (set! activated (get item :label)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 0),
        0,
        0,
        40,
        10,
        1.0,
        0.2,
    );
    assert_eq!(
        editor.runtime.eval_str("selected").unwrap().unwrap(),
        Value::String("one".to_string())
    );
    assert_eq!(
        editor.runtime.eval_str("activated").unwrap().unwrap(),
        Value::String(String::new())
    );

    editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(
        editor.runtime.eval_str("highlighted").unwrap().unwrap(),
        Value::String("two".to_string())
    );
    assert_eq!(
        editor.runtime.eval_str("activated").unwrap().unwrap(),
        Value::String(String::new())
    );

    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        editor.runtime.eval_str("activated").unwrap().unwrap(),
        Value::String("two".to_string())
    );
}

#[test]
fn tree_header_rows_are_not_selectable_or_keyboard_targets() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def selected (state ""))
                (def highlighted (state ""))
                (def activated (state ""))
                (effect
                  (tree
                    :focusable true
                    :row-height 1.0
                    :items '(
                      (:label "Built-in" :kind "header")
                      (:label "Sampler" :kind "builtin-instrument")
                      (:label "Library" :kind "header")
                      (:label "digitone" :kind "instrument"))
                    :on-select (lambda (item) (set! selected (get item :label)))
                    :on-cursor-change (lambda (item) (set! highlighted (get item :label)))
                    :on-activate (lambda (item) (set! activated (get item :label)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);
    let layout = editor.widget_layout().expect("tree layout");
    assert_eq!(layout.widget_type, "tree");
    let col = layout.rect.col + 1.0;
    let row_y = |row: f32| layout.rect.row + row + 0.5;

    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            col as u16,
            row_y(1.0) as u16,
        ),
        0,
        0,
        40,
        10,
        col,
        row_y(1.0),
    );
    assert_eq!(
        editor.runtime.eval_str("selected").unwrap().unwrap(),
        Value::String("Sampler".to_string())
    );

    editor
        .runtime
        .eval_str(r#"(set! selected "")"#)
        .expect("reset selected");
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            col as u16,
            row_y(0.0) as u16,
        ),
        0,
        0,
        40,
        10,
        col,
        row_y(0.0),
    );
    assert_eq!(
        editor.runtime.eval_str("selected").unwrap().unwrap(),
        Value::String(String::new()),
        "clicking a header must not invoke on-select"
    );

    editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(
        editor.runtime.eval_str("highlighted").unwrap().unwrap(),
        Value::String("digitone".to_string()),
        "keyboard navigation should skip header rows"
    );

    editor.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(
        editor.runtime.eval_str("highlighted").unwrap().unwrap(),
        Value::String("Sampler".to_string()),
        "reverse keyboard navigation should skip header rows"
    );

    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(
        editor.runtime.eval_str("activated").unwrap().unwrap(),
        Value::String("Sampler".to_string())
    );
}

#[test]
fn tree_right_click_reaches_on_right_click_with_the_hit_item() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def selected (state ""))
                (def menu-item (state ""))
                (def menu-phase (state ""))
                (def menu-count (state 0))
                (effect
                  (tree
                    :focusable true
                    :row-height 1.0
                    :items '(
                      (:label "one" :path "/one.lisp" :status-icon :check)
                      (:label "two" :path "/two.lisp"))
                    :on-select (lambda (item) (set! selected (get item :label)))
                    :on-right-click (lambda (event)
                      (do
                        (set! menu-count (+ menu-count 1))
                        (set! menu-phase (get event :phase))
                        (set! menu-item (if (= (get event :item) nil) "none" (get (get event :item) :label)))))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Right), 1, 1),
        0,
        0,
        40,
        10,
        1.0,
        1.2,
    );
    assert_eq!(
        editor.runtime.eval_str("menu-item").unwrap().unwrap(),
        Value::String("two".to_string()),
        "the right-clicked row's item rides on the event"
    );
    assert_eq!(
        editor.runtime.eval_str("menu-phase").unwrap().unwrap(),
        Value::String("right-click".to_string())
    );
    assert_eq!(
        editor.runtime.eval_str("selected").unwrap().unwrap(),
        Value::String(String::new()),
        "a right-click never fires :on-select"
    );

    // Outside the tree nothing fires.
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Right), 1, 6),
        0,
        0,
        40,
        10,
        1.0,
        6.2,
    );
    assert_eq!(
        editor.runtime.eval_str("menu-count").unwrap().unwrap(),
        Value::Number(1.0)
    );

    // ctrl+click is the macOS right-click synonym.
    let mut ctrl_click = mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 0);
    ctrl_click.modifiers = KeyModifiers::CONTROL;
    editor.handle_mouse_precise(ctrl_click, 0, 0, 40, 10, 1.0, 0.2);
    assert_eq!(
        editor.runtime.eval_str("menu-item").unwrap().unwrap(),
        Value::String("one".to_string())
    );
    assert_eq!(
        editor.runtime.eval_str("selected").unwrap().unwrap(),
        Value::String(String::new())
    );
}

/// `:detail-yields true`: on a row too narrow for both, the label keeps
/// its whole text and the detail drops out; wide rows still show both. A
/// tree without the prop keeps the detail and truncates the label. Checked
/// on both renderers: the GPU primitives (whose width check counts the
/// status icon and badge columns) and the text cells (which draw neither).
#[test]
fn tree_detail_yields_to_the_label_on_narrow_rows() {
    let render = |yields: bool, width: u16| -> (Vec<String>, String) {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor.set_layout_viewport(width, 6);
        editor
            .runtime_mut()
            .eval_str(&format!(
                r#"(effect-buffer "*tree*"
                     (tree :width :fill :row-height 1.0 :detail-yields {yields}
                       :items '((:label "Dilla take" :path "/a" :detail "1 bar · 1/16"
                                 :status-icon :check :badge 2))))"#
            ))
            .unwrap();
        editor.refresh_runtime_side_effects();
        let id = editor
            .buffers
            .iter()
            .find(|b| b.name == "*tree*")
            .unwrap()
            .id;
        editor.set_active_buffer(id);
        let layout = editor.widget_layout().expect("tree layout");
        let tree = find_widget_of_type(&layout, "tree").expect("tree node");
        let viewport = crate::widget_render::WidgetViewport {
            cell_w: 10.0,
            cell_h: 10.0,
            vp_w: width as f32 * 10.0,
            vp_h: 60.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 6.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let texts = crate::widget_render::widget_primitives_for_node(tree, viewport)
            .iter()
            .filter_map(|primitive| match primitive {
                crate::widget_render::GpuPrimitive::ProportionalText(text) => {
                    Some(text.text.clone())
                }
                _ => None,
            })
            .collect();
        let mut cells = crate::widget_render::CellBuffer::new(width, 6);
        crate::widget_render::render_widget_tree(&layout, &mut cells);
        let cells = cells
            .cells
            .iter()
            .map(|row| {
                row.iter()
                    .map(|cell| cell.as_ref().map(|cell| cell.ch).unwrap_or(' '))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        (texts, cells)
    };
    let (narrow, narrow_cells) = render(true, 20);
    assert!(
        narrow.iter().any(|t| t == "Dilla take"),
        "label wins: {narrow:?}"
    );
    assert!(
        !narrow.iter().any(|t| t == "1 bar · 1/16"),
        "detail drops: {narrow:?}"
    );
    assert!(
        narrow_cells.contains("Dilla take"),
        "text label wins: {narrow_cells}"
    );
    assert!(
        !narrow_cells.contains("1 bar"),
        "text detail drops: {narrow_cells}"
    );
    let (wide, wide_cells) = render(true, 40);
    assert!(wide.iter().any(|t| t == "Dilla take"), "{wide:?}");
    assert!(
        wide.iter().any(|t| t == "1 bar · 1/16"),
        "room for both: {wide:?}"
    );
    assert!(
        wide_cells.contains("Dilla take") && wide_cells.contains("1 bar · 1/16"),
        "{wide_cells}"
    );
    let (default, default_cells) = render(false, 20);
    assert!(default.iter().any(|t| t == "1 bar · 1/16"), "{default:?}");
    // The label keeps its text and fades out where the detail starts.
    assert!(default.iter().any(|t| t == "Dilla take"), "{default:?}");
    assert!(default_cells.contains("1 bar · 1/16"), "{default_cells}");
    assert!(
        !default_cells.contains("Dilla take"),
        "text label truncates: {default_cells}"
    );
}

#[test]
fn tree_without_right_click_handler_swallows_right_clicks() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def selected (state ""))
                (effect
                  (tree
                    :items '((:label "one" :path "/one.lisp"))
                    :on-select (lambda (item) (set! selected (get item :label)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Right), 1, 0),
        0,
        0,
        40,
        10,
        1.0,
        0.2,
    );
    assert_eq!(
        editor.runtime.eval_str("selected").unwrap().unwrap(),
        Value::String(String::new())
    );
}

#[test]
fn tree_double_click_activates_leaf() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def activated (state ""))
                (effect
                  (tree
                    :items '((:label "one" :path "/one.wav"))
                    :on-activate (lambda (item) (set! activated (get item :label)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);

    let click = mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 0);
    editor.handle_mouse_precise(click, 0, 0, 40, 10, 1.0, 0.2);
    editor.handle_mouse_precise(click, 0, 0, 40, 10, 1.0, 0.2);

    assert_eq!(
        editor.runtime.eval_str("activated").unwrap().unwrap(),
        Value::String("one".to_string())
    );
}

/// An `:activate-parent` row (an instrument above its presets) is an item:
/// a click on its label selects it and a double-click activates it; only
/// its chevron opens it. Under `:expand-all`, `:auto-expand false` keeps it
/// closed.
#[test]
fn tree_item_parent_activates_and_opens_only_on_its_chevron() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def activated (state ""))
                (def selected (state ""))
                (def toggles (state 0))
                (def searching (state false))
                (effect
                  (tree :width 30
                    :items (list (dict :label "Mono" :name "mono" :activate-parent true :auto-expand false
                              :children (list (dict :label "Acid" :path "preset:mono/Acid"))))
                    :expand-all searching
                    :on-select (lambda (item) (set! selected (get item :label)))
                    :on-toggle (lambda (item) (set! toggles (+ toggles 1)))
                    :on-activate (lambda (item) (set! activated (get item :label)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);
    let click = |editor: &mut Editor, col: f32, row: f32| {
        let event = mouse_event(MouseEventKind::Down(MouseButton::Left), col as u16, row as u16);
        editor.handle_mouse_precise(event, 0, 0, 40, 10, col, row);
    };
    let get = |editor: &mut Editor, name: &str| editor.runtime.eval_str(name).unwrap().unwrap();

    click(&mut editor, 10.0, 0.2);
    assert_eq!(get(&mut editor, "selected"), Value::String("Mono".into()), "a label click selects");
    assert_eq!(get(&mut editor, "toggles"), Value::Number(0.0));
    click(&mut editor, 10.0, 0.2);
    assert_eq!(get(&mut editor, "activated"), Value::String("Mono".into()), "double-click activates");
    assert_eq!(get(&mut editor, "toggles"), Value::Number(0.0), "and does not open it");

    click(&mut editor, 0.8, 0.2);
    assert_eq!(get(&mut editor, "toggles"), Value::Number(1.0), "the chevron opens it");
    editor.set_layout_viewport(40, 10);
    click(&mut editor, 10.0, 1.5);
    click(&mut editor, 10.0, 1.5);
    assert_eq!(get(&mut editor, "activated"), Value::String("Acid".into()), "its child row activates");

    click(&mut editor, 0.8, 0.2);
    editor.set_layout_viewport(40, 10);
    editor.runtime.eval_str("(set! searching true)").unwrap();
    editor.set_layout_viewport(40, 10);
    editor.runtime.eval_str(r#"(set! activated "")"#).unwrap();
    click(&mut editor, 10.0, 1.5);
    click(&mut editor, 10.0, 1.5);
    assert_eq!(get(&mut editor, "activated"), Value::String(String::new()), "stays closed under expand-all");
}

#[test]
fn stale_overlay_node_does_not_swallow_underlying_clicks() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def clicked (state 0))
                (effect
                  (box :width 12 :height 2 :on-click (lambda (info) (set! clicked (+ clicked 1)))
                    (label "target")))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 8);
    assert!(editor.widget_layout().is_some());

    crate::widget_render::set_overlay(
        999_999,
        crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 20.0,
            height: 4.0,
        },
    );

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 1),
        0,
        0,
        40,
        8,
        2.0,
        1.0,
    );

    assert_eq!(
        editor.runtime.eval_str("clicked").unwrap().unwrap(),
        Value::Number(1.0),
        "a stale overlay id must be cleared and the current layout should receive the click"
    );
    assert_eq!(crate::widget_render::overlay_widget_id(), None);
}

#[test]
fn clickable_child_inside_draggable_parent_does_not_start_parent_drag() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def clicked (state 0))
                (def dropped (state 0))
                (effect
                  (box :width 20 :height 4
                       :drag-type "thing"
                       :drag-payload (dict :id 1)
                       :drop-types '("thing")
                       :on-drop (lambda (event) (set! dropped (+ dropped 1)))
                    (box :width 8 :height 2
                         :on-click (lambda (info) (set! clicked (+ clicked 1)))
                      (label "child"))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 8);
    assert!(editor.widget_layout().is_some());

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 1),
        0,
        0,
        40,
        8,
        2.0,
        1.0,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 6, 1),
        0,
        0,
        40,
        8,
        6.0,
        1.0,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 6, 1),
        0,
        0,
        40,
        8,
        6.0,
        1.0,
    );

    assert_eq!(
        editor.runtime.eval_str("clicked").unwrap().unwrap(),
        Value::Number(1.0)
    );
    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::Number(0.0),
        "dragging after pressing a clickable child must not arm the draggable parent"
    );
}

#[test]
fn box_drag_modifier_latches_shift_pointer_mode_instead_of_drag_and_drop() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def pushed (state false))
                (def dragged-with-shift (state false))
                (def released (state false))
                (def dropped (state 0))
                (effect
                  (box :width 20 :height 4
                       :capture-pointer true
                       :drag-type "scene"
                       :drag-modifier :none
                       :drag-payload (dict :scene 0)
                       :drop-types '("scene")
                       :on-drop (lambda (event) (set! dropped (+ dropped 1)))
                       :on-mouse-down (lambda (event) (set! pushed (get event :shift)))
                       :on-drag (lambda (event) (set! dragged-with-shift (get event :shift)))
                       :on-mouse-up (lambda (event) (set! released true))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 8);

    let shifted_down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 2,
        row: 1,
        modifiers: KeyModifiers::SHIFT,
    };
    editor.handle_mouse(shifted_down, 0, 0, 40, 8);
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 8, 3),
        0,
        0,
        40,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 30, 7),
        0,
        0,
        40,
        8,
    );

    assert_eq!(
        editor.runtime.eval_str("pushed").unwrap(),
        Some(Value::Bool(true))
    );
    assert_eq!(
        editor.runtime.eval_str("dragged-with-shift").unwrap(),
        Some(Value::Bool(true)),
        "the pointer-down modifier must remain latched for the whole gesture"
    );
    assert_eq!(
        editor.runtime.eval_str("released").unwrap(),
        Some(Value::Bool(true))
    );
    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap(),
        Some(Value::Number(0.0))
    );

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 1),
        0,
        0,
        40,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 8, 3),
        0,
        0,
        40,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 8, 3),
        0,
        0,
        40,
        8,
    );
    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap(),
        Some(Value::Number(1.0)),
        "an unmodified gesture must retain the original drag-and-drop mode"
    );
}

#[test]
fn patcher_background_double_click_consumes_local_only_event() {
    let path = temp_file_path("patcher-double-click-create");
    std::fs::write(&path, "(+ 1 2)\n").unwrap();

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 12);
    editor
        .runtime
        .eval_str(&format!(
            r#"
                (def last-event (state nil))
                (effect
                  (patcher
                    :height 10
                    :path "{}"
                    :on-change (lambda (event) (set! last-event event))))
                "#,
            path.display()
        ))
        .unwrap();
    editor.set_layout_viewport(40, 12);

    let click = mouse_event(MouseEventKind::Down(MouseButton::Left), 20, 5);
    editor.handle_mouse_precise(click, 0, 0, 40, 12, 20.0, 5.0);
    editor.handle_mouse_precise(click, 0, 0, 40, 12, 20.0, 5.0);
    editor.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    assert_ne!(
        editor.runtime.eval_str("last-event").unwrap().unwrap(),
        Value::Nil,
        "double-click should leave the patcher text edit active so Enter emits a patcher change"
    );
}

#[test]
fn cmd_y_toggles_visible_patcher_selected_cable_without_widget_focus() {
    let path = temp_file_path("patcher-visible-cable-cmd-y");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(40, 12);
    editor
        .runtime
        .eval_str(&format!(
            r#"
                (effect
                  (patcher
                    :height 10
                    :path "{}"))
                "#,
            path.display()
        ))
        .unwrap();
    editor.set_layout_viewport(40, 12);
    let patcher = first_patcher_layout_node(
        editor
            .runtime
            .current_layout
            .as_ref()
            .expect("layout should contain patcher"),
    )
    .expect("patcher node");
    crate::widget_render::patcher::select_first_patcher_cable_for_test(&patcher)
        .expect("selected cable");
    let initially_segmented =
        crate::widget_render::patcher::selected_patcher_cable_is_segmented_for_test(&patcher)
            .expect("selected cable should have segmentation state");
    editor.clear_focused_widget();

    editor.handle_key(KeyEvent::new(
        KeyCode::Char('y'),
        crate::ui::platform::primary_shortcut_modifier(),
    ));

    let after =
        crate::widget_render::patcher::selected_patcher_cable_is_segmented_for_test(&patcher)
            .expect("selected cable should still have segmentation state");
    assert_ne!(after, initially_segmented);
}

/// Load the REAL ui/patcher.lisp, mount a patcher the way the host's buffer
/// template does, and right-click the canvas: the menu state opens and the
/// entries evaluate without a Lisp error.
#[test]
fn real_patcher_lisp_right_click_opens_context_menu() {
    let _overlay_guard = OverlayClearGuard;
    let path = temp_file_path("patcher-context-menu");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let source_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../content/ui/patcher.lisp");
    let source = std::fs::read_to_string(&source_path).expect("read real patcher.lisp");
    editor
        .runtime_mut()
        .eval_source_at_path(source_path, &source)
        .expect("load real patcher.lisp");
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(40, 14);
    editor
        .runtime
        .eval_str(&format!(
            r#"
                (effect
                  (v-stack :width :fill :height :fill
                    (eseq.patcher/context-menu-panel)
                    (patcher
                      :height 12
                      :path "{}"
                      :on-focus-key (lambda (key text) (eseq.patcher/handle-focus-key key text))
                      :on-right-click (lambda (event) (eseq.patcher/open-context-menu event)))))
                "#,
            path.display()
        ))
        .unwrap();
    editor.set_layout_viewport(40, 14);
    assert_eq!(
        editor.runtime.eval_str("eseq.patcher/menu-open").unwrap(),
        Some(Value::Bool(false))
    );

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Right), 30, 10),
        0,
        0,
        40,
        14,
    );

    assert_eq!(
        editor.runtime.eval_str("eseq.patcher/menu-open").unwrap(),
        Some(Value::Bool(true)),
        "right-click on the canvas opens the patcher context menu"
    );
    let entries = editor
        .runtime
        .eval_str("(len (eseq.patcher/menu-entries))")
        .expect("menu entries evaluate");
    assert!(
        matches!(entries, Some(Value::Number(n)) if n >= 2.0),
        "empty canvas still offers Ask Agent and Paste: {entries:?}"
    );
    assert_eq!(
        editor
            .runtime
            .eval_str("(patcher-key-for-command \"open-bubble\")")
            .unwrap(),
        Some(Value::String(
            crate::widget_render::patcher::resolve_default_binding_key("P-k")
        )),
        "the Lisp defaults populated the binding table"
    );
}

/// `(patcher-breadcrumb path)` lists the segments a toolbar renders, and
/// `(patcher-breadcrumb-pop! depth path)` leaves the macro view from them.
#[test]
fn patcher_breadcrumb_natives_list_segments_and_pop_to_root() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let path = std::env::temp_dir().join(format!(
        "eseqlisp-breadcrumb-native-{}.lisp",
        std::process::id()
    ));
    let lisp_path = path.to_string_lossy().replace('\\', "/");
    let file_name = path.file_name().unwrap().to_string_lossy().into_owned();
    crate::widget_render::patcher::open_macro_view_for_path_for_test(&path, Some("ap"));
    let mut eval = |source: String| editor.runtime.eval_str(&source).unwrap();
    let strings = |value: Option<Value>| -> Vec<String> {
        let Some(Value::List(items)) = value else {
            panic!("expected a list, got {value:?}");
        };
        items
            .iter()
            .map(|item| match &*item.borrow() {
                Value::String(text) => text.clone(),
                other => panic!("expected a string segment, got {other:?}"),
            })
            .collect()
    };

    assert_eq!(
        strings(eval(format!("(patcher-breadcrumb \"{lisp_path}\")"))),
        vec!["root".to_string(), file_name.clone(), "ap".to_string()]
    );
    assert_eq!(
        eval(format!("(patcher-breadcrumb-pop! 2 \"{lisp_path}\")")),
        Some(Value::Bool(false)),
        "the last segment is the current view"
    );
    assert_eq!(
        eval(format!("(patcher-breadcrumb-pop! 0 \"{lisp_path}\")")),
        Some(Value::Bool(true))
    );
    assert_eq!(
        strings(eval(format!("(patcher-breadcrumb \"{lisp_path}\")"))),
        vec!["root".to_string(), file_name]
    );
    assert_eq!(
        strings(eval("(patcher-breadcrumb \"/no/such/dsp.lisp\")".to_string())),
        Vec::<String>::new()
    );
    assert_eq!(
        eval("(patcher-set-breadcrumb-overlay! false)".to_string()),
        Some(Value::Bool(false))
    );
    eval("(patcher-set-breadcrumb-overlay! true)".to_string());
}

/// The REAL ui/patcher.lisp menu offers Insert Probe / Insert Scope on a
/// cable and the other view on a probe node, and every probe command it
/// names is a patcher command.
#[test]
fn real_patcher_lisp_menu_offers_probe_entries() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let source_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content/ui/patcher.lisp");
    let source = std::fs::read_to_string(&source_path).expect("read real patcher.lisp");
    editor
        .runtime_mut()
        .eval_source_at_path(source_path, &source)
        .expect("load real patcher.lisp");
    for command in [
        "insert-probe",
        "insert-scope",
        "insert-spectrogram",
        "show-as-scope",
        "show-as-spectrogram",
        "show-as-number",
    ] {
        assert!(
            source.contains(&format!("\"{command}\"")),
            "patcher.lisp menu names {command}"
        );
        assert!(crate::widget_render::patcher::PATCHER_COMMANDS.contains(&command));
    }
    let mut entry_count = |event: &str| {
        editor
            .runtime
            .eval_str(&format!("(eseq.patcher/open-context-menu {event})"))
            .expect("open menu");
        match editor
            .runtime
            .eval_str("(len (eseq.patcher/menu-entries))")
            .expect("menu entries evaluate")
        {
            Some(Value::Number(count)) => count as usize,
            other => panic!("menu entries: {other:?}"),
        }
    };
    // Ask Agent, Paste, Insert Probe, Insert Scope, Insert Spectrogram,
    // Toggle Cable Style, Delete.
    assert_eq!(
        entry_count(r#"(dict :col 1 :row 1 :node nil :cable "a:0->b:0" :ghosts false)"#),
        7
    );
    let plain = entry_count(
        r#"(dict :col 1 :row 1 :node (dict :id "ph" :macro? false :probe-view nil) :cable nil :ghosts false)"#,
    );
    let number = entry_count(
        r#"(dict :col 1 :row 1 :node (dict :id "p1" :macro? false :probe-view "number") :cable nil :ghosts false)"#,
    );
    let scope = entry_count(
        r#"(dict :col 1 :row 1 :node (dict :id "p1" :macro? false :probe-view "scope") :cable nil :ghosts false)"#,
    );
    let spectrogram = entry_count(
        r#"(dict :col 1 :row 1 :node (dict :id "p1" :macro? false :probe-view "spectrogram") :cable nil :ghosts false)"#,
    );
    assert_eq!(number, plain + 2, "a number probe offers Show as Scope / Spectrogram");
    assert_eq!(scope, plain + 2, "a scope probe offers Show as Number / Spectrogram");
    assert_eq!(spectrogram, plain + 2, "a spectrogram probe offers Show as Number / Scope");
    let local_macro = entry_count(
        r#"(dict :col 1 :row 1 :node (dict :id "m" :macro? true :library-macro? false :probe-view nil) :cable nil :ghosts false)"#,
    );
    let library_macro = entry_count(
        r#"(dict :col 1 :row 1 :node (dict :id "m" :macro? true :library-macro? true :probe-view nil) :cable nil :ghosts false)"#,
    );
    assert_eq!(library_macro, local_macro + 1, "a library macro offers Fork into Patch");
    let comment = entry_count(
        r#"(dict :col 1 :row 1 :node (dict :id "c" :macro? false :comment? true :probe-view nil) :cable nil :ghosts false)"#,
    );
    assert_eq!(
        comment,
        plain - 2,
        "a comment offers neither Connect with Agent nor Encapsulate"
    );
    // Add Comment, Ask Agent, Paste.
    assert_eq!(
        entry_count(r#"(dict :col 1 :row 1 :node nil :cable nil :ghosts false)"#),
        3
    );
    // Several selected nodes encapsulate from the empty canvas too.
    assert_eq!(
        entry_count(r#"(dict :col 1 :row 1 :node nil :cable nil :ghosts false :selected 5)"#),
        4
    );
    assert_eq!(
        entry_count(
            r#"(dict :col 1 :row 1 :node (dict :id "ph" :macro? false :probe-view nil) :cable nil :ghosts false :selected 5)"#
        ),
        plain,
        "on a node it replaces the single-node entry"
    );
    assert!(source.contains("\"Encapsulate \" (selected-count event) \" Nodes\""));
    assert!(source.contains("\"create-comment\""));
    assert!(crate::widget_render::patcher::PATCHER_COMMANDS.contains(&"create-comment"));
}

/// Cmd+E on a selection the patcher cannot encapsulate says why instead of
/// doing nothing, and it reaches the patcher from a buffer whose mode is the
/// sequencer's read-only key mode (the patch tab's canvas).
#[test]
fn a_refused_encapsulate_says_why() {
    let path = temp_file_path("patcher-encapsulate-refusal");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();
    let mut editor = real_patcher_lisp_editor(&[&path]);
    editor
        .runtime_mut()
        .eval_str(
            r#"(define-mode "test/view-keys" :read-only true :live-keys true)
               (mode-bind-key "test/view-keys" "/" "noop")
               (set-buffer-mode "test/view-keys")"#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    assert!(matches!(editor.active_buffer().mode, BufferMode::Named(_)));
    let patcher = patcher_layout_nodes(&editor).remove(0);
    editor.set_focused_widget(patcher.clone());
    crate::widget_render::patcher::select_first_patcher_node_for_test(&patcher)
        .expect("a node to select");

    editor.handle_key(KeyEvent::new(
        KeyCode::Char('e'),
        crate::ui::platform::primary_shortcut_modifier(),
    ));

    let toast = editor.toast().expect("the refusal is shown");
    assert!(toast.message.starts_with("Can't encapsulate"), "{}", toast.message);
    assert_eq!(toast.kind, crate::host::ToastKind::Error);
}

#[test]
fn cmd_k_opens_visible_patcher_agentic_bubble_without_widget_focus() {
    let path = temp_file_path("patcher-visible-cmd-k");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(40, 12);
    editor
        .runtime
        .eval_str(&format!(
            r#"
                (effect
                  (patcher
                    :height 10
                    :path "{}"))
                "#,
            path.display()
        ))
        .unwrap();
    editor.set_layout_viewport(40, 12);
    let patcher = first_patcher_layout_node(
        editor
            .runtime
            .current_layout
            .as_ref()
            .expect("layout should contain patcher"),
    )
    .expect("patcher node");
    editor.clear_focused_widget();
    assert_eq!(
        crate::widget_render::patcher::patcher_agentic_bubble_count(&patcher),
        0
    );

    editor.handle_key(KeyEvent::new(
        KeyCode::Char('k'),
        crate::ui::platform::primary_shortcut_modifier(),
    ));

    assert_eq!(
        crate::widget_render::patcher::patcher_agentic_bubble_count(&patcher),
        1,
        "cmd+k should open a bubble on the visible patcher without clicking it first"
    );
    assert_eq!(
        editor
            .focused_widget_node()
            .expect("cmd+k should focus the patcher it opened a bubble on")
            .widget_type,
        "patcher"
    );
}

/// An editor with the REAL ui/patcher.lisp loaded and one patcher per path,
/// each mounted the way the host's buffer template mounts it.
fn real_patcher_lisp_editor(paths: &[&std::path::Path]) -> Editor {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let source_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../content/ui/patcher.lisp");
    let source = std::fs::read_to_string(&source_path).expect("read real patcher.lisp");
    editor
        .runtime_mut()
        .eval_source_at_path(source_path, &source)
        .expect("load real patcher.lisp");
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(40, 24);
    let patchers = paths
        .iter()
        .map(|path| {
            format!(
                r#"(patcher
                      :height 10
                      :path "{}"
                      :on-focus-key (lambda (key text) (eseq.patcher/handle-focus-key key text)))"#,
                path.display()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    editor
        .runtime
        .eval_str(&format!(
            "(effect (v-stack :width :fill :height :fill {patchers}))"
        ))
        .unwrap();
    editor.set_layout_viewport(40, 24);
    editor
}

fn patcher_layout_nodes(editor: &Editor) -> Vec<crate::layout::LayoutNode> {
    fn collect(node: &crate::layout::LayoutNode, out: &mut Vec<crate::layout::LayoutNode>) {
        if node.widget_type == "patcher" {
            out.push(node.clone());
        }
        for child in &node.children {
            collect(child, out);
        }
    }
    let mut out = Vec::new();
    collect(
        editor.runtime.current_layout.as_ref().expect("patcher layout"),
        &mut out,
    );
    out
}

/// Edit > Copy / Paste / Delete on a focused patcher run its Lisp-bound
/// commands. The patcher refuses the synthetic key, so the action has to
/// reach its :on-focus-key; driven through the editor, not `press_patcher_key`.
#[test]
fn edit_menu_copy_paste_delete_reach_a_focused_patcher() {
    let path = temp_file_path("patcher-edit-menu");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();
    let mut editor = real_patcher_lisp_editor(&[&path]);
    let patcher = patcher_layout_nodes(&editor).remove(0);
    editor.set_focused_widget(patcher.clone());
    crate::widget_render::patcher::select_first_patcher_node_for_test(&patcher)
        .expect("a node to select");
    let before = crate::widget_render::patcher::patcher_visible_node_count_for_test(&patcher);
    assert!(before > 0);

    assert!(editor.perform_edit_action("copy"));
    assert!(editor.perform_edit_action("paste"));
    let pasted = crate::widget_render::patcher::patcher_visible_node_count_for_test(&patcher);
    assert!(pasted > before, "Edit > Paste adds the copied node: {before} -> {pasted}");

    crate::widget_render::patcher::select_first_patcher_node_for_test(&patcher)
        .expect("a node to select");
    assert!(editor.perform_edit_action("delete"));
    assert_eq!(
        crate::widget_render::patcher::patcher_visible_node_count_for_test(&patcher),
        pasted - 1,
        "Edit > Delete removes the selected node"
    );
}

/// The clipboard chord off macOS is Ctrl-Shift-C/V, which is what Edit >
/// Copy/Paste send there; the patcher has to bind it on every platform.
#[test]
fn ctrl_shift_copy_paste_reach_a_focused_patcher() {
    let path = temp_file_path("patcher-ctrl-shift-clipboard");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();
    let mut editor = real_patcher_lisp_editor(&[&path]);
    let patcher = patcher_layout_nodes(&editor).remove(0);
    editor.set_focused_widget(patcher.clone());
    crate::widget_render::patcher::select_first_patcher_node_for_test(&patcher)
        .expect("a node to select");
    let before = crate::widget_render::patcher::patcher_visible_node_count_for_test(&patcher);
    let chord = KeyModifiers::CONTROL.union(KeyModifiers::SHIFT);

    assert!(editor.deliver_key_to_focused_widget(KeyEvent::new(KeyCode::Char('c'), chord)));
    assert!(editor.deliver_key_to_focused_widget(KeyEvent::new(KeyCode::Char('v'), chord)));
    assert_eq!(
        crate::widget_render::patcher::patcher_visible_node_count_for_test(&patcher),
        before + 1,
        "Ctrl-Shift-V pastes the copied node"
    );
}

/// Escape dismisses an error bubble through the Lisp ESC binding. The patcher
/// refuses Escape outside text entry, so the editor's Escape path must offer
/// it to :on-focus-key before blurring.
#[test]
fn escape_through_editor_dismisses_an_error_bubble_on_a_focused_patcher() {
    let path = temp_file_path("patcher-escape-error-bubble");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();
    let mut editor = real_patcher_lisp_editor(&[&path]);
    let patcher = patcher_layout_nodes(&editor).remove(0);
    editor.set_focused_widget(patcher.clone());
    let bubble_id = crate::widget_render::patcher::show_agentic_error_bubble_for_test(&patcher);

    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    assert_eq!(
        crate::widget_render::patcher::patcher_agentic_bubble_dismissed_for_test(
            &patcher, &bubble_id
        ),
        Some(true),
        "Escape dismisses the error bubble"
    );
    assert!(
        editor.focused_widget_node().is_some(),
        "a handled Escape keeps the patcher focused"
    );

    // With nothing left to dismiss, Escape blurs as before.
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(editor.focused_widget_node().is_none());
}

/// A key handed to :on-focus-key runs against the focused patcher, never
/// against one an earlier refusal or right-click recorded.
#[test]
fn patcher_command_targets_the_focused_patcher_not_a_stale_one() {
    let path_a = temp_file_path("patcher-stale-target-a");
    let path_b = temp_file_path("patcher-stale-target-b");
    std::fs::write(&path_a, "(def sig (in 1))\n(out sig 1)\n").unwrap();
    std::fs::write(&path_b, "(def sig (in 2))\n(out sig 1)\n").unwrap();
    let mut editor = real_patcher_lisp_editor(&[&path_a, &path_b]);
    // Space is refused before the patcher's key_event ever runs (it is not a
    // text widget), so the widget never records itself as the target.
    editor
        .runtime_mut()
        .eval_str(r#"(eseq.patcher/bind-key " " "dismiss-bubble")"#)
        .unwrap();
    let mut patchers = patcher_layout_nodes(&editor);
    assert_eq!(patchers.len(), 2);
    let b = patchers.remove(1);
    let a = patchers.remove(0);
    let bubble_a = crate::widget_render::patcher::show_agentic_error_bubble_for_test(&a);
    // A right-click on A left it recorded.
    crate::widget_render::patcher::set_focus_key_target(&a);
    editor.set_focused_widget(b.clone());

    editor.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));

    assert_eq!(
        crate::widget_render::patcher::patcher_agentic_bubble_dismissed_for_test(&a, &bubble_a),
        Some(false),
        "a key pressed in patcher B must not act on patcher A"
    );
}

/// `unbind-key` removes a chord for good: Cmd+K no longer opens a bubble on a
/// visible patcher, focus stays put, and the global binding gets the key.
#[test]
fn unbound_patcher_chord_falls_through_to_the_global_binding() {
    let path = temp_file_path("patcher-unbind-cmd-k");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();
    let mut editor = real_patcher_lisp_editor(&[&path]);
    let primary = crate::ui::platform::primary_shortcut_modifier();
    let chord = key_str(KeyEvent::new(KeyCode::Char('k'), primary));
    editor
        .runtime_mut()
        .eval_str(&format!(
            r#"
            (eseq.patcher/unbind-key "P-k")
            (def global-k-count (state 0))
            (def count-global-k ()
              (set! global-k-count (+ global-k-count 1)))
            (bind-key "{chord}" "count-global-k")
            "#
        ))
        .unwrap();
    editor.refresh_runtime_side_effects();
    let patcher = patcher_layout_nodes(&editor).remove(0);
    editor.clear_focused_widget();

    editor.handle_key(KeyEvent::new(KeyCode::Char('k'), primary));

    assert_eq!(
        crate::widget_render::patcher::patcher_agentic_bubble_count(&patcher),
        0,
        "an unbound Cmd+K must not revive its default open-bubble binding"
    );
    assert!(
        editor.focused_widget_node().is_none(),
        "an unbound chord must not move focus to the patcher"
    );
    assert_eq!(
        editor.runtime_mut().eval_str("global-k-count").unwrap(),
        Some(Value::Number(1.0)),
        "the global binding receives the unbound chord"
    );
}

/// Menu hints name the platform-primary chord, not the legacy Ctrl duplicate
/// that sorts first, and render in platform notation.
#[test]
fn patcher_menu_hint_prefers_the_primary_chord() {
    let path = temp_file_path("patcher-menu-hint");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();
    let editor = real_patcher_lisp_editor(&[&path]);
    let _ = editor;
    for (pattern, command) in [("P-c", "copy"), ("P-z", "undo"), ("P-S-z", "redo"), ("P-e", "encapsulate")] {
        assert_eq!(
            crate::widget_render::patcher::patcher_key_for_command(command),
            Some(crate::widget_render::patcher::resolve_default_binding_key(pattern)),
            "{command} hint"
        );
    }
    if crate::ui::platform::CURRENT_SHORTCUT_PLATFORM
        == crate::ui::platform::ShortcutPlatform::MacOS
    {
        assert_eq!(crate::widget_render::patcher::patcher_key_label("s-c"), "⌘C");
        assert_eq!(crate::widget_render::patcher::patcher_key_label("S-s-z"), "⇧⌘Z");
    } else {
        assert_eq!(crate::widget_render::patcher::patcher_key_label("C-S-z"), "Ctrl+Shift+Z");
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn linux_control_k_and_y_stay_with_text_editor_when_a_patcher_is_visible() {
    let path = temp_file_path("patcher-visible-linux-control-k");
    std::fs::write(&path, "(def sig (in 1))\n(out sig 1)\n").unwrap();

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor
        .runtime
        .eval_str(&format!(
            r#"(effect (patcher :height 10 :path "{}"))"#,
            path.display()
        ))
        .unwrap();
    editor.set_layout_viewport(40, 12);
    let patcher = first_patcher_layout_node(
        editor.runtime.current_layout.as_ref().expect("patcher layout"),
    )
    .expect("patcher node");
    crate::widget_render::patcher::select_first_patcher_cable_for_test(&patcher)
        .expect("selected cable");
    let initially_segmented =
        crate::widget_render::patcher::selected_patcher_cable_is_segmented_for_test(&patcher)
            .expect("selected cable state");
    editor.clear_focused_widget();

    editor.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));

    assert_eq!(
        crate::widget_render::patcher::patcher_agentic_bubble_count(&patcher),
        0,
        "Ctrl+K must retain its text-editor kill-line meaning on Linux",
    );
    assert_eq!(
        crate::widget_render::patcher::selected_patcher_cable_is_segmented_for_test(&patcher),
        Some(initially_segmented),
        "Ctrl+Y must retain its text-editor yank meaning on Linux",
    );
}

#[test]
fn tree_sample_drag_drops_on_compatible_box_target() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dropped (state ""))
                (effect
                  (h-stack :width 40 :height 4
                    (tree
                      :width 18
                      :height 2
                      :drag-type "sample"
                      :items '((:label "kick.wav" :path "/samples/kick.wav"))
                      :on-select (lambda (item) nil))
                    (box
                      :key "drop-target"
                      :width 18
                      :height 2
                      :drop-types (list "sample")
                      :drop-meta (dict :kind "test")
                      :on-drop (lambda (event)
                        (set! dropped (get (get event :payload) :path)))))) 
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(80, 10);

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 0),
        0,
        0,
        80,
        10,
        2.0,
        0.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );
    assert!(
        crate::widget_render::active_drop_hover_target().is_some(),
        "compatible drop target should become the active hover target during drag"
    );
    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::DragCopy
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );

    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("/samples/kick.wav".to_string())
    );
    assert_eq!(
        crate::widget_render::active_drop_hover_target(),
        None,
        "drop hover target should clear after mouse up"
    );
}

#[test]
fn tree_drag_payload_does_not_require_path_field() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dropped (state ""))
                (effect
                  (h-stack :width 40 :height 4
                    (tree
                      :width 18
                      :height 2
                      :drag-type "audio-effect"
                      :items '((:label "Filter" :kind "builtin-audio-effect" :name "Filter"))
                      :on-select (lambda (item) nil))
                    (box
                      :key "drop-target"
                      :width 18
                      :height 2
                      :drop-types (list "audio-effect")
                      :on-drop (lambda (event)
                        (set! dropped (get (get event :payload) :name))))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(80, 10);

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 0),
        0,
        0,
        80,
        10,
        2.0,
        0.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );

    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("Filter".to_string())
    );
}

#[test]
fn tree_item_drag_type_overrides_the_tree_default() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dropped (state ""))
                (effect
                  (h-stack :width 40 :height 4
                    (tree
                      :width 18
                      :height 2
                      :drag-type "dgen-macro"
                      :items '((:label "Factory bank" :drag-type "dgen-asset" :file "bank.json")))
                    (box
                      :width 18
                      :height 2
                      :drop-types (list "dgen-asset")
                      :on-drop (lambda (event)
                        (set! dropped (get (get event :payload) :file))))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(80, 10);

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 0),
        0, 0, 80, 10, 2.0, 0.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 24, 0),
        0, 0, 80, 10, 24.0, 0.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 24, 0),
        0, 0, 80, 10, 24.0, 0.4,
    );

    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("bank.json".to_string())
    );
}

#[test]
fn box_drag_payload_drops_on_compatible_box_target() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dropped (state ""))
                (effect
                  (h-stack :width 40 :height 4
                    (box
                      :key "drag-source"
                      :width 18
                      :height 2
                      :drag-type "effect-instance"
                      :drag-payload (dict :kind "audio-effect-instance" :slot 3 :name "Delay")
                      (label "Delay"))
                    (box
                      :key "drop-target"
                      :width 18
                      :height 2
                      :drop-types (list "effect-instance")
                      :on-drop (lambda (event)
                        (set! dropped (get (get event :payload) :name))))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(80, 10);

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 0),
        0,
        0,
        80,
        10,
        2.0,
        0.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );
    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::DragCopy
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );

    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("Delay".to_string())
    );
}

#[test]
fn box_drag_drops_on_target_inside_scrolled_container() {
    fn find_by_key<'a>(
        node: &'a crate::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a crate::layout::LayoutNode> {
        if node.stable_key.as_deref() == Some(key) {
            return Some(node);
        }
        node.children
            .iter()
            .find_map(|child| find_by_key(child, key))
    }

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dropped (state ""))
                (effect
                  (h-stack :width 48 :height 4
                    (box
                      :key "drag-source"
                      :width 18
                      :height 2
                      :drag-type "audio-effect"
                      :drag-payload (dict :kind "builtin-audio-effect" :name "Filter")
                      (label "Filter"))
                    (scroll :key "drop-scroll" :width 22 :height 4
                      (v-stack :gap 0
                        (box :width 20 :height 8)
                        (box
                          :key "drop-target"
                          :width 20
                          :height 2
                          :drop-types (list "audio-effect")
                          :on-drop (lambda (event)
                            (set! dropped (get (get event :payload) :name))))))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(80, 10);

    let layout = editor.widget_layout().expect("layout");
    let scroll = find_by_key(&layout, "drop-scroll").expect("drop scroll node");
    crate::widget_render::scroll::set_scroll_state(
        crate::widget_render::scroll::scroll_state_key(scroll),
        crate::widget_render::scroll::ScrollState {
            offset_y: 7.0,
            viewport_height: 4.0,
            content_height: 10.0,
            synced_selection: None,
            applied_center_bits: None,
        },
    );

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 0),
        0,
        0,
        80,
        10,
        2.0,
        0.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 24, 1),
        0,
        0,
        80,
        10,
        24.0,
        1.4,
    );
    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::DragCopy
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 24, 1),
        0,
        0,
        80,
        10,
        24.0,
        1.4,
    );

    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("Filter".to_string())
    );
}

#[test]
fn tree_sample_drag_cursor_starts_after_pointer_moves_past_threshold() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dropped (state ""))
                (effect
                  (h-stack :width 40 :height 4
                    (tree
                      :width 18
                      :height 2
                      :drag-type "sample"
                      :items '((:label "kick.wav" :path "/samples/kick.wav"))
                      :on-select (lambda (item) nil))
                    (box
                      :key "drop-target"
                      :width 18
                      :height 2
                      :drop-types (list "sample")
                      :on-drop (lambda (event)
                        (set! dropped (get (get event :payload) :path)))))) 
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(80, 10);

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 0),
        0,
        0,
        80,
        10,
        2.0,
        0.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 2, 0),
        0,
        0,
        80,
        10,
        2.2,
        0.4,
    );
    assert_eq!(crate::widget_render::active_drop_hover_target(), None);
    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::Default
    );

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );
    assert!(
        crate::widget_render::active_drop_hover_target().is_some(),
        "drag hover should start once the pointer moves past the gesture threshold"
    );
    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::DragCopy
    );

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );
    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("/samples/kick.wav".to_string())
    );
}

#[test]
fn tree_sample_drag_ignores_incompatible_box_target() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dropped (state ""))
                (effect
                  (h-stack :width 40 :height 4
                    (tree
                      :width 18
                      :height 2
                      :drag-type "sample"
                      :items '((:label "kick.wav" :path "/samples/kick.wav"))
                      :on-select (lambda (item) nil))
                    (box
                      :width 18
                      :height 2
                      :drop-types (list "instrument")
                      :on-drop (lambda (event)
                        (set! dropped "bad"))))) 
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(80, 10);

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 0),
        0,
        0,
        80,
        10,
        2.0,
        0.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );
    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::DragNotAllowed
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 24, 0),
        0,
        0,
        80,
        10,
        24.0,
        0.4,
    );

    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String(String::new())
    );
}

#[test]
fn typed_widget_drag_can_drop_on_another_tile() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dropped (state ""))
                (effect-buffer "*source*"
                  (tree
                    :width 18
                    :height 2
                    :drag-type "sample"
                    :items '((:label "kick.wav" :path "/samples/kick.wav"))
                    :on-select (lambda (item) nil)))
                (effect-buffer "*target*"
                  (box
                    :width 18
                    :height 2
                    :drop-types (list "sample")
                    :on-drop (lambda (event)
                      (set! dropped (get (get event :payload) :path)))))
                "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let source = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*source*")
        .expect("source buffer");
    let target = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*target*")
        .expect("target buffer");
    editor.set_active_buffer(editor.buffers[source].id);
    let target_tile = editor
        .split_active_tile(SplitDir::Vertical, target)
        .expect("split should create target tile");
    let source_tile = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|id| *id != target_tile)
        .expect("source tile");
    editor.switch_active_tile(source_tile);
    editor.update_tile_rects(100, 20);

    let (source_col, source_row, _, _) = editor
        .tile_content_area(source_tile, 1)
        .expect("source content area");
    let (target_col, target_row, _, _) = editor
        .tile_content_area(target_tile, 1)
        .expect("target content area");
    let down = (source_col as f32 + 2.0, source_row as f32 + 0.4);
    let drop = (target_col as f32 + 2.0, target_row as f32 + 0.4);

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            down.0.floor() as u16,
            down.1.floor() as u16,
        ),
        down.0,
        down.1,
        1,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            drop.0.floor() as u16,
            drop.1.floor() as u16,
        ),
        drop.0,
        drop.1,
        1,
    );
    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::DragCopy
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            drop.0.floor() as u16,
            drop.1.floor() as u16,
        ),
        drop.0,
        drop.1,
        1,
    );

    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("/samples/kick.wav".to_string())
    );
}

#[test]
fn typed_widget_drag_can_drop_on_horizontally_scrolled_target_tile() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dropped (state ""))
                (effect-buffer "*source*"
                  (tree
                    :width 18
                    :height 2
                    :drag-type "sample"
                    :items '((:label "kick.wav" :path "/samples/kick.wav"))
                    :on-select (lambda (item) nil)))
                (effect-buffer "*target*"
                  (h-stack :gap 0
                    (box :width 30 :height 2)
                    (box
                      :key "drop-target"
                      :width 30
                      :height 2
                      :drop-types (list "sample")
                      :on-drop (lambda (event)
                        (set! dropped (get (get event :payload) :path))))))
                "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let source = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*source*")
        .expect("source buffer");
    let target = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*target*")
        .expect("target buffer");
    editor.set_active_buffer(editor.buffers[source].id);
    let target_tile = editor
        .split_active_tile(SplitDir::Vertical, target)
        .expect("split should create target tile");
    let source_tile = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|id| *id != target_tile)
        .expect("source tile");
    editor.switch_active_tile(source_tile);
    editor.update_tile_rects(100, 20);
    editor
        .tile_root
        .find_leaf_mut(target_tile)
        .expect("target tile leaf")
        .widget_scroll_left = 20.0;

    let (source_col, source_row, _, _) = editor
        .tile_content_area(source_tile, 0)
        .expect("source content area");
    let (target_col, target_row, _, _) = editor
        .tile_content_area(target_tile, 0)
        .expect("target content area");
    let down = (source_col as f32 + 2.0, source_row as f32 + 0.4);
    let drop = (target_col as f32 + 35.0, target_row as f32 + 0.4);

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            down.0.floor() as u16,
            down.1.floor() as u16,
        ),
        down.0,
        down.1,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            drop.0.floor() as u16,
            drop.1.floor() as u16,
        ),
        drop.0,
        drop.1,
        0,
    );
    assert_eq!(
        editor.widget_cursor(),
        crate::widget_render::WidgetCursor::DragCopy
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            drop.0.floor() as u16,
            drop.1.floor() as u16,
        ),
        drop.0,
        drop.1,
        0,
    );

    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("/samples/kick.wav".to_string())
    );
}

#[test]
fn scrolled_tree_double_click_and_drag_use_visible_row() {
    fn find_by_key<'a>(
        node: &'a crate::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a crate::layout::LayoutNode> {
        if node.stable_key.as_deref() == Some(key) {
            return Some(node);
        }
        node.children
            .iter()
            .find_map(|child| find_by_key(child, key))
    }

    let items = (0..20)
        .map(|idx| format!("(:label \"item-{idx}.wav\" :path \"/samples/item-{idx}.wav\")"))
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!(
        r#"
            (def selected (state ""))
            (def activated (state ""))
            (def dropped (state ""))
            (effect
              (h-stack :width 48 :height 5
                (scroll :key "sample-scroll" :width 20 :height 4
                  (tree
                    :key "sample-tree"
                    :width 20
                    :row-height 1.0
                    :drag-type "sample"
                    :items '({items})
                    :on-select (lambda (item) (set! selected (get item :path)))
                    :on-activate (lambda (item) (set! activated (get item :path)))))
                (box
                  :key "drop-target"
                  :width 20
                  :height 4
                  :drop-types (list "sample")
                  :on-drop (lambda (event)
                    (set! dropped (get (get event :payload) :path))))))
        "#
    );

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 10);
    editor.runtime.eval_str(&source).unwrap();
    editor.set_layout_viewport(80, 10);

    let layout = editor.widget_layout().expect("layout");
    let scroll = find_by_key(&layout, "sample-scroll").expect("scroll node");
    crate::widget_render::scroll::set_scroll_state(
        crate::widget_render::scroll::scroll_state_key(scroll),
        crate::widget_render::scroll::ScrollState {
            offset_y: 10.0,
            viewport_height: 4.0,
            content_height: 20.0,
            synced_selection: None,
            applied_center_bits: None,
        },
    );

    let click = mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 1);
    editor.handle_mouse_precise(click, 0, 0, 80, 10, 2.0, 1.4);
    assert_eq!(
        editor.runtime.eval_str("selected").unwrap().unwrap(),
        Value::String("/samples/item-11.wav".to_string())
    );
    editor.handle_mouse_precise(click, 0, 0, 80, 10, 2.0, 1.4);
    assert_eq!(
        editor.runtime.eval_str("activated").unwrap().unwrap(),
        Value::String("/samples/item-11.wav".to_string())
    );

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 3),
        0,
        0,
        80,
        10,
        2.0,
        3.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 26, 3),
        0,
        0,
        80,
        10,
        26.0,
        3.4,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 26, 3),
        0,
        0,
        80,
        10,
        26.0,
        3.4,
    );
    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("/samples/item-13.wav".to_string())
    );
}

#[test]
fn active_widget_drag_exposes_sample_payload_and_cancels_cleanly() {
    let source = r#"
        (def dropped (state ""))
        (effect
          (h-stack :width 48 :height 4
            (tree
              :key "sample-tree"
              :width 20
              :row-height 1.0
              :drag-type "sample"
              :items '((:label "808 Kick" :path "samples/kick.wav")))
            (box
              :key "drop-target"
              :width 20
              :height 4
              :drop-types (list "sample")
              :on-drop (lambda (event)
                (set! dropped (get (get event :payload) :path))))))
    "#;

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 8);
    editor.runtime.eval_str(source).unwrap();
    editor.set_layout_viewport(60, 8);

    assert!(editor.active_widget_drag().is_none());

    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 0),
        0,
        0,
        60,
        8,
        2.0,
        0.5,
    );
    let (drag_type, payload) = editor
        .active_widget_drag()
        .expect("pressing a draggable sample row arms active_widget_drag");
    assert_eq!(drag_type, "sample");
    let Value::Map(map) = payload else {
        panic!("expected map payload, got {payload:?}");
    };
    assert_eq!(
        map.get("path").map(|v| v.borrow().clone()),
        Some(Value::String("samples/kick.wav".to_string()))
    );
    assert_eq!(
        map.get("label").map(|v| v.borrow().clone()),
        Some(Value::String("808 Kick".to_string()))
    );

    // Drag over the drop target to arm hover state and DragCopy cursor.
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 26, 1),
        0,
        0,
        60,
        8,
        26.0,
        1.5,
    );
    assert_eq!(editor.widget_cursor(), crate::widget_render::WidgetCursor::DragCopy);

    // Handing the drag off to the OS cancels the in-app drag without firing on-drop.
    editor.cancel_active_widget_drag();
    assert!(editor.active_widget_drag().is_none());
    assert_eq!(editor.widget_cursor(), crate::widget_render::WidgetCursor::Default);
    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String(String::new())
    );
}

/// A sample drag handed to the OS (drag-out) keeps its in-app gesture; when
/// the OS drag comes back and is released over the window, the host replays a
/// drag + release at the drop point and it lands on the internal drop target
/// (not the external-file importer).
#[test]
fn handed_off_sample_drag_released_back_in_window_drops_internally() {
    let source = r#"
        (def dropped (state ""))
        (effect
          (h-stack :width 48 :height 4
            (tree
              :key "sample-tree"
              :width 20
              :row-height 1.0
              :drag-type "sample"
              :items '((:label "808 Kick" :path "samples/kick.wav")))
            (box
              :key "drop-target"
              :width 20
              :height 4
              :drop-types (list "sample")
              :on-drop (lambda (event)
                (set! dropped (get (get event :payload) :path))))))
    "#;

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 8);
    editor.runtime.eval_str(source).unwrap();
    editor.set_layout_viewport(60, 8);

    let press = |editor: &mut Editor, kind, col: f32, row: f32| {
        editor.handle_mouse_precise(
            mouse_event(kind, col as u16, row as u16),
            0,
            0,
            60,
            8,
            col,
            row,
        );
    };
    press(&mut editor, MouseEventKind::Down(MouseButton::Left), 2.0, 0.5);
    // Drag far enough to start the drag, then (pointer leaves the window, the
    // OS owns the pointer: no events) the host leaves the gesture alone.
    press(&mut editor, MouseEventKind::Drag(MouseButton::Left), 10.0, 2.5);
    assert!(editor.active_widget_drag().is_some());

    // OS drag released back over the drop target: the host's replay.
    press(&mut editor, MouseEventKind::Drag(MouseButton::Left), 26.0, 1.5);
    press(&mut editor, MouseEventKind::Up(MouseButton::Left), 26.0, 1.5);

    assert!(editor.active_widget_drag().is_none());
    assert_eq!(
        editor.runtime.eval_str("dropped").unwrap().unwrap(),
        Value::String("samples/kick.wav".to_string())
    );
}

#[test]
fn tiled_mouse_hit_testing_uses_fractional_tile_origin() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(24, 9);
    editor
        .runtime
        .eval_str(
            r#"
                (def picked (state ""))
                (effect
                  (tree
                    :items '(
                      (:label "one")
                      (:label "two"))
                    :on-select (lambda (item) (set! picked (get item :label)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(24, 9);

    let tile_id = editor.active_tile;
    if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
        leaf.show_border = false;
    }
    editor.cached_tile_rects = vec![(
        tile_id,
        crate::layout::Rect {
            col: 3.25,
            row: 10.5,
            width: 24.0,
            height: 10.0,
        },
    )];
    let layout = editor.widget_layout().expect("tree layout");
    let row_height = layout.rect.height / 2.0;
    let precise_col = 3.25 + layout.rect.col + 1.0;
    let precise_row = 10.5 + layout.rect.row + row_height * 0.9;

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            precise_col.floor() as u16,
            precise_row.floor() as u16,
        ),
        precise_col,
        precise_row,
        0,
    );

    let value = editor.runtime.eval_str("picked").unwrap().unwrap();
    assert_eq!(value, Value::String("one".to_string()));
}

#[test]
fn scale_factor_cell_update_relayouts_proportional_label_height() {
    struct ScaleTextMeasurer(std::sync::Arc<std::sync::atomic::AtomicU32>);
    impl crate::layout::TextMeasurer for ScaleTextMeasurer {
        fn measure_text_px(&self, text: &str, _font_size: f32) -> f32 {
            text.chars().count() as f32 * 5.0
        }

        fn line_height_px(&self, _font_size: f32) -> f32 {
            f32::from_bits(self.0.load(std::sync::atomic::Ordering::Relaxed))
        }
    }

    let line_height_bits = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(8.0f32.to_bits()));
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_text_measurer(
        Box::new(ScaleTextMeasurer(std::sync::Arc::clone(&line_height_bits))),
        10.0,
        20.0,
    );
    editor
        .runtime
        .eval_str(r#"(effect (label "scaled" :font-size 8))"#)
        .unwrap();
    let before = editor.widget_layout().expect("initial label layout");
    assert!((before.rect.height - 0.4).abs() < 0.0001, "{:?}", before.rect);

    // Wayland reports its real scale after the surface maps. The proportional
    // measurer updates through its shared scale, and the editor must update the
    // physical cell metrics and relayout in the same frame.
    line_height_bits.store(12.0f32.to_bits(), std::sync::atomic::Ordering::Relaxed);
    editor.set_layout_cell_dimensions(15.0, 30.0);
    let after = editor.widget_layout().expect("scaled label layout");
    assert!((after.rect.height - 0.4).abs() < 0.0001, "{:?}", after.rect);
}

#[test]
fn tiled_text_click_uses_precise_content_origin_and_border_inset() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abcdef\nsecond");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.set_layout_viewport(20, 8);
    struct TestTextMeasurer;
    impl crate::layout::TextMeasurer for TestTextMeasurer {
        fn measure_text_px(&self, text: &str, _font_size: f32) -> f32 {
            text.chars().count() as f32 * 10.0
        }

        fn line_height_px(&self, _font_size: f32) -> f32 {
            20.0
        }
    }
    editor.set_text_measurer(Box::new(TestTextMeasurer), 10.0, 20.0);
    editor.set_text_cell_dimensions(10.0, 20.0, 10.0, 20.0);

    let tile_id = editor.active_tile;
    if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
        leaf.show_border = true;
        leaf.border_width_px = 2.0;
    }
    editor.cached_tile_rects = vec![(
        tile_id,
        crate::layout::Rect {
            col: 3.25,
            row: 10.5,
            width: 20.0,
            height: 8.0,
        },
    )];
    let precise_col: f32 = 3.25 + 0.2 + 2.9;
    let precise_row: f32 = 10.5 + 0.1 + 0.9;
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            precise_col.floor() as u16,
            precise_row.floor() as u16,
        ),
        precise_col,
        precise_row,
        0,
    );

    assert_eq!(editor.active_buffer().cursor, (0, 2));
}

#[test]
fn reveal_widget_pans_the_tile_to_the_keyed_widget() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (h-stack :gap 0
                    (box :key "wide-box-0" :width 8 :height 2)
                    (box :key "wide-box-1" :width 8 :height 2)
                    (box :key "wide-box-2" :width 8 :height 2)
                    (box :key "wide-box-3" :width 8 :height 2)
                    (box :key "wide-box-4" :width 8 :height 2)
                    (box :key "wide-box-5" :width 8 :height 2)
                    (box :key "wide-box-6" :width 8 :height 2)
                    (box :key "wide-box-7" :width 8 :height 2)
                    (box :key "wide-box-8" :width 8 :height 2)
                    (box :key "wide-box-9" :width 8 :height 2)))
            "#,
        )
        .unwrap();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport_exact(20.0, 8.0);
    editor.sync_layout_to_active_leaf();
    assert_eq!(editor.widget_scroll_left(), 0.0);

    let name = editor.active_buffer().name.clone();
    editor
        .runtime
        .request_reveal_widget(name.clone(), "wide-box-7".to_string());
    editor.refresh_runtime_side_effects();
    let left = editor.widget_scroll_left();
    // Box 7 starts at col 56; content is 80 wide in a 20-wide viewport, so
    // the pan lands at 55.5 (half a cell of margin), inside the 60 limit.
    assert!((left - 55.5).abs() < 0.01, "revealed left = {left}");

    // An unknown key leaves the offset alone and does not pin the request.
    editor
        .runtime
        .request_reveal_widget(name.clone(), "no-such-widget".to_string());
    editor.refresh_runtime_side_effects();
    assert!((editor.widget_scroll_left() - 55.5).abs() < 0.01);

    // An empty key pans back to the start.
    editor.runtime.request_reveal_widget(name, String::new());
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.widget_scroll_left(), 0.0);
}

#[test]
fn metal_tiled_widget_click_uses_fractional_layout_viewport_without_relayout() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime
        .eval_str(
            r#"
                (def clicked (state false))
                (effect
                  (button "hit"
                    :width 4
                    :height 1
                    :on-click (lambda (info) (set! clicked true))))
            "#,
        )
        .unwrap();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;

    let tile_id = editor.active_tile;
    if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
        leaf.show_border = true;
        leaf.show_status = false;
        leaf.border_width_px = 0.25;
    }
    editor.cached_tile_rects = vec![(
        tile_id,
        crate::layout::Rect {
            col: 3.25,
            row: 10.5,
            width: 20.0,
            height: 8.0,
        },
    )];
    editor.set_layout_viewport_exact(19.5, 7.5);
    editor.runtime.drain_rendered_layouts();
    let layout_revision = editor.widget_layout_revision();

    let precise_col: f32 = 3.25 + 0.25 + 0.5;
    let precise_row: f32 = 10.5 + 0.25 + 0.5;
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            precise_col.floor() as u16,
            precise_row.floor() as u16,
        ),
        precise_col,
        precise_row,
        0,
    );

    assert_eq!(editor.widget_layout_revision(), layout_revision);
    assert!(
        editor.runtime.drain_rendered_layouts().is_empty(),
        "routing a Metal tile click must not relayout from fractional viewport to floored viewport"
    );
    assert_eq!(
        editor.runtime.eval_str("clicked").unwrap().unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn metal_tiled_fill_widget_does_not_scroll_horizontally_from_floored_content_width() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (box :width :fill :height :fill
                    (label "fits")))
            "#,
        )
        .unwrap();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;

    let tile_id = editor.active_tile;
    if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
        leaf.show_border = true;
        leaf.show_status = false;
        leaf.border_width_px = 0.25;
    }
    editor.cached_tile_rects = vec![(
        tile_id,
        crate::layout::Rect {
            col: 3.25,
            row: 10.5,
            width: 20.0,
            height: 8.0,
        },
    )];

    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::ScrollRight, 10, 12),
        4.0,
        12.0,
        0,
    );

    let layout = editor.widget_layout().expect("widget layout");
    assert_eq!(layout.rect.width, 19.5);
    assert_eq!(
        crate::ui::hit::max_extent_exact(&layout, editor.layout_aspect()).0,
        19.5
    );
    assert_eq!(
        editor.widget_scroll_left(),
        0.0,
        "Metal tiled wheel routing must use the exact 19.5-cell layout viewport, not the floored 19-cell event width"
    );
}

#[test]
fn mouse_down_updates_knob_via_bind_shorthand() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(6, 6);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0))
                (effect
                  (knob
                    :size 2
                    :min 0
                    :max 100
                    :bind level))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(6, 6);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        1,
        1,
        6,
        6,
    );

    let value = editor.runtime.eval_str("level").unwrap().unwrap();
    match value {
        Value::Number(n) => assert!(n >= 99.0),
        _ => panic!("expected numeric knob state"),
    }
}

#[test]
fn mouse_click_toggle_via_bind_shorthand_round_trips_bool_state() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(8, 4);
    editor
        .runtime
        .eval_str(
            r#"
                (def enabled (state true))
                (effect
                  (toggle :bind enabled))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(8, 4);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        1,
        1,
        8,
        4,
    );
    assert_eq!(
        editor.runtime.eval_str("enabled").unwrap(),
        Some(Value::Bool(false))
    );

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        1,
        1,
        8,
        4,
    );
    assert_eq!(
        editor.runtime.eval_str("enabled").unwrap(),
        Some(Value::Bool(true))
    );
}

#[test]
fn box_pointer_handlers_receive_clicks_through_noninteractive_sdf_child() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(8, 4);
    editor
        .runtime
        .eval_str(
            r#"
                (def armed (state false))
                (def toggled (state false))
                (defwidget visual-dot
                  :width 2 :height 2
                  :shader (sdf/layer
                            (sdf/fill (sdf/circle 0.7) :accent)))
                (effect
                  (box :width 4 :height 2 :align :center
                    :on-mouse-down (lambda (evt) (set! armed true))
                    :on-mouse-up (lambda (evt)
                      (if armed
                        (set! toggled true)
                        nil))
                    (visual-dot)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(8, 4);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 1),
        1,
        1,
        8,
        4,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 2, 1),
        1,
        1,
        8,
        4,
    );

    assert_eq!(
        editor.runtime.eval_str("armed").unwrap(),
        Some(Value::Bool(true))
    );
    assert_eq!(
        editor.runtime.eval_str("toggled").unwrap(),
        Some(Value::Bool(true))
    );
}

#[test]
fn button_release_stays_bound_to_the_original_pressed_button() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(8, 4);
    editor
        .runtime
        .eval_str(
            r#"
                (def pressed (state false))
                (def released (state false))
                (effect
                  (button "hold" :width 4 :height 2
                    :on-press (lambda (evt) (set! pressed true))
                    :on-release (lambda (evt) (set! released true))))
                "#,
        )
        .unwrap();

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 1),
        1,
        1,
        8,
        4,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 7, 3),
        1,
        1,
        8,
        4,
    );

    assert_eq!(
        editor.runtime.eval_str("pressed").unwrap(),
        Some(Value::Bool(true))
    );
    assert_eq!(
        editor.runtime.eval_str("released").unwrap(),
        Some(Value::Bool(true)),
        "releasing outside the button must not leave a momentary action engaged"
    );
}

#[test]
fn knob_updates_shared_label_state_from_each_binding() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 12);
    editor
        .runtime
        .eval_str(
            r#"
                (defstate steps '(20 30 40 50))
                (effect
                  (h-stack
                    (grid :cols 4 :col-width 4
                      (each steps |step|
                        (knob :min 0 :max 100 :bind step)))
                    (grid :cols 4 :col-width 4
                      (each steps |step|
                        (label (fmt "{:.0}" step))))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 12);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        1,
        1,
        40,
        12,
    );

    let value = editor.runtime.eval_str("steps").unwrap().unwrap();
    let Value::List(items) = value else {
        panic!("expected steps list");
    };
    let first = items[0].borrow().clone();
    match first {
        Value::Number(n) => assert!(n >= 99.0),
        _ => panic!("expected numeric step"),
    }

    let layout = editor.runtime.current_layout.as_ref().expect("layout");
    let rendered = crate::layout::format_layout_tree_lines(layout, 0);
    assert!(
        rendered.iter().any(|line| line.contains("text=\"100\"")),
        "expected shared label text to reflect updated knob value: {rendered:?}"
    );
}

#[test]
fn knob_drag_clamps_after_leaving_hit_rect() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(10, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0))
                (effect
                  (knob
                    :size 4
                    :min 0
                    :max 100
                    :bind level))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(10, 10);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 4),
        1,
        1,
        10,
        10,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 2, 0),
        1,
        1,
        10,
        10,
    );

    let value = editor.runtime.eval_str("level").unwrap().unwrap();
    match value {
        Value::Number(n) => assert!(n >= 99.0),
        _ => panic!("expected numeric knob state"),
    }
}

#[test]
fn eval_sexp_replaces_previous_preview_effect_layout() {
    let init = r#"
            (def eval-sexp ()
              (let ((form (s-expression-at-cursor)))
                (if (= form "")
                  (status "No s-expression at cursor")
                  (let ((result (eval form)))
                    result))))
            (bind-key "C-x C-e" "eval-sexp")
        "#;
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.open_scratch_buffer(
        "*test*",
        "(effect (h-stack (label \"hello\") (hslider :min 0 :max 100 :bind x)))",
    );
    editor.runtime.eval_str("(defstate x 0)").unwrap();
    editor.active_buffer_mut().cursor = (0, editor.active_buffer().lines[0].len());

    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));

    editor
        .active_buffer_mut()
        .set_text("(effect (h-stack (hslider :min 0 :max 100 :bind x)))");
    editor.active_buffer_mut().cursor = (0, editor.active_buffer().lines[0].len());

    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    editor.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));

    editor
        .runtime
        .set_reactive("APP", "unused", Value::Number(0.0));
    let layout = editor.runtime.current_layout.as_ref().expect("layout");
    assert_eq!(layout.widget_type, "h-stack");
    assert_eq!(layout.children.len(), 1);
    assert_eq!(layout.children[0].widget_type, "hslider");
}

#[test]
fn mouse_drag_updates_bound_step_field_from_each() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 6);
    editor
        .runtime
        .eval_str(
            r#"
                (defstate pattern
                  (dict :steps
                    (list
                      (dict :velocity 20)
                      (dict :velocity 50))))
                (effect
                  (h-stack
                    (each pattern.steps |v|
                      (hslider :min 0 :max 100 :bind v.velocity))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 6);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 10, 1),
        1,
        1,
        40,
        6,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 10, 1),
        1,
        1,
        40,
        6,
    );

    let value = editor.runtime.eval_str("pattern.steps").unwrap().unwrap();
    let Value::List(items) = value else {
        panic!("expected steps list");
    };
    let first = items[0].borrow().clone();
    let Value::Map(map) = first else {
        panic!("expected step map");
    };
    let velocity = map.get("velocity").expect("velocity").borrow().clone();
    match velocity {
        Value::Number(n) => assert!(n > 50.0),
        _ => panic!("expected numeric velocity"),
    }
}

#[test]
fn mouse_drag_updates_bound_list_item_from_each() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 12);
    editor
        .runtime
        .eval_str(
            r#"
                (defstate steps '(20 30 40 50 60))
                (effect
                  (h-stack
                    (each steps |step|
                      (vslider :min 0 :max 100 :bind step))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 12);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 5),
        1,
        1,
        40,
        12,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 1, 2),
        1,
        1,
        40,
        12,
    );

    let value = editor.runtime.eval_str("steps").unwrap().unwrap();
    let Value::List(items) = value else {
        panic!("expected steps list");
    };
    match &*items[0].borrow() {
        Value::Number(n) => assert!(*n > 20.0),
        _ => panic!("expected numeric step"),
    }
}

#[test]
fn mouse_updates_zipped_destructured_each_bindings() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 12);
    editor
        .runtime
        .eval_str(
            r#"
                (defstate toggles (list true true))
                (defstate levels (list 20 30))
                (effect
                  (h-stack :gap 1
                    (each (zip toggles levels) |(enabled level)|
                      (v-stack :gap 1
                        (toggle :bind enabled)
                        (vslider :min 0 :max 100 :bind level)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(20, 12);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        1,
        1,
        20,
        12,
    );

    let toggles = editor.runtime.eval_str("toggles").unwrap().unwrap();
    let Value::List(toggle_items) = toggles else {
        panic!("expected toggle list");
    };
    assert_eq!(*toggle_items[0].borrow(), Value::Bool(false));

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 6),
        1,
        1,
        20,
        12,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 1, 3),
        1,
        1,
        20,
        12,
    );

    let levels = editor.runtime.eval_str("levels").unwrap().unwrap();
    let Value::List(level_items) = levels else {
        panic!("expected level list");
    };
    match &*level_items[0].borrow() {
        Value::Number(n) => assert!(*n > 20.0),
        _ => panic!("expected numeric level"),
    }
}

#[test]
fn reevaluating_defstate_and_effect_rebuilds_each_layout() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());

    editor
        .runtime
        .eval_str("(defstate steps '(1 2 3 4 5))")
        .unwrap();
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (h-stack
                    (each steps |step|
                      (vslider :min 0 :max 100 :bind step))))
                "#,
        )
        .unwrap();

    let layout = editor.runtime.current_layout.as_ref().expect("layout");
    assert_eq!(layout.children.len(), 5);

    editor
        .runtime
        .eval_str("(defstate steps '(1 2 3 4 5 6 7 8 9))")
        .unwrap();
    let result = editor.runtime.eval_str(
        r#"
                (effect
                  (h-stack
                    (each steps |step|
                      (vslider :min 0 :max 100 :bind step))))
                "#,
    );

    assert!(result.is_ok(), "effect re-eval failed: {result:?}");
    let layout = editor.runtime.current_layout.as_ref().expect("layout");
    assert_eq!(layout.children.len(), 9);
}

#[test]
fn dired_mode_loads_and_refreshes() {
    let init = std::fs::read_to_string(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../content/core/init.lisp")).unwrap_or_default();
    let runtime = Runtime::new();
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );

    // Call dired-here and verify full state
    editor.call_lisp_handler("dired-here");

    assert_eq!(editor.active_buffer().name, "*dired*");
    assert!(
        editor.active_buffer().read_only,
        "dired buffer should be read-only, mode={:?}",
        editor.active_buffer().mode
    );
    assert!(
        matches!(editor.active_buffer().mode, BufferMode::Named(ref n) if n == "dired-mode"),
        "mode should be dired-mode, got {:?}",
        editor.active_buffer().mode
    );
    assert!(
        editor.widget_layout().is_none(),
        "dired should not have a widget layout"
    );
    assert!(
        editor.active_buffer().lines.len() >= 3,
        "dired should render a text listing"
    );
    assert_eq!(
        editor.active_buffer().cursor.0,
        2,
        "cursor should land on ../"
    );
}

#[test]
fn editable_widget_buffers_do_not_auto_focus_widgets() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8 :selected true))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| e))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    assert_eq!(editor.focused_widget_id(), None);
}

/// A focused number picker owns digits from the *first* keypress, so digit-keyed
/// global shortcuts (roll rates) must not consume the key that starts the edit.
#[test]
fn focused_numeric_widgets_capture_digits_before_the_edit_starts() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor.refresh_runtime_side_effects();
    let tree = editor
        .runtime_mut()
        .eval_str(
            r#"
                (v-stack
                  (button "Go" :key "num-button" :width 8 :height 1.4)
                  (number-picker
                    :key "num-picker"
                    :value 12 :min 0 :max 99 :decimals 0
                    :width 8 :height 1.4))
                "#,
        )
        .expect("build widget tree")
        .expect("widget tree");
    editor
        .active_buffer_mut()
        .set_widget_tree(Some(tree.clone()), None);
    editor.runtime_mut().set_widget_tree(tree);
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(40, 10);
    let _ = editor.widget_layout().expect("layout");

    assert!(!editor.focused_widget_captures_numeric_input());

    assert!(editor.focus_widget_by_stable_key("num-button", Some("button")));
    assert!(
        !editor.focused_widget_captures_numeric_input(),
        "a button does not take numeric input"
    );

    assert!(editor.focus_widget_by_stable_key("num-picker", Some("number-picker")));
    let picker_id = editor.focused_widget_id().expect("picker focus");
    assert!(
        !crate::widget_render::number_picker::number_picker_edit_state(picker_id).editing,
        "the picker starts idle — the guard must not depend on it already editing"
    );
    assert!(
        editor.focused_widget_captures_numeric_input(),
        "a focused, idle number picker still owns the first digit"
    );
}

/// A focused button must not swallow Backspace: destructive global shortcuts
/// (select-all then Backspace over a step selection) defer to a focused widget
/// only when that widget genuinely handles the key.
#[test]
fn focused_widget_consumes_key_only_for_real_key_handlers() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor.refresh_runtime_side_effects();
    let tree = editor
        .runtime_mut()
        .eval_str(
            r#"
                (v-stack
                  (button "Go" :key "focus-button" :width 8 :height 1.4)
                  (text-input :key "focus-text" :value "" :width 12 :height 1.4)
                  (number-picker
                    :key "focus-picker"
                    :value 12 :min 0 :max 99 :decimals 0
                    :width 8 :height 1.4))
                "#,
        )
        .expect("build widget tree")
        .expect("widget tree");
    editor
        .active_buffer_mut()
        .set_widget_tree(Some(tree.clone()), None);
    editor.runtime_mut().set_widget_tree(tree);
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(40, 10);
    let _ = editor.widget_layout().expect("layout");

    assert!(editor.focus_widget_by_stable_key("focus-button", Some("button")));
    assert!(
        !editor.focused_widget_consumes_key(KeyCode::Backspace, KeyModifiers::NONE),
        "a focused button must let Backspace through to the global shortcut"
    );
    assert!(
        editor.focused_widget_consumes_key(KeyCode::Enter, KeyModifiers::NONE),
        "a button does handle Enter"
    );

    assert!(editor.focus_widget_by_stable_key("focus-text", Some("text-input")));
    assert!(
        editor.focused_widget_consumes_key(KeyCode::Backspace, KeyModifiers::NONE),
        "a text input owns Backspace"
    );

    assert!(editor.focus_widget_by_stable_key("focus-picker", Some("number-picker")));
    assert!(
        !editor.focused_widget_consumes_key(KeyCode::Backspace, KeyModifiers::NONE),
        "an idle number picker does not own Backspace"
    );
    editor.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE));
    assert!(
        editor.focused_widget_consumes_key(KeyCode::Backspace, KeyModifiers::NONE),
        "a number picker mid-edit does own Backspace"
    );
}

#[test]
fn probing_focused_text_input_for_backspace_does_not_move_its_caret() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str("(def name (state \"alec\"))")
        .expect("define text state");
    let tree = editor
        .runtime_mut()
        .eval_str(
            r#"
            (text-input
              :key "rename-input"
              :width 20
              :value "alec"
              :on-change |value| (set! name value))
            "#,
        )
        .expect("build text input")
        .expect("text input tree");
    editor
        .active_buffer_mut()
        .set_widget_tree(Some(tree.clone()), None);
    editor.runtime_mut().set_widget_tree(tree);
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(30, 8);
    let layout = editor.widget_layout().expect("text input layout");
    let input = super::find_layout_node_by_stable_key(layout.as_ref(), "rename-input")
        .expect("rename input")
        .clone();
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            (input.rect.col + input.rect.width - 1.0) as u16,
            input.rect.row as u16,
        ),
        0,
        0,
        30,
        8,
        input.rect.col + input.rect.width - 1.0,
        input.rect.row + 0.5,
    );

    // The click focuses the input; where it puts the caret depends on font
    // metrics this harness lacks.
    editor.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    assert!(editor.focused_widget_consumes_key(
        KeyCode::Backspace,
        KeyModifiers::NONE,
    ));
    editor.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));

    assert_eq!(
        editor.runtime_mut().eval_str("name"),
        Ok(Some(Value::String("ale".to_string()))),
        "the consumption probe must not move the caret before dispatch"
    );
}

#[test]
fn focused_number_picker_escape_cancels_edit_and_runs_global_escape_binding() {
    let init = r#"
        (def escape-count (state 0))
        (def handle-global-escape ()
          (do
            (set! escape-count (+ escape-count 1))
            true))
        (bind-key "ESC" "handle-global-escape")
    "#;
    let runtime = Runtime::with_init_source(init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.set_layout_viewport(30, 8);
    editor.refresh_runtime_side_effects();
    let tree = editor
        .runtime_mut()
        .eval_str(
            r#"
                (number-picker
                  :key "focused-picker"
                  :value 12
                  :min 0
                  :max 99
                  :decimals 0
                  :width 8
                  :height 1.4)
                "#,
        )
        .expect("build number picker")
        .expect("number picker should produce a widget tree");
    editor
        .active_buffer_mut()
        .set_widget_tree(Some(tree.clone()), None);
    editor.runtime_mut().set_widget_tree(tree);
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(30, 8);
    let _ = editor.widget_layout().expect("number picker layout");
    assert!(editor.focus_widget_by_stable_key("focused-picker", Some("number-picker")));
    let picker_id = editor.focused_widget_id().expect("number picker focus");

    editor.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE));
    assert!(
        crate::widget_render::number_picker::number_picker_edit_state(picker_id).editing,
        "numeric input should put the focused picker into edit mode"
    );

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    assert!(
        !crate::widget_render::number_picker::number_picker_edit_state(picker_id).editing,
        "Escape should cancel the picker edit"
    );
    assert_eq!(
        editor.focused_widget_id(),
        None,
        "Escape should blur the picker"
    );
    assert_eq!(
        editor.runtime_mut().eval_str("escape-count").unwrap(),
        Some(Value::Number(1.0)),
        "the same Escape keypress should continue to the global binding"
    );
}

#[test]
fn focused_number_picker_second_enter_keeps_focus_without_reentering_edit_mode() {
    let init = r#"
        (def enter-count (state 0))
        (def change-count (state 0))
        (def current-value (state 12))
        (def handle-global-enter ()
          (do
            (set! enter-count (+ enter-count 1))
            true))
        (bind-key "RET" "handle-global-enter")
    "#;
    let runtime = Runtime::with_init_source(init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init.to_string()),
            ..EditorConfig::default()
        },
    );
    editor.set_layout_viewport(30, 8);
    editor.refresh_runtime_side_effects();
    let tree = editor
        .runtime_mut()
        .eval_str(
            r#"
                (number-picker
                  :key "focused-enter-picker"
                  :value current-value
                  :min 0
                  :max 99
                  :decimals 0
                  :width 8
                  :height 1.4
                  :on-change (lambda (v)
                    (do
                      (set! current-value v)
                      (set! change-count (+ change-count 1)))))
                "#,
        )
        .expect("build number picker")
        .expect("number picker should produce a widget tree");
    editor
        .active_buffer_mut()
        .set_widget_tree(Some(tree.clone()), None);
    editor.runtime_mut().set_widget_tree(tree);
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(30, 8);
    let _ = editor.widget_layout().expect("number picker layout");
    assert!(editor.focus_widget_by_stable_key("focused-enter-picker", Some("number-picker")));
    let picker_id = editor.focused_widget_id().expect("number picker focus");

    editor.handle_key(KeyEvent::new(KeyCode::Char('4'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    assert!(
        crate::widget_render::number_picker::number_picker_edit_state(picker_id).editing,
        "typing digits should enter edit mode"
    );

    // First Enter commits and hides the cursor while keeping focus.
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        !crate::widget_render::number_picker::number_picker_edit_state(picker_id).editing,
        "first Enter should exit edit mode"
    );
    assert_eq!(
        editor.focused_widget_id(),
        Some(picker_id),
        "first Enter should keep focus on the number picker"
    );
    assert_eq!(
        editor.runtime_mut().eval_str("current-value").unwrap(),
        Some(Value::Number(42.0))
    );
    assert_eq!(
        editor.runtime_mut().eval_str("change-count").unwrap(),
        Some(Value::Number(1.0))
    );
    assert_eq!(
        editor.runtime_mut().eval_str("enter-count").unwrap(),
        Some(Value::Number(0.0))
    );

    // Second Enter must keep focus, stay out of edit mode, and not fall through.
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        !crate::widget_render::number_picker::number_picker_edit_state(picker_id).editing,
        "second Enter must not re-enter text/number input mode"
    );
    assert_eq!(
        editor.focused_widget_id(),
        Some(picker_id),
        "second Enter should keep focus on the number picker"
    );
    assert_eq!(
        editor.runtime_mut().eval_str("change-count").unwrap(),
        Some(Value::Number(1.0)),
        "second Enter must not re-fire :on-change"
    );
    assert_eq!(
        editor.runtime_mut().eval_str("enter-count").unwrap(),
        Some(Value::Number(0.0)),
        "second Enter must not fall through to global RET bindings"
    );

    // Also verify editable ViewMode::Both: second Enter must not insert a newline into the buffer.
    editor.active_buffer_mut().view_mode = super::ViewMode::Both;
    editor.active_buffer_mut().set_text("hello");
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "hello");
    assert_eq!(editor.focused_widget_id(), Some(picker_id));
    assert!(
        !crate::widget_render::number_picker::number_picker_edit_state(picker_id).editing
    );
}

#[test]
fn click_outside_focused_number_picker_blurs_it() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    let tree = editor
        .runtime_mut()
        .eval_str(
            r#"
                (number-picker
                  :key "drag-picker"
                  :value 12
                  :min 0
                  :max 99
                  :decimals 0
                  :width 8
                  :height 1.4)
                "#,
        )
        .expect("build number picker")
        .expect("number picker should produce a widget tree");
    editor
        .active_buffer_mut()
        .set_widget_tree(Some(tree.clone()), None);
    editor.runtime_mut().set_widget_tree(tree);
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(30, 8);
    let layout = editor.widget_layout().expect("number picker layout");
    let picker =
        super::find_layout_node_by_stable_key(layout.as_ref(), "drag-picker").expect("picker node");
    let (col, row) = (
        picker.rect.col + picker.rect.width * 0.5,
        picker.rect.row + picker.rect.height * 0.5,
    );

    // Drag on the picker (mouse down + drag + up) — this focuses it.
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            col as u16,
            row as u16,
        ),
        0,
        0,
        30,
        8,
        col,
        row,
    );
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            col as u16,
            (row + 1.0) as u16,
        ),
        0,
        0,
        30,
        8,
        col,
        row + 1.0,
    );
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            col as u16,
            (row + 1.0) as u16,
        ),
        0,
        0,
        30,
        8,
        col,
        row + 1.0,
    );
    assert!(
        editor.focused_widget_id().is_some(),
        "dragging the picker should focus it"
    );

    // Click well outside the picker — focus must clear.
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 25, 6),
        0,
        0,
        30,
        8,
        25.0,
        6.0,
    );
    assert_eq!(
        editor.focused_widget_id(),
        None,
        "clicking outside the focused picker should blur it"
    );
}

#[test]
fn editable_buffers_keep_text_navigation_when_widget_is_unfocused() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.active_buffer_mut().set_text("abc");
    editor.active_buffer_mut().cursor = (0, 1);
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8 :selected true))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| e))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    assert_eq!(editor.focused_widget_id(), None);

    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().cursor, (0, 2));

    editor.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().text(), "ac");
}

#[test]
fn timeline_draw_click_focuses_even_without_pointer_down_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :tool :draw
                    :lanes (list (dict :id 0 :label "L0"))
                    :items ()
                    :view-start 0
                    :view-duration 16
                    :on-action |e| e))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 10, 3),
        1,
        1,
        30,
        8,
    );

    assert!(
        editor.focused_widget_id().is_some(),
        "timeline clicks should focus even when mouse-down does not dispatch an action"
    );
}

#[test]
fn widget_interaction_survives_buffer_switch() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 6);

    editor
        .runtime_mut()
        .eval_str(
            r#"(def level (state 0))
               (effect (hslider :min 0 :max 100 :value level :on-change |v| (set! level v)))"#,
        )
        .unwrap();
    editor.set_layout_viewport(20, 6);
    assert!(editor.widget_layout().is_some());

    // Interact before switch — should work
    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );
    let _val = editor.runtime_mut().eval_str("level").unwrap().unwrap();

    // Switch away
    editor.open_scratch_buffer("*other*", "hello");
    assert!(editor.widget_layout().is_none());

    // Switch back
    let id = editor
        .buffers
        .iter()
        .find(|b| b.name == "*scratch*")
        .unwrap()
        .id;
    editor.set_active_buffer(id);
    assert!(
        editor.widget_layout().is_some(),
        "layout should be restored"
    );

    // Try to interact after switch back
    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );

    let val = editor.runtime_mut().eval_str("level").unwrap().unwrap();
    match val {
        Value::Number(n) => assert!(n > 0.0, "level should have changed, got {n}"),
        _ => panic!("expected number"),
    }
}

#[test]
fn widget_tree_survives_buffer_switch() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 6);

    // Create an effect layout in the scratch buffer
    editor
        .runtime_mut()
        .eval_str(
            r#"(def level (state 0))
               (effect (hslider :min 0 :max 100 :value level :on-change |v| (set! level v)))"#,
        )
        .unwrap();
    editor.set_layout_viewport(20, 6);

    assert!(
        editor.widget_layout().is_some(),
        "should have layout before switch"
    );
    let original_buffer_name = editor.active_buffer().name.clone();

    // Open a new buffer (simulating switch away)
    editor.open_scratch_buffer("*other*", "hello");
    assert_eq!(editor.active_buffer().name, "*other*");
    // Widget should be gone for this buffer
    assert!(
        editor.widget_layout().is_none(),
        "other buffer should have no layout"
    );

    // Switch back
    let original_id = editor
        .buffers
        .iter()
        .find(|b| b.name == original_buffer_name)
        .unwrap()
        .id;
    editor.set_active_buffer(original_id);
    assert_eq!(editor.active_buffer().name, original_buffer_name);

    // Widget should be restored
    assert!(
        editor.widget_layout().is_some(),
        "widget layout should be restored after switching back. widget_tree={:?}",
        editor.active_buffer().widget_tree.is_some()
    );
}

#[test]
fn knob_number_rich_mod_props_survive_lisp_layout_and_emit_scene_primitives() {
    fn find_widget<'a>(
        node: &'a crate::layout::LayoutNode,
        widget_type: &str,
    ) -> Option<&'a crate::layout::LayoutNode> {
        if node.widget_type == widget_type {
            return Some(node);
        }
        node.children
            .iter()
            .find_map(|child| find_widget(child, widget_type))
    }

    let mut runtime = Runtime::new();
    runtime.register_reactive(
        "APP",
        vec![
            ("base", Value::Number(0.0)),
            ("depth-1", Value::Number(0.5)),
            ("origin", Value::Number(0.0)),
        ],
        true,
    );
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 16);
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*controls*"
              (knob-number :label "cut"
                :value 0 :min -1 :max 1 :decimals 2
                :origin #'APP.origin
                :base-value #'APP.base :base-min -1 :base-max 1
                :selected-mod-slot 1
                :mod-range-0-slot 1
                :mod-range-0-depth #'APP.depth-1
                :mod-ranges (list
                  (dict :slot 2 :depth -0.25))
                :width 4 :height 2.8
                :value-align :center))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    let controls_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*controls*")
        .unwrap()
        .id;
    editor.set_active_buffer(controls_id);

    let layout = editor.widget_layout().expect("rich knob layout");
    let knob = find_widget(&layout, "knob-number").expect("knob-number layout node");
    assert!(
        matches!(knob.props.get("mod-ranges"), Some(Value::List(items)) if items.len() == 1),
        "rich mod-ranges prop should survive Lisp -> layout: {:?}",
        knob.props.get("mod-ranges")
    );
    assert!(
        matches!(knob.props.get("origin"), Some(Value::ReactiveRef { .. })),
        "reactive origin should be accepted by knob-number: {:?}",
        knob.props.get("origin")
    );
    assert!(
        matches!(
            knob.props.get("mod-range-0-depth"),
            Some(Value::ReactiveRef { .. })
        ),
        "flat reactive mod range props should be accepted by knob-number: {:?}",
        knob.props.get("mod-range-0-depth")
    );

    let viewport = crate::widget_render::WidgetViewport {
        cell_w: 10.0,
        cell_h: 10.0,
        vp_w: 600.0,
        vp_h: 160.0,
        time_seconds: 0.0,
        focused_widget_id: None,
        focused_branch: false,
        overlay_viewport_bottom: 16.0,
        scroll_top: 0.0,
        scroll_left: 0.0,
        inherited_hover: false,
    };
    let primitives = crate::widget_render::widget_primitives_for_node(knob, viewport);
    let base_count = primitives
        .iter()
        .filter(|primitive| {
            matches!(
                primitive,
                crate::widget_render::GpuPrimitive::WidgetInstance { widget_type, .. }
                    if widget_type == "knob-number"
            )
        })
        .count();
    let range_uniforms = primitives
        .iter()
        .filter_map(|primitive| match primitive {
            crate::widget_render::GpuPrimitive::WidgetInstance {
                widget_type,
                instance,
                ..
            } if widget_type == "knob-number-mod-range" => Some(instance.uniform_b),
            _ => None,
        })
        .collect::<Vec<_>>();
    let text = primitives
        .iter()
        .filter_map(|primitive| match primitive {
            crate::widget_render::GpuPrimitive::ProportionalText(text) => {
                Some(text.text.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(base_count, 1);
    assert_eq!(range_uniforms.len(), 2);
    assert_eq!(range_uniforms[0], [0.956, 0.5, 0.375, 0.0]);
    assert!((range_uniforms[1][0] - 0.905).abs() < 0.000_01);
    assert_eq!(&range_uniforms[1][1..], &[0.5, 0.75, 1.0]);
    assert!(
        text.contains(&"cut"),
        "expected knob label text primitive: {text:?}"
    );
}

#[test]
fn cycle_view_mode_toggles_between_text_and_ui_when_ui_exists() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.active_buffer_mut().widget_tree = Some(Value::String("ui".to_string()));

    editor.runtime_mut().eval_str("(cycle-view-mode)").unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.active_buffer().view_mode, super::ViewMode::UiOnly);

    editor.runtime_mut().eval_str("(cycle-view-mode)").unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.active_buffer().view_mode, super::ViewMode::TextOnly);
}

#[test]
fn switching_to_widget_only_scratch_buffer_restores_ui_view() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(r#"(effect-buffer "*piano-roll*" (label "notes"))"#)
        .unwrap();
    editor.refresh_runtime_side_effects();

    let piano_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*piano-roll*")
        .unwrap();
    editor.buffers[piano_idx].view_mode = super::ViewMode::TextOnly;

    editor
        .runtime_mut()
        .eval_str(r#"(set-window-buffer "*piano-roll*")"#)
        .unwrap();
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().name, "*piano-roll*");
    assert_eq!(editor.active_buffer().view_mode, super::ViewMode::UiOnly);
    assert!(editor.widget_layout().is_some());
}

#[test]
fn cycle_view_mode_stays_in_text_when_no_ui_exists() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;

    editor.runtime_mut().eval_str("(cycle-view-mode)").unwrap();
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().view_mode, super::ViewMode::TextOnly);
    assert_eq!(editor.minibuffer.as_deref(), Some("No UI in this buffer"));
}

#[test]
fn text_visible_buffer_forces_status_bar_even_when_tile_hides_status() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "abc");
    let tile_id = editor.active_tile;
    editor.active_leaf_mut().show_status = false;
    editor.cached_tile_rects = vec![(
        tile_id,
        crate::layout::Rect {
            col: 0.0,
            row: 0.0,
            width: 20.0,
            height: 8.0,
        },
    )];

    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 20, 9);

    assert!(frame.tiles[0].show_status);
    assert_eq!(editor.tile_content_area(tile_id, 0).unwrap().3, 7);
}

#[test]
fn ui_only_buffer_can_still_hide_status_bar() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    let tile_id = editor.active_tile;
    editor.active_leaf_mut().show_status = false;
    editor.cached_tile_rects = vec![(
        tile_id,
        crate::layout::Rect {
            col: 0.0,
            row: 0.0,
            width: 20.0,
            height: 8.0,
        },
    )];

    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 20, 9);

    assert!(!frame.tiles[0].show_status);
    assert_eq!(editor.tile_content_area(tile_id, 0).unwrap().3, 8);
}

#[test]
fn hidden_ui_only_status_bar_reappears_for_chord_and_minibuffer_input() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let dir = std::env::temp_dir().join(format!(
        "eseqlisp-hidden-ui-minibuffer-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("font-demo.lisp"), "(demo)\n").unwrap();
    editor.active_buffer_mut().path = Some(dir.join("anchor.lisp"));
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.active_leaf_mut().show_status = false;
    let tile_id = editor.active_tile;

    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 40, 9);
    assert!(!frame.tiles[0].show_status);
    assert_eq!(editor.tile_content_area(tile_id, 0).unwrap().3, 8);

    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 40, 9);
    let status: String = frame.tiles[0]
        .frame
        .status_cells
        .iter()
        .map(|cell| cell.ch)
        .collect();
    assert!(frame.tiles[0].show_status);
    assert_eq!(editor.tile_content_area(tile_id, 0).unwrap().3, 7);
    assert!(status.contains("C-x -"));

    editor.handle_key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 40, 9);
    let status: String = frame.tiles[0]
        .frame
        .status_cells
        .iter()
        .map(|cell| cell.ch)
        .collect();
    assert!(frame.tiles[0].show_status);
    assert!(status.contains("Find file: "));

    editor.minibuffer_input = Some(super::MinibufferMode::FindFile {
        input: "demo".to_string(),
        selected: 0,
    });
    assert_eq!(
        editor.minibuffer_prompt().as_deref(),
        Some("Find file: demo  [font-demo.lisp]")
    );
    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 40, 9);
    let status: String = frame.tiles[0]
        .frame
        .status_cells
        .iter()
        .map(|cell| cell.ch)
        .collect();
    assert!(frame.tiles[0].show_status);
    assert!(status.contains("Find file: demo"), "{status}");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 40, 9);
    assert!(!frame.tiles[0].show_status);
    assert_eq!(editor.tile_content_area(tile_id, 0).unwrap().3, 8);
}

#[test]
fn hidden_ui_only_status_bar_reappears_in_inspect_mode() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.active_leaf_mut().show_status = false;
    let tile_id = editor.active_tile;

    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 40, 9);
    assert!(!frame.tiles[0].show_status);
    assert_eq!(editor.tile_content_area(tile_id, 0).unwrap().3, 8);

    editor.toggle_inspect_mode();
    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 40, 9);
    let status: String = frame.tiles[0]
        .frame
        .status_cells
        .iter()
        .map(|cell| cell.ch)
        .collect();
    assert!(frame.tiles[0].show_status);
    assert_eq!(editor.tile_content_area(tile_id, 0).unwrap().3, 7);
    assert!(status.contains("Inspect mode"), "{status}");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 40, 9);
    assert!(!frame.tiles[0].show_status);
    assert_eq!(editor.tile_content_area(tile_id, 0).unwrap().3, 8);
}

#[test]
fn describe_shows_a_widgets_doc_and_props() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let text = editor.describe_function_text("matrix");
    assert!(text.contains("An editable grid of numbers"), "{text}");
    assert!(text.contains("Props: :value :rows :cols"), "{text}");
    assert!(text.contains("Every widget also takes :key"), "{text}");
}

/// The agent learns widgets from `describe`: a widget without a doc or a
/// props list is one it will rebuild from boxes.
#[test]
fn every_builtin_widget_documents_itself_and_its_props() {
    let undocumented: Vec<&str> = crate::widgets::BUILTIN_WIDGET_NAMES
        .iter()
        .copied()
        .filter(|name| {
            crate::widget_render::widget_definition(name)
                .is_some_and(|definition| definition.doc().is_empty() || definition.completion_props().is_empty())
        })
        .collect();
    assert!(undocumented.is_empty(), "widgets missing a doc or completion_props: {undocumented:?}");
}

#[test]
fn explicit_source_navigation_reuses_the_inspect_source_pane() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "eseqlisp-source-pane-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let first = dir.join("first.lisp");
    let second = dir.join("second.lisp");
    std::fs::write(&first, "(label \"first\")").unwrap();
    std::fs::write(&second, "(label \"second\")").unwrap();

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let original_tile = editor.active_tile;

    editor.open_eseqlisp_file_in_source_pane(&first).unwrap();
    let source_tile = editor.active_tile;
    assert_ne!(source_tile, original_tile);
    assert_eq!(editor.tile_root.leaf_ids().len(), 2);
    assert_eq!(editor.active_buffer().path.as_deref(), Some(first.as_path()));
    assert_eq!(editor.active_buffer().view_mode, super::ViewMode::TextOnly);

    editor.switch_active_tile(original_tile);
    editor.open_eseqlisp_file_in_source_pane(&second).unwrap();
    assert_eq!(editor.active_tile, source_tile);
    assert_eq!(editor.tile_root.leaf_ids().len(), 2);
    assert_eq!(editor.active_buffer().path.as_deref(), Some(second.as_path()));

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn inspect_hover_reveals_status_for_inactive_ui_tile() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 12);
    editor.update_tile_rects(80, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*inspect-target*"
              (box :debug-name "inspect-target" :width 10 :height 4))
            (split-window-right "*inspect-target*")
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(80, 12);

    let target_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*inspect-target*")
        .unwrap();
    let target_tile = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|tile_id| {
            editor
                .tile_root
                .find_leaf(*tile_id)
                .is_some_and(|leaf| leaf.buffer_idx == target_idx)
        })
        .unwrap();
    let other_tile = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|tile_id| *tile_id != target_tile)
        .unwrap();
    editor.switch_active_tile(other_tile);
    editor
        .tile_root
        .find_leaf_mut(target_tile)
        .unwrap()
        .show_status = false;
    editor.active_leaf_mut().show_status = false;
    let other_idx = editor.tile_root.find_leaf(other_tile).unwrap().buffer_idx;
    editor.buffers[other_idx].view_mode = super::ViewMode::UiOnly;
    editor.buffers[target_idx].view_mode = super::ViewMode::UiOnly;

    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 12);
    assert!(
        !frame
            .tiles
            .iter()
            .find(|tile| tile.tile_id == target_tile)
            .unwrap()
            .show_status
    );

    editor.toggle_inspect_mode();
    let (content_col, content_row, _, _) = editor.tile_content_area(target_tile, 0).unwrap();
    let target_node = editor
        .tile_root
        .find_leaf(target_tile)
        .unwrap()
        .cached_layout
        .as_ref()
        .expect("target tile should have cached layout")
        .clone();
    let hover_col = content_col as f32 + target_node.rect.col + target_node.rect.width * 0.5;
    let hover_row = content_row as f32 + target_node.rect.row + target_node.rect.height * 0.5;
    assert!(
        editor
            .inspect_widget_node_at_tile(
                target_tile,
                content_col,
                content_row,
                hover_col,
                hover_row,
            )
            .is_some(),
        "test hover point should hit the inactive tile widget"
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Moved,
            hover_col.floor() as u16,
            hover_row.floor() as u16,
        ),
        hover_col,
        hover_row,
        0,
    );

    assert_eq!(
        editor.active_tile, other_tile,
        "inspect hover should not select the hovered tile"
    );
    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 80, 12);
    let other = frame
        .tiles
        .iter()
        .find(|tile| tile.tile_id == other_tile)
        .unwrap();
    assert!(
        !other.show_status,
        "non-hovered hidden-status UI tile should not show inspect hover info"
    );
    assert!(
        other.inspect_overlay.is_none(),
        "non-hovered tile should not have an inspect overlay"
    );
    let target = frame
        .tiles
        .iter()
        .find(|tile| tile.tile_id == target_tile)
        .unwrap();
    assert!(target.show_status);
    let overlay = target
        .inspect_overlay
        .expect("hovered tile should carry an inspect overlay");
    assert_eq!(overlay.rect, target_node.rect);
    assert!(overlay.rect.width > 0.0);
    assert!(overlay.rect.height > 0.0);
    let status = target
        .frame
        .status_cells
        .iter()
        .map(|cell| cell.ch)
        .collect::<String>();
    assert!(status.contains("Inspect:"), "{status}");
    assert!(status.contains("inspect-target"), "{status}");
}

#[test]
fn inspect_source_opens_as_root_right_tile() {
    use std::collections::HashMap;

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*left*", "(label \"left\")");
    editor
        .split_active_tile(SplitDir::Vertical, editor.active_buffer_idx())
        .expect("split should create a second tile");
    editor.set_layout_viewport(40, 10);
    editor
        .runtime_mut()
        .eval_str(r#"(effect (box :debug-name "stale-ui" :width 12 :height 4))"#)
        .unwrap();
    editor.refresh_runtime_side_effects();
    assert!(
        editor.runtime.current_layout.is_some(),
        "regression setup should start with a live UI layout"
    );
    editor.update_tile_rects(120, 20);
    let leaf_count_before = editor.tile_root.leaf_count();
    let root_width_before = editor.tile_root_rect().unwrap().width;

    let dir = std::env::temp_dir().join(format!(
        "eseqlisp-inspect-root-source-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("source.lisp");
    std::fs::write(
        &path,
        "(def render-target ()\n  (box :debug-name \"target\"))\n",
    )
    .unwrap();

    let mut props = HashMap::new();
    props.insert(
        crate::vm::SOURCE_MODULE_PATH_PROP.to_string(),
        Value::String(path.display().to_string()),
    );
    props.insert(
        "debug-name".to_string(),
        Value::String("target".to_string()),
    );
    let node = crate::layout::LayoutNode {
        widget_id: 1,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: None,
        widget_type: "box".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 1.0,
            height: 1.0,
        },
        props,
        children: Vec::new(),
        focusable: false,
        animation: Default::default(),
    };

    assert!(editor.open_source_for_inspected_node(&node).unwrap());
    editor.update_tile_rects(120, 20);

    assert_eq!(editor.tile_root.leaf_count(), leaf_count_before + 1);
    let source_tile = editor.active_tile;
    let source_leaf = editor.tile_root.find_leaf(source_tile).unwrap();
    assert_eq!(
        editor.buffers[source_leaf.buffer_idx].path.as_ref(),
        Some(&path)
    );
    assert_eq!(
        editor.buffers[source_leaf.buffer_idx].view_mode,
        super::ViewMode::TextOnly
    );
    assert!(
        editor.runtime.current_layout.is_none(),
        "source tile activation must not inherit the previously active UI layout"
    );
    let source_rect = editor.tile_rect(source_tile).unwrap();
    assert!(
        source_rect.col > root_width_before * 0.6,
        "source tile should be appended to the right of the previous layout"
    );

    let second_path = dir.join("other-source.lisp");
    std::fs::write(
        &second_path,
        "(def render-other ()\n  (button :debug-name \"other-target\"))\n",
    )
    .unwrap();
    let mut second_props = HashMap::new();
    second_props.insert(
        crate::vm::SOURCE_MODULE_PATH_PROP.to_string(),
        Value::String(second_path.display().to_string()),
    );
    second_props.insert(
        "debug-name".to_string(),
        Value::String("other-target".to_string()),
    );
    let second_node = crate::layout::LayoutNode {
        widget_id: 2,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: None,
        widget_type: "button".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 1.0,
            height: 1.0,
        },
        props: second_props,
        children: Vec::new(),
        focusable: false,
        animation: Default::default(),
    };

    assert!(editor.open_source_for_inspected_node(&second_node).unwrap());
    editor.update_tile_rects(120, 20);
    assert_eq!(
        editor.tile_root.leaf_count(),
        leaf_count_before + 1,
        "opening another inspected source file should reuse the inspect source tile"
    );
    assert_eq!(editor.active_tile, source_tile);
    let source_leaf = editor.tile_root.find_leaf(source_tile).unwrap();
    assert_eq!(
        editor.buffers[source_leaf.buffer_idx].path.as_ref(),
        Some(&second_path)
    );
    assert_eq!(editor.active_buffer().cursor, (1, 2));
}

#[test]
fn inspect_source_prefers_module_path_over_transient_source_buffer() {
    use std::collections::HashMap;

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*scripts*", "Scripts > fixtures");
    let scripts_buffer_id = editor.active_buffer().id;

    let path = std::env::temp_dir().join(format!(
        "eseqlisp-inspect-script-picker-source-{}.lisp",
        std::process::id()
    ));
    std::fs::write(
        &path,
        "(def script-ui ()\n  (number-picker :debug-name \"script-delay\"))\n",
    )
    .unwrap();

    let mut props = HashMap::new();
    props.insert(
        crate::vm::SOURCE_BUFFER_ID_PROP.to_string(),
        Value::Number(scripts_buffer_id as f64),
    );
    props.insert(
        crate::vm::SOURCE_MODULE_PATH_PROP.to_string(),
        Value::String(path.display().to_string()),
    );
    props.insert(
        "debug-name".to_string(),
        Value::String("script-delay".to_string()),
    );
    let node = crate::layout::LayoutNode {
        widget_id: 1,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: None,
        widget_type: "number-picker".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 1.0,
            height: 1.0,
        },
        props,
        children: Vec::new(),
        focusable: false,
        animation: Default::default(),
    };

    assert!(editor.open_source_for_inspected_node(&node).unwrap());
    assert_eq!(
        editor.active_buffer().path.as_ref(),
        Some(&path),
        "inspect should open the loaded script file, not the script picker buffer"
    );
    assert_eq!(editor.active_buffer().cursor, (1, 2));

    let _ = std::fs::remove_file(path);
}

#[test]
fn inspect_source_span_opens_exact_widget_form_without_legacy_identity() {
    use std::collections::HashMap;

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let path = std::env::temp_dir().join(format!(
        "eseqlisp-inspect-source-span-{}.lisp",
        std::process::id()
    ));
    let source = "(def render-target ()\n  (knob-number :label \"base\"))\n";
    std::fs::write(&path, source).unwrap();
    editor
        .runtime_mut()
        .eval_source_at_path(path.clone(), source)
        .unwrap();
    let start = source.find("(knob-number").unwrap();
    let end = source[start..]
        .find(')')
        .map(|offset| start + offset + 1)
        .unwrap();
    let revision = crate::hot_reload::hash_source(source);

    let mut props = HashMap::new();
    props.insert(
        crate::vm::SOURCE_MODULE_PATH_PROP.to_string(),
        Value::String(path.display().to_string()),
    );
    props.insert(
        crate::vm::SOURCE_START_BYTE_PROP.to_string(),
        Value::Number(start as f64),
    );
    props.insert(
        crate::vm::SOURCE_END_BYTE_PROP.to_string(),
        Value::Number(end as f64),
    );
    props.insert(
        crate::vm::SOURCE_REVISION_PROP.to_string(),
        Value::String(revision.to_string()),
    );
    let node = crate::layout::LayoutNode {
        widget_id: 1,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: None,
        widget_type: "knob-number".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 1.0,
            height: 1.0,
        },
        props,
        children: Vec::new(),
        focusable: false,
        animation: Default::default(),
    };

    assert!(super::inspect_node_has_source_identity(&node));
    assert!(editor.open_source_for_inspected_node(&node).unwrap());
    assert_eq!(editor.active_buffer().path.as_ref(), Some(&path));
    assert_eq!(
        editor.active_buffer().cursor,
        super::offset_to_position(source, start)
    );

    let _ = std::fs::remove_file(path);
}

#[test]
fn inspect_source_span_opens_evaluated_snapshot_when_file_changed() {
    use std::collections::HashMap;

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let path = std::env::temp_dir().join(format!(
        "eseqlisp-inspect-source-snapshot-{}.lisp",
        std::process::id()
    ));
    let evaluated_source = "(def render-target ()\n  (knob-number :label \"base\"))\n";
    std::fs::write(&path, evaluated_source).unwrap();
    editor
        .runtime_mut()
        .eval_source_at_path(path.clone(), evaluated_source)
        .unwrap();
    std::fs::write(
        &path,
        "(def render-target ()\n  ;; inserted after render\n  (knob-number :label \"base\"))\n",
    )
    .unwrap();
    let start = evaluated_source.find("(knob-number").unwrap();
    let end = evaluated_source[start..]
        .find(')')
        .map(|offset| start + offset + 1)
        .unwrap();
    let revision = crate::hot_reload::hash_source(evaluated_source);

    let mut props = HashMap::new();
    props.insert(
        crate::vm::SOURCE_MODULE_PATH_PROP.to_string(),
        Value::String(path.display().to_string()),
    );
    props.insert(
        crate::vm::SOURCE_START_BYTE_PROP.to_string(),
        Value::Number(start as f64),
    );
    props.insert(
        crate::vm::SOURCE_END_BYTE_PROP.to_string(),
        Value::Number(end as f64),
    );
    props.insert(
        crate::vm::SOURCE_REVISION_PROP.to_string(),
        Value::String(revision.to_string()),
    );
    let node = crate::layout::LayoutNode {
        widget_id: 1,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: None,
        widget_type: "knob-number".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 1.0,
            height: 1.0,
        },
        props,
        children: Vec::new(),
        focusable: false,
        animation: Default::default(),
    };

    assert!(editor.open_source_for_inspected_node(&node).unwrap());
    assert!(editor.active_buffer().read_only);
    assert_eq!(editor.active_buffer().path, None);
    assert_eq!(editor.active_buffer().text(), evaluated_source);
    assert_eq!(
        editor.active_buffer().cursor,
        super::offset_to_position(evaluated_source, start)
    );

    let _ = std::fs::remove_file(path);
}

#[test]
fn inspect_source_span_opens_sampler_base_knob_fixture() {
    use std::collections::HashMap;

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../content/ui/effects/sampler-panel.lisp")
        .canonicalize()
        .unwrap();
    let source = std::fs::read_to_string(&path).unwrap();
    let def_start = source.find("(def sampler-param-knob").unwrap();
    let start = source[def_start..]
        .find("(knob-number")
        .map(|offset| def_start + offset)
        .unwrap();
    let end = source[start..]
        .find(')')
        .map(|offset| start + offset + 1)
        .unwrap();

    let mut props = HashMap::new();
    props.insert(
        crate::vm::SOURCE_MODULE_PATH_PROP.to_string(),
        Value::String(path.display().to_string()),
    );
    props.insert(
        crate::vm::SOURCE_START_BYTE_PROP.to_string(),
        Value::Number(start as f64),
    );
    props.insert(
        crate::vm::SOURCE_END_BYTE_PROP.to_string(),
        Value::Number(end as f64),
    );
    props.insert(
        crate::vm::SOURCE_REVISION_PROP.to_string(),
        Value::String(crate::hot_reload::hash_source(&source).to_string()),
    );
    props.insert(
        "debug-name".to_string(),
        Value::String("sampler-param-base-base".to_string()),
    );
    let node = crate::layout::LayoutNode {
        widget_id: 1,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: None,
        widget_type: "knob-number".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 1.0,
            height: 1.0,
        },
        props,
        children: Vec::new(),
        focusable: true,
        animation: Default::default(),
    };

    assert!(editor.open_source_for_inspected_node(&node).unwrap());
    let expected_cursor = super::offset_to_position(&source, start);
    assert_eq!(editor.active_buffer().path.as_ref(), Some(&path));
    assert_eq!(editor.active_buffer().cursor, expected_cursor);
    assert!(
        editor.active_buffer().lines[expected_cursor.0].contains("(knob-number"),
        "sampler inspect target must be the constructor form, not the file top"
    );
}

#[test]
fn inspect_source_lookup_finds_debug_named_widget_form() {
    use std::collections::HashMap;

    let source = r#"
(def unrelated ()
  (box :debug-name "other"))

(def render-target ()
  (v-stack
    (box :debug-name "target-box"
      (label "inside"))))
"#;
    let mut props = HashMap::new();
    props.insert(
        "debug-name".to_string(),
        crate::vm::Value::String("target-box".to_string()),
    );
    let node = crate::layout::LayoutNode {
        widget_id: 1,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: None,
        widget_type: "box".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 1.0,
            height: 1.0,
        },
        props,
        children: Vec::new(),
        focusable: false,
        animation: Default::default(),
    };

    assert_eq!(super::find_widget_form_in_text(source, &node), Some((6, 4)));
}

#[test]
fn inspect_hit_test_prefers_source_identified_ancestor() {
    use std::collections::HashMap;

    let mut parent_props = HashMap::new();
    parent_props.insert(
        "key".to_string(),
        Value::String("seqv-select-1".to_string()),
    );
    let child = crate::layout::LayoutNode {
        widget_id: 2,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: None,
        widget_type: "label".to_string(),
        rect: crate::layout::Rect {
            row: 1.0,
            col: 1.0,
            width: 4.0,
            height: 1.0,
        },
        props: HashMap::new(),
        children: Vec::new(),
        focusable: false,
        animation: Default::default(),
    };
    let parent = crate::layout::LayoutNode {
        widget_id: 1,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: Some("seqv-select-1".to_string()),
        widget_type: "button".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 8.0,
            height: 3.0,
        },
        props: parent_props,
        children: vec![child],
        focusable: false,
        animation: Default::default(),
    };

    let (hit, _) = super::inspect_hit_test_layout(&parent, 1.2, 2.0).expect("hit");
    assert_eq!(hit.widget_id, 1);
    assert_eq!(hit.stable_key.as_deref(), Some("seqv-select-1"));
}

#[test]
fn inspect_source_lookup_finds_widget_form_with_dynamic_str_key() {
    use std::collections::HashMap;

    let source = r#"
(def seqv-step-cell (track step visible)
  (let ((odd 0))
    (box
      :width 3.05 :height 1.45
      :key (str "seqv-step-cell-" track "-" step)
      :active true
      (box :background "seqv-step-shell"))))
"#;
    let node = crate::layout::LayoutNode {
        widget_id: 1,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: Some("seqv-step-cell-1-0".to_string()),
        widget_type: "box".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 1.0,
            height: 1.0,
        },
        props: HashMap::new(),
        children: Vec::new(),
        focusable: false,
        animation: Default::default(),
    };

    let expected = source
        .find("(box\n      :width")
        .map(|offset| super::offset_to_position(source, offset));
    assert_eq!(super::find_widget_form_in_text(source, &node), expected);
}

#[test]
fn inspect_source_lookup_finds_unique_widget_form_inside_source_symbol() {
    use std::collections::HashMap;

    let source = r#"
(def instrument-panel (inst)
  (box
    (v-stack
      (waveform
        :height 4.85
        :buffer (get inst :buffer)))))
"#;
    let mut props = HashMap::new();
    props.insert(
        crate::vm::SOURCE_SYMBOL_PROP.to_string(),
        crate::vm::Value::String("instrument-panel".to_string()),
    );
    let node = crate::layout::LayoutNode {
        widget_id: 1,
        stable_widget_id: None,
        subtree_root_id: None,
        parent_subtree_root_id: None,
        stable_key: None,
        widget_type: "waveform".to_string(),
        rect: crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 1.0,
            height: 1.0,
        },
        props,
        children: Vec::new(),
        focusable: false,
        animation: Default::default(),
    };

    let expected = source
        .find("(waveform")
        .map(|offset| super::offset_to_position(source, offset));
    assert_eq!(
        super::find_unique_widget_form_in_definition(source, "instrument-panel", &node),
        expected
    );
}

fn eval_tabbed_test_layout(editor: &mut Editor) {
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (set-layout
              (list :buf "*sequencer*"
                :tabs (list
                  (list "Sequencer" "*sequencer*")
                  (list "Matrix" "*matrix*"))
                :hide-status true
                :border-radius 12
                :border-width 4))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
}

#[test]
fn side_pane_survives_a_layout_change_and_keeps_its_width() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*main*", "");
    editor.open_scratch_buffer("*fx*", "");
    editor.open_scratch_buffer("*pane*", "");
    let eval = |editor: &mut Editor, source: &str| {
        editor.runtime_mut().eval_str(source).unwrap();
        editor.refresh_runtime_side_effects();
    };
    let pane_split = |editor: &Editor| match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => match &*split.b {
            crate::tile::TileNode::Leaf(leaf) if editor.buffers[leaf.buffer_idx].name == "*pane*" => {
                Some((split.id, split.ratio))
            }
            _ => None,
        },
        crate::tile::TileNode::Leaf(_) => None,
    };

    eval(&mut editor, r#"(set-layout (list :rows 0.6 "*main*" 0.4 "*fx*"))"#);
    eval(&mut editor, r#"(select-window-for "*fx*")"#);
    eval(&mut editor, r#"(show-in-side-pane "*pane*")"#);
    let (split_id, _) = pane_split(&editor).expect("the pane opens on the right");
    editor.tile_root.content.find_split_mut(split_id).unwrap().ratio = 0.6;

    // From the pane, set-window-buffer shows the buffer in the tile used last.
    editor.open_scratch_buffer("*other*", "");
    eval(&mut editor, r#"(show-in-side-pane "*pane*")"#);
    eval(&mut editor, r#"(set-window-buffer "*other*")"#);
    let shown: Vec<&str> = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .map(|id| editor.buffers[editor.tile_root.find_leaf(id).unwrap().buffer_idx].name.as_str())
        .collect();
    assert_eq!(shown, ["*main*", "*other*", "*pane*"]);

    // An agent-pane button that shows a buffer and re-lays the project out:
    // the buffer lands in the project's tile and the pane stays, as wide.
    eval(
        &mut editor,
        r#"(do (set-window-buffer "*fx*") (set-layout (list :rows 0.5 "*fx*" 0.5 "*main*")))"#,
    );
    let (_, ratio) = pane_split(&editor).expect("the pane survives the new layout");
    assert!((ratio - 0.6).abs() < 1e-6, "pane width kept, got {ratio}");
    assert_eq!(editor.tile_root.leaf_ids().len(), 3);

    // Closed, it stays closed.
    eval(&mut editor, r#"(close-window-for "*pane*")"#);
    eval(&mut editor, r#"(set-layout (list :rows 0.6 "*main*" 0.4 "*fx*"))"#);
    assert!(pane_split(&editor).is_none());
    assert_eq!(editor.tile_root.leaf_ids().len(), 2);
}

#[test]
fn side_pane_takes_the_layouts_tile_chrome() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*bar*", "");
    editor.open_scratch_buffer("*main*", "");
    editor.open_scratch_buffer("*pane*", "");
    let eval = |editor: &mut Editor, source: &str| {
        editor.runtime_mut().eval_str(source).unwrap();
        editor.refresh_runtime_side_effects();
    };
    let pane = |editor: &Editor| match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => match &*split.b {
            crate::tile::TileNode::Leaf(leaf) => (
                split.gap,
                leaf.show_status,
                leaf.border_radius_px,
                leaf.border_width_px,
                leaf.background_color_name.clone(),
            ),
            _ => panic!("the pane is a leaf"),
        },
        _ => panic!("the pane opens on the right"),
    };
    let layout = |radius: u32, gap: f32| {
        format!(
            r#"(set-layout (list :rows :gap 1 :outer-gap {gap}
                 0.1 (list :buf "*bar*" :hide-status true :borderless true)
                 0.9 (list :buf "*main*" :hide-status true :border-radius {radius}
                       :border-width 3 :background-color :buffer-bg)))"#
        )
    };

    // Beside a borderless bar and a rounded tile, the pane takes the rounded
    // tile's chrome and the layout's tile gap, with no status line.
    eval(&mut editor, &layout(16, 1.5));
    eval(&mut editor, r#"(select-window-for "*bar*")"#);
    eval(&mut editor, r#"(show-in-side-pane "*pane*")"#);
    assert_eq!(pane(&editor), (1.5, false, 16.0, 3.0, Some("buffer-bg".to_string())));

    // A new layout restyles the carried pane and sets its gap.
    eval(&mut editor, &layout(8, 0.5));
    assert_eq!((pane(&editor).0, pane(&editor).2), (0.5, 8.0));
}

#[test]
fn flush_tile_extends_to_outer_window_edges_while_siblings_keep_outer_gap() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*sidebar*", "");
    editor.open_scratch_buffer("*main*", "");
    let eval = |editor: &mut Editor, source: &str| {
        editor.runtime_mut().eval_str(source).unwrap();
        editor.refresh_runtime_side_effects();
    };

    // With the flush sidebar showing, it runs to col=0 and full bottom while
    // *main* keeps the root :outer-gap on its right and bottom edges and the
    // split divider between them stays hit-testable at *main*'s left edge.
    eval(
        &mut editor,
        r#"(set-layout (list :cols :gap 1 :outer-gap 1
             0.25 (list :buf "*sidebar*" :hide-status true :borderless true :flush true)
             0.75 (list :buf "*main*" :hide-status true)))"#,
    );
    editor.update_tile_rects(120, 40);

    let sidebar_id = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|id| {
            editor
                .tile_root
                .find_leaf(*id)
                .and_then(|l| editor.buffers.get(l.buffer_idx))
                .is_some_and(|b| b.name == "*sidebar*")
        })
        .expect("sidebar tile");
    let main_id = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|id| {
            editor
                .tile_root
                .find_leaf(*id)
                .and_then(|l| editor.buffers.get(l.buffer_idx))
                .is_some_and(|b| b.name == "*main*")
        })
        .expect("main tile");

    let sidebar = editor.tile_rect(sidebar_id).expect("sidebar rect");
    let main = editor.tile_rect(main_id).expect("main rect");
    assert!((sidebar.col - 0.0).abs() < 1e-4, "flush sidebar must start at window left edge, got {}", sidebar.col);
    assert!(main.col > sidebar.col + sidebar.width, "split :gap between sidebar and main must remain");
    assert!(main.col + main.width < 120.0 - 0.5, "sibling *main* must keep right outer gap, got {}", main.col + main.width);

    // Split divider hit-testing still matches *main*'s left edge (not shifted by the flush bleed).
    let divider_hit = editor
        .tile_resize_hit_at_screen(main.col, main.row + main.height * 0.5, 0)
        .expect("divider hit at main's left edge");
    assert_eq!(divider_hit.dir, crate::tile::SplitDir::Vertical);

    // When the sidebar is hidden, the remaining layout keeps its left outer gap.
    eval(
        &mut editor,
        r#"(set-layout (list :rows :gap 1 :outer-gap 1
             1.0 (list :buf "*main*" :hide-status true)))"#,
    );
    editor.update_tile_rects(120, 40);
    let only_id = editor.tile_root.leaf_ids()[0];
    let only = editor.tile_rect(only_id).expect("main-only rect");
    assert!(only.col > 0.5, "without the flush sidebar, *main* must keep its left outer gap, got {}", only.col);
    assert!(only.col + only.width < 120.0 - 0.5, "without the flush sidebar, *main* must keep its right outer gap");
}

#[test]
fn buffers_shown_beside_the_side_pane_stack_to_its_right() {
    use crate::tile::{SplitDir, TileNode};
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*main*", "");
    editor.open_scratch_buffer("*pane*", "");
    editor.runtime_mut().eval_str(r#"(set-layout (list :rows 1.0 "*main*"))"#).unwrap();
    editor.runtime_mut().eval_str(r#"(show-in-side-pane "*pane*")"#).unwrap();
    editor.refresh_runtime_side_effects();
    let root_ratio = |editor: &Editor| match &editor.tile_root.content {
        TileNode::Split(split) => split.ratio,
        TileNode::Leaf(_) => panic!("the pane is open"),
    };
    let narrow = root_ratio(&editor);
    for name in ["*one*", "*two*", "*three*"] {
        editor.upsert_read_only_lisp_buffer(name, "(def x 1)");
        assert!(editor.show_buffer_beside("*pane*", name));
    }
    assert!(editor.show_buffer_beside("*pane*", "*two*"), "one already showing stays put");
    assert_eq!(editor.tile_root.leaf_ids().len(), 5);
    assert!(root_ratio(&editor) < narrow, "the pane widened");

    // The pane, then to its right a column of the three, one height each.
    let TileNode::Split(root) = &editor.tile_root.content else { unreachable!() };
    let TileNode::Split(pane) = root.b.as_ref() else { panic!("the pane split") };
    assert_eq!(pane.dir, SplitDir::Vertical);
    let TileNode::Split(column) = pane.b.as_ref() else { panic!("a column") };
    assert_eq!(column.dir, SplitDir::Horizontal);
    assert!((column.ratio - 1.0 / 3.0).abs() < 1e-6, "{}", column.ratio);
    let TileNode::Split(rest) = column.b.as_ref() else { panic!("two more") };
    assert!((rest.ratio - 0.5).abs() < 1e-6);

    // Closing one evens out the rest; closing the pane takes them along and
    // the next opening starts narrow again.
    assert!(editor.close_tile_showing_buffer_named("*one*"));
    assert!(!editor.buffer_named_is_showing("*one*"));
    assert!(editor.buffer_named_is_showing("*three*"));
    assert!(editor.close_tile_showing_buffer_named("*two*"));
    assert!(editor.close_tile_showing_buffer_named("*three*"));
    assert!((root_ratio(&editor) - narrow).abs() < 1e-6, "narrow again once none is beside it");
    editor.show_buffer_beside("*pane*", "*one*");
    assert!(editor.close_tile_showing_buffer_named("*pane*"));
    assert_eq!(editor.tile_root.leaf_ids().len(), 1, "the pane's neighbours closed with it");

    // C-x 0 on the last tile beside the pane narrows it too.
    editor.runtime_mut().eval_str(r#"(show-in-side-pane "*pane*")"#).unwrap();
    editor.refresh_runtime_side_effects();
    let narrow = root_ratio(&editor);
    editor.show_buffer_beside("*pane*", "*two*");
    assert!(editor.switch_active_tile_to_buffer_named("*two*"));
    assert!(editor.delete_active_tile());
    assert!((root_ratio(&editor) - narrow).abs() < 1e-6, "C-x 0 narrows the pane again");

    // A new layout drops them, and the next one starts a fresh column.
    editor.show_buffer_beside("*pane*", "*three*");
    editor.runtime_mut().eval_str(r#"(set-layout (list :rows 1.0 "*main*"))"#).unwrap();
    editor.refresh_runtime_side_effects();
    assert!(!editor.buffer_named_is_showing("*three*"));
    assert!(editor.beside_tiles.is_empty() && editor.beside_widened.is_none());
}

#[test]
fn side_pane_closes_when_dragged_through_its_minimum_width() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*main*", "");
    editor.open_scratch_buffer("*pane*", "");
    let show_pane = |editor: &mut Editor| {
        editor.runtime_mut().eval_str(r#"(show-in-side-pane "*pane*")"#).unwrap();
        editor.refresh_runtime_side_effects();
    };
    editor.runtime_mut().eval_str(r#"(set-layout (list :rows 1.0 "*main*"))"#).unwrap();
    show_pane(&mut editor);
    let (split_id, dir) = match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => (split.id, split.dir),
        crate::tile::TileNode::Leaf(_) => panic!("the pane opens on the right"),
    };
    let area = crate::layout::Rect { row: 0.0, col: 0.0, width: 200.0, height: 50.0 };
    let drag_to = |editor: &mut Editor, col: f32| {
        editor.active_tile_resize_drag = Some(super::TileResizeDrag { split_id, dir, area });
        editor.handle_tile_resize_drag(
            mouse_event(MouseEventKind::Drag(MouseButton::Left), col as u16, 10),
            col,
            10.0,
        );
    };

    // Narrower than its minimum, it stops at the minimum and stays open.
    drag_to(&mut editor, 200.0 - 30.0);
    match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => {
            let width = area.width * (1.0 - split.ratio);
            assert!((width - super::SIDE_PANE_MIN_WIDTH).abs() < 1e-3, "pane width {width}");
        }
        crate::tile::TileNode::Leaf(_) => panic!("a short drag keeps the pane"),
    }

    // Through a quarter of its minimum, it closes, and the gesture is spent.
    drag_to(&mut editor, 200.0 - 20.0);
    assert_eq!(editor.tile_root.leaf_ids().len(), 1, "the pane closed");
    assert!(editor.active_tile_resize_drag.is_none());
    assert!(editor.suppress_mouse_until_left_up);

    // It opens again as usual.
    show_pane(&mut editor);
    assert_eq!(editor.tile_root.leaf_ids().len(), 2);
}

#[test]
fn remembered_layout_split_restores_its_user_resized_ratio() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*main*", "");
    editor.open_scratch_buffer("*fx*", "");
    editor.open_scratch_buffer("*piano-roll*", "");

    editor
        .runtime_mut()
        .eval_str(
            r#"(set-layout
                (list :rows :remember "lower:piano-roll"
                  0.6 "*main*"
                  0.4 "*piano-roll*"))"#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let (split_id, split_dir) = match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => {
            assert_eq!(split.remember_key.as_deref(), Some("lower:piano-roll"));
            (split.id, split.dir)
        }
        crate::tile::TileNode::Leaf(_) => panic!("remembered layout should build a split"),
    };
    editor.update_tile_split_ratio(
        split_id,
        split_dir,
        crate::layout::Rect {
            row: 0.0,
            col: 0.0,
            width: 100.0,
            height: 100.0,
        },
        0.0,
        42.0,
    );

    editor
        .runtime_mut()
        .eval_str(
            r#"(set-layout
                (list :rows :remember "lower:fx"
                  0.7 "*main*"
                  0.3 "*fx*"))"#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    let fx_ratio = match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => split.ratio,
        crate::tile::TileNode::Leaf(_) => panic!("FX layout should build a split"),
    };
    assert!((fx_ratio - 0.7).abs() < f32::EPSILON);

    editor
        .runtime_mut()
        .eval_str(
            r#"(set-layout
                (list :rows :remember "lower:piano-roll"
                  0.6 "*main*"
                  0.4 "*piano-roll*"))"#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    let restored_ratio = match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => split.ratio,
        crate::tile::TileNode::Leaf(_) => panic!("piano-roll layout should build a split"),
    };
    assert!(
        (restored_ratio - 0.42).abs() < f32::EPSILON,
        "piano-roll split should restore its remembered drag ratio: {restored_ratio}"
    );
}

#[test]
fn resize_window_remembers_the_constraint_clamped_ratio() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*main*", "");
    editor.open_scratch_buffer("*fx*", "");
    editor.open_scratch_buffer("*piano-roll*", "");

    let piano_roll_layout = r#"
        (set-layout
          (list :rows :remember "lower:piano-roll"
            0.6 "*main*"
            0.4 (list :buf "*piano-roll*" :min-height 40)))
    "#;
    editor.runtime_mut().eval_str(piano_roll_layout).unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(100, 100);
    let root_height = editor
        .tile_root_rect()
        .expect("piano-roll layout root rect")
        .height;
    assert!(editor.switch_active_tile_to_buffer_named("*piano-roll*"));

    editor
        .runtime_mut()
        .eval_str("(resize-window 0.3)")
        .unwrap();
    editor.refresh_runtime_side_effects();
    let resized_ratio = match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => split.ratio,
        crate::tile::TileNode::Leaf(_) => panic!("piano-roll layout should build a split"),
    };
    let expected_ratio = 1.0 - 40.0 / root_height;
    assert!(
        (resized_ratio - expected_ratio).abs() < f32::EPSILON,
        "resize-window should clamp the lower pane to its minimum height: {resized_ratio}"
    );

    editor
        .runtime_mut()
        .eval_str(
            r#"(set-layout
                (list :rows :remember "lower:fx"
                  0.7 "*main*"
                  0.3 "*fx*"))"#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.runtime_mut().eval_str(piano_roll_layout).unwrap();
    editor.refresh_runtime_side_effects();

    let restored_ratio = match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => split.ratio,
        crate::tile::TileNode::Leaf(_) => panic!("piano-roll layout should build a split"),
    };
    assert!(
        (restored_ratio - resized_ratio).abs() < f32::EPSILON,
        "restored layout should use the clamped ratio that was actually displayed: resized={resized_ratio}, restored={restored_ratio}"
    );
}

#[test]
fn three_pane_vertical_split_cascades_and_shrinks_both_other_panes() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*seq*", "");
    editor.open_scratch_buffer("*mix*", "");
    editor.open_scratch_buffer("*clip*", "");

    let layout = r#"
        (set-layout
          (list :rows :gap 0 :remember "outer"
            0.5 (list :rows :gap 0 :remember "inner"
                  0.5 (list :buf "*seq*" :min-height 2.5)
                  0.5 (list :buf "*mix*" :min-height 2.4))
            0.5 (list :buf "*clip*" :min-height 11.5)))
    "#;
    editor.runtime_mut().eval_str(layout).unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(100, 60);

    let height_of = |editor: &mut Editor, name: &str| -> f32 {
        editor.update_tile_rects(100, 60);
        let buf_idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
        let tile_id = editor.tile_root.find_leaf_by_buffer_idx(buf_idx).unwrap().id;
        editor
            .cached_tile_rects
            .iter()
            .find(|(id, _)| *id == tile_id)
            .unwrap()
            .1
            .height
    };
    let rect_of = |editor: &mut Editor, name: &str| -> crate::layout::Rect {
        editor.update_tile_rects(100, 60);
        let buf_idx = editor.buffers.iter().position(|b| b.name == name).unwrap();
        let tile_id = editor.tile_root.find_leaf_by_buffer_idx(buf_idx).unwrap().id;
        editor
            .cached_tile_rects
            .iter()
            .find(|(id, _)| *id == tile_id)
            .unwrap()
            .1
    };
    let drag_y = |editor: &mut Editor, from_y: f32, to_y: f32| {
        for (kind, y) in [
            (crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left), from_y),
            (crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left), to_y),
            (crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left), to_y),
        ] {
            editor.handle_tiled_mouse_precise(
                crossterm::event::MouseEvent {
                    kind,
                    column: 50,
                    row: y as u16,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                },
                50.0,
                y,
                0,
            );
        }
    };

    // Start: seq ~15, mix ~15, clip ~30.
    let seq0 = height_of(&mut editor, "*seq*");
    let mix0 = height_of(&mut editor, "*mix*");
    let clip0 = height_of(&mut editor, "*clip*");
    assert!(clip0 > 25.0 && seq0 > 12.0 && mix0 > 12.0, "{seq0}, {mix0}, {clip0}");

    // 1. Drag inner divider (seq/mix) far DOWN: mix shrinks to 2.4, then clip
    //    shrinks dynamically toward its 11.5 min-height so seq can grow tall.
    let seq_rect = rect_of(&mut editor, "*seq*");
    drag_y(&mut editor, seq_rect.row + seq_rect.height, seq_rect.row + 40.0);
    let seq1 = height_of(&mut editor, "*seq*");
    let mix1 = height_of(&mut editor, "*mix*");
    let clip1 = height_of(&mut editor, "*clip*");
    assert!(seq1 >= 39.0, "seq should grow past mix's floor into clip: {seq1}");
    assert!((mix1 - 2.4).abs() < 0.2, "mix should shrink to its floor: {mix1}");
    assert!(clip1 < clip0 - 8.0 && clip1 >= 11.5, "clip should shrink dynamically: {clip0} -> {clip1}");

    // 2. Drag outer divider (mix/clip) far UP: BOTH seq and mix shrink down to
    //    their tiny floors so clip can fill almost the whole window.
    let clip_rect = rect_of(&mut editor, "*clip*");
    drag_y(&mut editor, clip_rect.row, seq_rect.row + 4.0);
    let seq2 = height_of(&mut editor, "*seq*");
    let mix2 = height_of(&mut editor, "*mix*");
    let clip2 = height_of(&mut editor, "*clip*");
    assert!((seq2 - 2.5).abs() < 0.2, "seq should shrink to its floor: {seq2}");
    assert!((mix2 - 2.4).abs() < 0.2, "mix should stay at its floor: {mix2}");
    assert!(clip2 > 50.0, "clip should grow to take almost the entire window: {clip2}");
}

#[test]
fn fixed_height_fx_panel_keeps_exact_height_and_no_vertical_scroll_across_resizes() {
    use crate::ui::window_chrome::{self, WindowChrome};

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_cell_dimensions(18.0, 38.0);
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*transport*" (box :width :fill :height :fill))
            (effect-buffer "*sequencer*" (box :width :fill :height :fill))
            (effect-buffer "*fx*"
              (v-stack :padding 0.05 :gap 1
                (h-stack :gap 0.5 :height 11.2
                  (box :width 30 :height 11.2))))
            (set-layout
              (list :rows :gap 1 :outer-gap 1
                0.05 (list :buf "*transport*" :hide-status true :borderless true :min-height 3.4 :max-height 3.4)
                0.95 (list :rows :gap 1
                       0.95 (list :buf "*sequencer*" :hide-status true :border-width 2)
                       0.33 (list :buf "*fx*" :hide-status true :border-width 2 :min-height 11.5 :max-height 11.5))))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    assert!(editor.switch_active_tile_to_buffer_named("*fx*"));

    let transport_id = editor
        .tile_showing_buffer_named("*transport*")
        .expect("transport tile");
    let fx_id = editor.tile_showing_buffer_named("*fx*").expect("fx tile");

    let heights = [42.02_f32, 42.37, 42.51, 42.84, 46.05, 46.84, 52.18, 52.55, 61.93];
    for content_rows in heights {
        window_chrome::set(WindowChrome {
            titlebar_rows: 1.75,
            leading_cols: 5.0,
            content_rows,
        });
        let cols = 160;
        let rows = content_rows.floor() as usize;
        editor.update_tile_rects(cols as u16, rows as u16);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, cols, rows);

        let transport_rect = editor.tile_rect(transport_id).expect("transport rect");
        let fx_rect = editor.tile_rect(fx_id).expect("fx rect");
        assert!(
            (transport_rect.height - 3.4).abs() < 1e-3,
            "transport height drifted at content_rows={content_rows}: {}",
            transport_rect.height
        );
        assert!(
            (fx_rect.height - 11.5).abs() < 1e-3,
            "fx height drifted at content_rows={content_rows}: {}",
            fx_rect.height
        );
        assert_eq!(
            editor.max_widget_vertical_scroll(),
            0.0,
            "fx panel must not become vertically scrollable at content_rows={content_rows} (rect={:?}, vp_h={})",
            fx_rect,
            editor.active_leaf().widget_viewport_height
        );
    }

    window_chrome::set(WindowChrome::default());
}

#[test]
fn fixed_pane_collapses_only_after_dragging_through_its_threshold() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*main*", "");
    editor.open_scratch_buffer("*panel*", "");
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def panel-collapsed (state false))
            (def sidebar-collapsed (state false))
            (set-layout
              (list :rows
                0.8 "*main*"
                0.2 (list :buf "*panel*"
                      :min-height 20
                      :max-height 20
                      :collapse-threshold 0.25
                      :on-collapse (lambda () (set! panel-collapsed true)))))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let (split_id, split_dir) = match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => (split.id, split.dir),
        crate::tile::TileNode::Leaf(_) => panic!("collapsible layout should build a split"),
    };
    let area = crate::layout::Rect {
        row: 0.0,
        col: 0.0,
        width: 100.0,
        height: 100.0,
    };

    editor.active_tile_resize_drag = Some(super::TileResizeDrag {
        split_id,
        dir: split_dir,
        area,
    });
    editor.handle_tile_resize_drag(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 0, 84),
        0.0,
        84.0,
    );
    assert_eq!(
        editor.runtime_mut().eval_str("panel-collapsed").unwrap(),
        Some(Value::Bool(false)),
        "dragging less than 25% through the fixed height must keep the pane visible"
    );

    editor.active_tile_resize_drag = Some(super::TileResizeDrag {
        split_id,
        dir: split_dir,
        area,
    });
    editor.handle_tile_resize_drag(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 0, 86),
        0.0,
        86.0,
    );
    assert_eq!(
        editor.runtime_mut().eval_str("panel-collapsed").unwrap(),
        Some(Value::Bool(true)),
        "crossing 25% through the fixed height should collapse during the drag"
    );
    assert!(
        editor.active_tile_resize_drag.is_none(),
        "collapsing should cancel the stale divider drag before rebuilding the layout"
    );
    assert!(
        editor.suppress_mouse_until_left_up,
        "the remainder of a collapsed pane's pointer gesture should be suppressed"
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 0, 86),
        0.0,
        86.0,
        0,
    );
    assert!(
        !editor.suppress_mouse_until_left_up,
        "mouse-up should finish suppression after the pane has collapsed"
    );

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (set-layout
              (list :cols
                0.2 (list :buf "*panel*"
                      :min-width 20
                      :max-width 20
                      :collapse-threshold 0.25
                      :on-collapse (lambda () (set! sidebar-collapsed true)))
                0.8 "*main*"))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    let (split_id, split_dir) = match &editor.tile_root.content {
        crate::tile::TileNode::Split(split) => (split.id, split.dir),
        crate::tile::TileNode::Leaf(_) => panic!("collapsible sidebar should build a split"),
    };
    editor.active_tile_resize_drag = Some(super::TileResizeDrag {
        split_id,
        dir: split_dir,
        area,
    });
    editor.handle_tile_resize_drag(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 14, 0),
        14.0,
        0.0,
    );
    assert_eq!(
        editor.runtime_mut().eval_str("sidebar-collapsed").unwrap(),
        Some(Value::Bool(true)),
        "a fixed left sidebar should collapse as soon as its drag crosses the threshold"
    );
}

/// `:start-height` caps a pane's rows until its split is dragged, in any
/// window; the dragged size then holds, through a rebuild too.
#[test]
fn a_start_height_holds_until_the_split_is_dragged() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let layout = r#"(set-layout (list :rows :remember "start-height-split"
        0.4 "*top*" 0.6 (list :buf "*bottom*" :min-height 4 :start-height 10)))"#;
    editor
        .runtime_mut()
        .eval_str(r#"(effect-buffer "*top*" (label "top")) (effect-buffer "*bottom*" (label "bottom"))"#)
        .unwrap();
    editor.runtime_mut().eval_str(layout).unwrap();
    editor.refresh_runtime_side_effects();
    let bottom = |editor: &mut Editor, rows: u16| {
        editor.update_tile_rects(100, rows);
        let id = editor.tile_showing_buffer_named("*bottom*").unwrap();
        editor.tile_rect(id).unwrap()
    };
    let near = |height: f32, rows: f32| assert!((height - rows).abs() < 0.6, "{height} is not {rows}");
    near(bottom(&mut editor, 40).height, 10.0);
    near(bottom(&mut editor, 60).height, 10.0);
    // Never past its share: a short window leaves the top its own.
    near(bottom(&mut editor, 12).height, 7.2);

    let top = bottom(&mut editor, 40).row;
    assert!(editor.begin_tile_resize_drag(50.0, top, 0));
    for kind in [MouseEventKind::Drag(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
        editor.handle_tile_resize_drag(mouse_event(kind, 50, 20), 50.0, 20.0);
    }
    let dragged = bottom(&mut editor, 40).height;
    assert!(dragged > 18.0, "{dragged}");
    editor.runtime_mut().eval_str(layout).unwrap();
    editor.refresh_runtime_side_effects();
    near(bottom(&mut editor, 40).height, dragged);
}

#[test]
fn tile_expand_edge_pulls_collapsed_pane_back_and_hands_off_drag() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def top-visible true)
            (effect-buffer "*top*" (label "top"))
            (effect-buffer "*bottom*" (label "bottom"))
            (def apply-test-split ()
              (if top-visible
                (set-layout
                  (list :rows :remember "test-top-bottom-split"
                    0.5 (list :buf "*top*"
                          :min-height 6
                          :collapse-threshold 0.35
                          :on-collapse (lambda () (do (set! top-visible false) (apply-test-split))))
                    0.5 (list :buf "*bottom*" :min-height 10)))
                (set-layout
                  (list :buf "*bottom*"
                    :min-height 10
                    :expand-edge :top
                    :expand-threshold 1.0
                    :on-expand (lambda () (do (set! top-visible true) (apply-test-split)))))))
            (apply-test-split)
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(100, 40);

    // Drag the divider upward past *top*'s collapse threshold (6 * 0.65 = 3.9).
    let divider_row = 20.0;
    assert!(editor.begin_tile_resize_drag(50.0, divider_row, 0));
    editor.handle_tile_resize_drag(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 50, 3),
        50.0,
        3.0,
    );
    assert_eq!(
        editor.runtime_mut().eval_str("top-visible").unwrap(),
        Some(Value::Bool(false)),
        "dragging past the top pane's collapse threshold should hide it"
    );
    assert!(
        (editor
            .remembered_split_ratios
            .get("test-top-bottom-split")
            .copied()
            .unwrap_or(0.0)
            - 0.5)
            .abs()
            < 0.05,
        "collapsing via drag should preserve the pre-drag ratio so a toggle restores a usable height"
    );
    editor.suppress_mouse_until_left_up = false;

    // Hovering *bottom*'s top edge should expose the vertical resize cursor.
    assert!(editor.update_tile_resize_hover_cursor(50.0, 0.1, 0));
    assert_eq!(editor.widget_cursor, crate::widget_render::WidgetCursor::NsResize);

    // Drag downward from *bottom*'s top edge past the 1.0-cell threshold:
    // *top* re-appears and the active drag hands off seamlessly to the new split.
    assert!(editor.begin_tile_resize_drag(50.0, 0.1, 0));
    editor.handle_tile_resize_drag(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 50, 2),
        50.0,
        2.0,
    );
    assert_eq!(
        editor.runtime_mut().eval_str("top-visible").unwrap(),
        Some(Value::Bool(true)),
        "dragging down from the expanded pane's top edge should bring the collapsed pane back"
    );
    assert!(
        editor.active_tile_resize_drag.is_some(),
        "the drag should seamlessly hand off to the newly created split without re-collapsing"
    );

    // Continuing the same drag downward to row 16 should size *top* to ~16 rows.
    editor.handle_tile_resize_drag(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 50, 16),
        50.0,
        16.0,
    );
    editor.handle_tile_resize_drag(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 50, 16),
        50.0,
        16.0,
    );
    assert_eq!(
        editor.runtime_mut().eval_str("top-visible").unwrap(),
        Some(Value::Bool(true)),
    );
    let restored_ratio = editor
        .remembered_split_ratios
        .get("test-top-bottom-split")
        .copied()
        .unwrap_or(0.0);
    assert!(
        (restored_ratio - 0.4).abs() < 0.05,
        "continuing the drag should position the restored split under the pointer: {restored_ratio}"
    );
}

fn editor_with_tabbed_buffers() -> Editor {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def tab-clicked (state false))
            (effect-buffer "*sequencer*"
              (button "under-tab"
                :width 10
                :height 1
                :on-click (lambda (evt) (set! tab-clicked true))))
            (effect-buffer "*matrix*" (label "matrix"))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    eval_tabbed_test_layout(&mut editor);
    editor.update_tile_rects(60, 12);
    editor
}

#[test]
fn tabbed_layout_selects_primary_buffer_by_default() {
    let editor = editor_with_tabbed_buffers();
    let leaf = editor.active_leaf();

    assert_eq!(editor.active_buffer().name, "*sequencer*");
    assert_eq!(leaf.tabs.len(), 2);
    assert_eq!(leaf.selected_tab, Some(0));
}

#[test]
fn tabbed_layout_rejects_malformed_tabs_before_applying_layout() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*sequencer*", "");
    editor.open_scratch_buffer("*matrix*", "");

    let result = editor.runtime_mut().eval_str(
        r#"(set-layout
            (list :buf "*sequencer*"
              :tabs (list (list "Matrix" "*matrix*"))))"#,
    );
    if result.is_ok() {
        editor.refresh_runtime_side_effects();
        assert!(
            editor.active_leaf().tabs.is_empty(),
            "malformed tab specs must not apply a tabbed tile"
        );
    } else {
        let error = result.unwrap_err();
        assert!(
            format!("{error:?}").contains("must include the primary"),
            "unexpected error: {error:?}"
        );
    }
}

#[test]
fn clicking_folder_tab_switches_buffer_without_dispatching_underlying_widget() {
    let mut editor = editor_with_tabbed_buffers();
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*transport*"
              (button "under-tab"
                :width 80
                :height 4
                :on-click (lambda (evt) (set! tab-clicked true))))
            (set-layout
              (list :rows :gap 0
                0.25 (list :buf "*transport*" :hide-status true)
                0.75 (list :buf "*sequencer*"
                  :tabs (list
                    (list "Sequencer" "*sequencer*")
                    (list "Matrix" "*matrix*"))
                  :hide-status true
                  :border-radius 12
                  :border-width 4)))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 20);

    let sequencer_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*sequencer*")
        .unwrap();
    let tile_id = editor
        .tile_root
        .find_leaf_by_buffer_idx(sequencer_idx)
        .unwrap()
        .id;
    let leaf = editor.tile_root.find_leaf(tile_id).unwrap();
    let tab_rect = crate::tile::tile_tab_layouts(
        editor.tile_rect(tile_id).unwrap(),
        &leaf.tabs,
        leaf.selected_tab,
    )
    .into_iter()
    .find(|tab| tab.index == 1)
    .expect("matrix tab layout");

    let precise_col = tab_rect.rect.col + tab_rect.rect.width * 0.5;
    let precise_row = tab_rect.rect.row + tab_rect.rect.height * 0.5;
    let tile_rect = editor.tile_rect(tile_id).unwrap();
    assert!(
        tab_rect.rect.row >= tile_rect.row
            && tab_rect.rect.row + tab_rect.rect.height
                <= editor.tile_body_rect(tile_id).unwrap().row + f32::EPSILON,
        "tabs should live in the tile header row above the content body"
    );
    assert_eq!(
        editor.tile_at_screen(precise_col, precise_row),
        Some(tile_id),
        "tab click point should be inside the tabbed tile"
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            precise_col.floor() as u16,
            precise_row.floor() as u16,
        ),
        precise_col,
        precise_row,
        0,
    );

    assert_eq!(editor.active_buffer().name, "*matrix*");
    assert_eq!(editor.active_tile, tile_id);
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            precise_col.floor() as u16,
            precise_row.floor() as u16,
        ),
        precise_col,
        precise_row,
        0,
    );
    assert_eq!(editor.active_buffer().name, "*matrix*");
    assert_eq!(
        editor.active_tile, tile_id,
        "releasing on the internal tab header must keep the tabbed tile selected"
    );
    assert_eq!(editor.active_leaf().selected_tab, Some(1));
    assert_eq!(
        editor.runtime.eval_str("tab-clicked").unwrap().unwrap(),
        Value::Bool(false),
        "tab clicks must not dispatch to buffer widgets underneath"
    );
}

#[test]
fn dropdown_overlay_captures_move_and_mouse_up_without_selecting_the_tile_below() {
    fn find_widget<'a>(
        node: &'a crate::layout::LayoutNode,
        widget_type: &str,
    ) -> Option<&'a crate::layout::LayoutNode> {
        if node.widget_type == widget_type {
            return Some(node);
        }
        node.children
            .iter()
            .find_map(|child| find_widget(child, widget_type))
    }

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def underlay-clicked (state false))
            (effect-buffer "*transport*"
              (dropdown
                :width 6
                :height 1
                :options '("off" "1/16" "1/8" "1/4" "1/2" "1 bar")
                :value "off"
                :on-change (lambda (value) (host-command "overlay-selected" value))))
            (effect-buffer "*sequencer*"
              (button "underlay"
                :width 60
                :height 20
                :on-click (lambda (event) (set! underlay-clicked true))))
            (set-layout
              (list :rows :gap 0
                0.1 (list :buf "*transport*" :hide-status true)
                0.9 (list :buf "*sequencer*" :hide-status true)))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 20);
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);

    let transport_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*transport*")
        .unwrap();
    let sequencer_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*sequencer*")
        .unwrap();
    let transport_tile = editor
        .tile_root
        .find_leaf_by_buffer_idx(transport_idx)
        .unwrap()
        .id;
    let sequencer_tile = editor
        .tile_root
        .find_leaf_by_buffer_idx(sequencer_idx)
        .unwrap()
        .id;
    let (transport_col, transport_row, _, transport_height) = editor
        .tile_content_area(transport_tile, 0)
        .expect("transport content area");
    let transport_layout = editor
        .tile_root
        .find_leaf(transport_tile)
        .and_then(|leaf| leaf.cached_layout.clone())
        .expect("transport layout");
    let dropdown = find_widget(&transport_layout, "dropdown")
        .expect("transport dropdown")
        .clone();

    let trigger_col = transport_col as f32 + dropdown.rect.col + dropdown.rect.width * 0.5;
    let trigger_row = transport_row as f32 + dropdown.rect.row + dropdown.rect.height * 0.5;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(
            mouse_event(kind, trigger_col.floor() as u16, trigger_row.floor() as u16),
            trigger_col,
            trigger_row,
            0,
        );
    }

    assert_eq!(editor.active_tile, transport_tile);
    let _ = crate::widget_render::collect_gpu_primitives(
        &transport_layout,
        crate::widget_render::WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 600.0,
            vp_h: 400.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 20.0 - transport_row as f32,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        },
        0.0,
        transport_height,
    );
    let menu = crate::widget_render::get_overlay_rect().expect("open dropdown overlay");
    // Select 1/8 (third row). This point is below the two-row transport tile.
    let item_col = transport_col as f32 + menu.col + menu.width * 0.5;
    let item_row = transport_row as f32 + menu.row + 0.3 + 2.0 * 1.4 + 0.7;
    assert!(
        item_row >= editor.tile_rect(sequencer_tile).unwrap().row,
        "test click must visibly overlap the sequencer tile"
    );

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            item_col.floor() as u16,
            item_row.floor() as u16,
        ),
        item_col,
        item_row,
        0,
    );
    let commands = editor.drain_host_commands();
    assert!(
        matches!(
            commands.as_slice(),
            [HostCommand::Custom { name, payload: Value::String(value) }]
                if name == "overlay-selected" && value == "1/8"
        ),
        "menu={menu:?}, item=({item_col}, {item_row}), commands={commands:?}"
    );
    assert_eq!(editor.active_tile, transport_tile);
    // AppKit commonly emits a move between the item mouse-down and the
    // matching mouse-up. That move must not release overlay pointer capture.
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Moved,
            item_col.floor() as u16,
            item_row.floor() as u16,
        ),
        item_col,
        item_row,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            item_col.floor() as u16,
            item_row.floor() as u16,
        ),
        item_col,
        item_row,
        0,
    );

    assert_eq!(editor.active_tile, transport_tile);
    assert_eq!(
        editor
            .runtime
            .eval_str("underlay-clicked")
            .unwrap()
            .unwrap(),
        Value::Bool(false),
        "the same click must not reach the buffer beneath the menu"
    );
    crate::widget_render::clear_overlay();
}

#[test]
fn clicking_folder_tab_close_invokes_callback_without_selecting_tab() {
    let mut editor = editor_with_tabbed_buffers();
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def closed-buffer (state ""))
            (def closed-index (state -1))
            (set-layout
              (list :buf "*sequencer*"
                :tabs (list
                  (list "Sequencer" "*sequencer*")
                  (list "Matrix" "*matrix*"
                    :on-close (lambda (buffer index)
                      (do
                        (set! closed-buffer buffer)
                        (set! closed-index index)))))
                :hide-status true
                :border-radius 12
                :border-width 4))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 12);

    let sequencer_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*sequencer*")
        .unwrap();
    let tile_id = editor
        .tile_root
        .find_leaf_by_buffer_idx(sequencer_idx)
        .unwrap()
        .id;
    let leaf = editor.tile_root.find_leaf(tile_id).unwrap();
    let close_rect = crate::tile::tile_tab_layouts_with_hover(
        editor.tile_rect(tile_id).unwrap(),
        &leaf.tabs,
        leaf.selected_tab,
        Some(1),
    )
    .into_iter()
    .find(|tab| tab.index == 1)
    .and_then(|tab| tab.close_rect)
    .expect("matrix tab close rect");
    let precise_col = close_rect.col + close_rect.width * 0.5;
    let precise_row = close_rect.row + close_rect.height * 0.5;

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Moved,
            precise_col.floor() as u16,
            precise_row.floor() as u16,
        ),
        precise_col,
        precise_row,
        0,
    );
    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 12);
    let hovered_tab = frame.tiles[0]
        .tabs
        .iter()
        .find(|tab| tab.index == 1)
        .expect("matrix tab in frame");
    assert!(hovered_tab.close_visible);

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            precise_col.floor() as u16,
            precise_row.floor() as u16,
        ),
        precise_col,
        precise_row,
        0,
    );

    assert_eq!(editor.active_buffer().name, "*sequencer*");
    assert_eq!(editor.active_leaf().selected_tab, Some(0));
    assert_eq!(
        editor.runtime.eval_str("closed-buffer").unwrap().unwrap(),
        Value::String("*matrix*".to_string())
    );
    assert_eq!(
        editor.runtime.eval_str("closed-index").unwrap().unwrap(),
        Value::Number(1.0)
    );
}

#[test]
fn tab_selection_survives_reapplying_same_layout() {
    let mut editor = editor_with_tabbed_buffers();

    editor
        .runtime_mut()
        .eval_str(r#"(set-window-buffer-for "*sequencer*" "*matrix*")"#)
        .unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.active_buffer().name, "*matrix*");
    assert_eq!(editor.active_leaf().selected_tab, Some(1));

    eval_tabbed_test_layout(&mut editor);

    assert_eq!(editor.active_buffer().name, "*matrix*");
    assert_eq!(editor.active_leaf().selected_tab, Some(1));
}

#[test]
fn tab_selection_survives_moving_and_temporarily_removing_its_tile() {
    let mut editor = editor_with_tabbed_buffers();
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*top*" (label "top"))
            (effect-buffer "*side*" (label "side"))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    editor
        .runtime_mut()
        .eval_str(r#"(set-window-buffer-for "*sequencer*" "*matrix*")"#)
        .unwrap();
    editor.refresh_runtime_side_effects();

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (set-layout
              (list :rows
                0.2 "*top*"
                0.8 (list :cols
                  0.3 "*side*"
                  0.7 (list :buf "*sequencer*"
                    :tabs (list
                      (list "Sequencer" "*sequencer*")
                      (list "Matrix" "*matrix*"))))))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().name, "*matrix*");
    assert_eq!(editor.active_leaf().selected_tab, Some(1));

    editor
        .runtime_mut()
        .eval_str(r#"(set-layout "*side*")"#)
        .unwrap();
    editor.refresh_runtime_side_effects();
    eval_tabbed_test_layout(&mut editor);

    assert_eq!(editor.active_buffer().name, "*matrix*");
    assert_eq!(editor.active_leaf().selected_tab, Some(1));
}

#[test]
fn tabbed_tile_frame_reserves_internal_header_row_for_tabs() {
    let mut editor = editor_with_tabbed_buffers();
    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 12);
    let tile = &frame.tiles[0];

    assert!(!tile.tabs.is_empty());
    assert!(tile.body_rect.row > tile.rect.row);
    assert_eq!(tile.body_rect.col, tile.rect.col);
    assert_eq!(tile.body_rect.width, tile.rect.width);
    assert!(tile.body_rect.height < tile.rect.height);
    let first_tab_height = tile.tabs[0].rect.height;
    for tab in &tile.tabs {
        assert!(tab.rect.width > 0.0);
        assert_eq!(tab.rect.height, first_tab_height);
        assert!(tab.rect.col + tab.rect.width <= tile.rect.col + tile.rect.width);
        assert!(tab.rect.row >= tile.rect.row);
        assert!(tab.rect.row + tab.rect.height <= tile.body_rect.row + f32::EPSILON);
    }
    assert!(tile.frame.widget_layout.as_ref().unwrap().rect.height > 0.0);
    assert_eq!(
        editor.tile_body_rect(editor.active_tile).unwrap(),
        tile.body_rect
    );
}

#[test]
fn set_view_mode_supports_both_as_secondary_mode() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.active_buffer_mut().widget_tree = Some(Value::String("ui".to_string()));

    editor
        .runtime_mut()
        .eval_str(r#"(set-view-mode "both")"#)
        .unwrap();
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().view_mode, super::ViewMode::Both);
}

#[test]
fn effect_buffer_creates_target_buffer_without_switching() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 6);

    editor
        .runtime_mut()
        .eval_str(r#"(effect-buffer "*controls*" (knob :size 4))"#)
        .unwrap();
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().name, "*scratch*");
    let controls = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*controls*")
        .unwrap();
    assert!(controls.widget_tree.is_some());

    editor.set_active_buffer(controls.id);
    assert!(editor.widget_layout().is_some());
}

#[test]
fn effect_buffer_ui_is_visible_immediately_in_split_target_window() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);
    editor.update_tile_rects(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*controls*"
              (box :padding 2
                (knob :value 2 :size 4 :min 0 :max 10)))
            (split-window-right "*controls*")
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 12);

    let controls_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*controls*")
        .unwrap();
    let controls_leaf = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .filter_map(|tile_id| editor.tile_root.find_leaf(tile_id))
        .find(|leaf| leaf.buffer_idx == controls_idx)
        .unwrap();

    assert!(
        controls_leaf.cached_layout.is_some(),
        "split target should have cached layout immediately"
    );
}

#[test]
fn visible_inactive_tile_binding_write_marks_editor_for_redraw() {
    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("peak", Value::Number(0.1))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);
    editor.update_tile_rects(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*meters*"
              (mixer-meter
                :level-l #'APP.peak
                :level-r 0.0
                :width 2.22
                :height 4.24))
            (split-window-right "*meters*")
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 12);
    editor.sync_reactive_bindings_for_visible_layouts();

    let meters_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*meters*")
        .unwrap();
    let meters_leaf = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .filter_map(|tile_id| editor.tile_root.find_leaf(tile_id))
        .find(|leaf| leaf.buffer_idx == meters_idx)
        .unwrap();
    assert_ne!(
        meters_leaf.id, editor.active_tile,
        "regression setup expects the bound widget to be in an inactive visible tile"
    );
    let widget_id = meters_leaf
        .cached_layout
        .as_ref()
        .expect("meter layout should be cached for visible inactive tile")
        .widget_id;

    // Relaying out the active tree replaces the runtime's widget-binding map.
    // The editor must immediately restore the union of all visible layouts,
    // even though their cached layout identities have not changed.
    editor.set_layout_viewport(61, 12);

    editor.clear_needs_redraw();
    let _ = editor.take_dirty_widget_ids();

    editor
        .runtime_mut()
        .set_reactive("APP", "peak", Value::Number(0.7));
    editor.set_layout_viewport(62, 12);

    assert!(
        editor.needs_redraw(),
        "binding-only writes in inactive visible tiles must survive an active-tree relayout and schedule a render"
    );
    assert_eq!(editor.take_dirty_widget_ids(), vec![widget_id]);
}

#[test]
fn tiled_frame_routes_binding_dirty_ids_to_inactive_tile() {
    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("peak", Value::Number(0.1))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);
    editor.update_tile_rects(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*meters*"
              (mixer-meter
                :level-l #'APP.peak
                :level-r 0.0
                :width 2.22
                :height 4.24))
            (split-window-right "*meters*")
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 12);
    editor.sync_reactive_bindings_for_visible_layouts();

    let meters_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*meters*")
        .unwrap();
    let meters_leaf = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .filter_map(|tile_id| editor.tile_root.find_leaf(tile_id))
        .find(|leaf| leaf.buffer_idx == meters_idx)
        .unwrap();
    assert_ne!(meters_leaf.id, editor.active_tile);
    let meters_tile_id = meters_leaf.id;
    let widget_id = meters_leaf
        .cached_layout
        .as_ref()
        .expect("meter layout should be cached")
        .widget_id;

    let _ = editor.take_dirty_widget_ids();
    editor
        .runtime_mut()
        .set_reactive("APP", "peak", Value::Number(0.7));

    let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 12);
    let meters_tile = frame
        .tiles
        .iter()
        .find(|tile| tile.tile_id == meters_tile_id)
        .expect("meters tile should be in tiled frame");
    assert_eq!(meters_tile.frame.dirty_widget_ids, vec![widget_id]);
}

#[test]
fn unpresented_tiled_frame_requeues_inactive_tile_widget_dirtiness() {
    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("peak", Value::Number(0.1))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);
    editor.update_tile_rects(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*meters*"
              (mixer-meter
                :level-l #'APP.peak
                :level-r 0.0
                :width 2.22
                :height 4.24))
            (split-window-right "*meters*")
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 12);
    editor.sync_reactive_bindings_for_visible_layouts();

    let meters_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*meters*")
        .unwrap();
    let meters_tile_id = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|tile_id| {
            editor
                .tile_root
                .find_leaf(*tile_id)
                .is_some_and(|leaf| leaf.buffer_idx == meters_idx)
        })
        .unwrap();
    let widget_id = editor
        .tile_root
        .find_leaf(meters_tile_id)
        .and_then(|leaf| leaf.cached_layout.as_ref())
        .expect("meter layout should be cached")
        .widget_id;

    let _ = editor.take_dirty_widget_ids();
    editor
        .runtime_mut()
        .set_reactive("APP", "peak", Value::Number(0.7));

    let unpresented = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 12);
    let first_dirty = unpresented
        .tiles
        .iter()
        .find(|tile| tile.tile_id == meters_tile_id)
        .expect("meters tile should be visible")
        .frame
        .dirty_widget_ids
        .clone();
    assert_eq!(first_dirty, vec![widget_id]);

    crate::ui::frame::requeue_unpresented_tiled_frame(&mut editor, &unpresented);
    assert!(editor.needs_redraw());

    let retry = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 12);
    let retried_dirty = &retry
        .tiles
        .iter()
        .find(|tile| tile.tile_id == meters_tile_id)
        .expect("meters tile should remain visible")
        .frame
        .dirty_widget_ids;
    assert_eq!(retried_dirty, &first_dirty);
}

#[test]
fn hidden_effect_buffer_defers_rerender_until_the_target_becomes_visible() {
    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("count", Value::Number(1.0))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*controls*"
              (label (fmt "count:{}" APP.count)))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let controls_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*controls*")
        .expect("effect-buffer should create its target")
        .id;
    assert!(!editor.runtime().has_live_reactive_consumers("APP", "count"));
    editor
        .runtime_mut()
        .set_reactive("APP", "count", Value::Number(7.0));
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let hidden_tree = editor
        .buffers
        .iter()
        .find(|buffer| buffer.id == controls_id)
        .and_then(|buffer| buffer.widget_tree.as_ref())
        .expect("hidden target should retain its last committed tree");
    let hidden_rendered = crate::vm::format_lisp_value(hidden_tree);
    assert!(
        hidden_rendered.contains("count:1"),
        "hidden effect must not rerender eagerly: {hidden_rendered}"
    );

    editor.set_active_buffer(controls_id);
    assert!(editor.runtime().has_live_reactive_consumers("APP", "count"));
    // This is the reactive phase of the same frame that presents the buffer.
    // It must resume deferred work even though no new reactive field changed.
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let visible_tree = editor
        .runtime
        .current_widget_tree()
        .expect("newly visible target should have a current tree");
    let visible_rendered = crate::vm::format_lisp_value(&visible_tree);
    assert!(
        visible_rendered.contains("count:7"),
        "newly visible target must be current in its first frame: {visible_rendered}"
    );
}

#[test]
fn selecting_a_tile_tab_resumes_the_revealed_buffers_deferred_effect() {
    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("count", Value::Number(1.0))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*tab-a*"
              (label (fmt "a:{}" APP.count)))
            (effect-buffer "*tab-b*"
              (label (fmt "b:{}" APP.count)))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let buffer_id = |editor: &Editor, name: &str| {
        editor
            .buffers
            .iter()
            .find(|buffer| buffer.name == name)
            .unwrap_or_else(|| panic!("{name} should exist"))
            .id
    };
    let buffer_idx = |editor: &Editor, name: &str| {
        editor
            .buffers
            .iter()
            .position(|buffer| buffer.name == name)
            .unwrap_or_else(|| panic!("{name} should exist"))
    };
    let tab_a_id = buffer_id(&editor, "*tab-a*");
    let tab_b_idx = buffer_idx(&editor, "*tab-b*");

    editor.set_active_buffer(tab_a_id);
    editor
        .set_tabs_in_tile_showing(
            "*tab-a*",
            vec![
                crate::runtime::LayoutTabSpec {
                    label: "A".to_string(),
                    buffer_name: "*tab-a*".to_string(),
                    on_close: None,
                    on_select: None,
                    icon: None,
                    icon_fill: None,
                },
                crate::runtime::LayoutTabSpec {
                    label: "B".to_string(),
                    buffer_name: "*tab-b*".to_string(),
                    on_close: None,
                    on_select: None,
                    icon: None,
                    icon_fill: None,
                },
            ],
        )
        .expect("tabs should install");

    editor
        .runtime_mut()
        .set_reactive("APP", "count", Value::Number(7.0));
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let hidden_rendered = crate::vm::format_lisp_value(
        editor.buffers[tab_b_idx]
            .widget_tree
            .as_ref()
            .expect("hidden tab target keeps its committed tree"),
    );
    assert!(
        hidden_rendered.contains("b:1"),
        "hidden tab target must defer while it is not presented: {hidden_rendered}"
    );

    // Clicking the tab presents *tab-b*; no unrelated reactive change follows,
    // so the tab click itself has to resume the deferred effect.
    let tile_id = editor.active_tile;
    assert!(editor.select_tile_tab(tile_id, 1, 0));

    let revealed_rendered = crate::vm::format_lisp_value(
        editor.buffers[tab_b_idx]
            .widget_tree
            .as_ref()
            .expect("revealed tab target should have a tree"),
    );
    assert!(
        revealed_rendered.contains("b:7"),
        "tab selection must resume deferred work for the revealed buffer: {revealed_rendered}"
    );
}

/// A tab's `:on-select` hears a tab-strip click that switches the tile to
/// it, with (buffer tab-index); re-clicking the showing tab does not fire.
#[test]
fn selecting_a_tile_tab_fires_its_on_select() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(60, 12);
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def picked (list))
            (effect-buffer "*tab-a*" (label "a"))
            (effect-buffer "*tab-b*" (label "b"))
            (set-layout (list :buf "*tab-a*"))
            (set-window-tabs-for "*tab-a*"
              (list (list "A" "*tab-a*" :on-select (lambda (b i) (set! picked (append picked (list b i)))))
                    (list "B" "*tab-b*" :on-select (lambda (b i) (set! picked (append picked (list b i)))))))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    let tile_id = editor.active_tile;
    assert!(editor.select_tile_tab(tile_id, 1, 0));
    assert!(editor.select_tile_tab(tile_id, 1, 0));
    assert_eq!(editor.active_buffer().name, "*tab-b*");
    let picked = editor.runtime_mut().eval_str("picked").unwrap().expect("picked");
    assert_eq!(crate::vm::format_lisp_value(&picked), "(\"*tab-b*\" 1)");
}

#[test]
fn idle_reactive_cycles_leave_hidden_deferred_effects_for_the_presentation_seam() {
    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![("count", Value::Number(1.0))], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*controls*"
              (label (fmt "count:{}" APP.count)))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let controls_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*controls*")
        .expect("effect-buffer should create its target");

    editor
        .runtime_mut()
        .set_reactive("APP", "count", Value::Number(7.0));
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    // The deferred effect stays dirty in the DAG. Idle cycles must treat that
    // as no work at all rather than re-sorting the dirty set every frame.
    for _ in 0..3 {
        assert!(
            !editor.runtime.has_pending_visible_effect_work(),
            "a hidden deferred effect is not resumable work"
        );
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
    }
    let hidden_rendered = crate::vm::format_lisp_value(
        editor.buffers[controls_idx]
            .widget_tree
            .as_ref()
            .expect("hidden target keeps its committed tree"),
    );
    assert!(
        hidden_rendered.contains("count:1"),
        "idle cycles must not rerender a hidden target: {hidden_rendered}"
    );

    // Presenting the buffer makes the same dirty node resumable, and the
    // resume seam still runs it.
    editor.split_active_tile(SplitDir::Vertical, controls_idx);
    let visible_rendered = crate::vm::format_lisp_value(
        editor.buffers[controls_idx]
            .widget_tree
            .as_ref()
            .expect("presented target should have a tree"),
    );
    assert!(
        visible_rendered.contains("count:7"),
        "presentation must resume the deferred effect: {visible_rendered}"
    );
    assert!(
        !editor.runtime.has_pending_visible_effect_work(),
        "resumed work should be drained"
    );
}

#[test]
fn effect_buffer_updates_live_when_named_target_buffer_is_active() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (defstate level 2)
            (effect-buffer "*controls*"
              (label (fmt "{}" level)))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let controls_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*controls*")
        .unwrap()
        .id;
    editor.set_active_buffer(controls_id);

    editor.runtime_mut().eval_str("(set! level 7)").unwrap();

    let tree = editor.runtime.current_widget_tree().unwrap();
    let rendered = crate::vm::format_lisp_value(&tree);
    assert!(
        rendered.contains("\"7\""),
        "tree should reflect updated state: {rendered}"
    );
}

#[test]
fn active_named_buffer_reactive_full_update_replaces_current_runtime_tree() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);
    editor
        .runtime_mut()
        .register_reactive("APP", vec![("count", Value::Number(2.0))], true);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*controls*"
              (label (fmt "{}" APP.count)))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let controls_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*controls*")
        .unwrap()
        .id;
    editor.set_active_buffer(controls_id);

    editor
        .runtime_mut()
        .set_reactive("APP", "count", Value::Number(7.0));
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let tree = editor.runtime.current_widget_tree().unwrap();
    let rendered = crate::vm::format_lisp_value(&tree);
    assert!(
        rendered.contains("\"7\""),
        "active named buffer runtime tree should reflect full reactive update: {rendered}"
    );
    let layout = editor.widget_layout().expect("updated active layout");
    assert!(
        matches!(layout.props.get("text"), Some(Value::String(text)) if text == "7"),
        "active named buffer hit-test layout should be rebuilt from the updated tree"
    );
}

#[test]
fn named_effect_buffer_commits_nested_subtree_roots() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (defstate level 2)
            (effect-buffer "*controls*"
              (v-stack
                (subtree :key "counter-label"
                  (label (fmt "{}" level)))
                (label "static")))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let controls = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*controls*")
        .unwrap();
    let snapshot = controls
        .committed_ui_snapshot
        .as_ref()
        .expect("expected committed snapshot");
    assert!(
        snapshot
            .subtree_roots
            .values()
            .any(|subtree| subtree.stable_key.as_deref() == Some("counter-label")),
        "expected nested subtree root to be indexed in committed snapshot"
    );
}

#[test]
fn named_effect_buffer_nested_subtree_updates_when_inactive() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (defstate level 2)
            (effect-buffer "*controls*"
              (v-stack
                (subtree :key "counter-label"
                  (label (fmt "{}" level)))
                (label "static")))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let controls_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*controls*")
        .unwrap();
    // Hidden named buffers defer reactive reruns (eseq-md1n.4); "inactive"
    // here means presented in a non-active tile, so split one off for it.
    editor.split_active_tile(SplitDir::Vertical, controls_idx);
    let initial_tree = editor.buffers[controls_idx]
        .widget_tree
        .clone()
        .expect("initial widget tree");
    let initial_rendered = crate::vm::format_lisp_value(&initial_tree);
    assert!(initial_rendered.contains("\"2\""));

    editor.runtime_mut().eval_str("(set! level 7)").unwrap();
    editor.refresh_runtime_side_effects();

    let updated_tree = editor.buffers[controls_idx]
        .widget_tree
        .clone()
        .expect("updated widget tree");
    let updated_rendered = crate::vm::format_lisp_value(&updated_tree);
    assert!(
        updated_rendered.contains("\"7\""),
        "inactive named buffer subtree should update in place: {updated_rendered}"
    );
}

#[test]
fn active_named_buffer_batches_multiple_subtree_updates_into_one_relayout() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);
    editor.runtime_mut().register_reactive(
        "APP",
        vec![
            ("left-level", Value::Number(2.0)),
            ("right-level", Value::Number(3.0)),
        ],
        true,
    );

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*controls*"
              (v-stack
                (subtree :key "left-label"
                  (label (fmt "left:{}" APP.left-level) :width 8))
                (subtree :key "right-label"
                  (label (fmt "right:{}" APP.right-level) :width 8))))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let controls_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*controls*")
        .unwrap()
        .id;
    editor.set_active_buffer(controls_id);
    editor
        .runtime_mut()
        .set_reactive("APP", "left-level", Value::Number(7.0));
    editor
        .runtime_mut()
        .set_reactive("APP", "right-level", Value::Number(9.0));
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let trace = editor
        .runtime()
        .last_ui_invalidation_trace()
        .expect("reactive invalidation trace");
    assert_eq!(trace.pending_subtree_patch_count, 2);
    assert_eq!(trace.subtree_failure_reason, None);
    let tree = editor.runtime.current_widget_tree().unwrap();
    let rendered = crate::vm::format_lisp_value(&tree);
    assert!(
        rendered.contains("\"left:7\"") && rendered.contains("\"right:9\""),
        "batched active subtree update should apply both patches: {rendered}"
    );
}

#[test]
fn active_full_rerender_survives_delegated_subtree_patches() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (defstate panel-open false)
            (effect-buffer "*fx*"
              (v-stack
                (if panel-open
                  (label "panel-open")
                  (label "panel-closed"))
                (subtree :key "stable-child"
                  (label (if panel-open "stable-open" "stable-closed")))
                (subtree :key (if panel-open "mode-open-key" "mode-closed-key")
                  (label (if panel-open "mode-open" "mode-closed")))))
            "#,
        )
        .expect("install structural active effect");
    editor.refresh_runtime_side_effects();

    let fx_id = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*fx*")
        .expect("fx buffer")
        .id;
    editor.set_active_buffer(fx_id);
    editor
        .runtime_mut()
        .eval_str("(set! panel-open true)")
        .expect("open panel");
    editor.refresh_runtime_side_effects();

    let tree = editor
        .runtime
        .current_widget_tree()
        .expect("active fx tree after open");
    assert!(
        widget_has_label_text(&tree, "panel-open"),
        "full active rerender should keep structural panel insertion"
    );
    assert!(
        widget_has_label_text(&tree, "stable-open"),
        "stable subtree patch should still apply"
    );
    assert!(
        widget_has_label_text(&tree, "mode-open"),
        "state-dependent subtree key should come from the full rerender"
    );
    assert!(
        !widget_has_label_text(&tree, "panel-closed"),
        "delegated subtree fallback must not restore the old active buffer tree"
    );
}

#[test]
fn named_effect_buffer_emits_replace_subtree_for_committed_root() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
            (defstate level 2)
            (effect-buffer "*controls*"
              (v-stack
                (subtree :key "counter-label"
                  (label (fmt "{}" level)))
                (label "static")))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let controls_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*controls*")
        .unwrap();
    // Hidden named buffers defer reactive reruns (eseq-md1n.4); present the
    // target in a second tile so the rerun emits its subtree replacement.
    editor.split_active_tile(SplitDir::Vertical, controls_idx);
    let committed_root_id = editor.buffers[controls_idx]
        .committed_ui_snapshot
        .as_ref()
        .and_then(|snapshot| {
            snapshot
                .subtree_roots
                .values()
                .find(|subtree| subtree.stable_key.as_deref() == Some("counter-label"))
                .and_then(|subtree| subtree.subtree_root_id)
        })
        .expect("committed subtree root id");

    editor.runtime_mut().eval_str("(set! level 7)").unwrap();
    let pending = editor.runtime_mut().take_pending_buffer_widget_trees();
    let emitted_root_id = pending
        .iter()
        .find_map(|update| match update {
            crate::vm::PendingUiUpdate::ReplaceSubtree {
                target: crate::vm::EffectTarget::BufferName(name),
                subtree_root_id,
                ..
            } if name == "*controls*" => Some(*subtree_root_id),
            _ => None,
        })
        .expect("replace subtree update for named buffer");

    assert_eq!(
        emitted_root_id, committed_root_id,
        "replace subtree should target committed subtree root"
    );
}

#[test]
fn first_layout_buffer_stays_interactive_after_second_layout_buffer_eval() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 6);

    editor
        .runtime_mut()
        .eval_str(
            r#"
                (def roll-level (state 0))
                (effect
                  (h-stack
                    (label (fmt "roll={}" roll-level))
                    (hslider :min 0 :max 100 :value roll-level :on-change |v| (set! roll-level v))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(20, 6);
    let roll_id = editor.active_buffer().id;

    editor.open_scratch_buffer("*grid*", "");
    editor
        .runtime_mut()
        .eval_str(
            r#"
                (def grid-level (state 0))
                (effect
                  (h-stack
                    (label (fmt "grid={}" grid-level))
                    (hslider :min 0 :max 100 :value grid-level :on-change |v| (set! grid-level v))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(20, 6);

    editor.set_active_buffer(roll_id);
    assert!(
        editor.widget_layout().is_some(),
        "roll layout should be restored"
    );

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );

    let val = editor
        .runtime_mut()
        .eval_str("roll-level")
        .unwrap()
        .unwrap();
    match val {
        Value::Number(n) => assert!(n > 0.0, "roll-level should have changed, got {n}"),
        _ => panic!("expected number"),
    }

    let layout = editor.widget_layout().expect("roll layout");
    let label_text = layout.children[0]
        .props
        .get("text")
        .and_then(|value| match value {
            Value::String(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or("");
    assert_ne!(label_text, "roll=0", "roll layout should have rerendered");
}

#[test]
fn first_layout_buffer_stays_interactive_after_buffer_list_switch() {
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let runtime = Runtime::with_init_source(&init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );
    editor.set_layout_viewport(80, 12);

    editor
        .runtime_mut()
        .eval_str(
            r#"
                (def roll-level (state 0))
                (effect
                  (hslider :min 0 :max 100 :value roll-level :on-change |v| (set! roll-level v)))
                "#,
        )
        .unwrap();
    let roll_id = editor.active_buffer().id;

    editor.open_scratch_buffer("*grid*", "");
    editor
        .runtime_mut()
        .eval_str(
            r#"
                (def grid-level (state 0))
                (effect
                  (hslider :min 0 :max 100 :value grid-level :on-change |v| (set! grid-level v)))
                "#,
        )
        .unwrap();

    editor.runtime_mut().eval_str("(buffer-list-here)").unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.active_buffer().name, "*buffers*");

    editor.set_active_buffer(roll_id);
    assert!(
        editor.widget_layout().is_some(),
        "roll layout should be restored"
    );

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 16, 1),
        1,
        1,
        20,
        6,
    );

    let val = editor
        .runtime_mut()
        .eval_str("roll-level")
        .unwrap()
        .unwrap();
    match val {
        Value::Number(n) => assert!(n > 0.0, "roll-level should have changed, got {n}"),
        _ => panic!("expected number"),
    }
}

#[test]
fn buffer_list_selection_overrides_column_colors_and_follows_cursor() {
    let restore = crate::theme::current();
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let mut editor = Editor::new(
        Runtime::with_init_source(&init),
        EditorConfig { init_source: Some(init), ..EditorConfig::default() },
    );
    editor.runtime_mut().eval_str(include_str!(
        "../../../../content/ui/themes/mac-osx-rune.lisp"
    )).unwrap();
    editor.refresh_runtime_side_effects();
    editor.open_scratch_buffer("*grid*", "(+ 1 2)");
    editor.open_scratch_buffer("*gain*", "0.75");
    editor.runtime_mut().eval_str("(buffer-list-here)").unwrap();
    editor.refresh_runtime_side_effects();

    let first_row = editor.active_buffer().cursor.0;
    let assert_selected = |frame: &crate::backend::RenderFrame, row: usize| {
        assert!(frame.lines[row].len() >= 100, "selection fills the row");
        assert!(frame.lines[row].iter().all(|cell|
            cell.style.bg == Some(crate::theme::COMP_SELECTED_BG())
                && cell.style.fg == crate::theme::COMP_SELECTED_FG()),
            "selected name, flags, count, mode and path must use the selected palette");
    };
    let frame = crate::frame::build_render_frame(&mut editor, 100, 20);
    assert_selected(&frame, first_row);

    editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let next_row = editor.active_buffer().cursor.0;
    assert_eq!(next_row, first_row + 1);
    let frame = crate::frame::build_render_frame(&mut editor, 100, 20);
    assert_selected(&frame, next_row);
    assert_eq!(frame.lines[first_row][2].style.fg, crate::theme::FG());
    assert_eq!(frame.lines[first_row][33].style.fg, crate::theme::SYN_NUMBER());
    assert_eq!(frame.lines[first_row][41].style.fg, crate::theme::BLUE());
    assert!(frame.lines[first_row].iter().all(|cell| cell.style.bg.is_none()));
    crate::theme::set_current(restore);
}

#[test]
fn buffer_list_mode_accepts_filter_input_while_read_only() {
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let runtime = Runtime::with_init_source(&init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );

    editor.open_scratch_buffer("*grid*", "");
    editor.open_scratch_buffer("*gain*", "");
    editor.runtime_mut().eval_str("(buffer-list-here)").unwrap();
    editor.refresh_runtime_side_effects();

    editor.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().name, "*buffers*");
    assert_eq!(editor.minibuffer.as_deref(), Some("1 buffers"));
    assert_eq!(editor.active_buffer().lines[0], "Switch to: gr");
    assert!(
        editor
            .active_buffer()
            .lines
            .iter()
            .any(|line| line.contains("*grid*")),
        "filtered list should include *grid*"
    );
    assert!(
        !editor
            .active_buffer()
            .lines
            .iter()
            .any(|line| line.contains("*gain*")),
        "filtered list should exclude *gain*"
    );
}

#[test]
fn buffer_list_native_order_tracks_recent_buffer_switches() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());

    let grid_id = editor.open_scratch_buffer("*grid*", "");
    editor.open_scratch_buffer("*gain*", "");
    editor.set_active_buffer(grid_id);

    let value = editor
        .runtime_mut()
        .eval_str("(buffer-list)")
        .unwrap()
        .unwrap();
    let Value::List(items) = value else {
        panic!("expected buffer-list to return a list");
    };
    let names = items
        .iter()
        .map(|item| match &*item.borrow() {
            Value::String(name) => name.clone(),
            other => panic!("expected buffer name string, got {other:?}"),
        })
        .collect::<Vec<_>>();

    assert_eq!(names[0], "*grid*");
    assert_eq!(names[1], "*gain*");
}

#[test]
fn named_buffer_text_natives_replace_append_and_create_buffers() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());

    let target_id = editor.create_scratch_buffer("*target*", "alpha", BufferMode::ESeqLisp);
    editor.set_active_buffer(target_id);

    editor
        .runtime_mut()
        .eval_str(r#"(set-buffer-text-for "*target*" "beta")"#)
        .unwrap();
    editor.refresh_runtime_side_effects();

    let target = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*target*")
        .expect("target buffer");
    assert_eq!(target.text(), "beta");

    editor
        .runtime_mut()
        .eval_str(r#"(append-buffer-lines-for "*target*" (list "delta" "epsilon"))"#)
        .unwrap();
    editor.refresh_runtime_side_effects();

    let target = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*target*")
        .expect("target buffer");
    assert_eq!(target.text(), "beta\n\ndelta\nepsilon");

    editor
        .runtime_mut()
        .eval_str(r#"(append-buffer-lines-for "*created*" (list "gamma"))"#)
        .unwrap();
    editor.refresh_runtime_side_effects();

    let created = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == "*created*")
        .expect("created buffer");
    assert_eq!(created.text(), "gamma");
}

#[test]
fn buffer_list_mode_shows_previous_buffer_first() {
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let runtime = Runtime::with_init_source(&init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );

    let grid_id = editor.open_scratch_buffer("*grid*", "");
    editor.open_scratch_buffer("*gain*", "");
    editor.set_active_buffer(grid_id);

    editor.runtime_mut().eval_str("(buffer-list-here)").unwrap();
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().name, "*buffers*");
    assert!(
        editor.active_buffer().lines[1].starts_with("> *grid* "),
        "previous buffer should be listed first with the source marker, got {:?}",
        editor.active_buffer().lines[1]
    );
    assert!(
        !editor
            .active_buffer()
            .lines
            .iter()
            .any(|line| line.contains("*buffers*")),
        "buffer-list mode should not offer the buffer-list buffer itself"
    );
}

#[test]
fn buffer_list_mode_excludes_buffers_shown_in_other_tiles() {
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let runtime = Runtime::with_init_source(&init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );

    let grid_id = editor.open_scratch_buffer("*grid*", "");
    editor.open_scratch_buffer("*gain*", "");
    editor.set_active_buffer(grid_id);

    // Present *gain* in a second tile; the active tile keeps *grid*.
    let gain_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*gain*")
        .expect("gain buffer");
    editor.split_active_tile(SplitDir::Vertical, gain_idx);

    editor.runtime_mut().eval_str("(buffer-list-here)").unwrap();
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().name, "*buffers*");
    assert!(
        !editor
            .active_buffer()
            .lines
            .iter()
            .any(|line| line.contains("*gain*")),
        "buffer shown in another tile should be excluded"
    );
    assert!(
        editor.active_buffer().lines[1].starts_with("> *grid* "),
        "the source buffer stays listed even though its tile was visible, got {:?}",
        editor.active_buffer().lines[1]
    );
}

#[test]
fn buflist_count_label_compacts_thousands() {
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let runtime = Runtime::with_init_source(&init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );

    let value = editor
        .runtime_mut()
        .eval_str(
            r#"(str (buflist-count-label 985) " "
                    (buflist-count-label 5712) " "
                    (buflist-count-label 55000))"#,
        )
        .unwrap();
    assert_eq!(value, Some(Value::String("985 5.7k 55k".to_string())));
}

#[test]
fn buffer_list_mode_backspace_updates_filter() {
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let runtime = Runtime::with_init_source(&init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );

    editor.open_scratch_buffer("*grid*", "");
    editor.runtime_mut().eval_str("(buffer-list-here)").unwrap();
    editor.refresh_runtime_side_effects();

    editor.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().lines[0], "Switch to: g");
}

#[test]
fn buffer_list_mode_escape_returns_to_source_buffer() {
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let runtime = Runtime::with_init_source(&init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );

    let grid_id = editor.open_scratch_buffer("*grid*", "");
    editor.open_scratch_buffer("*gain*", "");
    editor.set_active_buffer(grid_id);

    editor.runtime_mut().eval_str("(buffer-list-here)").unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.active_buffer().name, "*buffers*");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().name, "*grid*");
}

#[test]
fn buffer_list_mode_escape_clears_filter_before_quitting() {
    let init = include_str!("../../../../content/core/init.lisp").to_string();
    let runtime = Runtime::with_init_source(&init);
    let mut editor = Editor::new(
        runtime,
        EditorConfig {
            init_source: Some(init),
            ..EditorConfig::default()
        },
    );

    let grid_id = editor.open_scratch_buffer("*grid*", "");
    editor.open_scratch_buffer("*gain*", "");
    editor.set_active_buffer(grid_id);

    editor.runtime_mut().eval_str("(buffer-list-here)").unwrap();
    editor.refresh_runtime_side_effects();

    editor.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().lines[0], "Switch to: gr");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(editor.active_buffer().name, "*buffers*");
    assert_eq!(editor.active_buffer().lines[0], "Switch to: ");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.active_buffer().name, "*grid*");
}

#[test]
fn timeline_click_item_emits_select_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 9, 2),
        1,
        1,
        30,
        8,
    );

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("select".to_string())
    );
    assert_eq!(super::get_first_list_number(&action, "ids"), Some(10.0));
}

#[test]
fn timeline_drag_item_emits_move_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8 :selected true))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 11, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 15, 2),
        1,
        1,
        30,
        8,
    );

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("move-items-absolute".to_string())
    );
    assert!(super::get_map_field_number(&action, "start").unwrap_or(0.0) > 4.5);
    assert_eq!(super::get_first_list_number(&action, "ids"), Some(10.0));
}

#[test]
fn timeline_drag_unselected_item_moves_that_item_even_if_another_is_selected() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :sidebar-width 4
                    :lanes (list
                      (dict :id 0 :label "L0")
                      (dict :id 1 :label "L1"))
                    :items (list
                      (dict :id 10 :lane 0 :start 2 :end 6 :selected true)
                      (dict :id 11 :lane 1 :start 8 :end 12 :selected false))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 26, 6),
        1,
        1,
        40,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 30, 6),
        1,
        1,
        40,
        8,
    );

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("move-items-absolute".to_string())
    );
    assert_eq!(
        super::get_first_list_number(&action, "ids"),
        Some(11.0),
        "dragging an unselected item should target that item, not stale selection"
    );
}

#[test]
fn focusable_timeline_click_still_dispatches_pointer_selection_before_drag() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :sidebar-width 4
                    :lanes (list
                      (dict :id 0 :label "L0")
                      (dict :id 1 :label "L1"))
                    :items (list
                      (dict :id 10 :lane 0 :start 2 :end 6 :selected true)
                      (dict :id 11 :lane 1 :start 8 :end 12 :selected false))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 26, 6),
        1,
        1,
        40,
        8,
    );

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("select".to_string()),
        "focusable widgets should still receive pointer down if they do not have :on-enter"
    );
    assert_eq!(super::get_first_list_number(&action, "ids"), Some(11.0));
}

#[test]
fn focusable_timeline_mouse_down_does_not_scroll_before_drag_gesture() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 13);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 35
                    :focusable true
                    :lane-height 1
                    :lanes (list
                      (dict :id 0 :label "L0") (dict :id 1 :label "L1")
                      (dict :id 2 :label "L2") (dict :id 3 :label "L3")
                      (dict :id 4 :label "L4") (dict :id 5 :label "L5")
                      (dict :id 6 :label "L6") (dict :id 7 :label "L7")
                      (dict :id 8 :label "L8") (dict :id 9 :label "L9")
                      (dict :id 10 :label "L10") (dict :id 11 :label "L11")
                      (dict :id 12 :label "L12") (dict :id 13 :label "L13")
                      (dict :id 14 :label "L14") (dict :id 15 :label "L15")
                      (dict :id 16 :label "L16") (dict :id 17 :label "L17")
                      (dict :id 18 :label "L18") (dict :id 19 :label "L19"))
                    :items (list)
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 13);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 10, 5),
        1,
        1,
        40,
        13,
    );

    assert_eq!(
        editor.widget_scroll_top(),
        0.0,
        "mouse down focus must not move widget scroll before gesture capture"
    );

    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 12, 7),
        1,
        1,
        40,
        13,
    );

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("marquee-select".to_string())
    );
    assert_eq!(super::get_map_field_number(&action, "lane-a"), Some(3.0));
    assert_eq!(super::get_map_field_number(&action, "lane-b"), Some(5.0));
}

#[test]
fn ui_only_widget_scrolls_when_content_is_taller_than_viewport() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (box :width :fill :height 20
                    (label "tall content")))
                "#,
        )
        .unwrap();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(20, 8);

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollDown, 2, 2), 1, 1, 20, 8);

    assert!(
        editor.widget_scroll_top() > 0.0,
        "UI-only overflow content should allow vertical widget scrolling"
    );
}

#[test]
fn can_reveal_widget_in_visible_inactive_buffer_without_switching_focus() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (effect-buffer "*sequencer*"
                  (v-stack :width :fill :gap 0
                    (box :width :fill :height 18)
                    (box :key "target-row" :width :fill :height 3)))
                (split-window-right "*sequencer*")
                "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 10);

    let active_before = editor.active_tile;
    let sequencer_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*sequencer*")
        .expect("sequencer buffer");
    let sequencer_scroll_before = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .filter_map(|tile_id| editor.tile_root.find_leaf(tile_id))
        .find(|leaf| leaf.buffer_idx == sequencer_idx)
        .expect("visible sequencer leaf")
        .widget_scroll_top;
    assert_eq!(sequencer_scroll_before, 0.0);

    assert!(
        editor.ensure_widget_stable_key_visible_in_buffer_named("*sequencer*", "target-row", 1.0),
        "revealing a below-viewport row should update the inactive tile scroll"
    );

    assert_eq!(
        editor.active_tile, active_before,
        "revealing an inactive buffer must not steal tile focus"
    );
    let sequencer_scroll_after = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .filter_map(|tile_id| editor.tile_root.find_leaf(tile_id))
        .find(|leaf| leaf.buffer_idx == sequencer_idx)
        .expect("visible sequencer leaf")
        .widget_scroll_top;
    assert!(
        sequencer_scroll_after > 0.0,
        "inactive sequencer tile should scroll to reveal the target row"
    );
}

#[test]
fn ui_only_widget_does_not_scroll_when_content_exactly_fits_viewport() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (box :width :fill :height 8.4
                    (label "fitting content")))
                "#,
        )
        .unwrap();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(20, 8);
    editor.active_leaf_mut().widget_viewport_height = 8.4;

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollDown, 2, 2), 1, 1, 20, 8);

    assert_eq!(
        editor.widget_scroll_top(),
        0.0,
        "UI-only content that exactly fits the viewport should not scroll"
    );
}

#[test]
fn ui_only_nested_scroll_content_does_not_inflate_outer_widget_scroll() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (v-stack :width :fill :height 8 :gap 0
                    (scroll :width :fill :height 4
                      (box :width :fill :height 20
                        (label "tall clipped inner content")))
                    (box :width :fill :height 4
                      (label "footer"))))
                "#,
        )
        .unwrap();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(20, 8);
    editor.active_leaf_mut().widget_viewport_height = 8.0;

    assert_eq!(
        editor.max_widget_vertical_scroll(),
        0.0,
        "outer widget scroll should ignore content clipped inside a nested scroll container"
    );

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollDown, 10, 7), 1, 1, 20, 8);

    assert_eq!(
        editor.widget_scroll_top(),
        0.0,
        "scrolling outside the inner scroll should not move the outer viewport"
    );
}

#[test]
fn ui_only_nested_scroll_content_does_not_inflate_outer_horizontal_scroll() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport_exact(19.5, 8.0);
    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (box :width :fill :height :fill
                    (scroll :width :fill :height 4
                      (h-stack :gap 0
                        (box :width 50 :height 2
                          (label "wide clipped content"))))))
                "#,
        )
        .unwrap();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport_exact(19.5, 8.0);

    let layout = editor.widget_layout().expect("widget layout");
    assert_eq!(
        crate::ui::hit::max_extent_exact(&layout, editor.layout_aspect()).0,
        19.5,
        "outer widget scroll extent should stop at nested scroll viewport"
    );

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollRight, 2, 2), 1, 1, 19, 8);

    assert_eq!(
        editor.widget_scroll_left(),
        0.0,
        "content clipped inside nested scroll should not move the outer viewport horizontally"
    );
}

#[test]
fn widget_scroll_limit_cache_recomputes_after_layout_revision_changes() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport_exact(10.0, 8.0);
    editor
        .runtime
        .eval_str("(effect (box :width 40 :height 20))")
        .unwrap();

    let first = editor.clamp_widget_scroll_offsets();
    assert!(first.0 > 0.0 && first.1 > 0.0, "first limits={first:?}");
    assert!(editor.active_leaf().widget_scroll_limits_cache.is_some());

    editor
        .runtime
        .eval_str("(effect (box :width 12 :height 9))")
        .unwrap();
    let second = editor.clamp_widget_scroll_offsets();
    assert!(second.0 < first.0, "first={first:?} second={second:?}");
    assert!(second.1 < first.1, "first={first:?} second={second:?}");
}

#[test]
fn tiled_touchpad_scroll_uses_fractional_content_origin() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_cell_dimensions(8.0, 16.0);
    editor.runtime.eval_str(r#"
        (effect
          (scroll :key "fractional-scroll" :width 10 :height 4
            (box :width :fill :height 40 :on-click (lambda (event) nil))))
    "#).unwrap();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(24, 9);
    let tile_id = editor.active_tile;
    let leaf = editor.active_leaf_mut();
    leaf.show_border = true;
    leaf.border_width_px = 1.0;
    editor.cached_tile_rects = vec![(tile_id, crate::layout::Rect {
        col: 3.25, row: 10.5, width: 24.0, height: 10.0,
    })];
    let layout = editor.widget_layout().unwrap();
    let key = crate::widget_render::scroll::scroll_state_key(&layout);
    let border = crate::widget_render::ui_design_px(1.0);
    let at = (3.25 + border / 8.0 + 9.9, 10.5 + border / 16.0 + 3.9);
    assert!(editor.handle_tiled_touchpad_scroll(at.0, at.1, 0, 0.0, -20.0),
        "gesture just inside the painted viewport must hit its scroll container");
    assert!(crate::widget_render::scroll::get_scroll_state(key).offset_y > 0.0);
}

#[test]
fn touchpad_scroll_inside_clickable_parent_reaches_nested_scroll() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.runtime.eval_str(r#"
        (effect
          (box :width 12 :height 10 :on-click (lambda (event) nil)
            (scroll :key "nested-scroll" :width 10 :height 4
              (v-stack :width :fill :gap 1
                (box :width :fill :height 2 :on-click (lambda (event) nil))
                (box :width :fill :height 20 :on-click (lambda (event) nil))))))
    "#).unwrap();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(24, 12);
    let layout = editor.widget_layout().unwrap();
    let scroll = find_widget_of_type(&layout, "scroll").unwrap();
    let key = crate::widget_render::scroll::scroll_state_key(scroll);
    // The gap has no click handler. Click bubbling must not discard the
    // scroll container when choosing the target of a different event kind.
    assert_eq!(crate::layout::hit_test_layout(&layout, 2.5, 5.0).unwrap().widget_id,
        layout.widget_id, "clicks on the gap still belong to the clickable parent");
    assert!(editor.handle_touchpad_scroll(0, 0, 5.0, 2.5, 0.0, -20.0));
    assert!(crate::widget_render::scroll::get_scroll_state(key).offset_y > 0.0);
}

#[test]
fn touchpad_scroll_over_plain_scroll_container_does_not_relayout() {
    // eseq-pzp: a plain scroll container applies its offset at render time, so
    // moving it changes no layout geometry. Scrolling one used to force a full
    // LayoutEngine pass per raw event.
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    let children = (0..40)
        .map(|i| {
            format!(
                r#"(box :key "item-{i}" :width :fill :height 2
                     (label "item-{i}"))"#
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!(
        r#"
            (scroll :key "plain-scroll" :width :fill :height 8
              (v-stack :key "plain-list" :width :fill :gap 0 :padding 0
                {children}))
            "#
    );
    let tree = editor
        .runtime
        .eval_str(&source)
        .unwrap()
        .expect("widget expression should return a tree");
    editor.runtime.set_widget_tree(tree);
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    let _ = crate::frame::build_render_frame(&mut editor, 30, 8);
    let scroll_key = {
        let layout = editor.widget_layout().expect("initial widget layout");
        let scroll = find_widget_of_type(&layout, "scroll").expect("scroll node");
        crate::widget_render::scroll::scroll_state_key(scroll)
    };
    let before = crate::widget_render::scroll::get_scroll_state(scroll_key).offset_y;
    editor.runtime.drain_rendered_layouts();

    for _ in 0..3 {
        assert!(
            editor.handle_touchpad_scroll(1, 1, 4.0, 4.0, 0.0, -140.0),
            "touchpad scroll should be handled by the scroll widget"
        );
    }
    assert!(
        crate::widget_render::scroll::get_scroll_state(scroll_key).offset_y > before,
        "scroll gesture should still move the container offset"
    );
    assert!(
        editor.runtime.drain_rendered_layouts().is_empty(),
        "scrolling a plain container must not relayout during the gesture"
    );

    let _ = crate::frame::build_render_frame(&mut editor, 30, 8);
    assert!(
        editor.runtime.drain_rendered_layouts().is_empty(),
        "scrolling a plain container must not relayout on the next frame either"
    );
}

#[test]
fn tiled_touchpad_scroll_burst_relayouts_virtual_stack_once_per_frame() {
    // eseq-pzp: tile routing set the layout viewport before every raw event,
    // and that settled the deferred invalidation the previous event had just
    // queued — one full relayout per scroll event instead of one per frame.
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    let children = (0..40)
        .map(|i| {
            format!(
                r#"(box :key "item-{i}" :width :fill :height 2
                     (label "item-{i}"))"#
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!(
        r#"
            (scroll :key "outer-scroll" :width :fill :height 8
              (virtual-v-stack
                :key "virtual-list"
                :width :fill
                :gap 0
                :padding 0
                :estimated-item-height 2
                :overscan 0
                {children}))
            "#
    );
    let tree = editor
        .runtime
        .eval_str(&source)
        .unwrap()
        .expect("widget expression should return a tree");
    editor.runtime.set_widget_tree(tree);
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    let _ = crate::frame::build_tiled_render_frame_borderless(&mut editor, 30, 8);
    editor.runtime.drain_rendered_layouts();

    for _ in 0..4 {
        assert!(
            editor.handle_tiled_touchpad_scroll(4.0, 4.0, 0, 0.0, -140.0),
            "tiled touchpad scroll should be handled by the scroll widget"
        );
    }
    assert!(
        editor.runtime.drain_rendered_layouts().is_empty(),
        "a routed scroll burst must not relayout once per event"
    );

    let _ = crate::frame::build_tiled_render_frame_borderless(&mut editor, 30, 8);
    assert_eq!(
        editor.runtime.drain_rendered_layouts().len(),
        1,
        "the coalesced burst should rematerialize the virtual stack exactly once"
    );
}

#[test]
fn touchpad_scroll_rematerializes_virtual_stack_on_next_frame() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    let children = (0..40)
        .map(|i| {
            format!(
                r#"(box :key "item-{i}" :width :fill :height 2
                     (label "item-{i}"))"#
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!(
        r#"
            (scroll :key "outer-scroll" :width :fill :height 8
              (virtual-v-stack
                :key "virtual-list"
                :width :fill
                :gap 0
                :padding 0
                :estimated-item-height 2
                :overscan 0
                {children}))
            "#
    );
    let tree = editor
        .runtime
        .eval_str(&source)
        .unwrap()
        .expect("widget expression should return a tree");
    assert!(
        !matches!(tree, Value::Nil),
        "widget expression should produce a non-nil virtual scroll tree"
    );
    editor.runtime.set_widget_tree(tree);
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    let initial_frame = crate::frame::build_render_frame(&mut editor, 30, 8);
    let initial_layout = initial_frame.widget_layout.expect("initial widget layout");
    let initial_rendered = crate::layout::format_layout_tree_lines(&initial_layout, 0);
    assert!(
        initial_rendered.iter().any(|line| line.contains("item-0")),
        "initial virtual stack should materialize top rows: {initial_rendered:?}"
    );
    assert!(
        !initial_rendered.iter().any(|line| line.contains("item-10")),
        "initial virtual stack should not materialize later rows: {initial_rendered:?}"
    );
    editor.runtime.drain_rendered_layouts();

    for _ in 0..3 {
        assert!(
            editor.handle_touchpad_scroll(1, 1, 4.0, 4.0, 0.0, -140.0),
            "touchpad scroll should be handled by the scroll widget"
        );
    }
    assert!(
        editor.runtime.drain_rendered_layouts().is_empty(),
        "scroll bursts should defer relayout until frame build"
    );

    let scrolled_frame = crate::frame::build_render_frame(&mut editor, 30, 8);
    let rendered_layouts = editor.runtime.drain_rendered_layouts();
    assert_eq!(
        rendered_layouts.len(),
        1,
        "coalesced scroll burst should produce one relayout on the next frame"
    );
    let scrolled_layout = scrolled_frame
        .widget_layout
        .expect("scrolled widget layout");
    let scrolled_rendered = crate::layout::format_layout_tree_lines(&scrolled_layout, 0);
    assert!(
        scrolled_rendered
            .iter()
            .any(|line| line.contains("item-10")),
        "scroll relayout should rematerialize the visible virtual rows: {scrolled_rendered:?}"
    );
    assert!(
        !scrolled_rendered.iter().any(|line| line.contains("item-0")),
        "old top rows should no longer be materialized after scroll: {scrolled_rendered:?}"
    );
}

#[test]
fn timeline_drag_item_edge_emits_resize_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 16, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 18, 2),
        1,
        1,
        30,
        8,
    );

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("resize-item-absolute".to_string())
    );
    assert_eq!(
        super::get_map_field_keyword(&action, "edge"),
        Some("end".to_string())
    );
    assert_eq!(super::get_map_field_number(&action, "id"), Some(10.0));
}

#[test]
fn timeline_draw_tool_emits_create_item() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :tool :draw
                    :lanes (list (dict :id 0 :label "L0"))
                    :items ()
                    :view-start 0
                    :view-duration 16
                    :snap 1
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 6, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 12, 2),
        1,
        1,
        30,
        8,
    );

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("create-item".to_string())
    );
    assert!(
        super::get_map_field_number(&action, "end").unwrap_or(0.0)
            > super::get_map_field_number(&action, "start").unwrap_or(0.0)
    );
}

#[test]
fn timeline_draw_tool_mouse_up_emits_finish_create_item() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :tool :draw
                    :lanes (list (dict :id 0 :label "L0"))
                    :items ()
                    :view-start 0
                    :view-duration 16
                    :snap 1
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 6, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 12, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 12, 2),
        1,
        1,
        30,
        8,
    );

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("finish-create-item".to_string())
    );
}

#[test]
fn timeline_scroll_content_vertical_wheel_emits_lane_scroll_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :lane-height 1
                    :lanes (list
                      (dict :id 0 :label "L0") (dict :id 1 :label "L1")
                      (dict :id 2 :label "L2") (dict :id 3 :label "L3")
                      (dict :id 4 :label "L4") (dict :id 5 :label "L5")
                      (dict :id 6 :label "L6") (dict :id 7 :label "L7")
                      (dict :id 8 :label "L8") (dict :id 9 :label "L9")
                      (dict :id 10 :label "L10") (dict :id 11 :label "L11")
                      (dict :id 12 :label "L12") (dict :id 13 :label "L13")
                      (dict :id 14 :label "L14") (dict :id 15 :label "L15"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollDown, 10, 2), 1, 1, 30, 8);

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("scroll-view".to_string())
    );
    assert_eq!(
        super::get_map_field_number(&action, "delta-time"),
        Some(0.0)
    );
    assert!(super::get_map_field_number(&action, "delta-lanes").unwrap_or(0.0) > 0.0);
}

#[test]
fn timeline_scroll_header_vertical_wheel_emits_zoom_view_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollUp, 10, 1), 1, 1, 30, 8);

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("zoom-view".to_string())
    );
    assert!(super::get_map_field_number(&action, "factor").unwrap_or(0.0) > 1.0);
}

#[test]
fn timeline_touchpad_magnify_emits_zoom_view_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_touchpad_magnify(1, 1, 10.5, 3.0, 0.2);

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("zoom-view".to_string())
    );
    assert!(super::get_map_field_number(&action, "factor").unwrap_or(0.0) > 1.0);
}

#[test]
fn widget_touchpad_magnify_internal_state_marks_redraw() {
    let path = std::env::temp_dir().join(format!(
        "eseqlisp-patcher-magnify-redraw-{}.lisp",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::write(&path, "(+ 1 2)\n").unwrap();

    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(40, 12);
    editor
        .runtime
        .eval_str(&format!(
            r#"
                (effect
                  (patcher
                    :height 10
                    :path "{}"))
                "#,
            path.display()
        ))
        .unwrap();
    editor.set_layout_viewport(40, 12);
    editor.clear_needs_redraw();

    editor.handle_touchpad_magnify(1, 1, 10.0, 4.0, 0.2);

    assert!(editor.needs_redraw());
}

#[test]
fn timeline_scroll_content_horizontal_wheel_emits_time_scroll_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8))
                    :view-start 0
                    :view-duration 16
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollRight, 10, 2), 1, 1, 30, 8);

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("scroll-view".to_string())
    );
    assert_eq!(
        super::get_map_field_number(&action, "delta-lanes"),
        Some(0.0)
    );
    assert!(super::get_map_field_number(&action, "delta-time").unwrap_or(0.0) > 0.0);
}

#[test]
fn text_buffer_horizontal_scroll_ignores_stale_widget_layout_width() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "short line");

    editor
        .runtime
        .eval_str(
            r#"
                (effect
                  (h-stack
                    (label "left")
                    (box :width 120 (label ""))))
                "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    editor.active_buffer_mut().widget_tree = None;

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollRight, 10, 2), 1, 1, 30, 8);

    assert_eq!(editor.widget_scroll_left(), 0.0);
}

#[test]
fn text_only_horizontal_scroll_requires_current_line_overflow() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "short\n01234567890123456789");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.active_buffer_mut().cursor = (0, 0);

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollRight, 10, 2), 1, 1, 10, 8);
    assert_eq!(editor.widget_scroll_left(), 0.0);

    editor.active_buffer_mut().cursor = (1, 0);
    editor.handle_mouse(mouse_event(MouseEventKind::ScrollRight, 10, 2), 1, 1, 10, 8);

    assert_eq!(editor.widget_scroll_left(), 3.0);
}

#[test]
fn text_only_horizontal_scroll_resets_when_cursor_moves_to_fitting_line() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "short\n01234567890123456789");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.active_buffer_mut().cursor = (1, 12);

    editor.handle_mouse(mouse_event(MouseEventKind::ScrollRight, 10, 2), 1, 1, 10, 8);
    assert_eq!(editor.widget_scroll_left(), 3.0);

    editor.active_buffer_mut().cursor = (0, 0);
    let frame = crate::frame::build_render_frame(&mut editor, 10, 8);

    assert_eq!(editor.widget_scroll_left(), 0.0);
    assert_eq!(frame.widget_scroll_left, 0.0);
}

#[test]
fn text_only_mouse_click_uses_horizontal_scroll_offset() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "01234567890123456789");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.set_layout_viewport(10, 8);
    editor.active_leaf_mut().widget_scroll_left = 6.0;

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 4, 1),
        1,
        1,
        10,
        8,
    );

    assert_eq!(editor.active_buffer().cursor, (0, 9));
}

#[test]
fn text_only_mouse_drag_selection_uses_horizontal_scroll_offset() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "01234567890123456789");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.set_layout_viewport(10, 8);
    editor.active_leaf_mut().widget_scroll_left = 6.0;

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 3, 1),
        1,
        1,
        10,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 6, 1),
        1,
        1,
        10,
        8,
    );
    editor.handle_mouse(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 6, 1),
        1,
        1,
        10,
        8,
    );

    assert_eq!(editor.active_buffer().cursor, (0, 11));
    assert_eq!(editor.active_region_range(), Some(((0, 8), (0, 11))));
}

#[test]
fn text_only_right_arrow_keeps_cursor_visible_horizontally() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "01234567890123456789");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.set_layout_viewport(10, 8);
    editor.active_buffer_mut().cursor = (0, 9);
    editor.active_leaf_mut().widget_scroll_left = 0.0;

    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().cursor, (0, 10));
    assert_eq!(editor.widget_scroll_left(), 4.0);
}

#[test]
fn text_horizontal_scroll_stays_fixed_until_cursor_reaches_left_margin() {
    for view_mode in [super::ViewMode::TextOnly, super::ViewMode::Both] {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor.open_scratch_buffer("*test*", "01234567890123456789");
        editor.active_buffer_mut().view_mode = view_mode;
        editor.set_layout_viewport(10, 8);
        editor.active_buffer_mut().cursor = (0, 9);
        editor.active_leaf_mut().widget_scroll_left = 4.0;

        let frame = crate::frame::build_render_frame(&mut editor, 10, 8);
        assert_eq!(frame.widget_scroll_left, 4.0);

        for expected_col in [8, 7] {
            editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
            let frame = crate::frame::build_render_frame(&mut editor, 10, 8);
            assert_eq!(editor.active_buffer().cursor, (0, expected_col));
            assert_eq!(frame.widget_scroll_left, 4.0);
        }

        editor.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        let frame = crate::frame::build_render_frame(&mut editor, 10, 8);
        assert_eq!(editor.active_buffer().cursor, (0, 6));
        assert_eq!(frame.widget_scroll_left, 3.0);
    }
}

#[test]
fn text_buffer_mouse_click_uses_horizontal_scroll_offset() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "01234567890123456789");
    editor.set_layout_viewport(10, 8);
    editor.active_leaf_mut().widget_scroll_left = 6.0;

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 4, 1),
        1,
        1,
        10,
        8,
    );

    assert_eq!(editor.active_buffer().cursor, (0, 9));
}

#[test]
fn text_buffer_right_arrow_keeps_cursor_visible_horizontally() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*test*", "01234567890123456789");
    editor.set_layout_viewport(10, 8);
    editor.active_buffer_mut().cursor = (0, 9);
    editor.active_leaf_mut().widget_scroll_left = 0.0;

    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));

    assert_eq!(editor.active_buffer().cursor, (0, 10));
    assert_eq!(editor.widget_scroll_left(), 4.0);
}

#[test]
fn focused_timeline_right_arrow_emits_nudge_selection_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8 :selected true))
                    :view-start 0
                    :view-duration 16
                    :snap 1
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 11, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("nudge-selection".to_string())
    );
    assert_eq!(
        super::get_map_field_number(&action, "delta-time"),
        Some(1.0)
    );
}

#[test]
fn focused_timeline_delete_emits_delete_items_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8 :selected true))
                    :view-start 0
                    :view-duration 16
                    :snap 1
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 11, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("delete-items".to_string())
    );
    assert_eq!(super::get_first_list_number(&action, "ids"), Some(10.0));
}

/// A clicked clip is published on BOTH per-lane channels (a click selects and
/// binds the sound), so the widget must dedup them: two copies of the id here
/// meant Backspace emitted two :delete-items for one clip — the first delete
/// succeeded and the second errored on the already-gone id.
#[test]
fn focused_timeline_delete_dedups_selected_and_bound_channel_ids() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8))
                    :selected-id 10
                    :bound-id 10
                    :view-start 0
                    :view-duration 16
                    :snap 1
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 11, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("delete-items".to_string())
    );
    let Value::Map(map) = &action else {
        panic!("delete action is a map");
    };
    let ids = map.get("ids").expect("action carries :ids");
    let Value::List(ids) = &*ids.borrow() else {
        panic!(":ids is a list");
    };
    assert_eq!(
        ids.len(),
        1,
        "the selected+bound clip is named exactly once"
    );
    assert!(
        matches!(&*ids[0].borrow(), Value::Number(n) if *n == 10.0),
        "the one id is the clip's"
    );
}

#[test]
fn focused_timeline_cmd_a_emits_select_all_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list
                      (dict :id 10 :lane 0 :start 4 :end 8)
                      (dict :id 11 :lane 0 :start 9 :end 12))
                    :view-start 0
                    :view-duration 16
                    :snap 1
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 11, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::SUPER));

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("select".to_string())
    );
    let Value::Map(map) = action else {
        panic!("expected action map");
    };
    let ids = map.get("ids").expect("ids");
    let Value::List(ids) = &*ids.borrow() else {
        panic!("expected ids list");
    };
    assert_eq!(ids.len(), 2);
}

#[test]
fn focused_timeline_escape_emits_clear_selection_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8 :selected true))
                    :view-start 0
                    :view-duration 16
                    :snap 1
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 11, 2),
        1,
        1,
        30,
        8,
    );
    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("clear-selection".to_string())
    );
}

#[test]
fn focused_timeline_d_shortcut_emits_set_tool_action() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(30, 8);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (effect
                  (timeline
                    :height 8
                    :focusable true
                    :tool :pointer
                    :lanes (list (dict :id 0 :label "L0"))
                    :items (list (dict :id 10 :lane 0 :start 4 :end 8 :selected true))
                    :view-start 0
                    :view-duration 16
                    :snap 1
                    :on-action |e| (set! last-action e)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(30, 8);

    editor.handle_mouse(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 11, 2),
        1,
        1,
        30,
        8,
    );
    editor.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("set-tool".to_string())
    );
    assert_eq!(
        super::get_map_field_keyword(&action, "tool"),
        Some("draw".to_string())
    );
}

// ── defmacro tests ────────────────────────────────────────────────────

fn eval_number(runtime: &mut Runtime, src: &str) -> f64 {
    match runtime.eval_str(src).unwrap().unwrap() {
        Value::Number(n) => n,
        other => panic!("expected Number, got {:?}", other),
    }
}

#[test]
fn macro_basic_expansion() {
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro double (x) `(+ ,x ,x))").unwrap();
    assert_eq!(eval_number(&mut rt, "(double 5)"), 10.0);
}

#[test]
fn macro_nested_arg_expression() {
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro double (x) `(+ ,x ,x))").unwrap();
    assert_eq!(eval_number(&mut rt, "(double (+ 1 2))"), 6.0);
}

#[test]
fn macro_multiple_params() {
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro add3 (a b c) `(+ ,a ,b ,c))")
        .unwrap();
    assert_eq!(eval_number(&mut rt, "(add3 1 2 3)"), 6.0);
}

#[test]
fn macro_expanding_to_let() {
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro with-ten (body) `(let ((x 10)) ,body))")
        .unwrap();
    assert_eq!(eval_number(&mut rt, "(with-ten (+ x 1))"), 11.0);
}

#[test]
fn macro_using_macro() {
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro square (x) `(* ,x ,x))").unwrap();
    rt.eval_str("(defmacro sum-of-squares (a b) `(+ (square ,a) (square ,b)))")
        .unwrap();
    assert_eq!(eval_number(&mut rt, "(sum-of-squares 3 4)"), 25.0);
}

#[test]
fn macro_persistence_across_eval() {
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro inc (x) `(+ ,x 1))").unwrap();
    // Macro defined in previous eval_str should be available
    assert_eq!(eval_number(&mut rt, "(inc 41)"), 42.0);
}

#[test]
fn macro_with_literal_symbols() {
    // Symbols in quasiquote that aren't params stay literal
    let mut rt = Runtime::new();
    rt.eval_str("(def y 100)").unwrap();
    rt.eval_str("(defmacro use-y () `y)").unwrap();
    assert_eq!(eval_number(&mut rt, "(use-y)"), 100.0);
}

#[test]
fn defmacro_returns_nil() {
    let mut rt = Runtime::new();
    let result = rt
        .eval_str("(defmacro foo (x) `(+ ,x 1))")
        .unwrap()
        .unwrap();
    assert!(matches!(result, Value::Nil));
}

#[test]
fn macro_in_let_context() {
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro double (x) `(+ ,x ,x))").unwrap();
    assert_eq!(eval_number(&mut rt, "(let ((a 7)) (double a))"), 14.0);
}

#[test]
fn macro_in_lambda_context() {
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro double (x) `(+ ,x ,x))").unwrap();
    assert_eq!(eval_number(&mut rt, "((lambda (n) (double n)) 8)"), 16.0);
}

#[test]
fn macro_recursive_expansion() {
    // Macro A expands to a call of macro B
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro inc (x) `(+ ,x 1))").unwrap();
    rt.eval_str("(defmacro inc2 (x) `(inc (inc ,x)))").unwrap();
    assert_eq!(eval_number(&mut rt, "(inc2 10)"), 12.0);
}

#[test]
fn macro_with_keyword_args() {
    let mut rt = Runtime::new();
    rt.eval_str("(defmacro make-dict (k v) `(dict ,k ,v))")
        .unwrap();
    let result = rt
        .eval_str("(get (make-dict :name 42) :name)")
        .unwrap()
        .unwrap();
    assert!(matches!(result, Value::Number(n) if n == 42.0));
}

// ── Math native tests ─────────────────────────────────────────────────

#[test]
fn sin_cos_basic() {
    let mut rt = Runtime::new();
    assert!((eval_number(&mut rt, "(sin 0)")).abs() < 1e-10);
    assert!((eval_number(&mut rt, "(sin 1.5707963267948966)") - 1.0).abs() < 1e-10);
    assert!((eval_number(&mut rt, "(cos 0)") - 1.0).abs() < 1e-10);
    assert!((eval_number(&mut rt, "(cos 3.141592653589793)") + 1.0).abs() < 1e-10);
}

#[test]
fn sqrt_basic() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(sqrt 4)"), 2.0);
    assert_eq!(eval_number(&mut rt, "(sqrt 0)"), 0.0);
    assert_eq!(eval_number(&mut rt, "(sqrt 1)"), 1.0);
}

#[test]
fn abs_basic() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(abs -5)"), 5.0);
    assert_eq!(eval_number(&mut rt, "(abs 3)"), 3.0);
    assert_eq!(eval_number(&mut rt, "(abs 0)"), 0.0);
}

#[test]
fn floor_ceil_round() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(floor 2.7)"), 2.0);
    assert_eq!(eval_number(&mut rt, "(ceil 2.3)"), 3.0);
    assert_eq!(eval_number(&mut rt, "(round 2.5)"), 3.0);
}

#[test]
fn fract_basic() {
    let mut rt = Runtime::new();
    assert!((eval_number(&mut rt, "(fract 3.7)") - 0.7).abs() < 1e-10);
}

#[test]
fn pow_basic() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(pow 2 3)"), 8.0);
    assert_eq!(eval_number(&mut rt, "(pow 4 0.5)"), 2.0);
}

#[test]
fn atan2_basic() {
    let mut rt = Runtime::new();
    assert!((eval_number(&mut rt, "(atan2 1 0)") - std::f64::consts::FRAC_PI_2).abs() < 1e-10);
    assert!((eval_number(&mut rt, "(atan2 0 1)")).abs() < 1e-10);
}

#[test]
fn mod_basic() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(mod 7 3)"), 1.0);
    assert_eq!(eval_number(&mut rt, "(mod 5.5 2)"), 1.5);
}

#[test]
fn clamp_basic() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(clamp 5 0 1)"), 1.0);
    assert_eq!(eval_number(&mut rt, "(clamp -1 0 1)"), 0.0);
    assert_eq!(eval_number(&mut rt, "(clamp 0.5 0 1)"), 0.5);
    assert!(eval_number(&mut rt, "(clamp 0 5 4)").is_nan());
}

#[test]
fn mix_basic() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(mix 0 10 0.5)"), 5.0);
    assert_eq!(eval_number(&mut rt, "(mix 0 10 0)"), 0.0);
    assert_eq!(eval_number(&mut rt, "(mix 0 10 1)"), 10.0);
}

#[test]
fn smoothstep_basic() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(smoothstep 0 1 0)"), 0.0);
    assert_eq!(eval_number(&mut rt, "(smoothstep 0 1 1)"), 1.0);
    assert_eq!(eval_number(&mut rt, "(smoothstep 0 1 0.5)"), 0.5);
}

#[test]
fn vec2_length() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(length (vec2 3 4))"), 5.0);
    assert_eq!(eval_number(&mut rt, "(length (vec2 0 0))"), 0.0);
}

#[test]
fn vec2_dot() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(dot (vec2 1 0) (vec2 0 1))"), 0.0);
    assert_eq!(eval_number(&mut rt, "(dot (vec2 2 3) (vec2 4 5))"), 23.0);
}

#[test]
fn bitwise_and_or_xor_are_variadic_u32() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(bit-and 12 10)"), 8.0);
    assert_eq!(eval_number(&mut rt, "(bit-or 12 10)"), 14.0);
    assert_eq!(eval_number(&mut rt, "(bit-xor 12 10)"), 6.0);
    assert_eq!(eval_number(&mut rt, "(bit-and 15 7 5)"), 5.0);
    assert_eq!(eval_number(&mut rt, "(bit-or 1 2 4 8)"), 15.0);
    assert_eq!(eval_number(&mut rt, "(bit-xor 1 3 7)"), 5.0);
    assert_eq!(eval_number(&mut rt, "(bit-and 0xACE1 0xFF)"), 225.0);
    // Fewer than two arguments, non-numbers and non-finite values are NaN.
    assert!(eval_number(&mut rt, "(bit-and 5)").is_nan());
    assert!(eval_number(&mut rt, "(bit-or)").is_nan());
    assert!(eval_number(&mut rt, "(bit-xor 1 \"a\")").is_nan());
    assert!(eval_number(&mut rt, "(bit-and 1 (/ 1 0))").is_nan());
}

#[test]
fn bitwise_args_truncate_and_wrap_to_u32() {
    let mut rt = Runtime::new();
    // Non-integers truncate toward zero.
    assert_eq!(eval_number(&mut rt, "(bit-or 5.9 0)"), 5.0);
    assert_eq!(eval_number(&mut rt, "(bit-and -1.9 0xFF)"), 255.0);
    // Negative numbers wrap: -1 is 0xFFFFFFFF.
    assert_eq!(eval_number(&mut rt, "(bit-or -1 0)"), 4_294_967_295.0);
    // 2^32 wraps to 0, 2^32 + 3 to 3.
    assert_eq!(eval_number(&mut rt, "(bit-or 4294967296 0)"), 0.0);
    assert_eq!(eval_number(&mut rt, "(bit-or 4294967299 0)"), 3.0);
    assert_eq!(eval_number(&mut rt, "(bit-not 0)"), 4_294_967_295.0);
    assert_eq!(eval_number(&mut rt, "(bit-not 0xFFFFFFFF)"), 0.0);
    assert_eq!(eval_number(&mut rt, "(bit-not 0xF0F0F0F0)"), 252_645_135.0);
    assert!(eval_number(&mut rt, "(bit-not nil)").is_nan());
}

#[test]
fn bitwise_shifts_wrap_and_mask_amount() {
    let mut rt = Runtime::new();
    assert_eq!(eval_number(&mut rt, "(shl 1 4)"), 16.0);
    assert_eq!(eval_number(&mut rt, "(shr 256 4)"), 16.0);
    // Left shift drops bits past 32.
    assert_eq!(eval_number(&mut rt, "(shl 0x80000001 1)"), 2.0);
    assert_eq!(eval_number(&mut rt, "(shl 1 31)"), 2_147_483_648.0);
    // Right shift is logical (no sign extension).
    assert_eq!(eval_number(&mut rt, "(shr 0x80000000 31)"), 1.0);
    assert_eq!(eval_number(&mut rt, "(shr -1 28)"), 15.0);
    // Shift amount is masked to 0..31.
    assert_eq!(eval_number(&mut rt, "(shl 1 32)"), 1.0);
    assert_eq!(eval_number(&mut rt, "(shl 1 33)"), 2.0);
    assert_eq!(eval_number(&mut rt, "(shr 8 35)"), 1.0);
    assert_eq!(eval_number(&mut rt, "(shl 3 1.9)"), 6.0);
    assert!(eval_number(&mut rt, "(shl 1)").is_nan());
    // A negative shift amount wraps then masks: -1 -> 31.
    assert_eq!(eval_number(&mut rt, "(shl 1 -1)"), 2_147_483_648.0);
    assert_eq!(eval_number(&mut rt, "(shr 0x80000000 -1)"), 1.0);
    assert!(eval_number(&mut rt, "(shr 8 (/ 0 0))").is_nan());
}

#[test]
fn bitwise_extreme_inputs_stay_in_u32_range() {
    let mut rt = Runtime::new();
    // Huge finite values wrap exactly (1e300 is a multiple of 2^32).
    assert_eq!(eval_number(&mut rt, "(bit-or 1e300 0)"), 0.0);
    assert_eq!(eval_number(&mut rt, "(bit-or -1e300 0)"), 0.0);
    // 2^52 + 2^32 + 5 wraps to 5; -(2^32) wraps to 0.
    assert_eq!(eval_number(&mut rt, "(bit-or 4503603922337797 0)"), 5.0);
    assert_eq!(eval_number(&mut rt, "(bit-or -4294967296 0)"), 0.0);
    assert_eq!(eval_number(&mut rt, "(bit-or -0.5 0)"), 0.0);
    assert!(eval_number(&mut rt, "(bit-not (/ 0 0))").is_nan());
    assert!(eval_number(&mut rt, "(bit-not)").is_nan());
}

// ── SDF stdlib tests ──────────────────────────────────────────────────

#[test]
fn sdf_circle_at_origin() {
    let mut rt = Runtime::new();
    // Point at origin, circle radius 0.5: distance = -0.5 (inside)
    let d = eval_number(&mut rt, "(let ((x 0) (y 0)) (sdf/circle 0.5))");
    assert!((d - (-0.5)).abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_circle_on_boundary() {
    let mut rt = Runtime::new();
    let d = eval_number(&mut rt, "(let ((x 1) (y 0)) (sdf/circle 1.0))");
    assert!(d.abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_circle_outside() {
    let mut rt = Runtime::new();
    let d = eval_number(&mut rt, "(let ((x 2) (y 0)) (sdf/circle 0.5))");
    assert!((d - 1.5).abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_rect_inside() {
    let mut rt = Runtime::new();
    // Point at origin, rect half-extents 2x1: distance = -1 (min of -2, -1)
    let d = eval_number(&mut rt, "(let ((x 0) (y 0)) (sdf/rect 2 1))");
    assert!((d - (-1.0)).abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_rect_on_edge() {
    let mut rt = Runtime::new();
    // Point on the right edge of a 2x1 rect
    let d = eval_number(&mut rt, "(let ((x 2) (y 0)) (sdf/rect 2 1))");
    assert!(d.abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_rect_corner() {
    let mut rt = Runtime::new();
    // Point at (3, 2) outside a 2x1 rect: corner distance = sqrt(1+1) = sqrt(2)
    let d = eval_number(&mut rt, "(let ((x 3) (y 2)) (sdf/rect 2 1))");
    assert!((d - 2.0_f64.sqrt()).abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_rounded_rect() {
    let mut rt = Runtime::new();
    // Rounded rect with r=0.1 should have distance reduced by r at origin
    let d_rect = eval_number(&mut rt, "(let ((x 0) (y 0)) (sdf/rect 2 1))");
    let d_rounded = eval_number(&mut rt, "(let ((x 0) (y 0)) (sdf/rounded-rect 2 1 0.1))");
    // rounded-rect at origin = rect(w-r, h-r) - r = rect(1.9, 0.9) - 0.1
    // rect(1.9, 0.9) at origin = min(-1.9, -0.9) = -0.9
    // so rounded = -0.9 - 0.1 = -1.0, same as rect(2,1)
    assert!(
        (d_rect - d_rounded).abs() < 1e-10,
        "rect={} rounded={}",
        d_rect,
        d_rounded
    );
}

#[test]
fn sdf_translate_circle() {
    let mut rt = Runtime::new();
    // Circle at (1,0), point at (1,0) → should be inside
    let d = eval_number(
        &mut rt,
        "(let ((x 1) (y 0)) (sdf/translate 1 0 (sdf/circle 0.5)))",
    );
    assert!((d - (-0.5)).abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_union() {
    let mut rt = Runtime::new();
    // Union = min of two distances
    let d = eval_number(
        &mut rt,
        "(let ((x 0) (y 0)) (sdf/union (sdf/circle 1) (sdf/circle 0.5)))",
    );
    assert!((d - (-1.0)).abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_subtract() {
    let mut rt = Runtime::new();
    // Subtract = max(d1, -d2)
    let d = eval_number(
        &mut rt,
        "(let ((x 0) (y 0)) (sdf/subtract (sdf/circle 1) (sdf/circle 0.5)))",
    );
    // d1 = -1, d2 = -0.5, result = max(-1, 0.5) = 0.5
    assert!((d - 0.5).abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_intersect() {
    let mut rt = Runtime::new();
    // Intersect = max(d1, d2)
    let d = eval_number(
        &mut rt,
        "(let ((x 0) (y 0)) (sdf/intersect (sdf/circle 1) (sdf/circle 0.5)))",
    );
    // max(-1, -0.5) = -0.5
    assert!((d - (-0.5)).abs() < 1e-10, "got {}", d);
}

#[test]
fn sdf_scale_circle() {
    let mut rt = Runtime::new();
    // Scale a unit circle by 2 → effective radius 2
    let d = eval_number(&mut rt, "(let ((x 0) (y 0)) (sdf/scale 2 (sdf/circle 1)))");
    assert!((d - (-2.0)).abs() < 1e-10, "got {}", d);
}

/// `sdf->metal` compiles for the platform's render backend: MSL where the
/// Metal backend runs, WGSL where the wgpu backend runs.
#[test]
fn sdf_to_metal_native() {
    let mut rt = Runtime::new();
    let result = rt
        .eval_str("(sdf->metal '(sdf/circle 0.5))")
        .unwrap()
        .unwrap();
    if let Value::String(shader) = result {
        #[cfg(target_os = "macos")]
        {
            assert!(shader.contains("fragment float4 widget_frag"));
            assert!(shader.contains("length(float2(x, y))"));
            assert!(shader.contains("discard_fragment"));
        }
        #[cfg(not(target_os = "macos"))]
        {
            assert!(shader.contains("fn widget_frag"), "shader: {shader}");
            assert!(shader.contains("length(vec2<f32>(x, y))"), "shader: {shader}");
            assert!(shader.contains("discard"), "shader: {shader}");
        }
    } else {
        panic!("expected String, got {:?}", result);
    }
}

#[test]
fn defwidget_registers_widget_for_later_forms_in_same_eval() {
    let mut rt = Runtime::new();
    let result = rt
        .eval_str(
            r#"
                (defwidget sdf-test
                  :width 3 :height 3
                  :shader (sdf/layer
                            (sdf/fill (sdf/circle 0.7) :accent)))
                (sdf-test)
                "#,
        )
        .unwrap()
        .unwrap();

    let Value::Map(widget) = result else {
        panic!("expected widget map");
    };
    let widget_type = widget
        .get("type")
        .map(|value| value.borrow().clone())
        .unwrap_or(Value::Nil);
    assert!(matches!(widget_type, Value::Keyword(name) if name == "sdf-test"));
}

#[test]
fn defwidget_uses_macros_defined_earlier_in_same_eval() {
    let mut rt = Runtime::new();
    let result = rt
        .eval_str(
            r#"
                (defmacro chasis (w h)
                  `(sdf/rect ,w ,h))
                (defwidget spore
                  :width 8 :height 8
                  :shader
                  (sdf/layer
                    (sdf/fill (chasis 0.5 0.3) :accent)))
                (spore)
                "#,
        )
        .unwrap()
        .unwrap();

    let Value::Map(widget) = result else {
        panic!("expected widget map");
    };
    let widget_type = widget
        .get("type")
        .map(|value| value.borrow().clone())
        .unwrap_or(Value::Nil);
    assert!(matches!(widget_type, Value::Keyword(name) if name == "spore"));
}

#[test]
fn defwidget_stores_paint_margin_without_changing_measure_size() {
    use crate::widget_render::sdf_widget::{sdf_widget_def, sdf_widget_measure};

    let mut rt = Runtime::new();
    rt.eval_str(
        r#"
            (defwidget sdf-shadowed
              :width 2 :height 2
              :paint-margin 1
              :shader (sdf/layer
                        (sdf/fill (sdf/circle 0.7)
                          (material
                            :color :accent
                            :shadow (shadow :color (rgba 0 0 0 0.2)
                                            :blur 0.18
                                            :offset (vec2 0 0.05))))))
            "#,
    )
    .unwrap();

    let def = sdf_widget_def("sdf-shadowed").expect("sdf widget def");
    assert_eq!(def.paint_margin, 1.0);
    assert_eq!(def.width, 2.0);
    assert_eq!(def.height, 2.0);

    let size = sdf_widget_measure(
        "sdf-shadowed",
        &Value::Nil,
        &[],
        crate::layout::Constraints {
            min_width: 0.0,
            max_width: 100.0,
            min_height: 0.0,
            max_height: 100.0,
            aspect: 1.0,
        },
        &crate::layout::MeasureCtx {
            cell_w: 1.0,
            cell_h: 1.0,
            text_measurer: None,
            inherited_font_size: 14.0,
        },
    )
    .expect("measure size");

    assert_eq!(size.width, 2.0);
    assert_eq!(size.height, 2.0);
}

#[test]
fn defwidget_derives_paint_margin_from_shadow_material() {
    use crate::widget_render::sdf_widget::sdf_widget_def;

    let mut rt = Runtime::new();
    rt.eval_str(
        r#"
            (defwidget sdf-auto-shadow
              :width 2 :height 2
              :shader (sdf/layer
                        (sdf/fill (sdf/circle 0.7)
                          (material
                            :color :accent
                            :shadow (shadow :color (rgba 0 0 0 0.2)
                                            :blur 0.8
                                            :offset (vec2 0 0.4))))))
            "#,
    )
    .unwrap();

    let def = sdf_widget_def("sdf-auto-shadow").expect("sdf widget def");
    assert!(def.paint_margin >= 1.0);
}

#[test]
fn sdf_rotate_90deg() {
    let mut rt = Runtime::new();
    // A 2x0.5 rect is wide and short. Point at (1.5, 0) is inside (dx=1.5-2=-0.5, dy=0-0.5=-0.5).
    // After 90° rotation, the rect becomes tall and narrow (0.5 wide, 2 tall).
    // Point (1.5, 0) should now be outside the rotated rect.
    let pi_2 = std::f64::consts::FRAC_PI_2;
    let d_no_rot = eval_number(&mut rt, "(let ((x 1.5) (y 0)) (sdf/rect 2 0.5))");
    assert!(
        d_no_rot < 0.0,
        "point should be inside un-rotated rect, got {}",
        d_no_rot
    );

    let d_rot = eval_number(
        &mut rt,
        &format!(
            "(let ((x 1.5) (y 0)) (sdf/rotate {} (sdf/rect 2 0.5)))",
            pi_2
        ),
    );
    assert!(
        d_rot > 0.0,
        "point should be outside 90°-rotated rect, got {}",
        d_rot
    );
}

#[test]
fn hslider_material_in_effect_simple() {
    // Simple test: material with just :color :accent inside effect
    let rt = Runtime::new();
    let mut editor = Editor::new(rt, EditorConfig::default());
    editor.set_layout_viewport(40, 20);
    let result = editor.runtime.eval_str(
        r#"
            (defstate test-vol 0.5)
            (effect
              (hslider :min 0 :max 1 :bind test-vol :width 20
                :material (material :color :accent)))
            "#,
    );
    assert!(result.is_ok(), "simple material failed: {:?}", result.err());
}

#[test]
fn hslider_material_with_y_no_effect() {
    // Material with `y` WITHOUT effect wrapper — does auto-quoting work?
    let mut rt = Runtime::new();
    let result = rt.eval_str(
        r#"(hslider :min 0 :max 1 :value 0.5
                :material (material :color (rgba y 0 0 1)))"#,
    );
    assert!(
        result.is_ok(),
        "material with y (no effect) failed: {:?}",
        result.err()
    );
}

#[test]
fn hslider_material_in_effect_with_y_variable() {
    // Material that references shader variable `y` inside effect
    let rt = Runtime::new();
    let mut editor = Editor::new(rt, EditorConfig::default());
    editor.set_layout_viewport(40, 20);
    let result = editor.runtime.eval_str(
        r#"
            (defstate test-vol 0.5)
            (effect
              (hslider :min 0 :max 1 :bind test-vol :width 20
                :material (material
                  :color (rgba y 0 0 1))))
            "#,
    );
    assert!(
        result.is_ok(),
        "material with y (in effect) failed: {:?}",
        result.err()
    );
}

#[test]
fn hslider_material_in_effect_with_lighting() {
    // Full material with lighting + vec3 inside effect
    let rt = Runtime::new();
    let mut editor = Editor::new(rt, EditorConfig::default());
    editor.set_layout_viewport(40, 20);
    let result = editor.runtime.eval_str(
        r#"
            (defstate test-vol 0.5)
            (effect
              (hslider :min 0 :max 1 :bind test-vol :width 20
                :material (material
                  :lighting (lighting :edge-min -0.35 :edge-max 0.5
                    :light (vec3 -0.5 -1.0 1.5) :shininess 32.0)
                  :color :accent)))
            "#,
    );
    assert!(
        result.is_ok(),
        "material with lighting failed: {:?}",
        result.err()
    );
}

#[test]
fn hslider_material_in_effect_with_aqua_macro() {
    let rt = Runtime::new();
    let mut editor = Editor::new(rt, EditorConfig::default());
    editor.set_layout_viewport(40, 20);
    let result = editor.runtime.eval_str(
        r#"
            (defmacro test-aqua (base1 base2)
              `(let ((__ny (+ y (* 0.3 (dot normal (vec3 0 1 0)))))
                    (__base (mix ,base1 ,base2 (smoothstep -0.5 0.5 __ny)))
                    (__rim (smoothstep -0.53 -0.033 d)))
                 (* __base (rgba __rim __rim __rim 1.0))))

            (defstate test-vol 0.5)
            (effect
              (hslider :min 0 :max 1 :bind test-vol :width 20
                :material (material
                  :lighting (lighting :edge-min -0.35 :edge-max 0.5
                    :light (vec3 -0.5 -1.0 1.5) :shininess 32.0)
                  :color (test-aqua (rgba 0.15 0.25 0.35 1.0) (rgba 0.20 0.50 0.92 1.0)))))
            "#,
    );
    assert!(
        result.is_ok(),
        "aqua macro material failed: {:?}",
        result.err()
    );
}

#[test]
fn hslider_material_with_lighting_and_vec3() {
    use crate::widget_render::sdf_widget::sdf_widget_def;

    let mut rt = Runtime::new();
    let result = rt
        .eval_str(
            r#"
                (hslider :min 0 :max 1 :value 0.5
                  :material (material
                    :lighting (lighting :edge-min -0.35 :edge-max 0.5
                      :light (vec3 -0.5 -1.0 1.5) :shininess 32.0)
                    :color :accent))
                "#,
        )
        .unwrap()
        .unwrap();

    if let Value::Map(map) = &result {
        let shader_type = map
            .get("__shader_type")
            .expect("hslider with :material+lighting should have __shader_type");
        if let Value::String(name) = &*shader_type.borrow() {
            assert!(
                sdf_widget_def(name).is_some(),
                "shader '{}' should be registered",
                name
            );
        } else {
            panic!("__shader_type should be a string");
        }
    } else {
        panic!("hslider should return a map");
    }
}

#[test]
fn hslider_material_with_macro_containing_vec3() {
    use crate::widget_render::sdf_widget::sdf_widget_def;

    let mut rt = Runtime::new();
    // Define the aqua-color macro (same as in the demo)
    rt.eval_str(
        r#"
            (defmacro aqua-color (base1 base2)
              `(let ((__ny (+ y (* 0.3 (dot normal (vec3 0 1 0)))))
                    (__base (mix ,base1 ,base2 (smoothstep -0.5 0.5 __ny)))
                    (__glass (smoothstep 0.1 -0.65 __ny))
                    (__edge-fade (smoothstep 0.0 -0.26 d))
                    (__hi (* __glass __edge-fade 0.655))
                    (__spec (* specular __edge-fade 0.3))
                    (__rim (smoothstep -0.53 -0.033 d)))
                 (+ (* __base (rgba __rim __rim __rim 1.0))
                    (rgba (+ __hi __spec) (+ __hi __spec) (+ __hi __spec) 0.0))))
            "#,
    )
    .unwrap();

    // Use the macro inside a :material expression
    let result = rt
        .eval_str(
            r#"
                (hslider :min 0 :max 1 :value 0.5
                  :material (material
                    :lighting (lighting :edge-min -0.35 :edge-max 0.5
                      :light (vec3 -0.5 -1.0 1.5) :shininess 32.0)
                    :color (aqua-color (rgba 0.15 0.25 0.35 1.0) (rgba 0.20 0.50 0.92 1.0))))
                "#,
        )
        .unwrap()
        .unwrap();

    if let Value::Map(map) = &result {
        let shader_type = map
            .get("__shader_type")
            .expect("hslider with aqua-color material should have __shader_type");
        if let Value::String(name) = &*shader_type.borrow() {
            assert!(
                sdf_widget_def(name).is_some(),
                "shader '{}' should be registered",
                name
            );
        } else {
            panic!("__shader_type should be a string");
        }
    } else {
        panic!("hslider should return a map");
    }
}

#[test]
fn hslider_material_compiles_and_sets_shader_type() {
    use crate::widget_render::sdf_widget::sdf_widget_def;

    let mut rt = Runtime::new();
    let result = rt
        .eval_str(
            r#"
                (hslider :min 0 :max 1 :value 0.5
                  :material (material :color :accent))
                "#,
        )
        .unwrap()
        .unwrap();

    // The widget should have __shader_type set
    if let Value::Map(map) = &result {
        let shader_type = map
            .get("__shader_type")
            .expect("hslider with :material should have __shader_type");
        if let Value::String(name) = &*shader_type.borrow() {
            // The compiled SDF widget should be registered
            assert!(
                sdf_widget_def(name).is_some(),
                "shader '{}' should be registered as SDF widget",
                name
            );
        } else {
            panic!("__shader_type should be a string");
        }
    } else {
        panic!("hslider should return a map");
    }
}

#[test]
fn vslider_material_shader_output_simple() {
    use crate::widget_render::sdf_widget::sdf_widget_def;

    let mut rt = Runtime::new();
    // Test with simple color to check fill geometry
    let result = rt
        .eval_str(
            r#"(vslider :min 0 :max 1 :value 0.5 :material (material :color (rgba y 0 0 1)))"#,
        )
        .unwrap()
        .unwrap();

    if let Value::Map(map) = &result {
        if let Some(st) = map.get("__shader_type") {
            if let Value::String(name) = &*st.borrow() {
                let def = sdf_widget_def(name).unwrap();
                assert!(
                    def.shader_source.contains("(0.32 * aspect)"),
                    "expected native vslider width term in shader source"
                );
                assert!(
                    def.shader_source.contains("(aspect * y)"),
                    "expected native vslider y remap in shader source"
                );
            }
        }
    }
}

#[test]
fn vslider_material_includes_origin_t_state() {
    use crate::widget_render::sdf_widget::sdf_widget_def;

    let mut rt = Runtime::new();
    let result = rt
        .eval_str(
            r#"
                (vslider :min 0 :max 100 :value 50 :origin 25
                  :material (material :color :accent))
                "#,
        )
        .unwrap()
        .unwrap();

    if let Value::Map(map) = &result {
        let shader_type = map
            .get("__shader_type")
            .expect("vslider with :material should have __shader_type");
        if let Value::String(name) = &*shader_type.borrow() {
            assert!(
                sdf_widget_def(name).is_some(),
                "shader '{}' should be registered",
                name
            );
        } else {
            panic!("__shader_type should be a string");
        }
        // origin_t prop should still be set (25/100 = 0.25)
        let origin_prop = map
            .get("shader-state-origin_t")
            .expect("vslider should have origin_t prop");
        if let Value::Number(n) = &*origin_prop.borrow() {
            assert!(
                (*n - 0.25).abs() < 0.001,
                "origin_t should be 0.25, got {}",
                n
            );
        }
    } else {
        panic!("vslider should return a map");
    }
}

#[test]
fn vslider_material_captures_explicit_props_as_uniforms() {
    use crate::widget_render::sdf_widget::sdf_widget_def;

    let mut rt = Runtime::new();
    let result = rt
        .eval_str(
            r#"
                (vslider :min 0 :max 1 :value 0.5
                  :track-r 0.8 :track-g 0.4 :track-b 0.2
                  :material (material :color (rgba track-r track-g track-b 1)))
                "#,
        )
        .unwrap()
        .unwrap();

    let Value::Map(map) = &result else {
        panic!("vslider should return a map");
    };
    let Value::String(shader_name) = &*map
        .get("__shader_type")
        .expect("vslider with :material should have __shader_type")
        .borrow()
    else {
        panic!("__shader_type should be a string");
    };
    let def = sdf_widget_def(shader_name).expect("shader should be registered");
    assert_eq!(
        def.state_uniforms,
        vec![
            "origin_t".to_string(),
            "track-r".to_string(),
            "track-g".to_string(),
            "track-b".to_string()
        ]
    );
    assert!(
        def.shader_source.contains("sdf_state_track_r"),
        "track-r should compile as a state uniform"
    );
    for (prop, expected) in [
        ("shader-state-track-r", 0.8),
        ("shader-state-track-g", 0.4),
        ("shader-state-track-b", 0.2),
    ] {
        let Value::Number(actual) = &*map.get(prop).expect(prop).borrow() else {
            panic!("{prop} should be a number");
        };
        assert!((actual - expected).abs() < 0.001);
    }
}

#[test]
fn slider_material_caches_identical_expressions() {
    let mut rt = Runtime::new();
    // Compile two sliders with the same material
    let r1 = rt
        .eval_str(r#"(hslider :material (material :color :accent))"#)
        .unwrap()
        .unwrap();
    let r2 = rt
        .eval_str(r#"(hslider :material (material :color :accent))"#)
        .unwrap()
        .unwrap();

    let name1 = if let Value::Map(m) = &r1 {
        if let Value::String(s) = &*m.get("__shader_type").unwrap().borrow() {
            s.clone()
        } else {
            panic!()
        }
    } else {
        panic!()
    };
    let name2 = if let Value::Map(m) = &r2 {
        if let Value::String(s) = &*m.get("__shader_type").unwrap().borrow() {
            s.clone()
        } else {
            panic!()
        }
    } else {
        panic!()
    };

    assert_eq!(
        name1, name2,
        "identical materials should produce the same shader name"
    );
}
#[test]
fn inline_slider_evaluates_to_plain_value_and_registers_in_editor_buffers() {
    let mut headless = Runtime::new();
    let value = headless
        .eval_str("(~slider 12 :min 0 :max 24)")
        .expect("headless inline form should evaluate")
        .expect("inline form should return its value");
    assert_eq!(value, Value::Number(12.0));
    assert!(headless.take_pending_inline_widgets().is_none());

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(def amount (~slider 12 :min 0 :max 24))");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    assert_eq!(editor.active_buffer().view_mode, super::ViewMode::Both);
    assert_eq!(editor.active_buffer().inline_code_widgets().len(), 1);
    let inline = &editor.active_buffer().inline_code_widgets()[0];
    let anchor = editor
        .active_buffer()
        .source_anchor(inline.anchor_id)
        .expect("inline widget source anchor");
    assert_eq!(
        &editor.active_buffer().text()[anchor.start_byte..anchor.end_byte],
        "(~slider 12 :min 0 :max 24)"
    );
}

#[test]
fn inline_widget_snapshot_sync_preserves_code_and_inline_layout() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let source = "(def amount (~slider 12 :min 0 :max 24))";
    editor.active_buffer_mut().set_text(source);
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    // A later editor refresh adopts the runtime's committed UI snapshot. Inline
    // roots must remain hybrid code+UI buffers rather than becoming UI-only.
    editor.refresh_runtime_side_effects();

    assert_eq!(editor.active_buffer().view_mode, super::ViewMode::Both);
    let frame = crate::frame::build_render_frame(&mut editor, 80, 8);
    let rendered_source = frame.lines[0]
        .iter()
        .map(|cell| cell.ch)
        .collect::<String>();
    let mut expected = source.to_string();
    expected.insert_str(source.find("12").unwrap(), "        ");
    assert_eq!(rendered_source.trim_end(), expected);
    assert!(frame.widget_layout.as_ref().is_some_and(|layout| {
        layout
            .children
            .iter()
            .any(|node| node.widget_type == "hslider")
    }));
}

#[test]
fn inline_slider_in_dormant_function_body_registers_during_compilation() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(def tune ()\n  (~slider 24 :min 0 :max 48))\n(def untouched 1)");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    assert_eq!(editor.active_buffer().inline_code_widgets().len(), 1);
    let inline = &editor.active_buffer().inline_code_widgets()[0];
    let anchor = editor
        .active_buffer()
        .source_anchor(inline.anchor_id)
        .expect("body inline widget source anchor");
    assert_eq!(
        &editor.active_buffer().text()[anchor.start_byte..anchor.end_byte],
        "(~slider 24 :min 0 :max 48)"
    );
}

#[test]
fn inline_slider_layout_stays_on_value_line_and_survives_edit_above() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(def header 1)\n(def amount (~slider 12 :min 0 :max 24))\n(def footer 2)");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    let frame = crate::frame::build_render_frame(&mut editor, 80, 10);
    let text_height_scale = frame.text_cell_height_scale;
    let layout = frame.widget_layout.expect("inline widget layout");
    let slider = layout
        .children
        .iter()
        .find(|node| node.widget_type == "hslider")
        .expect("inline hslider");
    assert_eq!(slider.rect.row, text_height_scale);

    editor.active_buffer_mut().cursor = (0, 0);
    editor.active_buffer_mut().insert_str(";; moved\n");
    let frame = crate::frame::build_render_frame(&mut editor, 80, 10);
    let layout = frame
        .widget_layout
        .expect("inline widget layout after edit");
    let slider = layout
        .children
        .iter()
        .find(|node| node.widget_type == "hslider")
        .expect("inline hslider after edit");
    assert_eq!(slider.rect.row, 2.0 * text_height_scale);
    assert!(!matches!(
        slider.props.get("muted"),
        Some(Value::Bool(true))
    ));
}

#[test]
fn nested_inline_knob_inserts_columns_before_its_value_without_reserving_rows() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(def nested\n  (list\n    (~knob 0.5 :min 0 :max 1)))\n(def after 2)");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    let map = editor.active_buffer().inline_display_row_map();
    assert_eq!(map.display_row_for_buffer_line(2), Some(2));
    assert_eq!(map.display_row_for_buffer_line(3), Some(3));

    let frame = crate::frame::build_render_frame(&mut editor, 80, 10);
    let text_width_scale = frame.text_cell_width_scale;
    let text_height_scale = frame.text_cell_height_scale;
    let layout = frame.widget_layout.expect("inline knob layout");
    let knob = layout
        .children
        .iter()
        .find(|node| node.widget_type == "inline-knob")
        .expect("inline knob");
    assert_eq!(knob.rect.row, 2.0 * text_height_scale);
    assert_eq!(knob.rect.height, text_height_scale);
    assert_eq!(knob.rect.width, 3.0 * text_width_scale);
    let value_col = editor.active_buffer().lines[2].find("0.5").unwrap();
    assert_eq!(knob.rect.col, value_col as f32 * text_width_scale);

    editor.set_text_zoom(1.5).unwrap();
    let zoomed = crate::frame::build_render_frame(&mut editor, 80, 10);
    let zoomed_layout = zoomed.widget_layout.expect("zoomed inline knob layout");
    let knob = zoomed_layout
        .children
        .iter()
        .find(|node| node.widget_type == "inline-knob")
        .expect("zoomed inline knob");
    assert_eq!(knob.rect.row, 3.0);
    assert_eq!(knob.rect.col, value_col as f32 * 1.5);
    assert_eq!(knob.rect.width, 4.5);
    assert_eq!(knob.rect.height, 1.5);
}

#[test]
fn inline_knob_uses_relative_drag_without_staling_its_owned_anchors() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(def before-a 1)\n(def before-b 2)\n(def amount (~knob 0.5 :min 0 :max 1))");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    let frame = crate::frame::build_render_frame(&mut editor, 80, 8);
    let knob = frame
        .widget_layout
        .expect("inline knob layout")
        .children
        .iter()
        .find(|node| node.widget_type == "inline-knob")
        .expect("inline knob")
        .clone();
    let col = knob.rect.col + knob.rect.width * 0.5;
    let start_row = knob.rect.row + knob.rect.height * 0.5;
    let end_row = 0.1;

    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            col as u16,
            start_row as u16,
        ),
        0,
        0,
        80,
        8,
        col,
        start_row,
    );
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            col as u16,
            end_row as u16,
        ),
        0,
        0,
        80,
        8,
        col,
        end_row,
    );

    assert!(
        !editor.active_buffer().text().contains("(~knob 0.5"),
        "relative drag should rewrite the inline knob literal"
    );
    let dragged = crate::frame::build_render_frame(&mut editor, 80, 8);
    let dragged_layout = dragged.widget_layout.expect("dragged inline knob layout");
    let dragged_knob = dragged_layout
        .children
        .iter()
        .find(|node| node.widget_type == "inline-knob")
        .expect("dragged inline knob");
    assert!(
        !matches!(dragged_knob.props.get("muted"), Some(Value::Bool(true))),
        "an inline widget must not become stale during its own writeback"
    );
}

#[test]
fn inline_toggle_reserves_five_zoom_scaled_text_cells() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let source = "(def enabled (~toggle 1))";
    editor.active_buffer_mut().set_text(source);
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    let frame = crate::frame::build_render_frame(&mut editor, 80, 8);
    let text_width_scale = frame.text_cell_width_scale;
    let text_height_scale = frame.text_cell_height_scale;
    let layout = frame.widget_layout.expect("inline toggle layout");
    let toggle = layout
        .children
        .iter()
        .find(|node| node.widget_type == "toggle")
        .expect("inline toggle");
    let value_col = source.find('1').expect("toggle value");
    assert_eq!(toggle.rect.col, value_col as f32 * text_width_scale);
    assert_eq!(toggle.rect.width, 5.0 * text_width_scale);
    assert_eq!(toggle.rect.height, text_height_scale);
}

#[test]
fn inline_slider_shifts_cursor_and_mouse_columns_around_inserted_widget() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let source = "(def amount (~slider 12 :min 0 :max 24))";
    editor.active_buffer_mut().set_text(source);
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);
    let value_col = source.find("12").unwrap();

    editor.active_buffer_mut().cursor = (0, value_col);
    let frame = crate::frame::build_render_frame(&mut editor, 80, 8);
    assert_eq!(frame.cursor, Some((0, value_col + 8)));
    let clicked_display_col = (value_col + 8) as f32 * frame.text_cell_width_scale;

    editor.active_buffer_mut().cursor = (0, 0);
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            clicked_display_col.floor() as u16,
            0,
        ),
        0,
        0,
        80,
        8,
        clicked_display_col + 0.1,
        0.1,
    );
    assert_eq!(editor.active_buffer().cursor, (0, value_col));

    editor.active_leaf_mut().widget_scroll_left = 4.0;
    assert_eq!(
        editor.widget_layout_scroll_left(),
        4.0 * frame.text_cell_width_scale
    );
}

#[test]
fn inline_scope_reserves_display_rows_and_keeps_following_source_line_identity() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(def before 1)\n(~scope :track 0 :height 3)\n(def after 2)");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    let map = editor.active_buffer().inline_display_row_map();
    assert_eq!(map.display_row_for_buffer_line(0), Some(0));
    assert_eq!(map.display_row_for_buffer_line(1), Some(1));
    assert_eq!(map.display_row_for_buffer_line(2), Some(5));

    let frame = crate::frame::build_render_frame(&mut editor, 80, 8);
    assert_eq!(frame.lines.len(), 6);
    assert!(frame.lines[2].is_empty());
    assert!(frame.lines[3].is_empty());
    assert!(frame.lines[4].is_empty());
    let text_height_scale = frame.text_cell_height_scale;
    let layout = frame.widget_layout.expect("scope layout");
    let scope = layout
        .children
        .iter()
        .find(|node| node.widget_type == "scope")
        .expect("inline scope node");
    assert_eq!(scope.rect.row, 2.0 * text_height_scale);
    assert_eq!(scope.rect.height, 3.0 * text_height_scale);
    assert!(scope.rect.width > 0.0);
}

#[test]
fn inline_slider_and_knob_in_quoted_pattern_default_to_normalized_range() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.active_buffer_mut().set_text(
        "(defmacro pat (&rest body) `(list '(,@body)))\n\
         (def pattern (pat (dotdecay (~slider 0.85))\n\
                           (basevel (~knob 0.5))))",
    );
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    let widgets = editor.active_buffer().inline_code_widgets();
    assert_eq!(widgets.len(), 2);
    for widget in widgets {
        let Value::Map(map) = &widget.widget else {
            panic!("inline range control should be a widget map");
        };
        assert!(matches!(&*map["min"].borrow(), Value::Number(0.0)));
        assert!(matches!(&*map["max"].borrow(), Value::Number(1.0)));
    }
}

#[test]
fn inline_slider_infers_range_from_enclosing_keyword_call_metadata() {
    let mut runtime = Runtime::new();
    runtime.register_native("synth", |_args, _ctx| Ok(Value::Nil));
    runtime.set_inline_widget_metadata_resolver(std::rc::Rc::new(|callee, inlet| {
        (callee == "synth" && inlet == "cutoff").then_some(crate::vm::InlineWidgetMetadata {
            min: Some(20.0),
            max: Some(20_000.0),
            step: Some(1.0),
        })
    }));
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(synth :cutoff (~slider 440))");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);

    let widget = &editor.active_buffer().inline_code_widgets()[0].widget;
    let Value::Map(map) = widget else {
        panic!("inline slider should be a widget map");
    };
    assert!(matches!(&*map["min"].borrow(), Value::Number(20.0)));
    assert!(matches!(&*map["max"].borrow(), Value::Number(20_000.0)));
    assert!(matches!(&*map["step"].borrow(), Value::Number(1.0)));
}

#[test]
fn inline_slider_drag_writes_literal_and_re_evaluates_once_on_release() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(def amount (~slider 12 :min 0 :max 24))");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);
    editor.active_buffer_mut().cursor = (0, editor.active_buffer().lines[0].chars().count());

    let frame = crate::frame::build_render_frame(&mut editor, 80, 8);
    let layout = frame.widget_layout.expect("inline slider layout");
    let slider = layout
        .children
        .iter()
        .find(|node| node.widget_type == "hslider")
        .expect("inline slider")
        .clone();
    let start_col = slider.rect.col + slider.rect.width * 0.5;
    let end_col = slider.rect.col + slider.rect.width - 0.1;
    let row = slider.rect.row + 0.5;
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            start_col as u16,
            row as u16,
        ),
        0,
        0,
        80,
        8,
        start_col,
        row,
    );
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            end_col as u16,
            row as u16,
        ),
        0,
        0,
        80,
        8,
        end_col,
        row,
    );
    assert!(
        !editor.active_buffer().text().contains("(~slider 12"),
        "drag should rewrite the literal: {}",
        editor.active_buffer().text()
    );
    editor.handle_mouse_precise(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            end_col as u16,
            row as u16,
        ),
        0,
        0,
        80,
        8,
        end_col,
        row,
    );

    assert!(!editor.active_buffer().text().contains("(~slider 12"));
    assert_eq!(editor.active_buffer().inline_code_widgets().len(), 1);
    assert_eq!(editor.undo_stack.len(), 1);
}

#[test]
fn tiled_inline_slider_drag_reapplies_anchor_after_pointer_viewport_relayout() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(def amount (~slider 12 :min 0 :max 24))");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);
    editor.active_buffer_mut().cursor = (0, editor.active_buffer().lines[0].chars().count());

    let tile_id = editor.active_tile;
    if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
        leaf.show_border = false;
    }
    let tile_rect = crate::layout::Rect {
        col: 7.25,
        row: 3.5,
        width: 80.0,
        height: 9.0,
    };
    editor.cached_tile_rects = vec![(tile_id, tile_rect)];
    editor.set_layout_viewport_exact(80.0, 8.0);
    let frame = crate::frame::build_render_frame(&mut editor, 80, 8);
    let slider = frame
        .widget_layout
        .expect("inline slider layout")
        .children
        .iter()
        .find(|node| node.widget_type == "hslider")
        .expect("inline slider")
        .clone();

    // Reproduce the tiled event router's viewport transition. A raw runtime
    // relayout puts the v-stack child back at its natural left edge; the
    // Editor must restore source-anchor placement before hit-testing.
    editor.runtime.set_layout_viewport_exact(12.0, 4.0);
    let start = (
        tile_rect.col + slider.rect.col + slider.rect.width * 0.25,
        tile_rect.row + slider.rect.row + slider.rect.height * 0.5,
    );
    let end = (
        tile_rect.col + slider.rect.col + slider.rect.width * 0.75,
        start.1,
    );

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            start.0.floor() as u16,
            start.1.floor() as u16,
        ),
        start.0,
        start.1,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Drag(MouseButton::Left),
            end.0.floor() as u16,
            end.1.floor() as u16,
        ),
        end.0,
        end.1,
        0,
    );
    assert!(
        !editor.active_buffer().text().contains("(~slider 12"),
        "drag at the rendered inline position must rewrite the literal"
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Up(MouseButton::Left),
            end.0.floor() as u16,
            end.1.floor() as u16,
        ),
        end.0,
        end.1,
        0,
    );
}

#[test]
fn inline_widget_dims_in_place_when_its_source_form_is_edited() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .active_buffer_mut()
        .set_text("(def amount (~slider 12 :min 0 :max 24))");
    editor.sync_runtime_context();
    let buffer_id = editor.active_buffer().id;
    editor.evaluate_buffer_transactional(buffer_id);
    let literal = editor.active_buffer().text().find("12").unwrap();
    editor
        .active_buffer_mut()
        .apply_text_edit(crate::buffer::TextEdit::new(literal, literal + 2, "oops"))
        .unwrap();

    let frame = crate::frame::build_render_frame(&mut editor, 80, 8);
    let layout = frame.widget_layout.expect("stale inline layout");
    let slider = layout
        .children
        .iter()
        .find(|node| node.widget_type == "hslider")
        .expect("stale slider remains visible");
    assert!(matches!(slider.props.get("muted"), Some(Value::Bool(true))));
}

// ── Modal input + focus (modal spec phase 3) ────────────────────────────────

/// Clears the thread-local overlay stack when the test ends, pass or fail, so
/// a mid-test assertion failure cannot leak overlay state into whichever test
/// runs next on the same thread.
struct OverlayClearGuard;

impl Drop for OverlayClearGuard {
    fn drop(&mut self) {
        crate::widget_render::clear_overlay();
    }
}

fn find_widget_of_type<'a>(
    node: &'a crate::layout::LayoutNode,
    widget_type: &str,
) -> Option<&'a crate::layout::LayoutNode> {
    if node.widget_type == widget_type {
        return Some(node);
    }
    node.children
        .iter()
        .find_map(|child| find_widget_of_type(child, widget_type))
}

/// Render the active tile's layout once so open overlays (modal panel,
/// dropdown menus) register their entries on the overlay stack, exactly as a
/// live frame draw would.
fn register_active_layout_overlays(editor: &mut Editor) {
    let layout = editor
        .runtime
        .current_layout
        .clone()
        .expect("active widget layout");
    // Mirror the backend: overlay rects are emitted in post-scroll tile-local
    // space, so the tile's live scroll has to reach the collector.
    let scroll_left = editor.widget_layout_scroll_left();
    let scroll_top = editor.total_scroll_top();
    let _ = crate::widget_render::collect_gpu_primitives(
        &layout,
        crate::widget_render::WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 600.0,
            vp_h: 400.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 20.0,
            scroll_top,
            scroll_left,
            inherited_hover: false,
        },
        scroll_top,
        20,
    );
}

fn modal_two_tile_editor(panel_body: &str) -> Editor {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(&format!(
            r#"
            (def modal-open (state true))
            (def modal-clicked (state false))
            (def underlay-clicked (state false))
            (effect-buffer "*panel*" {panel_body})
            (effect-buffer "*sequencer*"
              (button "underlay"
                :width 60
                :height 18
                :on-click (lambda (event) (set! underlay-clicked true))))
            (set-layout
              (list :rows :gap 0
                0.1 (list :buf "*panel*" :hide-status true)
                0.9 (list :buf "*sequencer*" :hide-status true)))
            "#
        ))
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 20);
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);

    // Activate the panel tile (top, 2 rows) with a click on its content, then
    // rebuild the frame so the runtime layout is the panel's, laid out against
    // the whole-window frame viewport.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 0),
        1.0,
        0.5,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 0),
        1.0,
        0.5,
        0,
    );
    let panel_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*panel*")
        .unwrap();
    let panel_tile = editor
        .tile_root
        .find_leaf_by_buffer_idx(panel_idx)
        .unwrap()
        .id;
    assert_eq!(editor.active_tile, panel_tile, "panel tile must be active");
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    editor
}

const MODAL_PANEL_BODY: &str = r#"
    (modal :is-open modal-open
           :on-close (lambda () (set! modal-open false))
      (v-stack
        (button "inside"
          :focusable true
          :on-click (lambda (event) (set! modal-clicked true)))))
"#;

fn eval_bool(editor: &mut Editor, expr: &str) -> bool {
    match editor.runtime_mut().eval_str(expr).unwrap().unwrap() {
        Value::Bool(value) => value,
        other => panic!("{expr} => {other:?}"),
    }
}

#[test]
fn modal_click_inside_hits_a_modal_child_not_the_tile_below() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_PANEL_BODY);
    register_active_layout_overlays(&mut editor);
    let entry = crate::widget_render::topmost_overlay().expect("modal overlay entry");
    assert_eq!(entry.kind, crate::widget_render::OverlayKind::Modal);

    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let button = find_widget_of_type(&layout, "button")
        .expect("modal child button")
        .clone();
    let click_col = button.rect.col + button.rect.width * 0.5;
    let click_row = button.rect.row + button.rect.height * 0.5;
    // The click point visibly overlaps the sequencer tile below the 2-row
    // panel tile — without the modal intercept it would land there.
    assert!(
        click_row > 2.0,
        "button row {click_row} must escape the panel tile"
    );

    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(
            mouse_event(kind, click_col.floor() as u16, click_row.floor() as u16),
            click_col,
            click_row,
            0,
        );
    }

    assert!(
        eval_bool(&mut editor, "modal-clicked"),
        "modal child must receive the click"
    );
    assert!(
        !eval_bool(&mut editor, "underlay-clicked"),
        "click must not reach the tile below"
    );
    assert!(
        eval_bool(&mut editor, "modal-open"),
        "inside click must not close the modal"
    );
}

/// Double-clicking a text field inside a modal selects its whole value, and
/// the release that ends the double-click keeps that selection. Modal
/// pointer events skip the normal double-click detection, so this needs its
/// own path.
#[test]
fn modal_text_input_double_click_selects_all() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(
        r#"
    (modal :is-open modal-open
           :on-close (lambda () (set! modal-open false))
      (v-stack
        (text-input :key "name" :width 30 :height 1.35 :value "kick drum"
          :on-change (lambda (v) nil))))
"#,
    );
    register_active_layout_overlays(&mut editor);
    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let input = find_widget_of_type(&layout, "text-input").expect("modal text input").clone();
    let click_col = input.rect.col + input.rect.width * 0.5;
    let click_row = input.rect.row + input.rect.height * 0.5;
    for _ in 0..2 {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            editor.handle_tiled_mouse_precise(
                mouse_event(kind, click_col.floor() as u16, click_row.floor() as u16),
                click_col,
                click_row,
                0,
            );
        }
    }
    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let input = find_widget_of_type(&layout, "text-input").expect("modal text input");
    let state = crate::widget_render::text_input::get_state(input.widget_id);
    assert_eq!(
        crate::widget_render::text_input::selection_range(&state),
        Some((0, "kick drum".chars().count())),
        "double-click selects the whole value; got {state:?}"
    );
}

/// Regression: a relayout triggered by a click handler (e.g. the sound
/// palette's "fork" growing its entry list) can reassign widget ids before
/// the next render refreshes the overlay entry. The stale id must not strand
/// the modal — clicks inside and Escape fall back to the open modal node by
/// type instead of consuming every event with no effect.
#[test]
fn stale_overlay_widget_id_cannot_strand_the_modal() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_PANEL_BODY);
    register_active_layout_overlays(&mut editor);
    let entry = crate::widget_render::topmost_overlay().expect("modal overlay entry");

    // Same rect, dead widget id — what the stack looks like between the
    // id-reassigning relayout and the next render.
    crate::widget_render::push_overlay(crate::widget_render::OverlayEntry {
        widget_id: entry.widget_id + 100_000,
        rect: entry.rect,
        kind: crate::widget_render::OverlayKind::Modal,
    });

    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let button = find_widget_of_type(&layout, "button")
        .expect("modal child button")
        .clone();
    let click_col = button.rect.col + button.rect.width * 0.5;
    let click_row = button.rect.row + button.rect.height * 0.5;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(
            mouse_event(kind, click_col.floor() as u16, click_row.floor() as u16),
            click_col,
            click_row,
            0,
        );
    }
    assert!(
        eval_bool(&mut editor, "modal-clicked"),
        "inside click must reach the modal child despite the stale entry id"
    );

    // Escape must still request close through the by-type fallback.
    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        !eval_bool(&mut editor, "modal-open"),
        "escape must close the modal despite the stale entry id"
    );
}

#[test]
fn modal_outside_click_fires_on_close_without_activating_underneath() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_PANEL_BODY);
    register_active_layout_overlays(&mut editor);
    let entry = crate::widget_render::topmost_overlay().expect("modal overlay entry");

    // A scrim point outside the panel, over the underlay button's tile.
    let click_col = (entry.rect.col - 2.0).max(0.5);
    let click_row = 18.5;
    assert!(
        click_row < entry.rect.row
            || click_row >= entry.rect.row + entry.rect.height
            || click_col < entry.rect.col,
        "click point must be outside the panel rect {:?}",
        entry.rect
    );

    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(
            mouse_event(kind, click_col.floor() as u16, click_row.floor() as u16),
            click_col,
            click_row,
            0,
        );
    }

    assert!(
        !eval_bool(&mut editor, "modal-open"),
        "scrim click must request close"
    );
    assert!(
        !eval_bool(&mut editor, "underlay-clicked"),
        "the dismissing click must not activate the widget underneath"
    );
}

const SCROLLABLE_MODAL_PANEL_BODY: &str = r#"
    (modal :is-open modal-open
           :on-close (lambda () (set! modal-open false))
      (scroll :height 10
        (v-stack
          (button "inside"
            :focusable true
            :on-click (lambda (event) (set! modal-clicked true)))
          (box :height 40))))
"#;

/// Regression: touchpad scroll used to route to the tile UNDER THE POINTER
/// while a modal was open. Wherever the panel hangs over a neighbouring
/// tile, the gesture switched the active tile (route_event_to_tile
/// persists the switch) — the modal then no longer existed in
/// runtime.current_layout, so every subsequent pointer event was consumed
/// with no effect and Escape could not close the modal (sound palette
/// "completely stuck" bug). Scroll must route to the modal's own tile.
#[test]
fn touchpad_scroll_over_modal_stays_in_the_modal_tile() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(SCROLLABLE_MODAL_PANEL_BODY);
    register_active_layout_overlays(&mut editor);
    let entry = crate::widget_render::topmost_overlay().expect("modal overlay entry");
    assert_eq!(entry.kind, crate::widget_render::OverlayKind::Modal);
    let panel_tile = editor.active_tile;

    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let scroll_node = find_widget_of_type(&layout, "scroll")
        .expect("modal scroll container")
        .clone();
    let scroll_key = crate::widget_render::scroll::scroll_state_key(&scroll_node);
    let point_col = scroll_node.rect.col + scroll_node.rect.width * 0.5;
    let point_row = scroll_node.rect.row + scroll_node.rect.height * 0.5;
    // The point visibly overlaps the sequencer tile below the 2-row panel
    // tile — pointer-tile routing would switch the active tile there.
    assert!(
        point_row > 2.0,
        "scroll point row {point_row} must escape the panel tile"
    );

    assert!(
        editor.handle_tiled_touchpad_scroll(point_col, point_row, 0, 0.0, -60.0),
        "scroll over the panel must be trapped by the modal"
    );
    assert_eq!(
        editor.active_tile, panel_tile,
        "scroll over the panel must not switch the active tile"
    );
    assert!(
        crate::widget_render::scroll::get_scroll_state(scroll_key).offset_y > 0.0,
        "the modal's scroll container must receive the scroll"
    );

    // The modal must still be closable after the gesture.
    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        !eval_bool(&mut editor, "modal-open"),
        "escape must close the modal after scrolling over a neighbouring tile"
    );
}

/// Regression: pinch-to-zoom hit-tested the whole tile layout while a modal
/// was open, so any underlay widget later in tree order won wherever it sat
/// behind the panel and the modal's timeline only zoomed in the gaps (MIDI
/// capture). The pinch must hit-test the modal subtree like scroll does.
#[test]
fn touchpad_magnify_over_modal_reaches_modal_timeline_not_underlay() {
    let _overlay_guard = OverlayClearGuard;
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 20);
    editor
        .runtime
        .eval_str(
            r#"
                (def last-action (state nil))
                (def modal-open (state true))
                (effect
                  (v-stack
                    (modal :is-open modal-open :on-close (lambda () (set! modal-open false))
                      (timeline :width :fill :height 8
                        :lanes (list (dict :id 0 :label "L0"))
                        :items (list (dict :id 10 :lane 0 :start 4 :end 8))
                        :view-start 0 :view-duration 16
                        :on-action |e| (set! last-action e)))
                    (timeline :width 60 :height 18
                      :lanes (list (dict :id 0 :label "U0"))
                      :items (list)
                      :view-start 0 :view-duration 16
                      :on-action |e| nil)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(60, 20);
    register_active_layout_overlays(&mut editor);
    let entry = crate::widget_render::topmost_overlay().expect("modal overlay entry");
    assert_eq!(entry.kind, crate::widget_render::OverlayKind::Modal);

    let layout = editor.runtime.current_layout.clone().expect("layout");
    let modal = super::widget_focus::find_open_modal_node(&layout).expect("open modal");
    let timeline = find_widget_of_type(modal, "timeline").expect("modal timeline").clone();
    let col = timeline.rect.col + timeline.rect.width * 0.6;
    let row = timeline.rect.row + timeline.rect.height * 0.5;
    let underlay = crate::layout::hit_test_layout(&layout, row, col).expect("underlay hit");
    assert_ne!(
        underlay.widget_id, timeline.widget_id,
        "the point must sit over an underlay widget later in tree order"
    );

    editor.handle_touchpad_magnify(0, 0, col, row, 0.2);

    let action = editor.runtime.eval_str("last-action").unwrap().unwrap();
    assert_eq!(
        super::get_map_field_keyword(&action, "type"),
        Some("zoom-view".to_string())
    );
}

/// Regression: inspect mode (ctrl+shift+i) hit-tested the full tile layout
/// with a containment gate at every node — the open modal's own layout node
/// is zero-size, so the recursion never entered its subtree and inspect
/// selected the widgets BEHIND the panel.
#[test]
fn inspect_mode_hits_modal_children_not_the_tile_below() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_PANEL_BODY);
    register_active_layout_overlays(&mut editor);

    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let button = find_widget_of_type(&layout, "button")
        .expect("modal child button")
        .clone();
    let hover_col = button.rect.col + button.rect.width * 0.5;
    let hover_row = button.rect.row + button.rect.height * 0.5;
    // The point visibly overlaps the sequencer tile below the 2-row panel
    // tile — pointer-tile routing would inspect the underlay there.
    assert!(
        hover_row > 2.0,
        "hover row {hover_row} must escape the panel tile"
    );

    editor.inspect_mode = true;
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Moved,
            hover_col.floor() as u16,
            hover_row.floor() as u16,
        ),
        hover_col,
        hover_row,
        0,
    );
    assert_eq!(
        editor.inspect_hover_widget_id,
        Some(button.widget_id),
        "inspect hover must select the modal child, not the tile below"
    );
}

/// Same as above but with the live sound-palette structure around the
/// modal: subtree wrapper, fill box root, scroll + each-generated rows.
const PALETTE_LIKE_MODAL_PANEL_BODY: &str = r#"
  (v-stack :width :fill :gap 0.0
    (subtree :key "test-sound-palette"
      (modal :is-open modal-open
             :on-close (lambda () (set! modal-open false))
        (box :debug-name "palette-panel" :width :fill :height :fill :bg :transparent
          (v-stack :width :fill :gap 0.2
            (scroll :width :fill :flex 1
              (v-stack :width :fill
                (each (range 0 6) |idx|
                  (button (str "entry-" idx)
                    :focusable true
                    :height 3
                    :on-click (lambda (event) (set! modal-clicked true)))))))))))
"#;

#[test]
fn inspect_mode_hits_palette_like_modal_children() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(PALETTE_LIKE_MODAL_PANEL_BODY);
    register_active_layout_overlays(&mut editor);

    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let button = find_widget_of_type(&layout, "button")
        .expect("palette entry button")
        .clone();
    let hover_col = button.rect.col + button.rect.width * 0.5;
    let hover_row = button.rect.row + button.rect.height * 0.5;
    assert!(
        hover_row > 2.0,
        "hover row {hover_row} must escape the panel tile"
    );

    editor.inspect_mode = true;
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Moved,
            hover_col.floor() as u16,
            hover_row.floor() as u16,
        ),
        hover_col,
        hover_row,
        0,
    );
    let hover_id = editor.inspect_hover_widget_id.expect("inspect hover hit");
    let modal = super::widget_focus::find_open_modal_node(&layout).expect("open modal");
    assert!(
        crate::layout::layout_contains_widget_id(modal, hover_id),
        "inspect hover must land inside the modal subtree"
    );
}

/// Regression: a modal can be open in a NON-active tile (the sound palette
/// opens from a badge click in the device panel, but mounts in the
/// step/arrangement buffer). Inspect must resolve the tile whose layout
/// contains the modal instead of hit-testing the active tile's layout —
/// which has no modal, so hits fell through to the widgets behind.
#[test]
fn inspect_mode_resolves_a_modal_in_a_non_active_tile() {
    let _overlay_guard = OverlayClearGuard;
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(&format!(
            r#"
            (def modal-open (state true))
            (def modal-clicked (state false))
            (def underlay-clicked (state false))
            (effect-buffer "*panel*" {MODAL_PANEL_BODY})
            (effect-buffer "*sequencer*"
              (button "underlay"
                :width 60
                :height 5
                :on-click (lambda (event) (set! underlay-clicked true))))
            (set-layout
              (list :rows :gap 0
                0.7 (list :buf "*panel*" :hide-status true)
                0.3 (list :buf "*sequencer*" :hide-status true)))
            "#
        ))
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 20);
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);

    // Activate the SEQUENCER tile (bottom) — the modal's panel tile stays
    // inactive, like the palette opened from another tile's badge.
    assert!(editor.switch_active_tile_to_buffer_named("*sequencer*"));
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);

    let panel_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*panel*")
        .unwrap();
    let panel_leaf = editor
        .tile_root
        .find_leaf_by_buffer_idx(panel_idx)
        .expect("panel tile");
    let panel_tile = panel_leaf.id;
    assert_ne!(
        editor.active_tile, panel_tile,
        "panel tile must be inactive"
    );
    let panel_layout = panel_leaf
        .cached_layout
        .as_deref()
        .expect("inactive panel tile keeps a cached layout")
        .clone();
    let modal = super::widget_focus::find_open_modal_node(&panel_layout)
        .expect("open modal in the inactive tile's layout")
        .clone();

    // Re-register the overlay entry from the panel tile's layout, as its
    // live frame collection does each draw.
    let _ = crate::widget_render::collect_gpu_primitives(
        &panel_layout,
        crate::widget_render::WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 600.0,
            vp_h: 400.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 20.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        },
        0.0,
        20,
    );
    assert!(crate::widget_render::topmost_overlay().is_some());

    let button = find_widget_of_type(&modal, "button")
        .expect("modal child button")
        .clone();
    let hover_col = button.rect.col + button.rect.width * 0.5;
    let hover_row = button.rect.row + button.rect.height * 0.5;

    editor.inspect_mode = true;
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Moved,
            hover_col.floor() as u16,
            hover_row.floor() as u16,
        ),
        hover_col,
        hover_row,
        0,
    );
    assert_eq!(
        editor.inspect_hover_tile_id,
        Some(panel_tile),
        "inspect must resolve the modal's tile, not the active tile"
    );
    let hover_id = editor.inspect_hover_widget_id.expect("inspect hover hit");
    assert!(
        crate::layout::layout_contains_widget_id(&modal, hover_id),
        "inspect hover must land inside the modal subtree"
    );
}

/// Regression for inspect-source + resize: once source inspection activates
/// another tile, the modal owner becomes inactive. Its cached layout must be
/// rebuilt against the resized whole-frame viewport (not its own short tile),
/// and Escape must dispatch `:on-close` through that owner tile.
#[test]
fn inactive_modal_survives_frame_resize_and_escape_closes_it() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_PANEL_BODY);
    let panel_tile = editor.active_tile;
    let source_tile = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|tile_id| *tile_id != panel_tile)
        .expect("second tile");
    editor.switch_active_tile(source_tile);

    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 90, 30);
    assert_eq!(editor.active_tile, source_tile, "source tile stays active");
    let panel_layout = editor
        .tile_root
        .find_leaf(panel_tile)
        .and_then(|leaf| leaf.cached_layout.clone())
        .expect("inactive modal layout after resize");
    let modal =
        super::widget_focus::find_open_modal_node(&panel_layout).expect("open modal after resize");
    let prop = |key: &str| match modal.props.get(key) {
        Some(Value::Number(value)) => *value as f32,
        other => panic!("missing numeric modal prop {key}: {other:?}"),
    };
    assert!((prop("_frame_width") - 90.0).abs() < 0.01);
    assert!((prop("_frame_height") - 30.0).abs() < 0.01);

    // Register the resized inactive tile's overlay as the backend does.
    let _ = crate::widget_render::collect_gpu_primitives(
        &panel_layout,
        crate::widget_render::WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 900.0,
            vp_h: 600.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 30.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        },
        0.0,
        30,
    );
    assert_eq!(
        crate::widget_render::topmost_overlay().map(|entry| entry.kind),
        Some(crate::widget_render::OverlayKind::Modal),
    );

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        !eval_bool(&mut editor, "modal-open"),
        "Escape must close a resized modal owned by an inactive tile"
    );
    assert_eq!(
        editor.active_tile, source_tile,
        "closing the modal must return to the inspected source tile"
    );
}

/// A modal remains the exclusive keyboard context when source inspection has
/// made its owner tile inactive. Focused modal controls still receive keys,
/// but an unhandled key must not fall through to a global editor binding.
#[test]
fn inactive_modal_routes_focused_keys_and_blocks_global_bindings() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_PANEL_BODY);
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def global-down-count (state 0))
            (def count-global-down ()
              (set! global-down-count (+ global-down-count 1)))
            (bind-key "DOWN" "count-global-down")
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let panel_tile = editor.active_tile;
    let source_tile = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|tile_id| *tile_id != panel_tile)
        .expect("second tile");
    editor.switch_active_tile(source_tile);
    assert!(editor.modal_is_open());
    let panel_scroll_before = editor
        .tile_root
        .find_leaf(panel_tile)
        .expect("panel tile")
        .widget_scroll_top;

    editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(
        editor.runtime_mut().eval_str("global-down-count").unwrap(),
        Some(Value::Number(0.0)),
        "an unhandled modal key must not reach a global binding"
    );
    assert_eq!(
        editor.active_tile, source_tile,
        "modal key routing must preserve the inspected source tile"
    );
    assert_eq!(
        editor
            .tile_root
            .find_leaf(panel_tile)
            .expect("panel tile")
            .widget_scroll_top,
        panel_scroll_before,
        "an unhandled modal arrow key must not scroll its owning tile"
    );

    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        eval_bool(&mut editor, "modal-clicked"),
        "Enter must still activate the focused control inside the modal"
    );
    assert_eq!(editor.active_tile, source_tile);
}

#[test]
fn inactive_modal_close_button_still_dispatches_after_resize() {
    let _overlay_guard = OverlayClearGuard;
    let body = r#"
        (modal :is-open modal-open
               :on-close (lambda () (set! modal-open false))
          (button "close"
            :focusable true
            :on-click (lambda (event) (set! modal-open false))))
    "#;
    let mut editor = modal_two_tile_editor(body);
    let panel_tile = editor.active_tile;
    let source_tile = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .find(|tile_id| *tile_id != panel_tile)
        .expect("second tile");
    editor.switch_active_tile(source_tile);
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 90, 30);

    let panel_layout = editor
        .tile_root
        .find_leaf(panel_tile)
        .and_then(|leaf| leaf.cached_layout.clone())
        .expect("inactive modal layout after resize");
    let button = find_widget_of_type(&panel_layout, "button")
        .expect("close button")
        .clone();
    let _ = crate::widget_render::collect_gpu_primitives(
        &panel_layout,
        crate::widget_render::WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 900.0,
            vp_h: 600.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 30.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        },
        0.0,
        30,
    );
    let (content_col, content_row, _, _) = editor
        .tile_content_area(panel_tile, 0)
        .expect("panel content area");
    let precise_col = content_col as f32 + button.rect.col + button.rect.width * 0.5;
    let precise_row = content_row as f32 + button.rect.row + button.rect.height * 0.5;

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            precise_col.floor() as u16,
            precise_row.floor() as u16,
        ),
        precise_col,
        precise_row,
        0,
    );
    assert!(
        !eval_bool(&mut editor, "modal-open"),
        "a modal child close button must dispatch through the inactive owner tile"
    );
    assert_eq!(
        editor.active_tile, source_tile,
        "modal interaction must preserve the inspected source as the active tile"
    );
}

const MODAL_WITH_DROPDOWN_BODY: &str = r#"
    (modal :is-open modal-open
           :on-close (lambda () (set! modal-open false))
      (v-stack
        (dropdown
          :width 12
          :height 1.4
          :options '("plate" "hall" "quad")
          :value "plate")))
"#;

fn open_dropdown_inside_modal(editor: &mut Editor) {
    register_active_layout_overlays(editor);
    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let dropdown = find_widget_of_type(&layout, "dropdown")
        .expect("modal dropdown")
        .clone();
    let col = dropdown.rect.col + dropdown.rect.width * 0.5;
    let row = dropdown.rect.row + dropdown.rect.height * 0.5;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(
            mouse_event(kind, col.floor() as u16, row.floor() as u16),
            col,
            row,
            0,
        );
    }
    // Re-render so the now-open menu registers its overlay entry above the modal.
    register_active_layout_overlays(editor);
    let top = crate::widget_render::topmost_overlay().expect("dropdown overlay entry");
    assert_eq!(
        top.kind,
        crate::widget_render::OverlayKind::Dropdown,
        "dropdown must stack above the modal"
    );
}

#[test]
fn outside_click_closes_dropdown_inside_modal_but_keeps_the_modal() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_WITH_DROPDOWN_BODY);
    open_dropdown_inside_modal(&mut editor);

    // Click the scrim, outside both the menu and the panel.
    let click_col = 0.5;
    let click_row = 19.0;
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 0, 19),
        click_col,
        click_row,
        0,
    );

    let top = crate::widget_render::topmost_overlay().expect("modal must survive");
    assert_eq!(
        top.kind,
        crate::widget_render::OverlayKind::Modal,
        "outside click closes only the dropdown above the modal"
    );
    assert!(eval_bool(&mut editor, "modal-open"), "modal must stay open");

    // The next outside click reaches the modal and requests close.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 0, 19),
        click_col,
        click_row,
        0,
    );
    assert!(!eval_bool(&mut editor, "modal-open"));
}

#[test]
fn escape_closes_the_dropdown_first_then_the_modal() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_WITH_DROPDOWN_BODY);
    open_dropdown_inside_modal(&mut editor);

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let top = crate::widget_render::topmost_overlay().expect("modal must survive first escape");
    assert_eq!(top.kind, crate::widget_render::OverlayKind::Modal);
    assert!(
        eval_bool(&mut editor, "modal-open"),
        "first escape closes only the dropdown"
    );

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        !eval_bool(&mut editor, "modal-open"),
        "second escape reaches the modal"
    );
}

#[test]
fn modal_traps_focus_while_open_and_restores_it_after_close() {
    let _overlay_guard = OverlayClearGuard;
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def modal-open (state false))
            (effect-buffer "*panel*"
              (v-stack
                (button "under"
                  :focusable true
                  :width 20
                  :height 2)
                (modal :is-open modal-open
                       :on-close (lambda () (set! modal-open false))
                  (v-stack
                    (button "inside" :focusable true)))))
            (set-layout (list :buf "*panel*" :hide-status true))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 20);
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);

    // Focus the underlay button with a click.
    let layout = editor.runtime.current_layout.clone().expect("layout");
    let under = find_widget_of_type(&layout, "button")
        .expect("under button")
        .clone();
    assert_eq!(
        under.props.get("text"),
        Some(&Value::String("under".to_string()))
    );
    let col = under.rect.col + under.rect.width * 0.5;
    let row = under.rect.row + under.rect.height * 0.5;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(
            mouse_event(kind, col.floor() as u16, row.floor() as u16),
            col,
            row,
            0,
        );
    }
    let focused_before = editor.focused_widget_node().expect("under button focused");
    assert_eq!(
        focused_before.props.get("text"),
        Some(&Value::String("under".to_string()))
    );

    // Open the modal: focus jumps to its first focusable child.
    editor
        .runtime_mut()
        .eval_str("(set! modal-open true)")
        .unwrap();
    editor.refresh_runtime_side_effects();
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    let focused_in_modal = editor.focused_widget_node().expect("modal child focused");
    assert_eq!(
        focused_in_modal.props.get("text"),
        Some(&Value::String("inside".to_string())),
        "focus must be trapped inside the open modal"
    );

    // Close: the previously focused widget gets focus back.
    editor
        .runtime_mut()
        .eval_str("(set! modal-open false)")
        .unwrap();
    editor.refresh_runtime_side_effects();
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    let restored = editor.focused_widget_node().expect("focus restored");
    assert_eq!(
        restored.props.get("text"),
        Some(&Value::String("under".to_string())),
        "closing the modal must restore the previous focus"
    );
}

/// Inspect mode outranks the modal keyboard boundary: the toggle chord and
/// the Esc that exits inspect must work while a modal is open, without
/// disturbing the modal itself.
#[test]
fn inspect_toggle_and_escape_outrank_an_open_modal() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_PANEL_BODY);
    assert!(editor.modal_is_open());

    editor.handle_key(KeyEvent::new(
        KeyCode::Char('I'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    ));
    assert!(
        editor.inspect_mode,
        "ctrl+shift+i must reach the inspect toggle over an open modal"
    );
    assert!(
        eval_bool(&mut editor, "modal-open"),
        "toggling inspect must not disturb the modal"
    );

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!editor.inspect_mode, "Esc must exit inspect mode first");
    assert!(
        eval_bool(&mut editor, "modal-open"),
        "the modal stays open until the next Esc"
    );

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        !eval_bool(&mut editor, "modal-open"),
        "with inspect closed, Esc closes the modal"
    );
}

/// An active prompt outranks the modal keyboard boundary: if a save prompt is
/// on screen while a modal is open, keystrokes must reach the prompt (its
/// filename input / y-n answers), not be swallowed by the modal.
#[test]
fn save_prompt_keys_outrank_an_open_modal() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = modal_two_tile_editor(MODAL_PANEL_BODY);
    assert!(editor.modal_is_open());

    editor.open_save_prompt(false);
    editor.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    assert_eq!(
        editor
            .save_prompt
            .as_ref()
            .expect("save prompt stays open")
            .input,
        "x",
        "a keystroke must reach the save prompt, not the open modal"
    );
    assert!(
        eval_bool(&mut editor, "modal-open"),
        "typing into the prompt must not disturb the modal"
    );

    // Esc answers the prompt (cancel) rather than closing the modal.
    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        editor.save_prompt.is_none(),
        "Esc must cancel the prompt first"
    );
    assert!(
        eval_bool(&mut editor, "modal-open"),
        "the modal stays open until the next Esc"
    );

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        !eval_bool(&mut editor, "modal-open"),
        "with the prompt gone, Esc closes the modal"
    );
}

// ── Module-system slice 3: late-bound handler module capture (spec §5) ──

fn eval_module(editor: &mut Editor, tag: &str, source: &str) {
    let path = temp_file_path(&format!("module-{tag}.lisp"));
    editor
        .runtime_mut()
        .eval_source_at_path(path, source)
        .expect("module eval");
    editor.refresh_runtime_side_effects();
}

#[test]
fn module_bind_key_captures_module_and_dispatches_local_handler() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*test*", "x");
    eval_module(
        &mut editor,
        "bindkey-local",
        r#"
(module test.keys)
(def my-handler () (host-command "module-handler-ran" true))
(bind-key "C-y" "my-handler")
"#,
    );
    // The stored binding record carries the module (qualified handler).
    assert_eq!(
        editor.runtime.lisp_bindings().get("C-y").map(String::as_str),
        Some("test.keys/my-handler"),
        "bind-key from a declared module must store the module-qualified handler"
    );
    editor.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
    let commands = editor.drain_host_commands();
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, HostCommand::Custom { name, .. } if name == "module-handler-ran")),
        "module-local handler should dispatch, got {commands:?}"
    );
}

#[test]
fn module_bind_key_falls_back_to_flat_handler() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*test*", "x");
    editor
        .runtime_mut()
        .eval_str(r#"(def shared-handler () (host-command "shared-ran" true))"#)
        .expect("vanilla handler");
    eval_module(
        &mut editor,
        "bindkey-fallback",
        r#"
(module test.keys2)
(bind-key "C-u" "shared-handler")
"#,
    );
    assert_eq!(
        editor.runtime.lisp_bindings().get("C-u").map(String::as_str),
        Some("test.keys2/shared-handler")
    );
    // test.keys2 never defined shared-handler: dispatch resolves the
    // stored module first, then falls back to the flat name (spec §5).
    editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    let commands = editor.drain_host_commands();
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, HostCommand::Custom { name, .. } if name == "shared-ran")),
        "flat-handler fallback should dispatch, got {commands:?}"
    );
}

#[test]
fn module_define_mode_qualifies_name_and_on_key_handler() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*modetest*", "");
    eval_module(
        &mut editor,
        "define-mode",
        r#"
(module test.modes)
(def my-on-key (k txt) (host-command "mode-key" k) true)
(define-mode "special" :read-only true :on-key "my-on-key")
(set-buffer-mode "special")
"#,
    );
    // Registry key and buffer mode are the module-qualified name; the flat
    // set-buffer-mode reference from inside the module resolved to it.
    assert!(
        editor.mode_registry.contains_key("test.modes/special"),
        "define-mode in a declared module must register qualified, got {:?}",
        editor.mode_registry.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        editor.active_buffer().mode,
        BufferMode::Named("test.modes/special".to_string())
    );
    // The on-key handler captured its module and dispatches.
    editor.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
    let commands = editor.drain_host_commands();
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, HostCommand::Custom { name, .. } if name == "mode-key")),
        "module on-key handler should dispatch, got {commands:?}"
    );
}

#[test]
fn major_modes_must_explicitly_opt_into_host_live_keys() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
(define-mode "text-mode")
(define-mode "performance-mode" :live-keys true)
(set-buffer-mode "text-mode")
"#,
        )
        .expect("define modes");
    editor.refresh_runtime_side_effects();
    assert!(!editor.active_mode_accepts_live_keys());

    editor
        .runtime_mut()
        .eval_str(r#"(set-buffer-mode "performance-mode")"#)
        .expect("select performance mode");
    editor.refresh_runtime_side_effects();
    assert!(editor.active_mode_accepts_live_keys());
}

/// A declared module's mode
/// reference is qualified against the *caller*, and must still fall back to
/// a vanilla mode the module never defined.
#[test]
fn module_mode_reference_falls_back_to_a_vanilla_mode() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*plain*", "");
    editor
        .runtime_mut()
        .eval_str(r#"(define-mode "plain-mode" :read-only true)"#)
        .expect("vanilla mode");
    editor.refresh_runtime_side_effects();
    eval_module(
        &mut editor,
        "mode-fallback",
        r#"
(module test.modeconsumer)
(set-buffer-mode-for "*plain*" "plain-mode")
"#,
    );
    let buffer = editor
        .buffers
        .iter()
        .find(|b| b.name == "*plain*")
        .expect("*plain* buffer");
    assert_eq!(
        buffer.mode,
        BufferMode::Named("plain-mode".to_string()),
        "module caller must still reach a vanilla mode by its flat name"
    );
    assert!(buffer.read_only, "the vanilla mode's read-only must apply");
}

/// A mode's own binding must beat a global `bind-key` on the same key.
/// Regression: the Packages view binds C-a to attach-to-scratch, but
/// `ui/step-grid-interactions.lisp` binds C-a globally to select-all-steps,
/// and the global keymap was consulted first — so C-a in the Packages view
/// silently selected steps instead of attaching the module.
#[test]
fn mode_keybinding_shadows_a_global_binding_on_the_same_key() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*shadowed*", "");
    editor
        .runtime_mut()
        .eval_str(
            r#"
(def global-select-all () (host-command "global-select-all-ran" true))
(def mode-attach () (host-command "mode-attach-ran" true))
(bind-key "C-a" "global-select-all")
(define-mode "shadow-mode")
(mode-bind-key "shadow-mode" "C-a" "mode-attach")
(set-buffer-mode-for "*shadowed*" "shadow-mode")
"#,
        )
        .expect("install competing bindings");
    editor.refresh_runtime_side_effects();
    assert_eq!(
        editor.active_buffer().mode,
        BufferMode::Named("shadow-mode".to_string())
    );

    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    let commands = editor.drain_host_commands();
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, HostCommand::Custom { name, .. } if name == "mode-attach-ran")),
        "mode binding should win, got {commands:?}"
    );
    assert!(
        !commands.iter().any(
            |c| matches!(c, HostCommand::Custom { name, .. } if name == "global-select-all-ran")
        ),
        "global binding must not also run, got {commands:?}"
    );
}

/// A globally bound key the active mode does NOT bind still reaches the
/// global keymap.
#[test]
fn global_binding_still_runs_when_the_mode_does_not_bind_the_key() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*unshadowed*", "");
    editor
        .runtime_mut()
        .eval_str(
            r#"
(def global-select-all () (host-command "global-select-all-ran" true))
(bind-key "C-a" "global-select-all")
(define-mode "quiet-mode")
(set-buffer-mode-for "*unshadowed*" "quiet-mode")
"#,
        )
        .expect("install global binding");
    editor.refresh_runtime_side_effects();

    editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    let commands = editor.drain_host_commands();
    assert!(
        commands.iter().any(
            |c| matches!(c, HostCommand::Custom { name, .. } if name == "global-select-all-ran")
        ),
        "global binding should still run, got {commands:?}"
    );
}

/// Hazard (d), second thread: `mode_bind_key` qualifies its *handler* string
/// unconditionally, and `ui/seq-grid-mode.lisp` binds seven handlers defined
/// outside itself. End-to-end proof that the dispatch-side ladder
/// (`Runtime::resolve_handler_name`) covers it.
#[test]
fn module_mode_binding_dispatches_a_vanilla_handler() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*bound*", "");
    editor
        .runtime_mut()
        .eval_str(r#"(def cursor-left () (host-command "cursor-left-ran" true))"#)
        .expect("vanilla handler");
    editor.refresh_runtime_side_effects();
    eval_module(
        &mut editor,
        "mode-bind-foreign",
        r#"
(module test.boundmode)
(define-mode "bound-mode")
(mode-bind-key "bound-mode" "C-b" "cursor-left")
(set-buffer-mode-for "*bound*" "bound-mode")
"#,
    );
    // The binding is stored under the caller's module, which never defined
    // the handler.
    assert_eq!(
        editor
            .mode_registry
            .get("test.boundmode/bound-mode")
            .and_then(|m| m.keybindings.get("C-b"))
            .map(String::as_str),
        Some("test.boundmode/cursor-left"),
        "mode-bind-key qualifies the handler against the caller's module"
    );
    // *bound* is the active buffer (last scratch opened), so the mode keymap
    // is the one consulted on key input.
    assert_eq!(
        editor.active_buffer().mode,
        BufferMode::Named("test.boundmode/bound-mode".to_string())
    );
    editor.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
    let commands = editor.drain_host_commands();
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, HostCommand::Custom { name, .. } if name == "cursor-left-ran")),
        "qualified→flat handler fallback should dispatch, got {commands:?}"
    );
}

#[test]
fn active_mode_keybinding_exposes_rebindable_hold_command_semantics() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*hold*", "");
    eval_module(
        &mut editor,
        "hold-binding",
        r#"
(module test.hold)
(def sequence-roll-hold () true)
(def ordinary () true)
(define-mode "hold-mode")
(mode-bind-key "hold-mode" "`" "sequence-roll-hold")
(set-buffer-mode-for "*hold*" "hold-mode")
"#,
    );
    let backquote = KeyEvent::new(KeyCode::Char('`'), KeyModifiers::NONE);
    assert_eq!(
        editor.active_mode_keybinding(backquote),
        Some("test.hold/sequence-roll-hold"),
    );

    // User lisp moves the semantic command by replacing the old binding and
    // assigning the command to a new key; host code only sees the keymap.
    editor
        .runtime_mut()
        .eval_str(
            r#"
(mode-bind-key "test.hold/hold-mode" "`" "ordinary")
(mode-bind-key "test.hold/hold-mode" "q" "test.hold/sequence-roll-hold")
"#,
        )
        .expect("rebind hold command");
    editor.refresh_runtime_side_effects();
    assert_ne!(
        editor.active_mode_keybinding(backquote),
        Some("test.hold/sequence-roll-hold"),
    );
    assert_eq!(
        editor.active_mode_keybinding(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE)),
        Some("test.hold/sequence-roll-hold"),
    );
}

#[test]
fn vanilla_bind_key_records_stay_flat() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*test*", "x");
    editor
        .runtime_mut()
        .eval_str(
            r#"
(def flat-handler () (host-command "flat-ran" true))
(bind-key "C-j" "flat-handler")
"#,
        )
        .expect("vanilla bind");
    editor.refresh_runtime_side_effects();
    assert_eq!(
        editor.runtime.lisp_bindings().get("C-j").map(String::as_str),
        Some("flat-handler"),
        "headerless bind-key must keep today's flat handler string"
    );
    editor.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
    let commands = editor.drain_host_commands();
    assert!(
        commands
            .iter()
            .any(|c| matches!(c, HostCommand::Custom { name, .. } if name == "flat-ran"))
    );
}

#[test]
fn mx_command_defined_in_a_declared_module_requires_its_qualified_name() {
    // M-x exposes a declared module's qualified command and does not retain
    // migration-era flat vocabulary.
    let runtime = Runtime::with_init_source("");
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_source_at_path(
            std::env::temp_dir().join("mx-module-test.lisp"),
            r#"
(module test.mxmod)
(defstate probe-open? false)
(def probe-command () (set! probe-open? true))
"#,
        )
        .expect("module eval");

    // The candidate list carries the qualified name and the typed bare
    // name substring-matches it.
    let candidates = editor.collect_mx_candidates();
    assert!(
        candidates
            .iter()
            .any(|c| c == "test.mxmod/probe-command"),
        "qualified command should be an M-x candidate"
    );
    let filtered = super::filter_candidates(&candidates, "mx-probe-command");
    assert!(
        filtered.is_empty(),
        "retired flat name must not remain an M-x candidate: {:?}",
        candidates
            .iter()
            .filter(|c| c.contains("probe"))
            .collect::<Vec<_>>()
    );

    // Executing by the qualified candidate works…
    editor.execute_mx_command("test.mxmod/probe-command");
    assert_eq!(
        editor.runtime_mut().eval_str("test.mxmod/probe-open?").unwrap(),
        Some(Value::Bool(true)),
        "qualified M-x execution should run the command"
    );

    // Executing the retired flat spelling is a miss.
    editor
        .runtime_mut()
        .eval_str("(set! test.mxmod/probe-open? false)")
        .unwrap();
    editor.execute_mx_command("mx-probe-command");
    assert_eq!(
        editor.runtime_mut().eval_str("test.mxmod/probe-open?").unwrap(),
        Some(Value::Bool(false)),
        "retired flat-name M-x execution must not run the command"
    );
}

/// The S3 batch-1 choose-model shape end-to-end: a modal + dropdown declared
/// inside a module, the row click dispatching an on-change that calls a
/// module-local fn writing module defstates. Covers the full pointer
/// pipeline (overlay hit-test → Custom event → closure) with qualified
/// widget keys and state bindings.
#[test]
fn module_dropdown_row_click_applies_selection_and_closes_modal() {
    let _overlay_guard = OverlayClearGuard;
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_source_at_path(
            std::env::temp_dir().join("module-picker-test.lisp"),
            r#"
(module test.picker)
(defstate picker-open? true)
(defstate picked "plate")
(def choose (v)
  (do
    (set! picked v)
    (set! picker-open? false)))
(def panel ()
  (modal :is-open picker-open?
         :on-close (lambda () (set! picker-open? false))
    (v-stack
      (dropdown
        :key "dropdown"
        :width 12
        :height 1.4
        :options '("plate" "hall" "quad")
        :value picked
        :on-change (lambda (v) (choose v))))))
"#,
        )
        .expect("module picker source");
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*panel*" (test.picker/panel))
            (effect-buffer "*sequencer*"
              (button "underlay"
                :width 60
                :height 18
                :on-click (lambda (event) true)))
            (set-layout
              (list :rows :gap 0
                0.1 (list :buf "*panel*" :hide-status true)
                0.9 (list :buf "*sequencer*" :hide-status true)))
            "#,
        )
        .expect("mount panel");
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 20);
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 0),
        1.0,
        0.5,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 0),
        1.0,
        0.5,
        0,
    );
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);

    open_dropdown_inside_modal(&mut editor);

    // Click the "hall" row (index 1) inside the open menu overlay.
    // Mirrors dropdown.rs MENU_PADDING_V=0.3 / MENU_ROW_HEIGHT=1.4.
    let menu = crate::widget_render::get_overlay_rect().expect("open dropdown menu rect");
    let row = menu.row + 0.3 + 1.4 * 1.0 + 0.7;
    let col = menu.col + menu.width * 0.5;
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            col.floor() as u16,
            row.floor() as u16,
        ),
        col,
        row,
        0,
    );
    editor.refresh_runtime_side_effects();

    assert_eq!(
        editor.runtime_mut().eval_str("test.picker/picked").unwrap(),
        Some(Value::String("hall".to_string())),
        "row click should dispatch on-change through the module fn"
    );
    assert_eq!(
        editor
            .runtime_mut()
            .eval_str("test.picker/picker-open?")
            .unwrap(),
        Some(Value::Bool(false)),
        "the module fn should close the modal"
    );
}

/// Load the REAL ui/choose-model.lisp (agent natives stubbed) and click a
/// dropdown row — reproduces the in-app ArityMismatch report if present.
#[test]
fn real_choose_model_dropdown_row_click_selects() {
    let _overlay_guard = OverlayClearGuard;
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .register_native("agent/models", |_args, _ctx| {
            Ok(Value::List(vec![
                Rc::new(RefCell::new(Value::String("gpt-5.5".into()))),
                Rc::new(RefCell::new(Value::String("claude-fable-5".into()))),
            ]))
        });
    let picked = Rc::new(RefCell::new(String::new()));
    let picked_for_native = picked.clone();
    editor
        .runtime_mut()
        .register_native("agent/patch-model", move |_args, _ctx| {
            Ok(Value::String(picked_for_native.borrow().clone()))
        });
    let picked_for_set = picked.clone();
    editor
        .runtime_mut()
        .register_native("agent/set-patch-model", move |args, _ctx| {
            if let Some(Value::String(v)) = args.first() {
                *picked_for_set.borrow_mut() = v.clone();
            }
            Ok(Value::Bool(true))
        });
    let source_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../content/ui/choose-model.lisp");
    let source = std::fs::read_to_string(&source_path).expect("read real choose-model.lisp");
    editor
        .runtime_mut()
        .eval_source_at_path(source_path, &source)
        .expect("load real choose-model.lisp");
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*panel*" (eseq.choose-model/panel))
            (effect-buffer "*sequencer*"
              (button "underlay"
                :width 60
                :height 18
                :on-click (lambda (event) true)))
            (set-layout
              (list :rows :gap 0
                0.1 (list :buf "*panel*" :hide-status true)
                0.9 (list :buf "*sequencer*" :hide-status true)))
            "#,
        )
        .expect("mount panel");
    editor
        .runtime_mut()
        .eval_str("(eseq.choose-model/choose-model)")
        .expect("open picker");
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(200, 60);
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 200, 60);
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 0),
        1.0,
        0.5,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 0),
        1.0,
        0.5,
        0,
    );
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 200, 60);

    open_dropdown_inside_modal(&mut editor);

    // Click the "claude-fable-5" row: options = Default (auto), gpt-5.5,
    // claude-fable-5 → index 2. MENU_PADDING_V=0.3, MENU_ROW_HEIGHT=1.4.
    let menu = crate::widget_render::get_overlay_rect().expect("open dropdown menu rect");
    let row = menu.row + 0.3 + 1.4 * 2.0 + 0.7;
    let col = menu.col + menu.width * 0.5;
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Down(MouseButton::Left),
            col.floor() as u16,
            row.floor() as u16,
        ),
        col,
        row,
        0,
    );
    editor.refresh_runtime_side_effects();
    assert_eq!(
        picked.borrow().as_str(),
        "claude-fable-5",
        "row click should write through agent/set-patch-model"
    );
    assert_eq!(
        editor.runtime_mut().eval_str("eseq.choose-model/open?").unwrap(),
        Some(Value::Bool(false)),
        "select should close the picker"
    );
}


#[test]
fn real_choose_model_reports_catalog_errors_without_closing_or_claiming_selection() {
    let mut runtime = Runtime::new();
    runtime.register_native("agent/models", |_args, _ctx| {
        Err("invalid agent-models.lisp catalog".to_string())
    });
    runtime.register_native("agent/set-patch-model", |_args, _ctx| {
        Err("selected model was removed from agent-models.lisp".to_string())
    });
    let source_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../content/ui/choose-model.lisp");
    let source = std::fs::read_to_string(&source_path).unwrap();
    runtime.eval_source_at_path(source_path, &source).unwrap();
    runtime.eval_str("(eseq.choose-model/choose-model)").unwrap();
    let options = runtime.eval_str("(eseq.choose-model/options)").unwrap();
    assert!(matches!(options, Some(Value::List(rows)) if rows.len() == 1));
    assert!(runtime.take_status_message().unwrap().contains("invalid agent-models.lisp"));
    runtime.eval_str(r#"(eseq.choose-model/select-model "removed-model")"#).unwrap();
    assert_eq!(runtime.eval_str("eseq.choose-model/open?").unwrap(), Some(Value::Bool(true)));
    assert_eq!(runtime.eval_str("eseq.choose-model/generation").unwrap(), Some(Value::Number(0.0)));
    assert!(runtime.take_status_message().unwrap().contains("selected model was removed"));
}

/// Differential probe: identical to module_dropdown_row_click test but the
/// module fn is named `select` (a builtin widget name).
#[test]
fn module_fn_named_select_compiles_with_correct_arity() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_source_at_path(
            std::env::temp_dir().join("module-select-arity-test.lisp"),
            r#"
(module test.selarity)
(defstate picked "plate")
(def select (v) (set! picked v))
(def handler-holder ()
  (lambda (v) (select v)))
"#,
        )
        .expect("module source");
    let cb = editor
        .runtime_mut()
        .eval_str("(test.selarity/handler-holder)")
        .expect("build handler")
        .expect("closure value");
    let one = editor
        .runtime
        .invoke(cb.clone(), vec![Value::String("hall".into())]);
    eprintln!("[probe-arity] invoke 1 arg => {one:?}");
    assert!(one.is_ok(), "lambda calling module fn named select must take 1 arg: {one:?}");
    assert_eq!(
        editor.runtime_mut().eval_str("test.selarity/picked").unwrap(),
        Some(Value::String("hall".to_string()))
    );
}



// ── Context menu: right-click plumbing + anchored overlay (eseq-dkn) ────────

const CONTEXT_MENU_PROGRAM: &str = r#"
    (def menu-open (state false))
    (def menu-col (state 0))
    (def menu-row (state 0))
    (def selected (state ""))
    (def underlay-clicked (state false))
    (effect-buffer "*panel*"
      (v-stack
        (box :width 58 :height 3
          :on-right-click (lambda (event)
            (set! menu-col (get event :col))
            (set! menu-row (get event :row))
            (set! menu-open true)))
        (context-menu :is-open menu-open
                      :anchor-col menu-col
                      :anchor-row menu-row
                      :on-close (lambda () (set! menu-open false))
          (menu-item "Rename" :shortcut "cmd-R"
            :on-select (lambda (event) (set! selected "rename")))
          (menu-separator)
          (menu-item "Blocked" :disabled true
            :on-select (lambda (event) (set! selected "blocked")))
          (menu-item "Delete"
            :on-select (lambda (event) (set! selected "delete"))))))
    (effect-buffer "*sequencer*"
      (button "underlay"
        :width 60
        :height 18
        :on-click (lambda (event) (set! underlay-clicked true))))
    (set-layout
      (list :rows :gap 0
        0.5 (list :buf "*panel*" :hide-status true)
        0.5 (list :buf "*sequencer*" :hide-status true)))
"#;

/// Same shape, but with a panel far wider and taller than its tile so the
/// tile can be panned/scrolled underneath the right-click.
const SCROLLED_CONTEXT_MENU_PROGRAM: &str = r#"
    (def menu-open (state false))
    (def menu-col (state 0))
    (def menu-row (state 0))
    (def selected (state ""))
    (def underlay-clicked (state false))
    (effect-buffer "*panel*"
      (v-stack
        (box :width 200 :height 30
          :on-right-click (lambda (event)
            (set! menu-col (get event :col))
            (set! menu-row (get event :row))
            (set! menu-open true)))
        (context-menu :is-open menu-open
                      :anchor-col menu-col
                      :anchor-row menu-row
                      :on-close (lambda () (set! menu-open false))
          (menu-item "Rename" :shortcut "cmd-R"
            :on-select (lambda (event) (set! selected "rename")))
          (menu-separator)
          (menu-item "Delete"
            :on-select (lambda (event) (set! selected "delete"))))))
    (effect-buffer "*sequencer*"
      (button "underlay"
        :width 60
        :height 18
        :on-click (lambda (event) (set! underlay-clicked true))))
    (set-layout
      (list :rows :gap 0
        0.5 (list :buf "*panel*" :hide-status true)
        0.5 (list :buf "*sequencer*" :hide-status true)))
"#;

fn context_menu_two_tile_editor() -> Editor {
    context_menu_two_tile_editor_for(CONTEXT_MENU_PROGRAM)
}

fn context_menu_two_tile_editor_for(program: &str) -> Editor {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.runtime_mut().eval_str(program).unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(60, 20);
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);

    // Activate the panel tile with a click, then rebuild so the runtime
    // layout is the panel's, laid out against the whole-window viewport.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 0),
        1.0,
        0.5,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 0),
        1.0,
        0.5,
        0,
    );
    let panel_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*panel*")
        .unwrap();
    let panel_tile = editor
        .tile_root
        .find_leaf_by_buffer_idx(panel_idx)
        .unwrap()
        .id;
    assert_eq!(editor.active_tile, panel_tile, "panel tile must be active");
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    editor
}

/// Right-click at the given point, then rebuild the frame and register the
/// resulting overlay entries, as a live render would.
fn right_click_at(editor: &mut Editor, col: f32, row: f32) {
    for kind in [
        MouseEventKind::Down(MouseButton::Right),
        MouseEventKind::Up(MouseButton::Right),
    ] {
        editor.handle_tiled_mouse_precise(mouse_event(kind, col as u16, row as u16), col, row, 0);
    }
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(editor, 60, 20);
    register_active_layout_overlays(editor);
}

fn eval_string(editor: &mut Editor, expr: &str) -> String {
    match editor.runtime_mut().eval_str(expr).unwrap().unwrap() {
        Value::String(value) => value,
        other => panic!("{expr} => {other:?}"),
    }
}

fn find_menu_item<'a>(
    node: &'a crate::layout::LayoutNode,
    text: &str,
) -> Option<&'a crate::layout::LayoutNode> {
    if node.widget_type == "menu-item"
        && matches!(node.props.get("text"), Some(Value::String(t)) if t == text)
    {
        return Some(node);
    }
    node.children
        .iter()
        .find_map(|child| find_menu_item(child, text))
}

#[test]
fn right_click_opens_the_context_menu_at_the_pointer() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor();
    right_click_at(&mut editor, 6.0, 1.5);

    assert!(
        eval_bool(&mut editor, "menu-open"),
        ":on-right-click must open the menu"
    );
    let entry = crate::widget_render::topmost_overlay().expect("context menu overlay entry");
    assert_eq!(entry.kind, crate::widget_render::OverlayKind::Modal);
    assert!(
        (entry.rect.col - 6.0).abs() < 0.5 && (entry.rect.row - 1.5).abs() < 0.5,
        "panel {:?} must open at the pointer",
        entry.rect
    );
    assert!(
        !eval_bool(&mut editor, "underlay-clicked"),
        "right-click must not activate widgets underneath"
    );
}

#[test]
fn context_menu_flips_and_clamps_near_the_screen_edge() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor();
    right_click_at(&mut editor, 57.5, 1.5);

    let entry = crate::widget_render::topmost_overlay().expect("context menu overlay entry");
    assert!(
        entry.rect.col + entry.rect.width <= 60.001,
        "panel {:?} must stay inside the 60-col frame",
        entry.rect
    );
    assert!(entry.rect.col >= -0.001, "panel {:?} clamped left", entry.rect);
    assert!(
        entry.rect.row + entry.rect.height <= 20.001,
        "panel {:?} must stay inside the 20-row frame",
        entry.rect
    );
}

#[test]
fn context_menu_anchors_at_the_pointer_when_the_tile_is_scrolled() {
    // eseq-05t: :col/:row reach the handler in tile CONTENT space (scroll
    // folded in), while the frame viewport the panel is clamped against is
    // fixed in frame space. Panning used to add the scroll to the anchor
    // without ever subtracting it back, flipping the panel to the left of the
    // pointer once the anchor ran past the frame's right edge.
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor_for(SCROLLED_CONTEXT_MENU_PROGRAM);
    {
        let leaf = editor.active_leaf_mut();
        leaf.widget_scroll_left = 55.0;
        leaf.widget_scroll_top = 18.0;
    }
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    assert_eq!(editor.widget_scroll_left(), 55.0, "pan must survive clamping");
    assert_eq!(editor.total_scroll_top(), 18.0, "scroll must survive clamping");

    right_click_at(&mut editor, 6.0, 1.5);

    assert!(
        eval_bool(&mut editor, "menu-open"),
        ":on-right-click must open the menu"
    );
    // The handler sees the content-space pointer, past the frame's right edge.
    assert!(
        (eval_number(editor.runtime_mut(), "menu-col") - 61.0).abs() < 0.5,
        "anchor is reported in content space"
    );
    let entry = crate::widget_render::topmost_overlay().expect("context menu overlay entry");
    assert!(
        (entry.rect.col - 6.0).abs() < 0.5 && (entry.rect.row - 1.5).abs() < 0.5,
        "panel {:?} must open at the pointer despite the 55x18 tile scroll",
        entry.rect
    );
}

#[test]
fn context_menu_anchor_ignores_another_tiles_scroll() {
    check_context_menu_anchor_ignores_another_tiles_scroll(false);
}

#[test]
fn inactive_context_menu_anchor_ignores_active_tiles_scroll() {
    check_context_menu_anchor_ignores_another_tiles_scroll(true);
}

fn check_context_menu_anchor_ignores_another_tiles_scroll(open_while_inactive: bool) {
    let _overlay_guard = OverlayClearGuard;
    let program = CONTEXT_MENU_PROGRAM.replace(":width 60", ":width 200")
        .replace(":height 18", ":height 40");
    let mut editor = context_menu_two_tile_editor_for(&program);
    assert!(editor.switch_active_tile_to_buffer_named("*sequencer*"));
    {
        let leaf = editor.active_leaf_mut();
        leaf.widget_scroll_left = 55.0;
        leaf.widget_scroll_top = 18.0;
    }
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    assert_eq!(editor.widget_scroll_left(), 55.0);
    assert_eq!(editor.total_scroll_top(), 18.0);

    if open_while_inactive {
        editor.runtime_mut().eval_str(
            "(set! menu-col 6) (set! menu-row 1.5) (set! menu-open true)"
        ).unwrap();
        editor.refresh_runtime_side_effects();
        assert!(editor.switch_active_tile_to_buffer_named("*panel*"));
        register_active_layout_overlays(&mut editor);
    } else {
        // Activate the unscrolled panel before its next render, as a File-button
        // mouse-down does, then open its menu without first rendering the tile.
        assert!(editor.switch_active_tile_to_buffer_named("*panel*"));
        right_click_at(&mut editor, 6.0, 1.5);
    }
    let entry = crate::widget_render::topmost_overlay().expect("context menu overlay entry");
    assert!(entry.rect.width.is_finite() && entry.rect.width > 0.0);
    assert!(entry.rect.height.is_finite() && entry.rect.height > 0.0);
    assert!(
        (entry.rect.col - 6.0).abs() < 0.5 && (entry.rect.row - 1.5).abs() < 0.5,
        "panel {:?} must anchor to its own pointer, not the other tile's scroll",
        entry.rect
    );
}

#[test]
fn context_menu_item_hover_schedules_redraw_on_pointer_change() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor();
    right_click_at(&mut editor, 6.0, 1.5);

    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let item = find_menu_item(&layout, "Rename").expect("Rename item").clone();
    let hover_col = item.rect.col + item.rect.width * 0.5;
    let hover_row = item.rect.row + item.rect.height * 0.5;
    crate::widget_render::set_pointer_hover_widget(None);
    editor.clear_needs_redraw();

    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Moved,
            hover_col.floor() as u16,
            hover_row.floor() as u16,
        ),
        hover_col,
        hover_row,
        0,
    );

    assert!(crate::widget_render::pointer_hovered(item.widget_id));
    assert!(
        editor.needs_redraw(),
        "changing render-only pointer hover state must schedule the next frame"
    );
}

#[test]
fn modal_overlay_pointer_move_updates_and_clears_hover() {
    // The Modal overlay arm of the precise mouse path returns before the
    // shared hover update, so it must refresh pointer hover itself: a stale
    // pre-modal hover (a widget under the panel) clears when the pointer moves
    // outside the panel, and a modal child lights up when the pointer is on it.
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor();
    right_click_at(&mut editor, 6.0, 1.5);

    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let item = find_menu_item(&layout, "Rename").expect("Rename item").clone();
    let entry = crate::widget_render::topmost_overlay().expect("context menu overlay entry");
    let stale_widget_id = u64::MAX - 1;
    crate::widget_render::set_pointer_hover_widget(Some(stale_widget_id));
    assert!(crate::widget_render::pointer_hovered(stale_widget_id));

    // Well outside the panel: the pre-modal hover must be cleared.
    let outside_col = (entry.rect.col + entry.rect.width + 3.0).min(58.0);
    let outside_row = (entry.rect.row + entry.rect.height + 2.0).min(18.0);
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Moved,
            outside_col.floor() as u16,
            outside_row.floor() as u16,
        ),
        outside_col,
        outside_row,
        0,
    );
    assert!(
        !crate::widget_render::pointer_hovered(stale_widget_id),
        "moving outside an open modal must clear the stale pre-modal hover"
    );

    let hover_col = item.rect.col + item.rect.width * 0.5;
    let hover_row = item.rect.row + item.rect.height * 0.5;
    editor.handle_tiled_mouse_precise(
        mouse_event(
            MouseEventKind::Moved,
            hover_col.floor() as u16,
            hover_row.floor() as u16,
        ),
        hover_col,
        hover_row,
        0,
    );
    assert!(
        crate::widget_render::pointer_hovered(item.widget_id),
        "moving onto a modal child must hover it"
    );
}

#[test]
fn context_menu_item_click_fires_exactly_its_handler_and_closes() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor();
    right_click_at(&mut editor, 6.0, 1.5);

    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let item = find_menu_item(&layout, "Delete").expect("Delete item").clone();
    let click_col = item.rect.col + item.rect.width * 0.5;
    let click_row = item.rect.row + item.rect.height * 0.5;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(
            mouse_event(kind, click_col as u16, click_row as u16),
            click_col,
            click_row,
            0,
        );
    }

    assert_eq!(
        eval_string(&mut editor, "selected"),
        "delete",
        "exactly the clicked item's handler must fire"
    );
    assert!(
        !eval_bool(&mut editor, "menu-open"),
        "selecting an item must close the menu"
    );
    assert!(!eval_bool(&mut editor, "underlay-clicked"));
}

#[test]
fn context_menu_disabled_item_click_neither_fires_nor_closes() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor();
    right_click_at(&mut editor, 6.0, 1.5);

    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let item = find_menu_item(&layout, "Blocked").expect("Blocked item").clone();
    let click_col = item.rect.col + item.rect.width * 0.5;
    let click_row = item.rect.row + item.rect.height * 0.5;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(
            mouse_event(kind, click_col as u16, click_row as u16),
            click_col,
            click_row,
            0,
        );
    }

    assert_eq!(eval_string(&mut editor, "selected"), "");
    assert!(
        eval_bool(&mut editor, "menu-open"),
        "a disabled item must not close the menu"
    );
}

#[test]
fn context_menu_outside_click_closes_without_firing_items() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor();
    right_click_at(&mut editor, 6.0, 1.5);
    assert!(eval_bool(&mut editor, "menu-open"));

    // Click well below the panel, over the sequencer tile's underlay button.
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(mouse_event(kind, 30, 15), 30.0, 15.5, 0);
    }

    assert!(
        !eval_bool(&mut editor, "menu-open"),
        "outside click must request close"
    );
    assert_eq!(eval_string(&mut editor, "selected"), "");
    assert!(
        !eval_bool(&mut editor, "underlay-clicked"),
        "the dismissing click must be consumed"
    );
}

const CELL_CHANGE: &str =
    ":on-cell-change (lambda (r c v) (set! calls (+ calls 1)) (set! last (list r c v)))";
const FULL_CHANGE: &str = ":on-change (lambda (m) (set! calls (+ calls 1)) (set! last m))";

fn eval_lisp(editor: &mut Editor, expr: &str) -> String {
    crate::vm::format_lisp_value(&editor.runtime_mut().eval_str(expr).unwrap().unwrap())
}

fn matrix_menu_program(callback: &str) -> String {
    format!(
        r#"
    (def calls (state 0))
    (def last (state nil))
    (def parent-menu (state false))
    (effect-buffer "*panel*"
      (box :on-right-click (lambda (event) (set! parent-menu true))
        (matrix :rows 2 :cols 2 :width 20 :height 6
          :value (list (list 1 0) (list 0 0.5))
          {callback})))
    (effect-buffer "*sequencer*" (label "underlay"))
    (set-layout
      (list :rows :gap 0
        0.5 (list :buf "*panel*" :hide-status true)
        0.5 (list :buf "*sequencer*" :hide-status true)))
"#
    )
}

fn click_menu_item(editor: &mut Editor, text: &str) {
    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let item = find_menu_item(&layout, text).expect("menu item").clone();
    let col = item.rect.col + item.rect.width * 0.5;
    let row = item.rect.row + item.rect.height * 0.5;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        editor.handle_tiled_mouse_precise(mouse_event(kind, col as u16, row as u16), col, row, 0);
    }
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(editor, 60, 20);
}

#[test]
fn matrix_right_click_clear_resets_changed_cells_per_cell() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor_for(&matrix_menu_program(CELL_CHANGE));
    right_click_at(&mut editor, 5.0, 2.0);

    assert!(!eval_bool(&mut editor, "parent-menu"), "the matrix keeps the right-click");
    let entry = crate::widget_render::topmost_overlay().expect("stock matrix menu overlay");
    assert_eq!(entry.kind, crate::widget_render::OverlayKind::Modal);

    click_menu_item(&mut editor, "Clear");

    assert_eq!(
        eval_lisp(&mut editor, "calls"),
        "2",
        "one on-cell-change per non-default cell"
    );
    assert_eq!(
        eval_lisp(&mut editor, "last"),
        "(1 1 0)"
    );
    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    assert!(find_menu_item(&layout, "Clear").is_none(), "selecting Clear closes the menu");
}

#[test]
fn matrix_right_click_clear_sends_one_full_matrix_on_change() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor_for(&matrix_menu_program(FULL_CHANGE));
    right_click_at(&mut editor, 5.0, 2.0);
    click_menu_item(&mut editor, "Clear");

    assert_eq!(eval_lisp(&mut editor, "calls"), "1");
    assert_eq!(
        eval_lisp(&mut editor, "last"),
        "((0 0) (0 0))"
    );
    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    assert!(find_menu_item(&layout, "Clear").is_none(), "selecting Clear closes the menu");
}

#[test]
fn matrix_stock_menu_escape_closes_without_clearing() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor_for(&matrix_menu_program(CELL_CHANGE));
    right_click_at(&mut editor, 5.0, 2.0);
    assert!(editor.modal_is_open());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);

    assert_eq!(eval_lisp(&mut editor, "calls"), "0");
    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    assert!(find_menu_item(&layout, "Clear").is_none());
}

#[test]
fn context_menu_escape_closes_without_firing_items() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor();
    right_click_at(&mut editor, 6.0, 1.5);
    assert!(editor.modal_is_open(), "menu must gate keyboard input");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    assert!(
        !eval_bool(&mut editor, "menu-open"),
        "Escape must request close"
    );
    assert_eq!(eval_string(&mut editor, "selected"), "");
}

/// A modal whose body can open a context menu inside itself — the nested
/// modal-family stack Escape has to unwind one panel at a time.
const MODAL_WITH_CONTEXT_MENU_PROGRAM: &str = r#"
    (def modal-open (state true))
    (def menu-open (state false))
    (def menu-col (state 0))
    (def menu-row (state 0))
    (def selected (state ""))
    (def underlay-clicked (state false))
    (effect-buffer "*panel*"
      (modal :is-open modal-open
             :on-close (lambda () (set! modal-open false))
        (v-stack
          (box :width 30 :height 6
            :on-right-click (lambda (event)
              (set! menu-col (get event :col))
              (set! menu-row (get event :row))
              (set! menu-open true)))
          (context-menu :is-open menu-open
                        :anchor-col menu-col
                        :anchor-row menu-row
                        :on-close (lambda () (set! menu-open false))
            (menu-item "Rename"
              :on-select (lambda (event) (set! selected "rename")))))))
    (effect-buffer "*sequencer*"
      (button "underlay"
        :width 60
        :height 18
        :on-click (lambda (event) (set! underlay-clicked true))))
    (set-layout
      (list :rows :gap 0
        0.5 (list :buf "*panel*" :hide-status true)
        0.5 (list :buf "*sequencer*" :hide-status true)))
"#;

#[test]
fn escape_closes_the_context_menu_first_then_the_modal() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor_for(MODAL_WITH_CONTEXT_MENU_PROGRAM);
    register_active_layout_overlays(&mut editor);
    assert!(eval_bool(&mut editor, "modal-open"), "modal starts open");

    // Right-click a spot inside the modal panel to raise the context menu.
    let layout = editor.runtime.current_layout.clone().expect("panel layout");
    let target = find_widget_of_type(&layout, "box")
        .expect("modal body box")
        .clone();
    right_click_at(
        &mut editor,
        target.rect.col + target.rect.width * 0.5,
        target.rect.row + target.rect.height * 0.5,
    );
    assert!(eval_bool(&mut editor, "menu-open"), "right-click opens menu");

    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        !eval_bool(&mut editor, "menu-open"),
        "first escape closes the context menu"
    );
    assert!(
        eval_bool(&mut editor, "modal-open"),
        "first escape must leave the modal open"
    );
    assert_eq!(eval_string(&mut editor, "selected"), "");

    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    register_active_layout_overlays(&mut editor);
    eprintln!("region = {:?}", editor.active_region_range().is_some());
    eprintln!("completion = {:?}", editor.completion.is_some());
    eprintln!("minibuffer_input = {:?}", editor.minibuffer_input.is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        !eval_bool(&mut editor, "modal-open"),
        "second escape reaches the modal"
    );
}


#[test]
fn routed_input_does_not_relayout_at_a_non_reference_window_scale() {
    // eseq-pzp, the dominant cost. `border_width_px` is authored in the 2x
    // design-pixel space. Input routing insets the tile's layout viewport by
    // `ui_design_px(border_width_px)` (`metal_tile_content_viewport`), matching
    // what both backends draw and what `tile_content_border_insets` maps
    // pointer coordinates through; the frame builder used the raw value. At the
    // 2.0 reference scale `ui_px_scale()` is 1.0 and the two agree, which is why
    // only the wgpu shell — the one backend that reports a real scale factor —
    // ever saw it. At any other scale each routed event laid the tree out for
    // one viewport and the next frame laid it out again for the other: two full
    // relayouts per frame, on any buffer, with no scroll widget involved.
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(r#"(effect (box :width :fill :height :fill))"#)
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.active_leaf_mut().show_border = true;
    editor.active_leaf_mut().border_width_px = 2.0;
    editor.set_layout_cell_dimensions(10.0, 20.0);

    crate::widget_render::set_ui_scale_factor(1.0);
    let _ = crate::frame::build_tiled_render_frame_borderless(&mut editor, 40, 12);
    let frame_viewport = (
        editor.runtime.layout_cols_exact(),
        editor.runtime.layout_rows_exact(),
    );
    editor.runtime.drain_rendered_layouts();

    let _ = editor.handle_tiled_touchpad_scroll(6.0, 6.0, 0, 0.0, -40.0);
    let routed_viewport = (
        editor.runtime.layout_cols_exact(),
        editor.runtime.layout_rows_exact(),
    );
    let routed_relayouts = editor.runtime.drain_rendered_layouts().len();

    let _ = crate::frame::build_tiled_render_frame_borderless(&mut editor, 40, 12);
    let frame_relayouts = editor.runtime.drain_rendered_layouts().len();
    crate::widget_render::set_ui_scale_factor(crate::widget_render::UI_DESIGN_REFERENCE_SCALE);

    assert_eq!(
        routed_viewport, frame_viewport,
        "input routing and the frame builder must derive the same tile layout viewport"
    );
    assert_eq!(
        (routed_relayouts, frame_relayouts),
        (0, 0),
        "a routed event on an unchanged tree must not relayout, at any window scale"
    );
}

#[test]
fn meta_period_opens_qualified_definition_in_module_file() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let dir = std::env::temp_dir().join(format!(
        "eseqlisp-goto-qualified-definition-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    // Caller lives below the configured module root. Navigation must use
    // that root, not search relative to the caller's directory.
    let ui_dir = dir.join("ui");
    let effects_dir = ui_dir.join("effects");
    std::fs::create_dir_all(&effects_dir).unwrap();
    let module_path = ui_dir.join("seqv-track-params.lisp");
    let caller_path = effects_dir.join("panel.lisp");
    std::fs::write(
        &module_path,
        "(module eseq.seqv-track-params)\n(def seqv-param-name 1)\n",
    )
    .unwrap();
    std::fs::write(
        &caller_path,
        "(eseq.seqv-track-params/seqv-param-name)\n",
    )
    .unwrap();

    editor.runtime.set_module_load_path(vec![ui_dir]);
    editor.open_file_buffer(&caller_path).unwrap();
    editor.active_buffer_mut().cursor = (0, 30);

    editor.handle_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::ALT));

    assert_eq!(editor.active_buffer().path.as_ref(), Some(&std::fs::canonicalize(&module_path).unwrap()));
    assert_eq!(editor.active_buffer().cursor, (1, 5));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn module_navigation_follows_imports_overrides_and_unsaved_definitions() {
    use crate::hot_reload::ModuleLoadRoot;
    let dir = std::env::temp_dir().join(format!("eseqlisp-module-navigation-{}", std::process::id()));
    let local = dir.join("local");
    let factory = dir.join("factory");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::create_dir_all(&factory).unwrap();
    let doc = local.join("doc.lisp");
    let core = local.join("core.lisp");
    std::fs::write(&doc, "; header\n(module test.algo.doc)\n(import test.algo.core)\n(def tick 1)\n").unwrap();
    std::fs::write(&core, "(module test.algo.core)\n(def run 2)\n").unwrap();
    std::fs::write(factory.join("doc.lisp"), "(module test.algo.doc)\n(def tick 99)\n").unwrap();
    let mut runtime = Runtime::new();
    runtime.set_scoped_module_load_path(vec![
        ModuleLoadRoot { path: local, module_prefix: Some("test.algo".into()) },
        ModuleLoadRoot { path: factory.clone(), module_prefix: Some("test.algo".into()) },
    ]);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    // Even an open lower-priority module must not steal the jump.
    editor.open_file_buffer(&factory.join("doc.lisp")).unwrap();
    let caller = editor.open_scratch_buffer("*caller*", "(import test.algo.doc)\n(test.algo.doc/tick)");
    editor.set_active_buffer(caller);
    editor.active_buffer_mut().cursor = (0, 12);
    editor.goto_definition();
    assert_eq!(editor.active_buffer().path.as_ref(), Some(&std::fs::canonicalize(&doc).unwrap()));
    assert_eq!(editor.active_buffer().cursor, (1, 8));
    let doc_id = editor.active_buffer().id;
    editor.active_buffer_mut().cursor = (2, 14);
    editor.goto_definition();
    assert_eq!(editor.active_buffer().path.as_ref(), Some(&std::fs::canonicalize(&core).unwrap()));
    editor.pop_definition_mark();
    assert_eq!(editor.active_buffer().id, doc_id);
    assert_eq!(editor.active_buffer().cursor, (2, 14));
    // The open buffer is authoritative, including a moved, unsaved definition.
    editor.active_buffer_mut().lines.insert(3, "; unsaved edit".into());
    editor.active_buffer_mut().dirty = true;
    editor.pop_definition_mark();
    assert_eq!(editor.active_buffer().id, caller);
    assert_eq!(editor.active_buffer().cursor, (0, 12));
    editor.active_buffer_mut().cursor = (1, 10);
    editor.goto_definition();
    assert_eq!(editor.active_buffer().id, doc_id);
    assert_eq!(editor.active_buffer().cursor, (4, 5));
    assert!(editor.active_buffer().dirty);
    assert!(!std::fs::read_to_string(&doc).unwrap().contains("unsaved edit"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn module_navigation_legacy_resolution_does_not_evaluate_source() {
    let dir = std::env::temp_dir().join(format!("eseqlisp-module-navigation-legacy-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("doc.lisp");
    std::fs::write(&path, "(module eseq.doc)\n(navigation-side-effect)\n(def tick 1)\n").unwrap();
    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = calls.clone();
    let mut runtime = Runtime::new();
    runtime.set_load_root(dir.clone());
    runtime.register_native("navigation-side-effect", move |_, _| {
        observed.set(observed.get() + 1);
        Ok(Value::Nil)
    });
    let mut editor = Editor::new(runtime, EditorConfig::default());
    let caller = editor.open_scratch_buffer("*caller*", "(import eseq.doc)");
    editor.set_active_buffer(caller);
    editor.active_buffer_mut().cursor = (0, 10);
    editor.goto_definition();
    assert_eq!(editor.active_buffer().path.as_ref(), Some(&std::fs::canonicalize(&path).unwrap()));
    assert_eq!(calls.get(), 0, "navigation must not import the module");
    editor.runtime.eval_str("(import eseq.doc)").unwrap();
    assert_eq!(calls.get(), 1, "navigation must not mark the module as already imported");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn module_navigation_rejects_fake_imports_and_unrelated_definitions() {
    let dir = std::env::temp_dir().join(format!("eseqlisp-module-navigation-errors-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("doc.lisp"), "(module test.algo.doc)\n(def other 1)\n").unwrap();
    let mut runtime = Runtime::new();
    runtime.set_scoped_module_load_path(vec![crate::hot_reload::ModuleLoadRoot {
        path: dir.clone(), module_prefix: Some("test.algo".into()),
    }]);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*unrelated*", "(def tick 42)");
    for text in [
        "; (import test.algo.doc)",
        "\"(import test.algo.doc)\"",
        "'(import test.algo.doc)",
        "(def example '(import test.algo.doc))",
        "(import test.algo.missing)",
        "(test.algo.doc/tick)",
    ] {
        let id = editor.open_scratch_buffer("*navigation-case*", text);
        editor.set_active_buffer(id);
        editor.active_buffer_mut().cursor = (0, text.find("test.algo").unwrap() + 2);
        let cursor = editor.active_buffer().cursor;
        editor.goto_definition();
        assert_eq!(editor.active_buffer().id, id, "{text}");
        assert_eq!(editor.active_buffer().cursor, cursor);
        assert!(editor.jump_stack.is_empty());
    }
    // Multiline imports, comments between tokens, and repeated imports work.
    let id = editor.open_scratch_buffer("*imports*", "(import test.algo.doc)\n(import ; comment\n  test.algo.doc :as d)\n(def unfinished");
    editor.set_active_buffer(id);
    editor.active_buffer_mut().cursor = (2, 5);
    editor.goto_definition();
    assert_eq!(editor.active_buffer().cursor, (0, 8));
    assert_ne!(editor.active_buffer().id, id);
    std::fs::remove_dir_all(dir).unwrap();
}

// ── Hidden-cursor infinite drag (eseq-c3xk.1) ────────────────────────────────

/// The four value widgets opt into the hidden-cursor drag; ordinary sliders do
/// not (they are absolute-position widgets, so hiding the pointer would strand
/// the user's reference point).
#[test]
fn hidden_drag_opt_in_covers_knobs_and_number_pickers_only() {
    for widget_type in [
        "knob",
        "inline-knob",
        "knob-number",
        "knob-number-mod-range",
        "knob-number-mod-dot",
        "number-picker",
        "number-picker-tri",
        "number-picker-slider",
    ] {
        assert!(
            crate::widget_render::widget_hidden_drag(widget_type),
            "{widget_type} should opt into hidden-cursor drag"
        );
    }
    for widget_type in ["hslider", "slider", "button", "label"] {
        assert!(
            !crate::widget_render::widget_hidden_drag(widget_type),
            "{widget_type} must not opt into hidden-cursor drag"
        );
    }
}

/// A press on a hidden-drag widget arms the flag the app loop uses to hide and
/// lock the pointer, and the release disarms it.
#[test]
fn hidden_drag_gesture_flag_tracks_the_pointer_gesture() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0))
                (effect
                  (knob-number
                    :min -1000 :max 1000
                    :drag-cells 100
                    :value level
                    :on-change |v| (set! level v)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);
    editor.update_tile_rects(40, 10);

    assert!(!editor.hidden_drag_gesture_active());
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        1.5,
        1.5,
        0,
    );
    assert!(
        editor.hidden_drag_gesture_active(),
        "pressing a knob-number should arm the hidden-cursor drag"
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 1),
        1.5,
        1.5,
        0,
    );
    assert!(
        !editor.hidden_drag_gesture_active(),
        "releasing must disarm it so the pointer is restored"
    );
}

/// The virtual pointer of a hidden drag walks far past the window; the editor
/// must keep dispatching those out-of-bounds drags to the gesture's widget.
#[test]
fn knob_number_drag_keeps_changing_past_window_bounds() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0))
                (effect
                  (knob-number
                    :min -1000 :max 1000
                    :drag-cells 100
                    :value level
                    :on-change |v| (set! level v)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);
    editor.update_tile_rects(40, 10);

    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        1.5,
        1.5,
        0,
    );
    // Inside the window.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 1, 5),
        1.5,
        5.5,
        0,
    );
    let near = numeric_state(&mut editor, "level");
    assert!(near < 0.0, "dragging down should lower the value: {near}");

    // Far below the 10-row viewport: only the hidden-drag virtual pointer can
    // reach here, and the editor must still route it to the gesture's widget.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 1, 60),
        1.5,
        61.5,
        0,
    );
    let far = numeric_state(&mut editor, "level");
    assert!(
        far < near,
        "out-of-bounds drag must keep moving the knob: {far} vs {near}"
    );
}

/// A `box` wrapping a composite control (a fader handle beside its meter) opts
/// into the same hidden-cursor drag with `:hidden-drag`, takes focus as one
/// region, and — given the press position — nudges its value from where it
/// was instead of jumping to the pointer.
#[test]
fn hidden_drag_box_is_one_focusable_relative_drag_region() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 0.75))
                (def press nil)
                (effect
                  (box :key "fader" :width 4 :height 4
                    :capture-pointer true :hidden-drag true
                    :focusable true :focus-decoration :corners
                    :on-mouse-down (lambda (e) (set! press (dict :level level :row e.row)))
                    :on-drag (lambda (e)
                      (set! level (- (get press :level)
                                     (/ (- e.row (get press :row)) 4))))
                    (label "meter")))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);
    editor.update_tile_rects(40, 10);

    assert!(!editor.hidden_drag_gesture_active());
    // Press near the bottom of the box: an absolute fader would drop to ~0.1.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 3),
        1.5,
        3.5,
        0,
    );
    assert!(
        editor.hidden_drag_gesture_active(),
        "pressing a :hidden-drag box should arm the hidden-cursor drag"
    );
    assert_eq!(numeric_state(&mut editor, "level"), 0.75, "a press must not move the value");
    let focused = editor
        .focused_widget_node()
        .expect("the press focuses the box");
    assert_eq!(focused.widget_type, "box");

    // One row down, far outside the box horizontally and vertically later.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 1, 4),
        1.5,
        4.5,
        0,
    );
    assert_eq!(numeric_state(&mut editor, "level"), 0.5);
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 30, 60),
        30.5,
        5.5,
        0,
    );
    assert_eq!(
        numeric_state(&mut editor, "level"),
        0.25,
        "the drag stays with the box past its bounds"
    );

    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 5),
        1.5,
        5.5,
        0,
    );
    assert!(!editor.hidden_drag_gesture_active());
}

#[test]
fn grab_pointer_in_mouse_down_hides_immediately_and_preserves_double_click() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def dragged (state 0))
                (def dbl-count (state 0))
                (effect
                  (box :key "step" :width 4 :height 4
                    :on-mouse-down (lambda (e) (unless e.shift (grab-pointer true)))
                    :on-drag (lambda (e) (set! dragged (+ dragged 1)))
                    :on-mouse-up (lambda (e) nil)
                    :on-double-click (lambda (e) (set! dbl-count (+ dbl-count 1)))
                    (label "0")))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);
    editor.update_tile_rects(40, 10);

    assert!(!editor.hidden_drag_gesture_active());
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        1.5,
        1.5,
        0,
    );
    assert!(
        editor.hidden_drag_gesture_active(),
        "(grab-pointer true) in :on-mouse-down should hide the pointer immediately on press"
    );

    // Drag far outside the box: capture-pointer keeps delivering to this box.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 30, 30),
        30.5,
        30.5,
        0,
    );
    assert_eq!(numeric_state(&mut editor, "dragged"), 1.0);

    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 1),
        1.5,
        1.5,
        0,
    );
    assert!(!editor.hidden_drag_gesture_active());

    // Rapid second click at the same spot triggers :on-double-click without re-hiding.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 1),
        1.5,
        1.5,
        0,
    );
    assert_eq!(numeric_state(&mut editor, "dbl-count"), 1.0);
    assert!(
        !editor.hidden_drag_gesture_active(),
        "double-click should not start a hidden drag gesture"
    );
}

/// A number picker's default travel is "distance to the content-area top",
/// which a virtual pointer has no notion of. Under a hidden drag it uses the
/// fixed `HIDDEN_DRAG_ROWS` travel instead, and keeps responding past the
/// window edge.
#[test]
fn number_picker_hidden_drag_uses_fixed_travel_past_window_bounds() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def level (state 100))
                (effect
                  (number-picker
                    :min 0 :max 100 :decimals 0
                    :width 8 :height 1.4
                    :value level
                    :on-change |v| (set! level v)))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);
    editor.update_tile_rects(40, 10);

    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 0),
        1.5,
        0.5,
        0,
    );
    assert!(editor.hidden_drag_gesture_active());

    // Four rows down. The picker sits at the top of the content area, so the
    // legacy `start_row.max(5.0)` travel would give 20; the fixed 8-row
    // hidden-drag travel gives 50.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 1, 4),
        1.5,
        4.5,
        0,
    );
    let mid = numeric_state(&mut editor, "level");
    assert!(
        (mid - 50.0).abs() < 0.01,
        "hidden drag should use the fixed 8-row travel, got {mid}"
    );

    // Far past the bottom of the 10-row viewport.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Drag(MouseButton::Left), 1, 40),
        1.5,
        40.5,
        0,
    );
    let far = numeric_state(&mut editor, "level");
    assert!(
        far < mid,
        "out-of-bounds drag must keep moving the picker: {far} vs {mid}"
    );
}

fn numeric_state(editor: &mut Editor, name: &str) -> f64 {
    match editor.runtime.eval_str(name).unwrap().unwrap() {
        Value::Number(n) => n,
        other => panic!("expected numeric state for {name}, got {other:?}"),
    }
}

#[test]
fn timeline_placement_click_reaches_callback_once() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.runtime.eval_str(r#"
        (defstate placing true)
        (def placed '())
        (effect (timeline :width 64 :height 3 :header-height 0 :sidebar-width 0
          :view-duration 64 :snap 4 :snap-mode :floor
          :placement-active (if placing 1 0)
          :on-action (lambda (event)
            (if (= (get event :type) :place-item)
              (do (set! placed (cons (get event :time) placed)) (set! placing false)) nil))))
    "#).unwrap();
    editor.refresh_runtime_side_effects();
    editor.set_layout_viewport(80, 20);
    editor.widget_layout().unwrap();
    for kind in [MouseEventKind::Moved, MouseEventKind::Down(MouseButton::Left),
                 MouseEventKind::Up(MouseButton::Left)] {
        editor.handle_mouse_precise(mouse_event(kind, 10, 1), 0, 0, 80, 20, 10.0, 1.0);
    }
    assert_eq!(editor.runtime.eval_str("(len placed)").unwrap(), Some(Value::Number(1.0)));
    assert_eq!(editor.runtime.eval_str("(nth placed 0)").unwrap(), Some(Value::Number(8.0)));
    assert_eq!(editor.runtime.eval_str("placing").unwrap(), Some(Value::Bool(false)));
}


#[test]
fn context_menu_nested_hover_keyboard_and_leaf_selection() {
    let _overlay_guard = OverlayClearGuard;
    let program = CONTEXT_MENU_PROGRAM.replace(
        "(menu-item \"Delete\"\n            :on-select (lambda (event) (set! selected \"delete\")))",
        r#"(menu-item "Branch" :key "branch"
            (menu-item "Disabled" :disabled true (menu-item "Hidden"))
            (menu-item "Current" :checked true :on-select (lambda (event) (set! selected "current")))
            (menu-item "Deep" :key "deep"
              (menu-item "Leaf" :on-select (lambda (event) (set! selected "leaf")))))"#,
    );
    assert!(program.contains("Branch"));
    let mut editor = context_menu_two_tile_editor_for(&program);
    right_click_at(&mut editor, 50.0, 2.5);
    let layout = editor.runtime.current_layout.clone().unwrap();
    assert!(find_menu_item(&layout, "Leaf").is_none());
    let parent = find_menu_item(&layout, "Branch").unwrap().clone();
    let col = parent.rect.col + parent.rect.width * 0.5;
    let row = parent.rect.row + parent.rect.height * 0.5;
    editor.handle_tiled_mouse_precise(mouse_event(MouseEventKind::Moved, col as u16, row as u16), col, row, 0);
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    register_active_layout_overlays(&mut editor);
    let layout = editor.runtime.current_layout.clone().unwrap();
    let current = find_menu_item(&layout, "Current").expect("hover opens child panel").clone();
    assert!(current.rect.width.is_finite() && current.rect.width > 0.0);
    assert!(current.rect.height.is_finite() && current.rect.height > 0.0);
    assert!(current.rect.col >= 0.0 && current.rect.col + current.rect.width <= 60.01);
    assert!(current.rect.row >= 0.0 && current.rect.row + current.rect.height <= 20.01);
    assert!(find_menu_item(&layout, "Hidden").is_none());
    // Right enters the first enabled child; Down selects the deeper branch.
    editor.set_focused_widget(find_menu_item(&layout, "Branch").unwrap().clone());
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let layout = editor.runtime.current_layout.clone().unwrap();
    assert!(find_menu_item(&layout, "Leaf").is_some());
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(eval_bool(&mut editor, "menu-open"));
    assert!(find_menu_item(&editor.runtime.current_layout.clone().unwrap(), "Leaf").is_none());
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    register_active_layout_overlays(&mut editor);
    let layout = editor.runtime.current_layout.clone().unwrap();
    let leaf = find_menu_item(&layout, "Leaf").unwrap();
    let col = leaf.rect.col + leaf.rect.width * 0.5;
    let row = leaf.rect.row + leaf.rect.height * 0.5;
    editor.handle_tiled_mouse_precise(mouse_event(MouseEventKind::Down(MouseButton::Left), col as u16, row as u16), col, row, 0);
    assert_eq!(eval_string(&mut editor, "selected"), "leaf");
    assert!(!eval_bool(&mut editor, "menu-open"));
    assert!(!eval_bool(&mut editor, "underlay-clicked"));
    right_click_at(&mut editor, 4.0, 2.0);
    assert!(find_menu_item(&editor.runtime.current_layout.clone().unwrap(), "Current").is_none(), "reopen starts collapsed");
}

/// The mixer's strip menu: a context menu that is itself the root of a
/// `subtree`, after a widget whose presence shifts the subtree's path. A
/// partial relayout keeps a subtree root's old stable id where a full one
/// takes the tree's, so the menu changes identity while it is open; its open
/// submenu must still close on hovering another row, and not outlive the menu.
#[test]
fn context_menu_submenu_in_a_subtree_root_menu_does_not_stay_latched() {
    let _overlay_guard = OverlayClearGuard;
    const PROGRAM: &str = r#"
        (def menu-open (state false))
        (def menu-col (state 0))
        (def menu-row (state 0))
        (effect-buffer "*panel*"
          (v-stack
            (box :width 58 :height 3
              :on-right-click (lambda (event)
                (set! menu-col (get event :col))
                (set! menu-row (get event :row))
                (set! menu-open true)))
            (subtree :key "strip-menu"
              (apply context-menu :is-open menu-open
                :anchor-col menu-col :anchor-row menu-row
                :on-close (lambda () (set! menu-open false))
                (if menu-open
                  (list
                    (menu-item "Rename" :key "rename" :on-select (lambda (event) nil))
                    (menu-item "Branch" :key "branch"
                      (menu-item "Leaf" :key "leaf"
                        :on-select (lambda (event) (set! menu-open false)))))
                  (list))))))
        (effect-buffer "*sequencer*" (button "underlay" :width 60 :height 18))
        (set-layout
          (list :rows :gap 0
            0.5 (list :buf "*panel*" :hide-status true)
            0.5 (list :buf "*sequencer*" :hide-status true)))
    "#;
    fn hover(editor: &mut Editor, text: &str) {
        let layout = editor.runtime.current_layout.clone().unwrap();
        let rect = find_menu_item(&layout, text).unwrap_or_else(|| panic!("{text} row")).rect;
        let (col, row) = (rect.col + rect.width * 0.5, rect.row + rect.height * 0.5);
        editor.handle_tiled_mouse_precise(mouse_event(MouseEventKind::Moved, col as u16, row as u16), col, row, 0);
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(editor, 60, 20);
        register_active_layout_overlays(editor);
    }
    fn leaf_shown(editor: &Editor) -> bool {
        find_menu_item(editor.runtime.current_layout.as_deref().unwrap(), "Leaf").is_some()
    }
    let mut editor = context_menu_two_tile_editor_for(PROGRAM);
    for opening in 0..3 {
        right_click_at(&mut editor, 20.0, 2.5);
        assert!(eval_bool(&mut editor, "menu-open"));
        assert!(!leaf_shown(&editor), "opening {opening} starts collapsed");
        hover(&mut editor, "Branch");
        assert!(leaf_shown(&editor), "opening {opening}: hover opens the submenu");
        hover(&mut editor, "Rename");
        assert!(!leaf_shown(&editor), "opening {opening}: hovering another row closes it");
        hover(&mut editor, "Branch");
        click_menu_item(&mut editor, "Leaf");
        register_active_layout_overlays(&mut editor);
        assert!(!eval_bool(&mut editor, "menu-open"));
    }
}

#[test]
fn context_menu_long_submenu_scrolls_and_keyboard_reaches_last_choice() {
    let _overlay_guard = OverlayClearGuard;
    let program = CONTEXT_MENU_PROGRAM.replace(
        "(menu-item \"Delete\"\n            :on-select (lambda (event) (set! selected \"delete\")))",
        r#"(menu-item "Branch" :key "long-branch"
            (each (range 0 40) |i|
              (menu-item (str i) :key (str "choice-" i)
                :on-select (lambda (event) (set! selected (str i))))))"#,
    );
    let mut editor = context_menu_two_tile_editor_for(&program);
    right_click_at(&mut editor, 50.0, 2.5);
    let layout = editor.runtime.current_layout.clone().unwrap();
    let parent = find_menu_item(&layout, "Branch").unwrap();
    let col = parent.rect.col + parent.rect.width * 0.5;
    let row = parent.rect.row + parent.rect.height * 0.5;
    // Opening is valid before a renderer has registered the first overlay.
    crate::widget_render::clear_overlay();
    for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
        editor.handle_mouse_precise(mouse_event(kind, col as u16, row as u16), 0, 0, 60, 10, col, row);
    }
    register_active_layout_overlays(&mut editor);
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let layout = editor.runtime.current_layout.clone().unwrap();
    assert!(find_menu_item(&layout, "39").is_none());
    let bottom = find_menu_item(&layout, "Branch").unwrap().children.last().unwrap();
    let col = bottom.rect.col + bottom.rect.width * 0.5;
    let row = bottom.rect.row + bottom.rect.height * 0.5;
    editor.handle_tiled_mouse_precise(mouse_event(MouseEventKind::ScrollDown, col as u16, row as u16), col, row, 0);
    assert!(find_menu_item(&editor.runtime.current_layout.clone().unwrap(), "0").is_none());
    editor.handle_tiled_mouse_precise(mouse_event(MouseEventKind::ScrollUp, col as u16, row as u16), col, row, 0);
    assert!(find_menu_item(&editor.runtime.current_layout.clone().unwrap(), "0").is_some());
    for _ in 0..39 { editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)); }
    let layout = editor.runtime.current_layout.clone().unwrap();
    let last = find_menu_item(&layout, "39").expect("keyboard scrolls to last choice");
    assert!(last.rect.row + last.rect.height <= 20.01);
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(eval_string(&mut editor, "selected"), "39");
    assert!(!eval_bool(&mut editor, "menu-open"));
    register_active_layout_overlays(&mut editor);
    right_click_at(&mut editor, 4.0, 2.0);
    let layout = editor.runtime.current_layout.clone().unwrap();
    editor.set_focused_widget(find_menu_item(&layout, "Branch").unwrap().clone());
    editor.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(find_menu_item(&editor.runtime.current_layout.clone().unwrap(), "0").is_some(), "reopen resets scrolling");
}

/// A package channel strip (the `~/.eseq.d` autechre mixer) reads
/// `(nth (or APP.field (list)) i)` inside a keyed subtree, living in a visible
/// *inactive* tile (the mixer sits beside the fx panel, which holds focus).
/// Republishing the list of device dicts, and growing the outer list, must
/// rerun the strip and land in the inactive tile's cached layout.
#[test]
fn subtree_device_strip_in_inactive_tile_reruns_when_reactive_list_grows() {
    fn label_texts(node: &crate::layout::LayoutNode, out: &mut Vec<String>) {
        if node.widget_type == "label" {
            if let Some(Value::String(text)) = node.props.get("text") {
                out.push(text.clone());
            }
        }
        for child in &node.children {
            label_texts(child, out);
        }
    }
    fn chains(entries: &[&[(&str, bool)]]) -> Value {
        Value::List(
            entries
                .iter()
                .map(|track| {
                    Rc::new(RefCell::new(Value::List(
                        track
                            .iter()
                            .map(|(name, enabled)| {
                                let mut map = std::collections::HashMap::new();
                                map.insert(
                                    "name".to_string(),
                                    Rc::new(RefCell::new(Value::String(name.to_string()))),
                                );
                                map.insert(
                                    "enabled".to_string(),
                                    Rc::new(RefCell::new(Value::Bool(*enabled))),
                                );
                                Rc::new(RefCell::new(Value::Map(map)))
                            })
                            .collect(),
                    )))
                })
                .collect(),
        )
    }
    let mut runtime = Runtime::new();
    runtime.register_reactive(
        "APP",
        vec![
            ("track-names", Value::List(vec![
                Rc::new(RefCell::new(Value::String("a".into()))),
                Rc::new(RefCell::new(Value::String("b".into()))),
            ])),
            ("track-device-chains", chains(&[&[("Space Echo", true)], &[]])),
        ],
        true,
    );
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(80, 20);
    editor.update_tile_rects(80, 20);
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def device-row (key name enabled)
              (box :key key :width :fill :height 1
                :on-click (lambda (e) (if name (str "open " name) nil))
                (label (if name name "") :width 8 :font-size 9)))
            (def device-strip (key devices open)
              (v-stack :gap 0.08 :width 10
                (each (range 0 3) |row|
                  (let ((device (nth devices row)))
                    (device-row (str key "-dev-" row)
                      (if device (get device :name) nil)
                      (if device (get device :enabled) false))))))
            (def track-cell (i)
              (let ((devices (nth (or APP.track-device-chains (list)) i)))
                (box :key (str "au-track-" i) :width 12 :height 5
                  (device-strip (str "au-track-" i) devices (lambda (d) d)))))
            (effect-buffer "*strip*"
              (h-stack
                (each (range 0 (len APP.track-names)) |i idx|
                  (subtree :key (str "au-track-sub-" i) (track-cell i)))))
            (split-window-right "*strip*")
            "#,
        )
        .expect("build strip");
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(80, 20);
    editor.sync_reactive_bindings_for_visible_layouts();

    let strip_idx = editor
        .buffers
        .iter()
        .position(|buffer| buffer.name == "*strip*")
        .unwrap();
    let strip_leaf_id = editor
        .tile_root
        .leaf_ids()
        .into_iter()
        .filter_map(|tile_id| editor.tile_root.find_leaf(tile_id))
        .find(|leaf| leaf.buffer_idx == strip_idx)
        .unwrap()
        .id;
    assert_ne!(strip_leaf_id, editor.active_tile, "strip must sit in an inactive tile");
    let leaf_labels = |editor: &Editor| {
        let leaf = editor.tile_root.find_leaf(strip_leaf_id).unwrap();
        let mut out = Vec::new();
        label_texts(leaf.cached_layout.as_ref().expect("cached inactive layout"), &mut out);
        out
    };
    assert_eq!(leaf_labels(&editor), vec!["Space Echo", "", "", "", "", ""]);

    editor.runtime_mut().set_reactive(
        "APP",
        "track-device-chains",
        chains(&[&[("Space Echo", true)], &[("808 Kick", true), ("Reverb", false)]]),
    );
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(80, 20);
    assert_eq!(
        leaf_labels(&editor),
        vec!["Space Echo", "", "", "808 Kick", "Reverb", ""],
        "inactive tile must show the republished chain"
    );

    editor.runtime_mut().set_reactive(
        "APP",
        "track-names",
        Value::List(vec![
            Rc::new(RefCell::new(Value::String("a".into()))),
            Rc::new(RefCell::new(Value::String("b".into()))),
            Rc::new(RefCell::new(Value::String("c".into()))),
        ]),
    );
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(80, 20);
    editor.runtime_mut().set_reactive(
        "APP",
        "track-device-chains",
        chains(&[
            &[("Space Echo", true)],
            &[("808 Kick", true), ("Reverb", false)],
            &[("Digiwave", true)],
        ]),
    );
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(80, 20);
    assert_eq!(
        leaf_labels(&editor),
        vec!["Space Echo", "", "", "808 Kick", "Reverb", "", "Digiwave", "", ""],
        "new track's subtree in the inactive tile must pick up the later chain"
    );
}

/// `(select-window-for name)` focuses the tile showing `name`, after a
/// `set-layout` queued in the same eval (the *processes* dock's edit button,
/// docs/expr-process-spec.md §7); an unknown name leaves focus alone.
#[test]
fn select_window_for_focuses_the_tile_after_a_queued_layout() {
    let mut editor = editor_with_tabbed_buffers();
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (effect-buffer "*left-pane*" (label "left"))
            (effect-buffer "*right-pane*" (label "right"))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (do
              (set-layout (list :cols 0.5 "*left-pane*" 0.5 "*right-pane*"))
              (select-window-for "*right-pane*"))
            "#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.active_buffer().name, "*right-pane*");

    editor
        .runtime_mut()
        .eval_str(r#"(select-window-for "*no-such-buffer*")"#)
        .unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.active_buffer().name, "*right-pane*");
}

#[test]
fn context_menu_opened_from_inactive_tile_hover_moves_the_highlight() {
    // Right-clicking a panel whose tile is not active opens its menu; hovering
    // another row must move the single highlight there, not leave the first
    // row painted as keyboard focus alongside the hovered one.
    let _overlay_guard = OverlayClearGuard;
    let mut editor = context_menu_two_tile_editor();
    assert!(editor.switch_active_tile_to_buffer_named("*sequencer*"));
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    right_click_at(&mut editor, 6.0, 1.5);
    assert!(eval_bool(&mut editor, "menu-open"));
    // Register the panel's menu overlay as the live render does for every
    // visible tile, then hand activity back to the sequencer.
    assert!(editor.switch_active_tile_to_buffer_named("*panel*"));
    register_active_layout_overlays(&mut editor);
    let entry = crate::widget_render::topmost_overlay().expect("context menu overlay entry");
    assert!(editor.switch_active_tile_to_buffer_named("*sequencer*"));
    crate::widget_render::push_overlay(entry);

    // The panel tile stays inactive, so its menu lives in its cached layout.
    let panel_layout = |editor: &Editor| {
        let idx = editor.buffers.iter().position(|b| b.name == "*panel*").unwrap();
        editor.tile_root.find_leaf_by_buffer_idx(idx).unwrap().cached_layout.clone().expect("panel layout")
    };
    let layout = panel_layout(&editor);
    let delete = find_menu_item(&layout, "Delete").expect("Delete item").clone();
    let col = delete.rect.col + delete.rect.width * 0.5;
    let row = delete.rect.row + delete.rect.height * 0.5;
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Moved, col.floor() as u16, row.floor() as u16),
        col, row, 0,
    );
    let layout = panel_layout(&editor);
    let rename = find_menu_item(&layout, "Rename").expect("Rename item").widget_id;
    let delete = find_menu_item(&layout, "Delete").expect("Delete item").widget_id;
    let focused: Vec<_> = editor.tile_root.leaf_ids().into_iter()
        .filter_map(|id| editor.tile_root.find_leaf(id).and_then(|leaf| leaf.focused_widget_id))
        .collect();
    assert!(!focused.contains(&rename), "Rename must not stay focused: {focused:?} (rename {rename}, delete {delete})");
    assert!(focused.contains(&delete), "hovered Delete must be focused: {focused:?}");
}

/// The context menu of [`CONTEXT_MENU_PROGRAM`], rendered by its own
/// `subtree` only while open, with a widget after it (eseq-0l17.27).
const SUBTREE_CONTEXT_MENU_PROGRAM: &str = r#"
    (def menu-open (state false))
    (def menu-col (state 0))
    (def menu-row (state 0))
    (def selected (state ""))
    (def underlay-clicked (state false))
    (def menu-view ()
      (if (not menu-open)
        (box :width 1 :height 1)
        (context-menu :is-open menu-open
                      :anchor-col menu-col
                      :anchor-row menu-row
                      :on-close (lambda () (set! menu-open false))
          (menu-item "Rename" :shortcut "cmd-R"
            :on-select (lambda (event) (set! selected "rename")))
          (menu-separator)
          (menu-item "Delete"
            :on-select (lambda (event) (set! selected "delete"))))))
    (effect-buffer "*panel*"
      (v-stack
        (box :width 58 :height 3
          :on-right-click (lambda (event)
            (set! menu-col (get event :col))
            (set! menu-row (get event :row))
            (set! menu-open true)))
        (subtree :key :menu (menu-view))
        (button "after" :width 10 :height 1)))
    (effect-buffer "*sequencer*"
      (button "underlay"
        :width 60
        :height 18
        :on-click (lambda (event) (set! underlay-clicked true))))
    (set-layout
      (list :rows :gap 0
        0.5 (list :buf "*panel*" :hide-status true)
        0.5 (list :buf "*sequencer*" :hide-status true)))
"#;

/// eseq-0l17.27: a context menu opened in a tile keeps its first item's
/// focus highlight while another tile is active. Only the active tile's
/// focus followed relayouts, so once the menu's tile went inactive and
/// was laid out afresh with new widget ids, its focus named an id the new
/// layout no longer gave the item and the menu painted no highlight.
#[test]
fn a_context_menu_in_an_inactive_tile_keeps_its_focus_across_relayouts() {
    let _overlay_guard = OverlayClearGuard;
    for program in [CONTEXT_MENU_PROGRAM, SUBTREE_CONTEXT_MENU_PROGRAM] {
        // Labels ahead of the menu while `extra` holds: showing them shifts
        // the ids of every widget after it.
        let program = program.replace(
            "    (effect-buffer \"*panel*\"\n      (v-stack\n",
            "    (def extra (state false))\n    (effect-buffer \"*panel*\"\n      (v-stack\n        (if extra (v-stack (label \"a\") (label \"b\")) (box :width 1 :height 1))\n",
        );
        assert!(program.contains("(if extra"));
        let mut editor = context_menu_two_tile_editor_for(&program);
        editor
            .runtime_mut()
            .eval_str("(set! menu-col 6) (set! menu-row 1) (set! menu-open true)")
            .unwrap();
        editor.refresh_runtime_side_effects();
        let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
        let focused = editor.focused_widget_node().expect("the menu takes focus");
        assert_eq!(focused.widget_type, "menu-item");
        let panel_tile = editor.active_tile;
        assert!(editor.switch_active_tile_to_buffer_named("*sequencer*"));
        // The menu's tile re-renders while inactive, with new widget ids.
        editor.runtime_mut().eval_str("(set! extra true)").unwrap();
        editor.refresh_runtime_side_effects();
        let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
        let panel = frame
            .tiles
            .iter()
            .find(|tile| tile.tile_id == panel_tile)
            .expect("panel tile");
        let layout = panel.frame.widget_layout.as_ref().expect("panel layout");
        let rename = find_menu_item(layout, "Rename").expect("the menu is open");
        assert_eq!(
            panel.frame.focused_widget_id,
            Some(rename.widget_id),
            "the inactive tile's focus follows its relayout"
        );
        crate::widget_render::clear_overlay();
    }
}

#[test]
fn removed_natives_fail_with_their_hint_and_stay_out_of_completion() {
    let mut runtime = Runtime::new();
    runtime.register_native("kept-native", |_args, _ctx| Ok(Value::Nil));
    // Populate the cache first: registering a removed native refreshes it.
    runtime.completion_symbols();
    runtime.register_removed_natives([("old-native", "old-native was removed; use new-native")]);
    let symbols = runtime.completion_symbols();
    assert!(symbols.iter().any(|name| name == "kept-native"));
    assert!(!symbols.iter().any(|name| name == "old-native"), "removed names are not completed");
    assert!(runtime.is_removed_native("old-native"));
    assert!(!runtime.completion_metadata().contains_key("old-native"), "no docs");
    runtime.take_status_message();
    let _ = runtime.eval_str("(old-native 1)");
    let status = runtime.take_status_message().unwrap_or_default();
    assert!(status.contains("old-native was removed; use new-native"), "{status}");
}

#[test]
fn held_button_shows_pressed_until_drag_off_and_still_clicks_on_mouse_down() {
    use crate::widget_render::button_press::{press_amount, press_held, reset_press_state};
    fn find_button(node: &crate::layout::LayoutNode) -> Option<crate::layout::LayoutNode> {
        if node.widget_type == "button" {
            return Some(node.clone());
        }
        node.children.iter().find_map(find_button)
    }
    reset_press_state();
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor
        .runtime_mut()
        .eval_str(
            r#"
            (def clicks (state 0))
            (effect
              (box :width 30 :height 6
                (button :text (if (> clicks 0) "Again" "Go") :width 10
                  :on-click |e| (set! clicks (+ clicks 1)))))
            "#,
        )
        .expect("build button");
    editor.refresh_runtime_side_effects();
    editor.active_buffer_mut().view_mode = super::ViewMode::UiOnly;
    editor.set_layout_viewport(30, 8);
    let button = find_button(&editor.widget_layout().expect("layout")).expect("button");
    let (col, row) = (button.rect.col + 2.0, button.rect.row + 0.5);
    let send = |editor: &mut Editor, kind: MouseEventKind, col: f32, row: f32| {
        editor.handle_mouse_precise(mouse_event(kind, col as u16, row as u16), 0, 0, 30, 8, col, row);
    };
    let pressed_now = |editor: &Editor| {
        let button = find_button(&editor.widget_layout().expect("layout")).expect("button");
        // Far past any fade: only a held, pointer-inside press reads 1.0.
        press_amount(&button, 1.0e6)
    };

    send(&mut editor, MouseEventKind::Down(MouseButton::Left), col, row);
    assert_eq!(editor.runtime_mut().eval_str("clicks"), Ok(Some(Value::Number(1.0))));
    assert_eq!(pressed_now(&editor), 1.0, "the re-rendered button shows the press");

    send(&mut editor, MouseEventKind::Drag(MouseButton::Left), 28.0, 7.5);
    assert!(press_held());
    assert_eq!(pressed_now(&editor), 0.0, "dragging off un-presses");

    send(&mut editor, MouseEventKind::Drag(MouseButton::Left), col, row);
    assert_eq!(pressed_now(&editor), 1.0, "dragging back re-presses");

    send(&mut editor, MouseEventKind::Drag(MouseButton::Left), 28.0, 7.5);
    send(&mut editor, MouseEventKind::Up(MouseButton::Left), 28.0, 7.5);
    assert!(!press_held());
    assert_eq!(pressed_now(&editor), 0.0);
    assert_eq!(
        editor.runtime_mut().eval_str("clicks"),
        Ok(Some(Value::Number(1.0))),
        "release (inside or out) never adds a click"
    );
}

/// Theme pick (the theme editor's Pick button): a click reports the theme
/// slots each widget under the pointer paints with, clicked widget first,
/// and leaves inspect mode.
#[test]
fn theme_pick_click_reports_slots_of_the_clicked_widget_and_its_ancestors() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime_mut()
        .eval_str(
            r#"(do
                 (def picked nil)
                 (effect (box :debug-name "panel" :width 30 :height 6 :background-color :accent
                           (label "hi" :color :status-ui-fg :font-size 20))))"#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(120, 20);
    editor
        .runtime_mut()
        .eval_str("(theme-pick-start (lambda (groups) (set! picked groups)))")
        .unwrap();
    editor.refresh_runtime_side_effects();
    assert!(editor.inspect_mode && editor.inspect_theme_pick.is_some());

    let tile = editor.active_tile;
    let (col, row, _, _) = editor.tile_content_area(tile, 0).expect("content area");
    let (precise_col, precise_row) = (col as f32 + 0.5, row as f32 + 0.5);
    let (hit, groups) = editor
        .theme_pick_groups_at_tile(tile, col, row, precise_col, precise_row)
        .expect("a widget under the pointer");
    assert_eq!(hit.widget_type, "label");
    assert!(groups[0].1.contains(&"status-ui-fg".to_string()), "{groups:?}");
    assert!(
        groups.iter().any(|(_, slots)| slots.contains(&"accent".to_string())),
        "the panel's background is listed after the label: {groups:?}"
    );

    editor.handle_theme_pick_click(tile, col, row, precise_col, precise_row);
    assert!(!editor.inspect_mode && editor.inspect_theme_pick.is_none());
    let picked = editor.runtime_mut().eval_str("(get (first picked) :slots)").unwrap();
    assert!(
        format!("{picked:?}").contains("status-ui-fg"),
        "callback got the groups: {picked:?}"
    );
}

/// A defwidget shader bakes its theme keywords at compile time, so the pick
/// has to read them off the shader the box names as its `:background`.
#[test]
fn theme_pick_reports_theme_keywords_of_a_defwidget_background() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime_mut()
        .eval_str(
            r#"(do
                 (defwidget pick-test-pill
                   :width 1 :height 1
                   :shader (sdf/fill (sdf/rounded-rect width height 0.5)
                             (material :color (+ :scene-queued-base :scene-push-base))))
                 (effect (box :debug-name "pill" :width 30 :height 6 :background "pick-test-pill")))"#,
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(120, 20);
    let tile = editor.active_tile;
    let (col, row, _, _) = editor.tile_content_area(tile, 0).expect("content area");
    let (_, groups) = editor
        .theme_pick_groups_at_tile(tile, col, row, col as f32 + 0.5, row as f32 + 0.5)
        .expect("a widget under the pointer");
    let slots: Vec<_> = groups.iter().flat_map(|(_, slots)| slots.iter().cloned()).collect();
    for expected in ["scene-queued-base", "scene-push-base"] {
        assert!(slots.contains(&expected.to_string()), "{expected} missing: {groups:?}");
    }
    assert!(!slots.contains(&"color".to_string()), "material arg keywords are not slots");
}

#[test]
fn matrix_click_below_the_fold_hits_the_cell_under_the_pointer_when_tile_scrolled() {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(20, 10);
    editor
        .runtime
        .eval_str(
            r#"
                (def weights (state (list (list 0) (list 0) (list 0) (list 0))))
                (effect
                  (v-stack
                    (box :width 10 :height 20)
                    (matrix
                      :rows 4
                      :cols 1
                      :min 0
                      :max 1
                      :toggle true
                      :width 4
                      :height 8
                      :value weights
                      :on-change (lambda (next) (set! weights next)))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(20, 10);
    editor.active_leaf_mut().widget_scroll_top = 18.0;
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 20, 10);
    assert_eq!(editor.total_scroll_top(), 18.0);

    // Content rows 20..28 hold the matrix; screen row 8.5 is content 26.5,
    // i.e. the last of the four 2-row cells.
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 8),
        0, 0, 20, 10, 1.5, 8.5,
    );
    editor.handle_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 8),
        0, 0, 20, 10, 1.5, 8.5,
    );

    let value = editor.runtime.eval_str("weights").unwrap().unwrap();
    let Value::List(rows) = value else { panic!("rows") };
    let Value::List(last) = &*rows[3].borrow() else { panic!("row 3") };
    assert_eq!(*last[0].borrow(), Value::Number(1.0), "the cell under the pointer flips");
}

/// A 30x12 `scroll` holding a 20-row spacer then a 4x1 matrix (content rows
/// 20..28) and a clickable box below it, scrolled 18 rows: screen row 8.5 is
/// content row 26.5, the matrix's last cell.
fn scrolled_container_editor() -> Editor {
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 20);
    editor
        .runtime
        .eval_str(
            r#"
                (def weights (state (list (list 0) (list 0) (list 0) (list 0))))
                (def click-y (state -1))
                (effect
                  (scroll :key "probe-scroll" :width 30 :height 12
                    (v-stack
                      (box :width 10 :height 20)
                      (matrix :rows 4 :cols 1 :min 0 :max 1 :toggle true
                        :width 4 :height 8 :value weights
                        :on-change (lambda (next) (set! weights next)))
                      (box :width 10 :height 4
                        :on-click (lambda (e) (set! click-y (get e :y)))))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(60, 20);
    let layout = editor.widget_layout().expect("layout");
    let scroll = find_widget_of_type(&layout, "scroll").expect("scroll");
    crate::widget_render::scroll::set_scroll_state(
        crate::widget_render::scroll::scroll_state_key(scroll),
        crate::widget_render::scroll::ScrollState {
            offset_y: 18.0,
            viewport_height: 12.0,
            content_height: 32.0,
            synced_selection: None,
            applied_center_bits: None,
        },
    );
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    editor
}

fn click_at(editor: &mut Editor, col: f32, row: f32) {
    for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
        editor.handle_mouse_precise(
            mouse_event(kind, col as u16, row as u16), 0, 0, 60, 20, col, row,
        );
    }
}

#[test]
fn matrix_click_inside_scrolled_container_hits_the_cell_under_the_pointer() {
    let mut editor = scrolled_container_editor();
    click_at(&mut editor, 1.5, 8.5);
    let value = editor.runtime.eval_str("weights").unwrap().unwrap();
    let Value::List(rows) = value else { panic!("rows") };
    let flipped: Vec<f64> = rows
        .iter()
        .map(|row| match &*row.borrow() {
            Value::List(cells) => match &*cells[0].borrow() {
                Value::Number(n) => *n,
                other => panic!("cell {other:?}"),
            },
            other => panic!("row {other:?}"),
        })
        .collect();
    assert_eq!(flipped, vec![0.0, 0.0, 0.0, 1.0], "only the bottom cell flips");
}

#[test]
fn pointer_y_inside_scrolled_container_is_relative_to_the_widget() {
    // The box spans content rows 28..32: screen row 10.5 is content 28.5.
    let mut editor = scrolled_container_editor();
    click_at(&mut editor, 1.5, 10.5);
    assert!(
        (eval_number(editor.runtime_mut(), "click-y") - 0.5).abs() < 1e-3,
        ":y measures from the box's top edge despite the container scroll"
    );
}

#[test]
fn matrix_menu_inside_scrolled_container_opens_at_the_pointer() {
    let _overlay_guard = OverlayClearGuard;
    let mut editor = scrolled_container_editor();
    right_click_at(&mut editor, 1.5, 8.5);
    let entry = crate::widget_render::topmost_overlay().expect("matrix menu overlay");
    assert!(
        (entry.rect.col - 1.5).abs() < 0.5 && (entry.rect.row - 8.5).abs() < 0.5,
        "menu {:?} opens at the pointer, not shifted by the container scroll",
        entry.rect
    );
}

#[test]
fn button_click_inside_scrolled_container_reports_its_own_top_left() {
    // A click activates the button, which reports its top-left: :y must stay
    // 0 rather than pick up the container's scroll offset.
    let runtime = Runtime::new();
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.set_layout_viewport(60, 20);
    editor
        .runtime
        .eval_str(
            r#"
                (def click-y (state -1))
                (effect
                  (scroll :key "button-scroll" :width 30 :height 10
                    (v-stack
                      (box :width 10 :height 20)
                      (button "go" :width 10 :height 2
                        :on-click (lambda (e) (set! click-y (get e :y)))))))
                "#,
        )
        .unwrap();
    editor.set_layout_viewport(60, 20);
    let layout = editor.widget_layout().expect("layout");
    let scroll = find_widget_of_type(&layout, "scroll").expect("scroll");
    crate::widget_render::scroll::set_scroll_state(
        crate::widget_render::scroll::scroll_state_key(scroll),
        crate::widget_render::scroll::ScrollState {
            offset_y: 12.0,
            viewport_height: 10.0,
            content_height: 22.0,
            synced_selection: None,
            applied_center_bits: None,
        },
    );
    let _ = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 60, 20);
    // Content rows 20..22 sit at screen rows 8..10.
    click_at(&mut editor, 2.5, 8.5);
    assert_eq!(eval_number(editor.runtime_mut(), "click-y"), 0.0);
}

/// `describe-key` names the next key and what it runs instead of running
/// it, following a chord to its end.
#[test]
fn describe_key_names_the_next_key_and_its_binding_without_running_it() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.open_scratch_buffer("*described*", "");
    editor
        .runtime_mut()
        .eval_str(
            r#"
(def bank-next () (host-command "bank-next-ran" true))
(def commit () (host-command "commit-ran" true))
(define-mode "described-mode")
(mode-bind-key "described-mode" "C-S-RIGHT" "bank-next")
(mode-bind-key "described-mode" "C-c C-c" "commit")
(set-buffer-mode-for "*described*" "described-mode")
"#,
        )
        .expect("install bindings");
    editor.refresh_runtime_side_effects();
    let describe = |editor: &mut Editor, keys: &[KeyEvent]| {
        editor.run_command("describe-key");
        for key in keys {
            editor.handle_key(*key);
        }
        editor.minibuffer.clone().unwrap_or_default()
    };

    let ctrl_shift_right = KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL | KeyModifiers::SHIFT);
    assert_eq!(
        describe(&mut editor, &[ctrl_shift_right]),
        "C-S-RIGHT runs bank-next (described-mode keymap)"
    );
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(
        describe(&mut editor, &[ctrl_c, ctrl_c]),
        "C-c C-c runs commit (described-mode keymap)"
    );
    assert_eq!(
        describe(&mut editor, &[KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE)]),
        "F(9) is undefined here"
    );
    assert!(
        editor.drain_host_commands().iter().all(|c| !matches!(c, HostCommand::Custom { .. })),
        "a described key does not run"
    );
    // Afterwards keys run again.
    editor.handle_key(ctrl_shift_right);
    assert!(editor
        .drain_host_commands()
        .iter()
        .any(|c| matches!(c, HostCommand::Custom { name, .. } if name == "bank-next-ran")));
}

fn frame_row_text(frame: &crate::backend::RenderFrame, row: usize) -> String {
    frame.lines[row].iter().map(|cell| cell.ch).collect()
}

#[test]
fn dgenlisp_code_draws_a_line_number_gutter_by_default() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.active_buffer_mut().mode = BufferMode::DGenLisp;
    editor.active_buffer_mut().set_text("alpha\nbeta");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.active_buffer_mut().cursor = (1, 2);

    let frame = crate::frame::build_render_frame(&mut editor, 40, 10);

    assert_eq!(frame.text_gutter_cols, 5);
    assert!(frame_row_text(&frame, 0).starts_with("   1 alpha"));
    assert!(frame_row_text(&frame, 1).starts_with("   2 beta"));
    assert_eq!(frame.cursor, Some((1, 7)), "cursor column includes the gutter");
    assert!(frame.lines[1][3].style.bold, "the cursor's line number is bright");
    assert!(!frame.lines[0][3].style.bold);
}

#[test]
fn display_line_numbers_mode_toggles_the_active_buffer_only() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.active_buffer_mut().mode = BufferMode::DGenLisp;
    editor.active_buffer_mut().set_text("alpha");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;

    editor.runtime_mut().eval_str("(display-line-numbers-mode)").unwrap();
    editor.refresh_runtime_side_effects();
    let frame = crate::frame::build_render_frame(&mut editor, 40, 10);
    assert_eq!(frame.text_gutter_cols, 0);
    assert!(frame_row_text(&frame, 0).starts_with("alpha"));

    // Non-DGenLisp buffers (UI Lisp, *scratch*, files) start bare and can be
    // opted in.
    editor.open_scratch_buffer("*notes*", "one");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    assert_eq!(editor.line_number_gutter_cols(editor.active_buffer()), 0);
    editor.runtime_mut().eval_str("(display-line-numbers-mode)").unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.line_number_gutter_cols(editor.active_buffer()), 5);
}

#[test]
fn global_display_line_numbers_mode_turns_the_default_off_and_clears_overrides() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.active_buffer_mut().mode = BufferMode::DGenLisp;
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.open_scratch_buffer("*notes*", "one");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.toggle_active_buffer_line_numbers();

    editor.runtime_mut().eval_str("(global-display-line-numbers-mode)").unwrap();
    editor.refresh_runtime_side_effects();

    assert!(editor.buffers.iter().all(|buffer| editor.line_number_gutter_cols(buffer) == 0));
}

#[test]
fn line_number_gutter_widens_with_the_line_count() {
    assert_eq!(super::line_number_gutter_width(1), 5);
    assert_eq!(super::line_number_gutter_width(999), 5);
    assert_eq!(super::line_number_gutter_width(1000), 6);
}

#[test]
fn mouse_clicks_map_past_the_line_number_gutter() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.active_buffer_mut().mode = BufferMode::DGenLisp;
    editor.active_buffer_mut().set_text("alpha\nbravo");
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.set_text_zoom(1.0).unwrap();

    // Content origin (1,1); the 5-cell gutter puts "bravo"'s 'a' at col 1+5+2.
    editor.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), 8, 2), 1, 1, 20, 10);
    assert_eq!(editor.active_buffer().cursor, (1, 2));

    editor.handle_mouse(mouse_event(MouseEventKind::Up(MouseButton::Left), 8, 2), 1, 1, 20, 10);
    editor.handle_mouse(mouse_event(MouseEventKind::Down(MouseButton::Left), 3, 1), 1, 1, 20, 10);
    assert_eq!(editor.active_buffer().cursor, (0, 0), "a gutter click lands at line start");
}

#[test]
fn horizontal_scroll_keeps_the_cursor_clear_of_the_line_number_gutter() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.active_buffer_mut().mode = BufferMode::DGenLisp;
    editor.active_buffer_mut().set_text(&"x".repeat(40));
    editor.active_buffer_mut().view_mode = super::ViewMode::TextOnly;
    editor.active_buffer_mut().cursor = (0, 14);

    // 20 cells less a 5-cell gutter leaves 15 text columns; col 14 sits in
    // the right scroll margin only once the gutter is accounted for.
    editor.sync_text_horizontal_scroll(20);

    assert!(editor.active_leaf().widget_scroll_left > 0.0);
}

#[test]
fn ui_zoom_natives_and_stepping_clamp_without_float_drift() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    assert!((editor.ui_zoom() - super::DEFAULT_UI_ZOOM).abs() < 1e-6);

    assert_eq!(
        editor.runtime_mut().eval_str("(ui-zoom)").unwrap(),
        Some(Value::Number(1.0))
    );
    editor.runtime_mut().eval_str("(ui-zoom-in)").unwrap();
    editor.refresh_runtime_side_effects();
    assert!((editor.ui_zoom() - 1.1).abs() < 1e-4);

    editor.runtime_mut().eval_str("(ui-zoom-in)").unwrap();
    editor.refresh_runtime_side_effects();
    assert!((editor.ui_zoom() - 1.2).abs() < 1e-4);

    editor.runtime_mut().eval_str("(ui-zoom-out)").unwrap();
    editor.refresh_runtime_side_effects();
    assert!((editor.ui_zoom() - 1.1).abs() < 1e-4);

    editor.runtime_mut().eval_str("(ui-zoom-out)").unwrap();
    editor.refresh_runtime_side_effects();
    assert!((editor.ui_zoom() - 1.0).abs() < 1e-6);

    editor.runtime_mut().eval_str("(set-ui-zoom 1.5)").unwrap();
    editor.refresh_runtime_side_effects();
    assert!((editor.ui_zoom() - 1.5).abs() < 1e-4);

    editor.runtime_mut().eval_str("(ui-zoom-reset)").unwrap();
    editor.refresh_runtime_side_effects();
    assert!((editor.ui_zoom() - 1.0).abs() < 1e-6);

    assert_eq!(
        editor.runtime_mut().eval_str("(set-ui-zoom 5.0)").unwrap(),
        Some(Value::Bool(false))
    );
    assert_eq!(
        editor.runtime_mut().eval_str("(set-ui-zoom 0.1)").unwrap(),
        Some(Value::Bool(false))
    );
    assert!((editor.ui_zoom() - 1.0).abs() < 1e-6);
    assert!(editor.set_ui_zoom(5.0).is_err());
    assert!(editor.set_ui_zoom(0.1).is_err());
    assert!((super::step_ui_zoom_factor(super::MAX_UI_ZOOM, 1) - super::MAX_UI_ZOOM).abs() < 1e-6);
    assert!((super::step_ui_zoom_factor(super::MIN_UI_ZOOM, -1) - super::MIN_UI_ZOOM).abs() < 1e-6);
}

#[test]
fn stale_queued_inactive_subtree_does_not_clobber_newer_active_subtree() {
    let mut runtime = Runtime::new();
    runtime.register_reactive("APP", vec![], true);
    let mut editor = Editor::new(runtime, EditorConfig::default());
    editor.open_scratch_buffer("*panel*", "");
    editor.runtime_mut().set_hidden_effect_buffer_names(std::collections::HashSet::new());
    editor
        .runtime_mut()
        .eval_str(
            r#"(set! APP.outer 0)
               (set! APP.inner 0)
               (effect-buffer "*panel*"
                 (subtree :key "outer"
                   (let ((o APP.outer))
                     (v-stack :width :fill :height :fill
                       (subtree :key "inner"
                         (let ((i APP.inner))
                           (label (if (= o 1) "stamp" (str "default-" i)) :key "mode-label")))))))"#,
        )
        .expect("install nested subtrees");
    editor.refresh_runtime_side_effects();
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    // Mutate inner while *panel* is inactive -> queues an older inner subtree
    // ("default-1") in pending_buffer_widget_trees.
    editor.runtime_mut().eval_str("(set! APP.inner 1)").unwrap();
    editor.runtime_mut().run_reactive_cycle();

    // Activate *panel* before the editor flushes pending_buffer_widget_trees,
    // then mutate outer and run a reactive cycle -> newer outer ("stamp") runs
    // while *panel* is active.
    assert!(editor.switch_active_tile_to_buffer_named("*panel*"));
    editor.runtime_mut().eval_str("(set! APP.outer 1)").unwrap();
    editor.runtime_mut().run_reactive_cycle();

    // Flushing editor side effects must NOT replay the older "default-1" inner
    // subtree over the newer "stamp" outer subtree.
    editor.refresh_runtime_side_effects();

    fn find_label_text(node: &Value, key: &str) -> Option<String> {
        let Value::Map(map) = node else { return None };
        if map.get("key").is_some_and(|v| *v.borrow() == Value::String(key.into())) {
            return match map.get("text").map(|v| v.borrow().clone()) {
                Some(Value::String(s)) => Some(s),
                _ => None,
            };
        }
        if let Some(Value::List(children)) = map.get("children").map(|v| v.borrow().clone()) {
            for child in children {
                if let Some(found) = find_label_text(&child.borrow(), key) {
                    return Some(found);
                }
            }
        }
        None
    }

    let panel_tree = editor
        .buffers
        .iter()
        .find(|b| b.name == "*panel*")
        .and_then(|b| b.widget_tree.as_ref())
        .expect("*panel* widget tree");
    assert_eq!(
        find_label_text(panel_tree, "mode-label").as_deref(),
        Some("stamp"),
        "older queued inactive inner subtree must not clobber newer active outer subtree"
    );
}

#[test]
fn double_click_on_unkeyed_child_survives_subtree_rerender_on_first_click() {
    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    editor.set_layout_viewport(40, 10);
    editor
        .runtime
        .eval_str(
            r#"
            (def selected (state false))
            (def dbl-count (state 0))
            (def row-dbl-count (state 0))
            (effect
              (v-stack
                (subtree :key "slot-sub"
                  (box :key "clip-slot-name"
                    :width 16 :height 2
                    :background-color (if selected :blue :gray)
                    :on-click (lambda (e) (set! selected true))
                    :on-double-click (lambda (e) (set! dbl-count (+ dbl-count 1)))
                    (h-stack :width :fill :height :fill
                      (label "Vocal Loop" :width :fill :height :fill))))
                (box :key "row-with-buttons"
                  :width 16 :height 2
                  :on-double-click (lambda (e) (set! row-dbl-count (+ row-dbl-count 1)))
                  (h-stack :width :fill :height :fill
                    (box :key "btn-a" :width 2 :height 2 :on-click (lambda (e) nil) (label "A"))
                    (box :key "btn-b" :width 2 :height 2 :on-click (lambda (e) nil) (label "B"))))))
            "#,
        )
        .unwrap();
    editor.set_layout_viewport(40, 10);
    editor.update_tile_rects(40, 10);
    let _ = crate::frame::build_tiled_render_frame_borderless(&mut editor, 40, 10);

    // First click on the unkeyed label inside the keyed :on-double-click box.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 4, 1),
        4.5,
        1.0,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 4, 1),
        4.5,
        1.0,
        0,
    );
    assert!(
        eval_bool(&mut editor, "selected"),
        "first click selects the slot"
    );

    // Rebuild the frame between clicks (mirrors the live event loop): the
    // subtree re-renders and assigns a fresh widget_id to the unkeyed label.
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    let _ = crate::frame::build_tiled_render_frame_borderless(&mut editor, 40, 10);

    // Second click at the same point must still invoke :on-double-click.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 4, 1),
        4.5,
        1.0,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 4, 1),
        4.5,
        1.0,
        0,
    );
    assert_eq!(
        numeric_state(&mut editor, "dbl-count"),
        1.0,
        "double-click on unkeyed child must survive first-click subtree re-render"
    );

    // Clicking two distinct sibling buttons within 1.5 cells slop must NOT
    // falsely trigger the enclosing row's :on-double-click.
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 1, 3),
        1.5,
        3.0,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 1, 3),
        1.5,
        3.0,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Down(MouseButton::Left), 2, 3),
        2.5,
        3.0,
        0,
    );
    editor.handle_tiled_mouse_precise(
        mouse_event(MouseEventKind::Up(MouseButton::Left), 2, 3),
        2.5,
        3.0,
        0,
    );
    assert_eq!(
        numeric_state(&mut editor, "row-dbl-count"),
        0.0,
        "clicking two distinct interactive buttons must not trigger ancestor double-click"
    );
}



