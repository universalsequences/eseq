//! The FM-1 controller map (`content/ui/midi-fm1.lisp`) against the real
//! model: what reaches the device when it appears, the track list and the
//! current (armed) track, a step toggled from its keys coming back as the
//! page it shows, and GLO mode's global settings.

use super::views::distro;
use super::*;
use crate::midi_dispatch::{dispatch_midi_to_lisp, register_device_state, sync_midi_devices, sync_midi_port};
use sequencer::midi_input::service::{Device, Snapshot};
use sequencer::midi_input::{MidiInputEvent, MidiMessage, MidiNoteEvent};

const DEVICE: &str = "FM-1 eseq";

/// Apply what Lisp queued and let the kinds and the observers follow, as the
/// event loop does; returns each SysEx sent to the device (between
/// F0 7D 45 and F7), strings flattened as the host command does.
fn pump(h: &mut Harness) -> Vec<Vec<u8>> {
    let mut sent = Vec::new();
    for _ in 0..4 {
        for (name, payload) in h.custom_commands() {
            if name != "midi-send" {
                h.command(&name, payload);
                continue;
            }
            let Value::Map(map) = &payload else { panic!("midi-send payload: {payload:?}") };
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
            assert_eq!(bytes[..3], [0xF0, 0x7D, 0x45]);
            assert_eq!(bytes.pop(), Some(0xF7));
            assert!(bytes[1..].iter().all(|b| *b < 0x80), "7-bit data: {bytes:?}");
            assert!(bytes.len() - 1 <= 44, "at most 44 data bytes (the device's buffer): {bytes:?}");
            sent.push(bytes[3..].to_vec());
        }
        h.sync();
        h.editor.runtime_mut().run_reactive_cycle();
    }
    sent
}

fn cc(h: &mut Harness, channel: u8, controller: u8, value: u8) {
    assert!(dispatch_midi_to_lisp(&mut h.editor, &MidiInputEvent {
        port: 0, message: MidiMessage::ControlChange { channel, controller, value },
    }));
}

/// A step key pressed and let go.
fn step_key(h: &mut Harness, index: u8) {
    step_hold(h, index, true);
    step_hold(h, index, false);
}

fn step_hold(h: &mut Harness, index: u8, on: bool) {
    assert!(dispatch_midi_to_lisp(&mut h.editor, &MidiInputEvent {
        port: 0,
        message: MidiMessage::Note { channel: 1, note: MidiNoteEvent { note: index, velocity: if on { 0.8 } else { 0.0 }, on } },
    }));
}

/// The last print graph sent (08): param and 16 levels, or [127] when over.
fn graph(sent: &[Vec<u8>]) -> Option<Vec<u8>> {
    sent.iter().rev().find(|m| m[0] == 8).map(|m| m[1..].to_vec())
}

fn step_value(h: &mut Harness, step: usize, field: &str) -> f64 {
    match h.eval(&format!("(let ((t (nth (eseq.kinds/tracks) 0)) (s (nth t.steps {step}))) s.{field})")) {
        Value::Number(n) => n,
        other => panic!("{field}: {other:?}"),
    }
}

fn plug_in(h: &mut Harness) {
    register_device_state(h.editor.runtime_mut());
    sync_midi_port(&mut h.editor, 0, Some(("fm1-id".into(), DEVICE.into())));
    sync_midi_devices(&mut h.editor, Snapshot {
        devices: vec![Device {
            id: "fm1-id".into(), name: DEVICE.into(), enabled: true, connected: true, status: "Connected".into(),
        }],
        error: String::new(),
    });
}

fn page(number: u8, pages: u8, on: &[usize]) -> Vec<u8> {
    [1, number, pages].into_iter().chain((0..16).map(|step| u8::from(on.contains(&step)))).collect()
}

