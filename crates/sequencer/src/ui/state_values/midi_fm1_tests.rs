//! The FM-1 controller map (`content/ui/midi-fm1.lisp`): what its controls do
//! and what goes back to the device, through the shipped entry point, over
//! seeded kinds. `host_kinds/tests/midi_fm1.rs` runs it against the real model.
use super::*;
use crate::midi_dispatch::{dispatch_midi_to_lisp, register_device_state, sync_midi_devices, sync_midi_port};
use sequencer::midi_input::service::{Device, Snapshot};
use sequencer::midi_input::{MidiInputEvent, MidiMessage, MidiNoteEvent};

const DEVICE: &str = "FM-1 eseq";

fn fixture(tracks: usize) -> Editor {
    let mut editor = full_grid_editor_for_scroll_tests();
    register_device_state(editor.runtime_mut());
    sync_midi_port(&mut editor, 0, Some(("fm1-id".into(), DEVICE.into())));
    editor.runtime_mut().register_native("seq-rack-macro-value", |_, _| Ok(Value::Number(0.5)));
    for name in ["seq-toggle-track-step", "seq-set-track", "seq-toggle-play", "seq-toggle-record",
                 "seq-set-record-arm", "seq-set-bpm"] {
        editor.runtime_mut().register_native(name, move |args, ctx| {
            ctx.enqueue_command(HostCommand::Custom {
                name: name.into(),
                payload: Value::List(args.iter().cloned().map(|v| Rc::new(RefCell::new(v))).collect()),
            });
            Ok(Value::Bool(true))
        });
    }
    // Track i has steps (step + i) % 2 == 0 on, 16 steps.
    seed_kind_test_tracks(&mut editor, tracks, |track| format!("track-{track}"));
    editor.drain_host_commands();
    editor
}

fn plug_in(editor: &mut Editor) {
    sync_midi_devices(editor, Snapshot {
        devices: vec![Device {
            id: "fm1-id".into(),
            name: DEVICE.into(),
            enabled: true,
            connected: true,
            status: "Connected".into(),
        }],
        error: String::new(),
    });
}

fn cc(editor: &mut Editor, channel: u8, controller: u8, value: u8) -> bool {
    let consumed = dispatch_midi_to_lisp(editor, &MidiInputEvent {
        port: 0, message: MidiMessage::ControlChange { channel, controller, value },
    });
    editor.runtime_mut().run_reactive_cycle();
    consumed
}

fn note(editor: &mut Editor, channel: u8, number: u8, on: bool) -> bool {
    dispatch_midi_to_lisp(editor, &MidiInputEvent {
        port: 0,
        message: MidiMessage::Note { channel, note: MidiNoteEvent {
            note: number, velocity: if on { 0.8 } else { 0.0 }, on,
        } },
    })
}

fn commands(editor: &mut Editor) -> Vec<(String, Value)> {
    editor.drain_host_commands().into_iter().map(|command| match command {
        HostCommand::Custom { name, payload } => (name, payload),
        other => panic!("unexpected FM-1 command: {other:?}"),
    }).collect()
}

/// A drained "midi-send": its bytes, strings as their characters (as the
/// host command flattens them).
fn sent(payload: &Value) -> Vec<u8> {
    let Value::Map(map) = payload else { panic!("midi-send payload: {payload:?}") };
    assert_eq!(*map["device"].borrow(), Value::String(DEVICE.into()));
    let Value::List(items) = &*map["bytes"].borrow() else { panic!("midi-send bytes") };
    let mut bytes = Vec::new();
    for item in items {
        match &*item.borrow() {
            Value::Number(n) => bytes.push(*n as u8),
            Value::String(text) => bytes.extend(text.bytes()),
            other => panic!("midi-send byte: {other:?}"),
        }
    }
    bytes
}

/// Every SysEx sent to the device since the last drain, without F0 7D 45 / F7.
fn feedback(editor: &mut Editor) -> Vec<Vec<u8>> {
    commands(editor).iter().filter(|(name, _)| name == "midi-send").map(|(_, payload)| {
        let bytes = sent(payload);
        assert_eq!(bytes[..3], [0xF0, 0x7D, 0x45]);
        assert_eq!(*bytes.last().unwrap(), 0xF7);
        assert!(bytes[1..bytes.len() - 1].iter().all(|b| *b < 0x80), "7-bit data: {bytes:?}");
        bytes[3..bytes.len() - 1].to_vec()
    }).collect()
}

fn list(values: &[Value]) -> Value {
    Value::List(values.iter().cloned().map(|v| Rc::new(RefCell::new(v))).collect())
}

fn args(values: &[f64]) -> Value {
    Value::List(values.iter().map(|n| Rc::new(RefCell::new(Value::Number(*n)))).collect())
}

