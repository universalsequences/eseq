//! The command palette over the real UI (docs/command-palette-spec.md):
//! the shipped `:command` definitions list, and their `:choices` stages
//! resolve against the live sequencer.

use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn open_palette(editor: &mut eseqlisp::Editor) {
    editor.runtime_mut().eval_str("(command-palette)").expect("open palette");
    editor.refresh_runtime_side_effects();
}

fn type_text(editor: &mut eseqlisp::Editor, text: &str) {
    for ch in text.chars() {
        editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
}

fn enter(editor: &mut eseqlisp::Editor) {
    editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
}

fn row_labels(editor: &eseqlisp::Editor) -> Vec<String> {
    editor.palette_frame().expect("palette open").rows.into_iter().map(|row| row.label).collect()
}

#[test]
fn change_theme_picks_from_the_registry_with_the_current_theme_checked() {
    let mut editor = full_grid_editor_for_scroll_tests();
    open_palette(&mut editor);
    let rows = row_labels(&editor);
    assert!(rows.iter().any(|row| row == "Change Theme"), "{rows:?}");
    assert!(rows.iter().any(|row| row == "Add Instrument"), "{rows:?}");

    type_text(&mut editor, "change theme");
    enter(&mut editor);
    let frame = editor.palette_frame().expect("theme stage");
    assert_eq!(frame.badge.as_deref(), Some("Theme"));
    let checked: Vec<_> = frame.rows.iter().filter(|row| row.checked).map(|row| row.label.as_str()).collect();
    assert_eq!(checked, ["macOS Dark"], "the startup theme is checked");

    // Only curated themes are offered (`seq-theme-choices`).
    let labels: Vec<_> = frame.rows.iter().map(|row| row.label.as_str()).collect();
    assert!(!labels.contains(&"Aura"), "uncurated themes stay off the list: {labels:?}");
    type_text(&mut editor, "phosphor blue");
    enter(&mut editor);
    assert!(editor.palette_frame().is_none());
    let current = editor.runtime_mut().eval_str("seq-current-theme").expect("read theme");
    assert_eq!(current, Some(Value::String("phosphor-blue".into())));
}

#[test]
fn add_instrument_lists_the_instruments_tab_flattened() {
    let mut editor = full_grid_editor_for_scroll_tests();
    open_palette(&mut editor);
    type_text(&mut editor, "add instrument");
    enter(&mut editor);
    let frame = editor.palette_frame().expect("instrument stage");
    assert_eq!(frame.badge.as_deref(), Some("Instrument"));
    assert!(!frame.rows.is_empty(), "instruments listed");
    assert!(frame.rows.iter().all(|row| !row.submenu), "folders are flattened away");
}

#[test]
fn every_shipped_command_is_documented_and_runnable_from_the_palette() {
    let editor = full_grid_editor_for_scroll_tests();
    let commands = editor.runtime().commands();
    assert!(commands.len() >= 30, "menu actions are commands: {}", commands.len());
    for (name, header) in &commands {
        assert!(header.summary().is_some(), "{name} has no :doc");
        assert!(header.command_problem(name).is_none(), "{name}: {:?}", header.command_problem(name));
    }
    let titles: Vec<_> = commands.iter().filter_map(|(_, header)| header.command.as_deref()).collect();
    for expected in ["New Project", "Save", "Transpose Pattern", "Choose Agent Model…", "Change Theme"] {
        assert!(titles.contains(&expected), "{expected} missing from {titles:?}");
    }
}

#[test]
fn change_theme_previews_while_browsing_and_restores_on_escape() {
    let mut editor = full_grid_editor_for_scroll_tests();
    editor.runtime_mut().eval_str(r#"(command-palette "change-theme")"#).expect("open theme stage");
    editor.refresh_runtime_side_effects();
    let theme = |editor: &mut eseqlisp::Editor| editor.runtime_mut().eval_str("seq-current-theme").expect("theme");
    editor.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    // The next curated theme after macOS Dark.
    assert_eq!(theme(&mut editor), Some(Value::String("mac-osx-haze".into())), "highlight previews");
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(theme(&mut editor), Some(Value::String("mac-osx-dark".into())), "Esc restores");
}

#[test]
fn the_home_list_is_everyday_commands_flat() {
    let mut editor = full_grid_editor_for_scroll_tests();
    open_palette(&mut editor);
    let frame = editor.palette_frame().expect("open");
    assert!(frame.rows.iter().all(|row| !row.header), "no sections before typing");
    let rows = row_labels(&editor);
    assert_eq!(rows.first().map(String::as_str), Some("Apply Sound"), "ranked first: {rows:?}");
    for expected in ["Change Theme", "Add Instrument", "Add Effect", "Load Preset", "Play", "Set Tempo"] {
        assert!(rows.iter().any(|row| row == expected), "{expected} missing from {rows:?}");
    }
    for absent in ["Quit eseq", "About eseq", "Export Package…"] {
        assert!(!rows.iter().any(|row| row == absent), "{absent} pinned: {rows:?}");
    }
}

#[test]
fn set_tempo_lists_tempos_under_a_tempo_badge() {
    // Previewing and restoring are covered in eseqlisp's palette tests; this
    // editor has no host pushing transport values back.
    let mut editor = full_grid_editor_for_scroll_tests();
    editor.runtime_mut().eval_str(r#"(command-palette "eseq.application-menus/set-tempo")"#).unwrap();
    editor.refresh_runtime_side_effects();
    assert_eq!(editor.palette_frame().unwrap().badge.as_deref(), Some("Tempo"));
    let rows = row_labels(&editor);
    assert!(rows.iter().any(|row| row == "120 BPM"), "{rows:?}");
}

#[test]
fn slash_opens_the_palette_from_sequencer_views_but_types_in_text_buffers() {
    let mut editor = full_grid_editor_for_scroll_tests();
    assert!(editor.switch_active_tile_to_buffer_named("*sequencer*"));
    type_text(&mut editor, "/");
    assert!(editor.palette_frame().is_some(), "/ opens the palette");
    editor.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    editor.open_scratch_buffer("*source*", "");
    type_text(&mut editor, "/");
    assert!(editor.palette_frame().is_none());
    assert_eq!(editor.active_buffer().text(), "/");
}

/// Cmd+1..9 show the view strip's tabs by position, whatever buffer has the
/// keys; a number past the last tab does nothing.
#[test]
fn cmd_digits_show_the_view_tabs_from_any_buffer() {
    let mut editor = full_grid_editor_for_scroll_tests();
    let current = |editor: &mut eseqlisp::Editor| {
        match editor.runtime_mut().eval_str("eseq.views/current-view-name").unwrap() {
            Some(Value::String(name)) => name,
            other => panic!("{other:?}"),
        }
    };
    let cmd = |editor: &mut eseqlisp::Editor, digit: char| {
        editor.handle_key(KeyEvent::new(KeyCode::Char(digit), KeyModifiers::SUPER));
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
    };
    editor.runtime_mut().eval_str("(eseq.views/new-view)").expect("a second view");
    editor.refresh_runtime_side_effects();
    let second = current(&mut editor);
    assert_ne!(second, "main");

    cmd(&mut editor, '1');
    assert_eq!(current(&mut editor), "main");
    cmd(&mut editor, '2');
    assert_eq!(current(&mut editor), second);
    cmd(&mut editor, '9');
    assert_eq!(current(&mut editor), second, "no ninth tab: nothing moves");

    // From a text buffer too.
    let scratch = editor.buffers.iter().find(|buffer| buffer.name == "*scratch*").map(|buffer| buffer.id);
    if let Some(id) = scratch {
        editor.set_active_buffer(id);
    }
    cmd(&mut editor, '1');
    assert_eq!(current(&mut editor), "main");
}

#[test]
fn searching_for_a_module_lists_add_module_once_without_new_instance_or_keyed_helpers() {
    let mut editor = full_grid_editor_for_scroll_tests();
    let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
    crate::host_commands::packages::register_package_tree_natives(editor.runtime_mut(), state);
    let titles: Vec<_> = editor
        .runtime()
        .commands()
        .into_iter()
        .filter_map(|(_, header)| header.command.clone())
        .collect();
    assert!(titles.iter().any(|title| title == "Add Module"), "{titles:?}");
    assert!(!titles.iter().any(|title| title == "New Instance"), "{titles:?}");

    open_palette(&mut editor);
    type_text(&mut editor, "cells");
    let frame = editor.palette_frame().expect("palette open");
    let headers: Vec<_> = frame
        .rows
        .iter()
        .filter(|row| row.header)
        .map(|row| row.label.as_str())
        .collect();
    assert!(headers.contains(&"Add Module"), "expected Add Module section: {headers:?}");
    assert!(!headers.contains(&"New Instance"), "duplicate New Instance section: {headers:?}");
    let cells = frame
        .rows
        .iter()
        .find(|row| !row.header && row.label == "cells")
        .expect("cells row");
    assert_eq!(cells.detail.as_deref(), Some("alez.cells.kind"));

    // Keyed UI helper kinds (like `:key ()` menus) are not offered as modules.
    let choices = editor
        .runtime_mut()
        .eval_str("(map (lambda (k) (get k :name)) (seq-package-kind-choices))")
        .expect("seq-package-kind-choices");
    let Value::List(items) = choices.expect("list") else {
        panic!("expected list from seq-package-kind-choices");
    };
    let names: Vec<_> = items
        .iter()
        .filter_map(|v| match &*v.borrow() {
            Value::String(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert!(names.iter().any(|name| name == "cells"), "{names:?}");
    for helper in ["jk-row-menu", "panel-menu", "tracker-cursor", "gvr-decay-menu"] {
        assert!(!names.iter().any(|name| name == helper), "keyed helper leaked: {helper}");
    }
}