/// The last text sent for line n of the left pane.
fn line(sent: &[Vec<u8>], n: u8) -> String {
    sent.iter().rev().find(|m| m.len() >= 2 && m[..2] == [3, n])
        .map(|m| String::from_utf8_lossy(&m[2..]).into_owned()).unwrap_or_default()
}

/// The last track list sent: (flags, name) per row shown.
fn rows(sent: &[Vec<u8>]) -> Vec<(u8, String)> {
    let Some(at) = sent.iter().rposition(|m| m[0] == 7) else { return Vec::new() };
    let shown = sent[at][1] as usize;
    let mut rows = vec![(0, String::new()); shown];
    for m in &sent[at + 1..] {
        if m[0] == 6 && (m[1] as usize) < shown {
            rows[m[1] as usize] = (m[2], String::from_utf8_lossy(&m[3..]).into_owned());
        }
    }
    rows
}

fn string(value: Value) -> String {
    match value { Value::String(s) => s, other => panic!("{other:?}") }
}

const CURRENT: u8 = 4;
const ARMED: u8 = 8;
const GROUP: u8 = 16;
const RACK: u8 = 32;

#[test]
fn fm1_shows_the_current_track_and_toggles_its_steps_a_page_at_a_time() {
    let mut h = distro();
    register_device_state(h.editor.runtime_mut());
    sync_midi_port(&mut h.editor, 0, Some(("fm1-id".into(), DEVICE.into())));
    h.shared.state.pattern.track_params[0].set_num_steps(32);
    assert!(pump(&mut h).is_empty(), "nothing is sent to a device that is not there");

    // The device appears: the track list with the selected track current
    // (nothing is armed), its name, the project's, the transport.
    plug_in(&mut h);
    let name = string(h.track_field(0, "name"));
    let sent = pump(&mut h);
    assert_eq!(line(&sent, 0), name, "the title is the current track's name: {sent:?}");
    assert_eq!(line(&sent, 1), "track  not armed");
    assert_eq!(line(&sent, 2), "untitled", "an unsaved project: {sent:?}");
    let list = rows(&sent);
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0], (CURRENT, name.clone()));
    assert_eq!(list[1].0, 0);
    assert!(sent.contains(&vec![4, 0, 0, 120, 0, 1, 1]), "stopped, 120 bpm, bar 1 beat 1: {sent:?}");
    assert!(sent.iter().all(|m| [3, 4, 6, 7].contains(&m[0])), "no steps before SEQ mode: {sent:?}");

    // The transport starting lights PLAY.
    h.set_playing(true);
    let sent = pump(&mut h);
    assert!(sent.iter().any(|m| m[..2] == [4, 1]), "{sent:?}");
    h.set_playing(false);
    pump(&mut h);

    // SEQ mode: page 1 of 2, empty, no playhead.
    cc(&mut h, 0, 111, 127);
    let sent = pump(&mut h);
    assert!(sent.contains(&page(0, 2, &[])), "{sent:?}");
    assert!(sent.contains(&vec![2, 127]), "{sent:?}");

    // A white key toggles its step, and the page comes back with it on.
    step_key(&mut h, 3);
    let sent = pump(&mut h);
    assert_eq!(h.eval("(seq-track-step-active? 0 3)"), Value::Bool(true));
    assert_eq!(sent.iter().rev().find(|m| m[0] == 1), Some(&page(0, 2, &[3])), "{sent:?}");

    // ALGORITHM: the second page (steps 17..32), where the same key is step 20.
    cc(&mut h, 1, 25, 1);
    let sent = pump(&mut h);
    assert!(sent.contains(&page(1, 2, &[])), "{sent:?}");
    cc(&mut h, 1, 25, 1);
    assert!(pump(&mut h).iter().all(|m| m[0] != 1), "the last page: the knob stops");
    step_key(&mut h, 3);
    let sent = pump(&mut h);
    assert_eq!(h.eval("(seq-track-step-active? 0 19)"), Value::Bool(true));
    assert_eq!(sent.iter().rev().find(|m| m[0] == 1), Some(&page(1, 2, &[3])), "{sent:?}");

    // EDIT mode's knobs (channel 4, over SEQ mode): the pattern's settings, a line each.
    cc(&mut h, 0, 114, 127);
    cc(&mut h, 3, 20, 16);                                    // KNOB 1: 16 steps longer
    let sent = pump(&mut h);
    assert_eq!(h.track_field(0, "num-steps"), Value::Number(48.0));
    assert!(sent.contains(&page(1, 3, &[3])), "{sent:?}");
    assert_eq!(line(&sent, 2), "1 LEN  48");
    assert_eq!(line(&sent, 3), "2 TB  16");
    cc(&mut h, 3, 21, 1);                                     // KNOB 2: the next timebase
    let sent = pump(&mut h);
    assert_eq!(h.track_field(0, "timebase"), Value::String("32".into()));
    assert_eq!(line(&sent, 3), "2 TB  32");
    cc(&mut h, 3, 22, 5);                                     // KNOB 3: swing
    let sent = pump(&mut h);
    assert_eq!(line(&sent, 4), "3 SWING  55");
    let Value::Number(bpm) = h.eval("transport.bpm") else { panic!("bpm") };
    cc(&mut h, 3, 23, 127);                                   // KNOB 4: the tempo, one down
    let sent = pump(&mut h);
    assert_eq!(h.eval("transport.bpm"), Value::Number(bpm - 1.0));
    assert_eq!(line(&sent, 5), format!("4 BPM  {}", bpm - 1.0));

    // The pattern shrinks to one page: the device is shown the page that is left.
    h.shared.state.pattern.track_params[0].set_num_steps(16);
    let sent = pump(&mut h);
    assert!(sent.contains(&page(0, 1, &[3])), "{sent:?}");

    // EDIT held: the current track's pattern is cleared.
    cc(&mut h, 0, 106, 127);
    pump(&mut h);
    assert_eq!(h.eval("(seq-track-step-active? 0 3)"), Value::Bool(false));
}