#[test]
fn fm1_seq_mode_shows_the_selected_tracks_page_and_toggles_its_steps() {
    let mut editor = fixture(2);
    plug_in(&mut editor);
    feedback(&mut editor);
    // SEQ: the title again (the device may have restarted), the page, the playhead.
    assert!(cc(&mut editor, 0, 111, 127));
    let sent = feedback(&mut editor);
    let page: Vec<u8> = [1, 0, 1].into_iter().chain((0..16).map(|step| u8::from(step % 2 == 0))).collect();
    assert!(sent.contains(&page), "page 1 of 1, even steps on: {sent:?}");
    assert!(sent.contains(&vec![2, 127]), "stopped: no playhead: {sent:?}");
    // A white key is a step of the page: toggled on the selected track, press only,
    // and its release never reaches the live keyboard either.
    assert!(note(&mut editor, 1, 5, true));
    assert_eq!(commands(&mut editor), vec![("seq-toggle-track-step".into(), args(&[0.0, 5.0]))]);
    assert!(note(&mut editor, 1, 5, false));
    assert!(commands(&mut editor).is_empty());
    // The keyboard's own notes are not the map's: they play.
    assert!(!note(&mut editor, 0, 60, true));
    // Back to keyboard mode: nothing more about steps.
    assert!(cc(&mut editor, 0, 111, 0));
    let sent = feedback(&mut editor);
    assert!(sent.iter().all(|m| [3, 4, 6, 7].contains(&m[0])),
        "keyboard mode sends text, state and the track list, no steps: {sent:?}");
}

#[test]
fn fm1_knobs_and_buttons_drive_selection_transport_and_macros() {
    let mut editor = fixture(3);
    plug_in(&mut editor);
    feedback(&mut editor);
    // SELECT a click clockwise: the next track alone armed, and selected
    // (the seeded kinds do not follow, so the next click starts from track 0 again).
    assert!(cc(&mut editor, 0, 24, 1));
    assert_eq!(commands(&mut editor), vec![
        ("seq-set-record-arm".into(), list(&[Value::Number(1.0), Value::Bool(true)])),
        ("seq-set-track".into(), args(&[1.0])),
    ]);
    assert!(cc(&mut editor, 0, 24, 127));                     // and back: stops at the first track
    assert_eq!(commands(&mut editor), vec![
        ("seq-set-record-arm".into(), list(&[Value::Number(0.0), Value::Bool(true)])),
        ("seq-set-track".into(), args(&[0.0])),
    ]);
    assert!(cc(&mut editor, 0, 112, 127));                    // PLAY: on the press only
    assert!(cc(&mut editor, 0, 112, 0));
    assert_eq!(commands(&mut editor), vec![("seq-toggle-play".into(), args(&[]))]);
    assert!(cc(&mut editor, 0, 113, 127));
    assert_eq!(commands(&mut editor), vec![("seq-toggle-record".into(), args(&[]))]);
    assert!(cc(&mut editor, 0, 26, 127));                     // PRESETS: the previous scene
    let scene = commands(&mut editor);
    assert_eq!(scene.len(), 1);
    assert_eq!(scene[0].0, "switch-pattern-relative");
    assert!(cc(&mut editor, 0, 21, 3));                       // KNOB 2: macro 1 up three detents from 0.5
    let macro_edit = commands(&mut editor);
    assert_eq!(macro_edit.len(), 1, "{macro_edit:?}");
    let Value::Map(edit) = &macro_edit[0].1 else { panic!("macro payload") };
    assert_eq!(*edit["id"].borrow(), Value::Number(1.0));
    let Value::Number(value) = *edit["value"].borrow() else { panic!("macro value") };
    assert!((value - 0.56).abs() < 1e-9, "{value}");
    // A control this map leaves alone falls through (ARP no longer arms).
    assert!(!cc(&mut editor, 0, 102, 127));
    assert!(!cc(&mut editor, 0, 110, 127));
}

#[test]
fn fm1_edit_clears_the_current_pattern_and_glo_knobs_drive_the_transport() {
    let mut editor = fixture(2);
    plug_in(&mut editor);
    feedback(&mut editor);
    // EDIT held (the device sends it after a second): the current track's pattern.
    assert!(cc(&mut editor, 0, 106, 127));
    let clear = commands(&mut editor);
    assert_eq!(clear.len(), 1, "{clear:?}");
    assert_eq!(clear[0].0, "menu-pattern-transform");
    let Value::Map(payload) = &clear[0].1 else { panic!("clear payload") };
    assert_eq!(*payload["operation"].borrow(), Value::String("clear".into()));
    assert_eq!(*payload["track"].borrow(), Value::Number(0.0));
    assert!(cc(&mut editor, 0, 106, 0));                      // its release: nothing
    assert!(commands(&mut editor).is_empty());
    // GLO mode's knobs, on channel 3.
    assert!(cc(&mut editor, 0, 107, 127));
    feedback(&mut editor);
    assert!(cc(&mut editor, 2, 20, 1));
    assert_eq!(commands(&mut editor), vec![("set-metronome".into(), Value::Bool(true))]);
    assert!(cc(&mut editor, 2, 21, 1));
    let quantize = commands(&mut editor);
    assert_eq!(quantize.len(), 1, "{quantize:?}");
    assert_eq!(quantize[0].0, "set-record-quantize");
    assert!(cc(&mut editor, 2, 23, 2));
    let tempo = commands(&mut editor);
    assert_eq!(tempo.len(), 1, "{tempo:?}");
    assert_eq!(tempo[0].0, "seq-set-bpm");
}
