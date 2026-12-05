//! Which character keys are held down right now, for Lisp that plays a key
//! like an instrument (alez.spores: hold z/x/c to steer a card, let go to
//! hand the orb back).
//!
//! Keymaps and `:on-key` handlers only ever see presses; a release reaches
//! the editor only as a live-keyboard note-off. The event loop reports every
//! character key's press and release here (`note_key`) before routing it,
//! and `(keys-held)` / `(key-held? "z")` read the set from Lisp, typically
//! from an instance's `:on-tick`. Keys are lowercased, so Shift+Z holds "z".
//! The set lives on the UI thread; losing a release (focus moved away mid
//! hold) leaves a key held until it is pressed and released again or
//! `(keys-held-clear)` runs.

use std::cell::RefCell;
use std::collections::BTreeSet;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use eseqlisp::Runtime;
use eseqlisp::vm::Value;

thread_local! {
    static HELD: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}

fn key_name(code: KeyCode) -> Option<String> {
    match code {
        KeyCode::Char(c) => Some(c.to_lowercase().collect()),
        _ => None,
    }
}

/// Record a key event: a press holds a character key, a release lets it go.
pub(crate) fn note_key(key: &KeyEvent) {
    let Some(name) = key_name(key.code) else {
        return;
    };
    HELD.with(|held| {
        let mut held = held.borrow_mut();
        match key.kind {
            KeyEventKind::Press | KeyEventKind::Repeat => {
                held.insert(name);
            }
            KeyEventKind::Release => {
                held.remove(&name);
            }
        }
    });
}

pub(crate) fn is_held(name: &str) -> bool {
    HELD.with(|held| held.borrow().contains(&name.to_lowercase()))
}

pub(crate) fn clear() {
    HELD.with(|held| held.borrow_mut().clear());
}

pub(crate) fn register_natives(runtime: &mut Runtime) {
    runtime.register_native("keys-held", |_args, _ctx| {
        let keys = HELD.with(|held| held.borrow().iter().cloned().collect::<Vec<_>>());
        Ok(crate::values::list_value(keys.into_iter().map(Value::String)))
    });
    runtime.register_native("key-held?", |args, _ctx| match args.first() {
        Some(Value::String(name)) => Ok(Value::Bool(is_held(name))),
        _ => Err("key-held?: expected a key string such as \"z\"".into()),
    });
    runtime.register_native("keys-held-clear", |_args, _ctx| {
        clear();
        Ok(Value::Nil)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(c: char, kind: KeyEventKind) -> KeyEvent {
        let mut event = KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        event.kind = kind;
        event
    }

    #[test]
    fn presses_hold_and_releases_let_go_case_insensitively() {
        clear();
        note_key(&key('Z', KeyEventKind::Press));
        assert!(is_held("z"));
        note_key(&key('x', KeyEventKind::Press));
        note_key(&key('z', KeyEventKind::Release));
        assert!(!is_held("z"));
        assert!(is_held("x"));
        clear();
        assert!(!is_held("x"));
    }
}