#[test]
fn fm1_select_arms_one_row_of_the_track_list_and_the_armed_track_is_current() {
    let mut h = distro();
    h.pkg_tracks(5);
    h.app.group_tracks_recorded(vec![1, 2]).expect("group");
    let (rack, _) = h.app.create_drum_rack_recorded(Some("Kit".into())).expect("rack");
    h.app
        .assign_rack_pad_track_recorded(rack, sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE, 4)
        .expect("pad");
    h.share_buses_and_groups();
    h.sync();
    plug_in(&mut h);
    let names: Vec<String> = (0..5).map(|t| string(h.track_field(t, "name"))).collect();
    let rack_armed = |h: &mut Harness| h.eval("(let ((g (first (filter |g| g.rack (eseq.kinds/groups))))) g.armed)");

    // A track, a group's header over its two members, a track, the rack as one row.
    let sent = pump(&mut h);
    let list = rows(&sent);
    let shape: Vec<(u8, &str)> = list.iter().map(|(f, n)| (*f & !(CURRENT | ARMED), n.as_str())).collect();
    assert_eq!(shape.len(), 6, "{list:?}");
    assert_eq!(shape[0], (0, names[0].as_str()));
    assert_eq!(shape[1].0, GROUP, "{list:?}");
    assert_eq!(shape[2], (1, names[1].as_str()));
    assert_eq!(shape[3], (1, names[2].as_str()));
    assert_eq!(shape[4], (0, names[3].as_str()));
    assert_eq!(shape[5], (RACK, "Kit"), "the pad is not a row of its own: {list:?}");
    assert_eq!(list[0].0 & CURRENT, CURRENT, "the selected track, nothing armed: {list:?}");

    // SELECT a click: the next track (the header is skipped) alone armed, and selected.
    cc(&mut h, 0, 24, 1);
    let sent = pump(&mut h);
    assert_eq!(h.track_field(1, "armed"), Value::Bool(true));
    assert_eq!(h.eval("selection.track.index"), Value::Number(1.0));
    assert_eq!(line(&sent, 0), names[1]);
    assert_eq!(line(&sent, 1), "track  armed");
    assert_eq!(rows(&sent)[2], (1 | CURRENT | ARMED, names[1].clone()), "{:?}", rows(&sent));

    // Three more: past the group to the rack, armed in its place.
    cc(&mut h, 0, 24, 3);
    let sent = pump(&mut h);
    assert_eq!(rack_armed(&mut h), Value::Bool(true));
    assert_eq!(h.track_field(1, "armed"), Value::Bool(false), "the track before is disarmed");
    assert_eq!(line(&sent, 0), "Kit");
    assert_eq!(line(&sent, 1), "drum rack  armed");
    assert!(rows(&sent).contains(&(RACK | CURRENT | ARMED, "Kit".into())), "{:?}", rows(&sent));
    cc(&mut h, 0, 24, 1);                                     // the last row: it stays
    pump(&mut h);
    assert_eq!(rack_armed(&mut h), Value::Bool(true));

    // SEQ mode on a rack: no steps to show.
    cc(&mut h, 0, 111, 127);
    let sent = pump(&mut h);
    assert!(sent.contains(&[1, 0, 0].into_iter().chain([0; 16]).collect::<Vec<u8>>()), "{sent:?}");
    assert_eq!(line(&sent, 2), "a drum rack:");
    cc(&mut h, 0, 111, 0);
    pump(&mut h);

    // EDIT held on the rack: each pad's pattern is cleared.
    h.eval("(seq-toggle-track-step 4 2)");
    pump(&mut h);
    assert_eq!(h.eval("(seq-track-step-active? 4 2)"), Value::Bool(true));
    cc(&mut h, 0, 106, 127);
    pump(&mut h);
    assert_eq!(h.eval("(seq-track-step-active? 4 2)"), Value::Bool(false));

    // Armed from the computer: that track is current, though another is
    // selected. (Track 0: the harness's record-arm vector keeps the length
    // the project started with; pkg_tracks does not grow it as adding a
    // track in the app does.)
    h.eval("(let ((g (first (filter |g| g.rack (eseq.kinds/groups))))) (set! g.armed false))");
    h.eval("(let ((t (nth (eseq.kinds/tracks) 0))) (set! t.armed true))");
    let sent = pump(&mut h);
    assert_eq!(h.eval("selection.track.index"), Value::Number(4.0), "the rack's pad is still selected");
    assert_eq!(line(&sent, 0), names[0]);
    assert!(rows(&sent).contains(&(CURRENT | ARMED, names[0].clone())), "{:?}", rows(&sent));
}

