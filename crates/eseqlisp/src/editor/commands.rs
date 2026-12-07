use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::Editor;

impl Editor {
    /// Menu entry point for logical editing actions. Widgets currently expose
    /// their editing protocol through key_event; dispatch directly there, never
    /// through user keymaps or OS event injection. An owning widget may decline
    /// an action without letting it modify an unrelated text/track selection.
    pub fn perform_edit_action(&mut self, action: &str) -> bool {
        let primary = crate::ui::platform::primary_clipboard_key_modifiers().next().unwrap();
        let code = match action {
            "cut" => KeyCode::Char('x'), "copy" => KeyCode::Char('c'),
            "paste" => KeyCode::Char('v'), "select-all" => KeyCode::Char('a'),
            "delete" => KeyCode::Delete, _ => return false,
        };
        if let Some(handled) = self.docked_edit_action(action) {
            return handled;
        }
        let key = KeyEvent::new(code, if action == "delete" { KeyModifiers::NONE } else { primary });
        if self.focused_widget_id().is_some() {
            // A widget that refuses the key may still take it through its
            // :on-focus-key (the patcher's Lisp-bound copy/paste/delete).
            let handled = self.deliver_key_to_focused_widget(key);
            if handled {
                return true;
            }
            if action == "cut"
                && self.deliver_key_to_focused_widget(KeyEvent::new(KeyCode::Char('c'), primary))
            {
                self.deliver_key_to_focused_widget(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
                return true;
            }
            // A focused non-text widget (e.g. a toolbar picker or button) that
            // declined Edit > Copy/Cut/Paste yields to the active buffer's
            // mode keymap (e.g. audio-clip-mode's s-c / s-x / s-v). If no mode
            // binding handles it either, still stop here so a declining widget
            // does not modify unrelated step/text selections.
            if self.handle_mode_keybinding(&key_str(key)) {
                self.mark_needs_redraw();
            }
            return true;
        }
        if self.active_buffer().view_mode == crate::editor::ViewMode::UiOnly {
            if self.handle_mode_keybinding(&key_str(key)) {
                self.mark_needs_redraw();
                return true;
            }
            return false;
        }
        match action {
            "copy" => { self.copy_active_region_to_clipboard(); },
            "paste" => self.run_command("paste-from-clipboard"),
            "cut" | "delete" => {
                if !self.guard_read_only() && (action != "cut" || self.copy_active_region_to_clipboard()) {
                    self.record_undo_snapshot();
                    self.delete_active_region();
                }
            }
            "select-all" => {
                self.mark = Some(super::Mark { buffer_id: self.active_buffer().id, cursor: (0, 0) });
                // Region ends are exclusive; the normal buffer-end motion
                // stops on the last character for Vim navigation.
                let buffer = self.active_buffer_mut();
                let row = buffer.lines.len().saturating_sub(1);
                let column = buffer.lines.get(row).map(|line| line.chars().count()).unwrap_or(0);
                buffer.cursor = (row, column);
            }
            _ => {}
        }
        self.mark_needs_redraw();
        true
    }

    pub fn open_command_choices(&mut self, title: String, entries: Vec<(String, crate::host::HostCommand)>) {
        self.completion = None;
        self.minibuffer = None;
        self.minibuffer_input = Some(super::MinibufferMode::CommandChoices {
            title, entries, input: String::new(), selected: 0,
        });
        self.mark_needs_redraw();
    }

    pub(super) fn bind_defaults(&mut self) {
        let binds: &[(KeyCode, KeyModifiers, &str)] = &[
            (KeyCode::Char('q'), KeyModifiers::CONTROL, "quit"),
            (KeyCode::Char('s'), KeyModifiers::CONTROL, "save-buffer"),
            (KeyCode::Char(' '), KeyModifiers::CONTROL, "set-mark"),
            (KeyCode::Char('a'), KeyModifiers::CONTROL, "move-line-start"),
            (KeyCode::Char('e'), KeyModifiers::CONTROL, "move-line-end"),
            (
                KeyCode::Char('f'),
                KeyModifiers::CONTROL,
                "move-page-forward",
            ),
            (
                KeyCode::Char('b'),
                KeyModifiers::CONTROL,
                "move-page-backward",
            ),
            (KeyCode::Char('l'), KeyModifiers::CONTROL, "recenter-cursor"),
            (
                KeyCode::Char('w'),
                KeyModifiers::CONTROL,
                "kill-region-or-word",
            ),
            (KeyCode::Char('w'), KeyModifiers::ALT, "copy-region"),
            (KeyCode::Char('y'), KeyModifiers::CONTROL, "yank"),
            (
                KeyCode::Char('k'),
                KeyModifiers::CONTROL,
                "delete-to-line-end",
            ),
            (KeyCode::Tab, KeyModifiers::NONE, "complete"),
            (KeyCode::Left, KeyModifiers::CONTROL, "move-word-left"),
            (KeyCode::Right, KeyModifiers::CONTROL, "move-word-right"),
            (KeyCode::Left, KeyModifiers::ALT, "move-word-left"),
            (KeyCode::Right, KeyModifiers::ALT, "move-word-right"),
            (KeyCode::Char('b'), KeyModifiers::ALT, "move-word-left"),
            (KeyCode::Char('f'), KeyModifiers::ALT, "move-word-right"),
            (KeyCode::Left, KeyModifiers::NONE, "move-left"),
            (KeyCode::Right, KeyModifiers::NONE, "move-right"),
            (KeyCode::Up, KeyModifiers::NONE, "move-up"),
            (KeyCode::Down, KeyModifiers::NONE, "move-down"),
            (KeyCode::Backspace, KeyModifiers::NONE, "delete-char-before"),
            (
                KeyCode::Char('x'),
                KeyModifiers::ALT,
                "execute-extended-command",
            ),
            (KeyCode::Char('s'), KeyModifiers::CONTROL, "search-forward"),
            (KeyCode::Char('r'), KeyModifiers::CONTROL, "search-backward"),
            (KeyCode::Char('.'), KeyModifiers::ALT, "goto-definition"),
            (KeyCode::Char(','), KeyModifiers::ALT, "pop-definition-mark"),
        ];
        for (code, mods, cmd) in binds {
            self.builtins
                .insert(KeyEvent::new(*code, *mods), cmd.to_string());
        }
        for modifiers in crate::ui::platform::primary_clipboard_key_modifiers() {
            for (code, command) in [
                (KeyCode::Char('c'), "copy-selection-to-clipboard"),
                (KeyCode::Char('v'), "paste-from-clipboard"),
            ] {
                let key = KeyEvent::new(code, modifiers);
                self.builtins.insert(key, command.to_string());
                // Linux uses Ctrl-Shift-C/V so conventional C-c chords remain
                // available. Direct clipboard bindings still outrank prefixes.
                self.default_lisp_bindings
                    .insert(key_str(key), command.to_string());
            }
        }

        // Tiling keybindings (C-x chords, registered as Lisp bindings)
        let tiling_binds: &[(&str, &str)] = &[
            ("C-x 2", "split-window-below"),
            ("C-x 3", "split-window-right"),
            ("C-x 0", "delete-window"),
            ("C-x 1", "delete-other-windows"),
            ("C-x o", "other-window"),
            ("C-x C-f", "find-file"),
            ("C-h f", "describe-function"),
            ("C-h k", "describe-key"),
            // Meta, never an "ESC" prefix: Escape must stay a plain key so
            // Vim's Esc-then-command never turns into a chord.
            ("M-.", "goto-definition"),
            ("M-,", "pop-definition-mark"),
        ];
        for (key, handler) in tiling_binds {
            self.default_lisp_bindings
                .insert(key.to_string(), handler.to_string());
        }
    }

    pub(super) fn run_command(&mut self, cmd: &str) {
        match cmd {
            "quit" => {
                self.completion = None;
                if self.should_prompt_on_quit() {
                    self.open_save_prompt(true);
                } else {
                    self.should_quit = true;
                    self.last_exit = super::EditorExit::Closed;
                }
            }
            "set-mark" => {
                self.completion = None;
                self.minibuffer = Some("Mark set".to_string());
                self.mark = Some(super::Mark {
                    buffer_id: self.active_buffer().id,
                    cursor: self.active_buffer().cursor,
                });
            }
            "move-left" => {
                self.completion = None;
                self.minibuffer = None;
                self.active_buffer_mut().move_left();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "move-right" => {
                self.completion = None;
                self.minibuffer = None;
                self.active_buffer_mut().move_right();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "move-up" => {
                self.completion = None;
                self.minibuffer = None;
                self.active_buffer_mut().move_up();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "move-down" => {
                self.completion = None;
                self.minibuffer = None;
                self.active_buffer_mut().move_down();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "move-buffer-end" => {
                self.completion = None;
                self.minibuffer = None;
                self.active_buffer_mut().move_to_buffer_end();
                self.sync_text_horizontal_scroll_to_viewport();
            }

            "move-line-start" => {
                self.completion = None;
                self.minibuffer = None;
                self.active_buffer_mut().move_to_line_start();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "move-line-end" => {
                self.completion = None;
                self.minibuffer = None;
                self.active_buffer_mut().move_to_line_end();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "move-page-forward" => {
                self.completion = None;
                self.minibuffer = None;
                self.move_page_forward();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "move-page-backward" => {
                self.completion = None;
                self.minibuffer = None;
                self.move_page_backward();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "recenter-cursor" => {
                self.completion = None;
                self.minibuffer = None;
                self.recenter_cursor();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "move-word-left" => {
                self.completion = None;
                self.minibuffer = None;
                self.active_buffer_mut().move_word_left();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "move-word-right" => {
                self.completion = None;
                self.minibuffer = None;
                self.active_buffer_mut().move_word_right();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "delete-char-before" => {
                if self.guard_read_only() {
                    return;
                }
                self.minibuffer = None;
                self.record_undo_snapshot();
                if !self.delete_active_region() {
                    self.clear_mark();
                    self.active_buffer_mut().delete_char_before();
                }
                self.sync_text_horizontal_scroll_to_viewport();
                self.refresh_completion();
            }
            "kill-region-or-word" => {
                if self.guard_read_only() {
                    return;
                }
                self.minibuffer = None;
                self.record_undo_snapshot();
                if !self.kill_active_region() {
                    self.active_buffer_mut().delete_word_before();
                }
                self.sync_text_horizontal_scroll_to_viewport();
                self.refresh_completion();
            }
            "copy-region" => {
                self.completion = None;
                self.minibuffer = None;
                if self.copy_active_region() {
                    self.clear_mark();
                } else {
                    self.minibuffer = Some("No active region".to_string());
                }
            }
            "yank" => {
                if self.guard_read_only() {
                    return;
                }
                self.completion = None;
                self.minibuffer = None;
                self.clear_mark();
                if let Some(text) = self.kill_ring.last().cloned() {
                    self.record_undo_snapshot();
                    self.active_buffer_mut().insert_str(&text);
                    self.sync_text_horizontal_scroll_to_viewport();
                } else {
                    self.minibuffer = Some("Kill ring is empty".to_string());
                }
            }
            "copy-selection-to-clipboard" => {
                self.completion = None;
                if !self.copy_active_region_to_clipboard() {
                    self.minibuffer = Some("No active region".to_string());
                }
            }
            "paste-from-clipboard" => {
                if self.guard_read_only() {
                    return;
                }
                self.completion = None;
                self.minibuffer = None;
                self.record_undo_snapshot();
                self.paste_from_system_clipboard();
            }
            "delete-to-line-end" => {
                if self.guard_read_only() {
                    return;
                }
                self.completion = None;
                self.minibuffer = None;
                self.clear_mark();
                self.record_undo_snapshot();
                self.active_buffer_mut().delete_to_line_end();
                self.sync_text_horizontal_scroll_to_viewport();
            }
            "save-buffer" => {
                self.completion = None;
                if let Some(handler) = self.active_save_handler() {
                    self.run_mode_save_handler(&handler);
                    self.refresh_runtime_side_effects();
                } else if self.needs_save_as_prompt() {
                    self.open_save_prompt(false);
                } else {
                    match self.save_active_buffer() {
                        Ok(path) => {
                            self.minibuffer = Some(format!("Saved {}", path.display()));
                            self.toast_buffer_saved(&path);
                        }
                        Err(error) => {
                            self.minibuffer = Some(format!("Error: {error:?}"));
                            self.toast_buffer_save_failed(&error);
                        }
                    }
                }
            }
            "complete" => {
                self.minibuffer = None;
                self.refresh_completion();
                if self.completion.is_none() {
                    self.record_undo_snapshot();
                    self.active_buffer_mut().indent_current_line();
                    self.sync_runtime_context();
                }
            }
            "execute-extended-command" => {
                self.dismiss_palette();
                self.completion = None;
                self.minibuffer = None;
                let candidates = self.collect_mx_candidates();
                self.minibuffer_input = Some(super::MinibufferMode::Mx { input: String::new(), candidates, selected: 0 });
            }
            super::palette::COMMAND_PALETTE => self.open_command_palette(),
            "switch-to-buffer" => {
                self.completion = None;
                self.minibuffer = None;
                let candidates = self.buffer_names_by_recency();
                self.minibuffer_input = Some(super::MinibufferMode::SwitchBuffer {
                    input: String::new(),
                    candidates,
                    selected: 0,
                });
            }
            "describe-function" => self.start_describe_function(),
            "describe-key" => self.start_describe_key(),
            "find-file" => {
                self.completion = None;
                self.minibuffer = None;
                self.minibuffer_input = Some(super::MinibufferMode::FindFile {
                    input: String::new(),
                    selected: 0,
                });
            }
            "search-forward" => {
                self.start_search(super::SearchDirection::Forward);
            }
            "search-backward" => {
                self.start_search(super::SearchDirection::Backward);
            }
            "goto-definition" => {
                self.goto_definition();
            }
            "pop-definition-mark" => {
                self.pop_definition_mark();
            }
            _ => {}
        }
        self.sync_runtime_context();
    }
}

pub(crate) fn key_str(key: KeyEvent) -> String {
    let mut prefix = String::new();
    for (modifier, name) in [
        (KeyModifiers::CONTROL, "C-"),
        (KeyModifiers::ALT, "M-"),
        (KeyModifiers::SHIFT, "S-"),
        (KeyModifiers::SUPER, "s-"),
    ] {
        if key.modifiers.contains(modifier) {
            prefix.push_str(name);
        }
    }

    let key_name = match key.code {
        // Spelled as bindings spell it: `(bind-key "SPC /" …)`.
        KeyCode::Char(' ') => "SPC".to_string(),
        KeyCode::Char(c) => c.to_ascii_lowercase().to_string(),
        KeyCode::Enter => "RET".to_string(),
        KeyCode::Backspace => "BS".to_string(),
        KeyCode::Esc => "ESC".to_string(),
        KeyCode::Up => "UP".to_string(),
        KeyCode::Down => "DOWN".to_string(),
        KeyCode::Left => "LEFT".to_string(),
        KeyCode::Right => "RIGHT".to_string(),
        _ => format!("{:?}", key.code),
    };
    format!("{prefix}{key_name}")
}

/// The key a [`key_str`] spelling names (`S-s-p`, `C-x`, `RET`, `PageDown`,
/// `F(5)`), the inverse of `key_str` for a single key. Also takes the
/// short names `SPC`, `TAB`, `PGUP` and `PGDN`.
pub fn parse_key_str(spelling: &str) -> Option<KeyEvent> {
    let mut modifiers = KeyModifiers::NONE;
    let mut rest = spelling;
    loop {
        let modifier = match rest.get(..2) {
            Some("C-") if rest.len() > 2 => KeyModifiers::CONTROL,
            Some("M-") if rest.len() > 2 => KeyModifiers::ALT,
            Some("S-") if rest.len() > 2 => KeyModifiers::SHIFT,
            Some("s-") if rest.len() > 2 => KeyModifiers::SUPER,
            _ => break,
        };
        modifiers |= modifier;
        rest = &rest[2..];
    }
    let code = match rest {
        "RET" => KeyCode::Enter,
        "BS" => KeyCode::Backspace,
        "ESC" => KeyCode::Esc,
        "UP" => KeyCode::Up,
        "DOWN" => KeyCode::Down,
        "LEFT" => KeyCode::Left,
        "RIGHT" => KeyCode::Right,
        "Tab" | "TAB" => KeyCode::Tab,
        "BackTab" => KeyCode::BackTab,
        "PageUp" | "PGUP" => KeyCode::PageUp,
        "PageDown" | "PGDN" => KeyCode::PageDown,
        "Home" => KeyCode::Home,
        "End" => KeyCode::End,
        "Delete" => KeyCode::Delete,
        "SPC" => KeyCode::Char(' '),
        f if f.starts_with("F(") && f.ends_with(')') => KeyCode::F(f[2..f.len() - 1].parse().ok()?),
        single => {
            let mut chars = single.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            KeyCode::Char(ch)
        }
    };
    Some(KeyEvent::new(code, modifiers))
}

#[cfg(test)]
mod key_str_round_trip_tests {
    use super::*;

    #[test]
    fn parse_key_str_inverts_key_str() {
        for (code, modifiers) in [
            (KeyCode::Char('p'), KeyModifiers::SHIFT | KeyModifiers::SUPER),
            (KeyCode::Char('x'), KeyModifiers::CONTROL),
            (KeyCode::Enter, KeyModifiers::NONE),
            (KeyCode::PageDown, KeyModifiers::NONE),
            (KeyCode::Tab, KeyModifiers::CONTROL),
            (KeyCode::F(5), KeyModifiers::NONE),
            (KeyCode::Down, KeyModifiers::ALT),
        ] {
            let key = KeyEvent::new(code, modifiers);
            assert_eq!(parse_key_str(&key_str(key)), Some(key), "{}", key_str(key));
        }
        assert_eq!(parse_key_str("SPC").map(|key| key.code), Some(KeyCode::Char(' ')));
        assert_eq!(parse_key_str("nope"), None);
    }
}

#[cfg(test)]
mod menu_edit_tests {
    use super::*;
    #[test]
    fn logical_select_all_and_delete_edit_the_active_text_buffer() {
        let mut editor = Editor::new(crate::Runtime::new(), crate::EditorConfig::default());
        editor.active_buffer_mut().insert_str("one\ntwo");
        assert!(editor.perform_edit_action("select-all"));
        assert!(editor.perform_edit_action("delete"));
        assert!(editor.active_buffer().lines.len() == 1 && editor.active_buffer().lines[0].is_empty());
    }
}