#[test]
fn fm1_sel_opens_a_drum_rack_on_the_last_played_pad_and_home_closes_it() {
    let mut h = distro();
    h.pkg_tracks(4);
    // The harness's record-arm vector does not grow with pkg_tracks; the app's does.
    *h.shared.record_armed.lock().unwrap() = vec![false; 4];
    let (rack, _) = h.app.create_drum_rack_recorded(Some("Kit".into())).expect("rack");
    let first = sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE;
    h.app.assign_rack_pad_track_recorded(rack, first, 2).expect("pad");
    h.app.assign_rack_pad_track_recorded(rack, first + 1, 3).expect("pad");
    h.share_buses_and_groups();
    h.sync();
    plug_in(&mut h);
    let names: Vec<String> = (0..4).map(|t| string(h.track_field(t, "name"))).collect();
    let rack_armed = |h: &mut Harness| h.eval("(let ((g (first (filter |g| g.rack (eseq.kinds/groups))))) g.armed)");
    let armed = |h: &mut Harness| -> Vec<bool> { (0..4).map(|t| h.track_field(t, "armed") == Value::Bool(true)).collect() };
    pump(&mut h);

    // SELECT to the rack's row, and play its second pad (a pad note is the
    // MIDI note less 60): SEL will open the rack there.
    cc(&mut h, 0, 24, 2);
    pump(&mut h);
    assert_eq!(rack_armed(&mut h), Value::Bool(true));
    dispatch_midi_to_lisp(&mut h.editor, &MidiInputEvent {
        port: 0,
        message: MidiMessage::Note { channel: 0, note: MidiNoteEvent { note: (first + 1 + 60) as u8, velocity: 0.8, on: true } },
    });
    pump(&mut h);
    assert_eq!(h.eval("(nth eseq.midi-fm1/last-pad 1)"), Value::Number(3.0));

    // SEL: the rack opens on that pad, armed alone (the rack is not).
    cc(&mut h, 0, 103, 127);
    let sent = pump(&mut h);
    assert_eq!(rack_armed(&mut h), Value::Bool(false));
    assert_eq!(armed(&mut h), [false, false, false, true]);
    assert_eq!(h.eval("selection.track.index"), Value::Number(3.0));
    let list = rows(&sent);
    assert_eq!(list, vec![
        (RACK, "< Kit".into()),
        (1, names[2].clone()),
        (1 | CURRENT | ARMED, names[3].clone()),
    ], "the open rack: its own row, then its pads");
    assert_eq!(line(&sent, 0), names[3]);
    assert_eq!(line(&sent, 1), "pad of Kit  armed");

    // SELECT walks the pads, and up to the rack's own row (all pads armed).
    cc(&mut h, 0, 24, 127);
    let sent = pump(&mut h);
    assert_eq!(armed(&mut h), [false, false, true, false]);
    assert_eq!(rows(&sent)[1], (1 | CURRENT | ARMED, names[2].clone()));
    cc(&mut h, 0, 24, 127);
    let sent = pump(&mut h);
    assert_eq!(rack_armed(&mut h), Value::Bool(true));
    assert_eq!(armed(&mut h), [false; 4]);
    assert_eq!(rows(&sent)[0], (RACK | CURRENT | ARMED, "< Kit".into()), "still open");
    cc(&mut h, 0, 24, 127);
    pump(&mut h);
    assert_eq!(rack_armed(&mut h), Value::Bool(true), "SELECT stays inside the open rack");

    // A pad is a track like any other: SEQ mode shows its steps.
    cc(&mut h, 0, 24, 1);
    cc(&mut h, 0, 111, 127);
    let sent = pump(&mut h);
    assert_eq!(armed(&mut h), [false, false, true, false]);
    assert!(sent.contains(&page(0, 1, &[])), "the pad's page: {sent:?}");

    // HOME (the device leaves SEQ mode first): the rack closes, armed again,
    // and remembers the pad it was on.
    cc(&mut h, 0, 111, 0);
    cc(&mut h, 0, 108, 127);
    let sent = pump(&mut h);
    assert_eq!(rack_armed(&mut h), Value::Bool(true));
    assert_eq!(armed(&mut h), [false; 4]);
    assert_eq!(rows(&sent).last(), Some(&(RACK | CURRENT | ARMED, "Kit".into())), "{:?}", rows(&sent));
    assert_eq!(line(&sent, 1), "drum rack  armed");

    // SEL again: back on that pad. SEL in it closes it too.
    cc(&mut h, 0, 103, 127);
    pump(&mut h);
    assert_eq!(armed(&mut h), [false, false, true, false]);
    cc(&mut h, 0, 103, 127);
    pump(&mut h);
    assert_eq!(rack_armed(&mut h), Value::Bool(true));
    assert_eq!(h.eval("eseq.midi-fm1/open-rack"), Value::Nil);
}

#[test]
fn fm1_a_held_step_takes_the_knobs_as_p_locks_and_recording_prints_them() {
    let mut h = distro();
    plug_in(&mut h);
    cc(&mut h, 0, 111, 127);
    pump(&mut h);

    // A short press on an off step turns it on; on an on step, off.
    step_key(&mut h, 2);
    pump(&mut h);
    assert_eq!(h.eval("(seq-track-step-active? 0 2)"), Value::Bool(true));
    step_key(&mut h, 2);
    pump(&mut h);
    assert_eq!(h.eval("(seq-track-step-active? 0 2)"), Value::Bool(false));

    // Held, an off step is on at once, and the knobs set it.
    step_hold(&mut h, 4, true);
    let sent = pump(&mut h);
    assert_eq!(h.eval("(seq-track-step-active? 0 4)"), Value::Bool(true));
    assert_eq!(line(&sent, 2), "1 XPOSE  0", "the held step's values: {sent:?}");
    let vel = step_value(&mut h, 4, "velocity");
    cc(&mut h, 1, 20, 3);                                     // KNOB 1: transpose +3
    cc(&mut h, 1, 21, 127);                                   // KNOB 2: velocity a click down
    cc(&mut h, 1, 22, 2);                                     // KNOB 3: duration two rungs up
    cc(&mut h, 1, 23, 2);                                     // KNOB 4: a 3-hit ratchet
    let sent = pump(&mut h);
    assert_eq!(step_value(&mut h, 4, "transpose"), 3.0);
    assert!((step_value(&mut h, 4, "velocity") - (vel - 0.02)).abs() < 1e-4);
    assert_eq!(step_value(&mut h, 4, "duration"), 2.0, "1 -> 1.5 -> 2");
    assert_eq!(step_value(&mut h, 4, "retrig"), 2.0, "3 hits: 2 repeats");
    assert_eq!(step_value(&mut h, 4, "retrig-rate"), 12.0, "3 hits a 16th: 12 a beat");
    assert_eq!(line(&sent, 1), "STEP 5  RATCHET 3x");
    assert_eq!(line(&sent, 5), "4 RATCHET  3x");
    let g = graph(&sent).expect("the graph");
    assert_eq!(g[0], 3, "the ratchet graphed: {g:?}");
    assert_eq!(g[1 + 4], 28, "step 5: rung 2 of 9 (3 hits) = 28: {g:?}");
    assert_eq!(g[1], 127, "step 1: no trig: {g:?}");

    // Let go: it stays on (a p-lock, not a toggle), and the graph is over.
    step_hold(&mut h, 4, false);
    let sent = pump(&mut h);
    assert_eq!(h.eval("(seq-track-step-active? 0 4)"), Value::Bool(true));
    assert_eq!(graph(&sent), Some(vec![127]));
    assert_eq!(line(&sent, 2), "hold a step,");

    // Nothing held, not recording: the knobs do nothing.
    cc(&mut h, 1, 20, 1);
    pump(&mut h);
    assert_eq!(step_value(&mut h, 4, "transpose"), 3.0);
    assert!(h.shared.step_print.lock().unwrap().latched(0, crate::step_print::PrintTarget::Step(StepParam::Transpose)).is_none());

    // Playing and recording: KNOB 2 prints velocity (from the step under the
    // playhead), graphed; the device's 0 lets it go.
    h.set_playing(true);
    h.shared.recording.store(true, Ordering::Relaxed);
    pump(&mut h);
    cc(&mut h, 1, 21, 5);
    let sent = pump(&mut h);
    let latched = h.shared.step_print.lock().unwrap().latched(0, crate::step_print::PrintTarget::Step(StepParam::Velocity));
    assert!(latched.is_some(), "velocity is printing");
    assert_eq!(graph(&sent).map(|g| g[0]), Some(1), "velocity graphed: {sent:?}");
    assert!(line(&sent, 1).starts_with("PRINT  VEL "), "{}", line(&sent, 1));
    cc(&mut h, 1, 23, 1);                                     // KNOB 4: the ratchet prints retrig and rate
    pump(&mut h);
    let print = h.shared.step_print.lock().unwrap();
    assert_eq!(print.latched(0, crate::step_print::PrintTarget::Step(StepParam::Retrig)), Some(1.0));
    assert_eq!(print.latched(0, crate::step_print::PrintTarget::Step(StepParam::RetrigRate)), Some(8.0));
    drop(print);
    cc(&mut h, 1, 21, 0);
    cc(&mut h, 1, 23, 0);
    let sent = pump(&mut h);
    let print = h.shared.step_print.lock().unwrap();
    assert!(print.latched(0, crate::step_print::PrintTarget::Step(StepParam::Velocity)).is_none(), "let go");
    assert!(print.latched(0, crate::step_print::PrintTarget::Step(StepParam::Retrig)).is_none(), "let go");
    drop(print);
    assert_eq!(graph(&sent), Some(vec![127]), "the print is over");
}

#[test]
fn fm1_glo_mode_knobs_set_the_metronome_record_quantize_scene_transpose_and_tempo() {
    let mut h = distro();
    plug_in(&mut h);
    pump(&mut h);
    let Value::Number(bpm) = h.eval("transport.bpm") else { panic!("bpm") };

    cc(&mut h, 0, 107, 127);
    let sent = pump(&mut h);
    assert_eq!(line(&sent, 2), "1 MET  off");
    let quantize = string(h.eval("transport.record-quantize"));
    assert_eq!(line(&sent, 3), format!("2 QUANT  {quantize}"));
    assert_eq!(line(&sent, 4), "3 XPOSE  0");
    assert_eq!(line(&sent, 5), format!("4 BPM  {bpm}"));

    cc(&mut h, 2, 20, 1);                                     // KNOB 1 clockwise: the metronome on
    let sent = pump(&mut h);
    assert_eq!(h.eval("transport.metronome"), Value::Bool(true));
    assert_eq!(line(&sent, 2), "1 MET  on");
    assert!(sent.iter().any(|m| m[0] == 4 && m[1] & 8 != 0), "the transport says so: {sent:?}");
    cc(&mut h, 2, 21, 1);                                     // KNOB 2: the next record quantize
    let sent = pump(&mut h);
    let next = string(h.eval("transport.record-quantize"));
    assert_ne!(next, quantize);
    assert_eq!(line(&sent, 3), format!("2 QUANT  {next}"));
    cc(&mut h, 2, 22, 2);                                     // KNOB 3: the scene two semitones up
    let sent = pump(&mut h);
    assert_eq!(h.eval("eseq.transport/scene-transpose"), Value::Number(2.0));
    assert_eq!(line(&sent, 4), "3 XPOSE  +2");
    cc(&mut h, 2, 23, 1);                                     // KNOB 4: the tempo
    let sent = pump(&mut h);
    assert_eq!(h.eval("transport.bpm"), Value::Number(bpm + 1.0));
    assert_eq!(line(&sent, 5), format!("4 BPM  {}", bpm + 1.0));
    cc(&mut h, 2, 20, 127);                                   // and back: off
    pump(&mut h);
    assert_eq!(h.eval("transport.metronome"), Value::Bool(false));

    // SEQ mode keeps GLO mode (the keys' mode and the knobs' layer); EDIT
    // mode leaves it.
    cc(&mut h, 0, 111, 127);
    pump(&mut h);
    assert_eq!(h.eval("eseq.midi-fm1/glo-mode"), Value::Bool(true));
    cc(&mut h, 0, 114, 127);
    pump(&mut h);
    assert_eq!(h.eval("eseq.midi-fm1/glo-mode"), Value::Bool(false));
    assert_eq!(h.eval("eseq.midi-fm1/edit-mode"), Value::Bool(true));
}
