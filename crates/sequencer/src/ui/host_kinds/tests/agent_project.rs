//! The agent's project tools against a real headless project: what it reads
//! of the mixer, and that its edits land as the user's own would.

use super::*;
use sequencer::agent::harness::{MixTarget, ProjectAction, RenderSection};
use serde_json::{json, Value as Json};

fn project(h: &mut Harness, action: ProjectAction) -> Result<Json, String> {
    let mut ctx = LoopCtx {
        sessions: &mut h.sessions,
        meters: &mut h.meters,
        frame: &mut h.frame,
        gesture: &mut h.gesture,
        track_names: &mut h.track_names,
        shared: &h.shared,
    };
    crate::agent_pane::project::serve(&mut h.app, &mut h.editor, &mut ctx, &action)
}

fn param<'a>(rows: &'a Json, name: &str) -> &'a Json {
    rows.as_array().unwrap().iter().find(|row| row["name"] == name).unwrap_or_else(|| panic!("no {name} in {rows}"))
}

#[test]
fn the_agent_reads_the_mixer_and_edits_effects_and_faders_undoably() {
    let mut h = Harness::new();
    let track = MixTarget::Track(0);

    let mixer = project(&mut h, ProjectAction::Mixer).unwrap();
    let tracks = mixer["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), h.app.tracks.len());
    assert_eq!(tracks[0]["track"], 1);
    assert_eq!(tracks[0]["effects"], json!([]));
    assert_eq!(tracks[0]["output"], "mix");

    // Adding an effect is one undo step and returns what can be set on it.
    let undo_before = h.app.history.undo_len();
    let added = project(&mut h, ProjectAction::AddEffect { target: track, name: "eq8".into() }).unwrap();
    assert_eq!(added["added"], "EQ8");
    assert_eq!(added["slot"], 1);
    assert_eq!(param(&added["params"], "b1 freq")["value"], 80.0);
    assert_eq!(h.app.history.undo_len(), undo_before + 1);
    let mixer = project(&mut h, ProjectAction::Mixer).unwrap();
    assert_eq!(mixer["tracks"][0]["effects"], json!([{ "slot": 1, "name": "EQ8", "enabled": true }]));

    // Parameters are set by name, a choice by its label; the old value
    // comes back so the agent can take a move back.
    let set = project(
        &mut h,
        ProjectAction::SetEffectParams {
            target: track,
            slot: 0,
            params: vec![("b1 type".into(), json!("bell")), ("b1 freq".into(), json!(60)), ("b1 gain".into(), json!(-4.5))],
        },
    )
    .unwrap();
    assert_eq!(param(&set["set"], "b1 freq")["value"], 60.0);
    assert_eq!(param(&set["set"], "b1 freq")["was"], 80.0);
    assert_eq!(param(&set["set"], "b1 type")["value"], "bell");
    assert_eq!(param(&set["set"], "b1 gain")["value"], -4.5);
    assert!(h.app.history.undo_len() > undo_before + 1, "the settings are undoable");
    let read = project(&mut h, ProjectAction::EffectParams { target: track, slot: 0 }).unwrap();
    assert_eq!(param(&read["params"], "b1 gain")["value"], -4.5);

    // A bad name or an out-of-range value changes nothing.
    let bad = project(
        &mut h,
        ProjectAction::SetEffectParams {
            target: track,
            slot: 0,
            params: vec![("b1 freq".into(), json!(100)), ("b1 frequency".into(), json!(50))],
        },
    );
    assert!(bad.unwrap_err().contains("b1 freq"), "the error lists the real names");
    let out_of_range = project(
        &mut h,
        ProjectAction::SetEffectParams { target: track, slot: 0, params: vec![("b1 freq".into(), json!(1.0e9))] },
    );
    assert!(out_of_range.is_err());
    let read = project(&mut h, ProjectAction::EffectParams { target: track, slot: 0 }).unwrap();
    assert_eq!(param(&read["params"], "b1 freq")["value"], 60.0);

    // The fader, in dB.
    let fader = project(&mut h, ProjectAction::SetVolume { target: track, db: -6.0 }).unwrap();
    assert_eq!(fader["volume_db"], -6.0);
    let mixer = project(&mut h, ProjectAction::Mixer).unwrap();
    assert_eq!(mixer["tracks"][0]["volume_db"], -6.0);
    assert_eq!(fader["was"], mixer["tracks"][1]["volume_db"], "the other track still has the fader it started with");
    assert!(project(&mut h, ProjectAction::SetVolume { target: track, db: 40.0 }).is_err());

    // The user's undo takes the fader move back.
    assert!(matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_)));
    let mixer = project(&mut h, ProjectAction::Mixer).unwrap();
    assert_eq!(mixer["tracks"][0]["volume_db"], fader["was"]);

    // Taking an effect back out.
    let removed = project(&mut h, ProjectAction::RemoveEffect { target: track, slot: 0 }).unwrap();
    assert_eq!(removed["removed"], "EQ8");
    assert_eq!(removed["effects"], json!([]));

    // What is not there says what is.
    assert!(project(&mut h, ProjectAction::EffectParams { target: track, slot: 0 }).unwrap_err().contains("no effects"));
    assert!(project(&mut h, ProjectAction::Mixer).is_ok());
    assert!(project(&mut h, ProjectAction::SetVolume { target: MixTarget::Track(99), db: 0.0 }).unwrap_err().contains("no track 100"));

    // Transposing is a sound change the user can undo; the mixer shows it.
    let moved = project(&mut h, ProjectAction::Transpose { track: 0, pad: None, semitones: -7.0 }).unwrap();
    assert_eq!((moved["transpose_semitones"].as_f64(), moved["was"].as_f64()), (Some(-7.0), Some(0.0)));
    assert_eq!(project(&mut h, ProjectAction::Mixer).unwrap()["tracks"][0]["transpose_semitones"], -7.0);
    assert!(project(&mut h, ProjectAction::Transpose { track: 0, pad: None, semitones: 90.0 }).is_err());
    assert!(matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_)));
    assert_eq!(project(&mut h, ProjectAction::Mixer).unwrap()["tracks"][0]["transpose_semitones"], 0.0);

    // A track with no synthesised instrument says so instead of listing nothing.
    let none = project(&mut h, ProjectAction::InstrumentParams { track: 0, pad: None });
    if let Err(why) = &none {
        assert!(why.contains("track 1"), "{why}");
        assert!(project(&mut h, ProjectAction::SetInstrumentParams { track: 0, pad: None, params: vec![("x".to_string(), json!(1))] }).is_err());
    }
    assert!(project(&mut h, ProjectAction::AddEffect { target: track, name: "Nope".into() }).is_err());
}

#[test]
fn a_snapshot_for_a_scene_render_plays_the_scene_through_clips() {
    let mut h = Harness::new();
    h.app.state.pattern.patterns[0].set_step_active(0, true);
    let dir = tempfile::tempdir().unwrap();
    let described = project(
        &mut h,
        ProjectAction::Snapshot { dir: dir.path().to_path_buf(), section: RenderSection::Scene { bars: 2.0 } },
    )
    .unwrap();
    assert_eq!(described["section"], "scene");
    assert_eq!(described["bars"], 2.0);
    let path = described["project"].as_str().unwrap();
    let saved = sequencer::project::load_project_from_path(std::path::Path::new(path)).unwrap();
    let arrangement = saved.arrangement.expect("a scene render carries its own arrangement");
    assert_eq!(arrangement.end_beat, 8.0);
    assert!(arrangement.track_lanes.iter().any(|lane| lane.len() == 1 && lane[0].end_beat == 8.0));
    // The user's project is left as it was: no arrangement was committed.
    assert!(!h.app.state.committed_arrangement().is_some_and(|arrangement| arrangement.track_lanes.iter().any(|lane| !lane.is_empty())));

    // With nothing arranged, asking for the arrangement says to use the scene.
    let empty = project(
        &mut h,
        ProjectAction::Snapshot {
            dir: dir.path().to_path_buf(),
            section: RenderSection::Arrangement { from_beat: None, to_beat: None },
        },
    );
    assert!(empty.unwrap_err().contains("scene"));
}

/// The map names a setup the user would have wired by hand: a Modulator
/// track cabled into a track's ext1, moving its filter's cutoff.
#[test]
fn the_modulation_map_reads_slots_what_they_move_and_the_cables() {
    let mut h = Harness::new();
    let track = MixTarget::Track(0);
    let empty = project(&mut h, ProjectAction::ModulationMap).unwrap();
    assert_eq!(empty["tracks"], json!([]));

    let filter = project(&mut h, ProjectAction::AddEffect { target: track, name: "Filter".into() }).unwrap();
    let slot = filter["slot"].as_u64().unwrap() as usize - 1;
    let names: Vec<String> =
        filter["params"].as_array().unwrap().iter().filter_map(|row| row["name"].as_str().map(str::to_string)).collect();
    let depth = names
        .iter()
        .find(|name| name.contains("cutoff") && name.contains("slot 1"))
        .unwrap_or_else(|| panic!("a cutoff depth for slot 1 in {names:?}"))
        .clone();
    assert!(names.iter().any(|name| name == "mod1_source"), "{names:?}");
    project(
        &mut h,
        ProjectAction::SetEffectParams { target: track, slot, params: vec![("mod1_source".into(), json!("ext1")), (depth.clone(), json!(2.0))] },
    )
    .unwrap();

    let modulator = h.app.graph_controller().add_modulator_track().unwrap();
    h.app
        .graph_controller()
        .set_mod_route_to_destination(modulator, 0, sequencer::sequencer::ModDestination::Track(0), 0)
        .unwrap();

    let map = project(&mut h, ProjectAction::ModulationMap).unwrap();
    let tracks = map["tracks"].as_array().unwrap();
    let destination = tracks.iter().find(|row| row["track"] == 1).unwrap_or_else(|| panic!("track 1 in {map}"));
    assert_eq!(destination["cables_in"][0]["into"], "ext1");
    assert_eq!(destination["cables_in"][0]["from_track"], modulator as u64 + 1);
    let device = &destination["modulation"][0];
    assert_eq!((device["on"].as_str(), device["name"].as_str()), (Some("effect"), Some("Filter")));
    assert_eq!(device["slots"][0], json!({ "slot": 1, "source": "ext1" }));
    let moved = &device["moves"][0];
    assert_eq!((moved["param"].as_str(), moved["slot"].as_u64(), moved["depth"].as_f64()), (Some("cutoff"), Some(1), Some(2.0)));
    assert_eq!(moved["depth_param"], depth);

    let source = tracks.iter().find(|row| row["track"] == modulator as u64 + 1).unwrap();
    assert_eq!((source["modulator"].as_bool(), source["feeds_cables"].as_u64()), (Some(true), Some(1)));
    // A Modulator's own settings read like any instrument's.
    let own = project(&mut h, ProjectAction::InstrumentParams { track: modulator, pad: None }).unwrap();
    assert_eq!(own["instrument"], "Modulator");
    assert!(own["params"].as_array().unwrap().iter().any(|row| row["name"] == "mode"));
}

/// The whole modulation flow an agent would run: a new Modulator with a
/// pattern that does not fill a bar, cabled into a track, moving a filter.
#[test]
fn the_agent_writes_a_polymetric_modulator_and_wires_it_to_a_filter() {
    let mut h = Harness::new();
    let track = MixTarget::Track(0);

    // A pattern reads as its length and the steps that are on.
    let before = project(&mut h, ProjectAction::ReadPattern { track: 0, pad: None }).unwrap();
    assert_eq!((before["steps"].as_u64(), before["step_rate"].as_str()), (Some(16), Some("16")));
    assert_eq!(before["length_bars"], 1.0);

    let added = project(&mut h, ProjectAction::AddModulatorTrack).unwrap();
    let modulator = added["track"].as_u64().unwrap() as usize - 1;
    assert_eq!(h.app.tracks.len(), modulator + 1);

    // Thirteen sixteenths: it meets a one-bar part again only after 13 bars.
    let notes = vec![
        json!({ "step": 1, "velocity": 1.0, "length": 2 }),
        json!({ "step": 5, "velocity": 0.5 }),
        json!({ "step": 10, "note": 7, "velocity": 0.8 }),
    ];
    let written = project(&mut h, ProjectAction::WritePattern { track: modulator, steps: Some(13), rate: None, clear: true, notes, pad: None }).unwrap();
    assert_eq!(written["steps"], 13);
    assert_eq!(written["length_bars"], 0.8125);
    let on = written["notes"].as_array().unwrap();
    assert_eq!(on.iter().map(|note| note["step"].as_u64().unwrap()).collect::<Vec<_>>(), vec![1, 5, 10]);
    assert_eq!((on[0]["length"].as_f64(), on[1]["velocity"].as_f64(), on[2]["note"].as_f64()), (Some(2.0), Some(0.5), Some(7.0)));
    assert_eq!(written["pattern"], "13 steps at 16, 3 on");

    // One step taken off again, the rest left alone.
    let fewer = project(
        &mut h,
        ProjectAction::WritePattern { track: modulator, steps: None, rate: None, clear: false, notes: vec![json!({ "step": 5, "on": false })], pad: None },
    )
    .unwrap();
    assert_eq!(fewer["notes"].as_array().unwrap().len(), 2);

    // Bad input changes nothing and says why.
    let bad = |notes: Vec<Json>, steps: Option<usize>, rate: Option<&str>| ProjectAction::WritePattern {
        track: modulator,
        steps,
        rate: rate.map(str::to_string),
        clear: false,
        notes,
        pad: None,
    };
    assert!(project(&mut h, bad(vec![json!({ "step": 14, "velocity": 1 })], None, None)).unwrap_err().contains("13 steps"));
    assert!(project(&mut h, bad(vec![json!({ "step": 1, "velocity": 3 })], None, None)).is_err());
    assert!(project(&mut h, bad(vec![], Some(0), None)).is_err());
    assert!(project(&mut h, bad(vec![], None, Some("5"))).unwrap_err().contains("16T"));
    assert_eq!(project(&mut h, ProjectAction::ReadPattern { track: modulator, pad: None }).unwrap()["notes"].as_array().unwrap().len(), 2);

    // The cable, then a slot that reads it.
    let cable = project(&mut h, ProjectAction::PatchCable { from_track: modulator, to: track, input: 0, remove: false }).unwrap();
    assert_eq!((cable["patched"].as_bool(), cable["was"].as_bool()), (Some(true), Some(false)));
    // A track that makes no modulation signal has nothing to patch from.
    assert!(project(&mut h, ProjectAction::PatchCable { from_track: 0, to: MixTarget::Track(modulator), input: 0, remove: false }).is_err());

    let filter = project(&mut h, ProjectAction::AddEffect { target: track, name: "Filter".into() }).unwrap();
    let slot = filter["slot"].as_u64().unwrap() as usize - 1;
    let depth = filter["params"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["name"].as_str())
        .find(|name| name.contains("cutoff") && name.contains("slot 1"))
        .unwrap()
        .to_string();
    project(&mut h, ProjectAction::SetEffectParams { target: track, slot, params: vec![("mod1_source".into(), json!("ext1")), (depth, json!(2.0))] })
        .unwrap();
    let map = project(&mut h, ProjectAction::ModulationMap).unwrap();
    let destination = map["tracks"].as_array().unwrap().iter().find(|row| row["track"] == 1).unwrap();
    assert_eq!(destination["cables_in"][0]["from_track"], modulator as u64 + 1);
    assert_eq!(destination["modulation"][0]["moves"][0]["param"], "cutoff");

    // Unpatching is its own step, and the user's undo puts the cable back.
    let removed = project(&mut h, ProjectAction::PatchCable { from_track: modulator, to: track, input: 0, remove: true }).unwrap();
    assert_eq!(removed["patched"], false);
    assert!(matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_)));
    assert_eq!(h.app.state.current_mod_connections().len(), 1);
}

/// Steps of a Modulator can each hold their own shape: its settings locked
/// per step, by name, and read back the same way.
#[test]
fn a_modulators_steps_lock_their_own_settings() {
    let mut h = Harness::new();
    let modulator = project(&mut h, ProjectAction::AddModulatorTrack).unwrap()["track"].as_u64().unwrap() as usize - 1;
    let write = |h: &mut Harness, notes: Vec<Json>| {
        project(h, ProjectAction::WritePattern { track: modulator, steps: None, rate: None, clear: false, notes, pad: None })
    };
    let undo_before = h.app.history.undo_len();
    let written = write(
        &mut h,
        vec![
            json!({ "step": 1, "locks": { "mode": "lfo" } }),
            json!({ "step": 4, "locks": { "mode": "adsr", "attack": 5 } }),
        ],
    )
    .unwrap();
    let notes = written["notes"].as_array().unwrap();
    // A lock switches its step on.
    assert_eq!(notes.iter().map(|note| note["step"].as_u64().unwrap()).collect::<Vec<_>>(), vec![1, 4]);
    assert_eq!(notes[0]["locks"], json!({ "mode": "lfo" }));
    assert_eq!(notes[1]["locks"]["mode"], "adsr");
    assert_eq!(notes[1]["locks"]["attack"], 5.0);
    assert!(h.app.history.undo_len() > undo_before, "locks are undoable edits");
    // The track's own setting is untouched.
    let own = project(&mut h, ProjectAction::InstrumentParams { track: modulator, pad: None }).unwrap();
    assert_ne!(param(&own["params"], "mode")["value"], "adsr");

    // null takes one lock off; the step's other lock stays.
    let fewer = write(&mut h, vec![json!({ "step": 4, "locks": { "attack": null } })]).unwrap();
    assert_eq!(fewer["notes"][1]["locks"], json!({ "mode": "adsr" }));

    // A wrong name or value changes nothing.
    assert!(write(&mut h, vec![json!({ "step": 2, "locks": { "nope": 1 } })]).unwrap_err().contains("instrument_params"));
    assert!(write(&mut h, vec![json!({ "step": 2, "locks": { "mode": "wobble" } })]).is_err());
    assert_eq!(project(&mut h, ProjectAction::ReadPattern { track: modulator, pad: None }).unwrap()["notes"].as_array().unwrap().len(), 2);
}

/// A stereo WAV of a short tone in `dir`, for building rack pads from.
fn tone_wav(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    let spec = hound::WavSpec { channels: 2, sample_rate: 48_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for n in 0..4800 {
        let value = 0.5 * (n as f32 * 0.02).sin();
        writer.write_sample(value).unwrap();
        writer.write_sample(value).unwrap();
    }
    writer.finalize().unwrap();
    path
}

/// Drum kits are racks: the instrument a user means by "the kick" sits on a
/// pad. The instrument tools reach it there, by pad number or on their own
/// when the rack has one.
#[test]
fn the_instrument_tools_reach_instruments_on_rack_pads() {
    let mut h = Harness::new();
    let folder = tempfile::tempdir().unwrap();
    let (kick, hat) = (tone_wav(folder.path(), "kick.wav"), tone_wav(folder.path(), "hat.wav"));
    let single = h.app.graph_controller().add_sampler_rack_track(std::slice::from_ref(&kick)).unwrap();
    h.app.commit_created_track(single, "Add rack track").unwrap();
    let kit = h.app.graph_controller().add_sampler_rack_track(&[kick.clone(), hat]).unwrap();
    h.app.commit_created_track(kit, "Add rack track").unwrap();

    // The mixer says which tracks are racks and what is on each pad.
    let mixer = project(&mut h, ProjectAction::Mixer).unwrap();
    assert_eq!(mixer["tracks"][single]["rack_pads"].as_array().unwrap().len(), 1);
    assert_eq!(mixer["tracks"][kit]["rack_pads"][1]["pad"], 2);
    assert!(mixer["tracks"][0].get("rack_pads").is_none());

    // One pad: no need to say which.
    let read = project(&mut h, ProjectAction::InstrumentParams { track: single, pad: None }).unwrap();
    assert_eq!(read["pad"], 1);
    let rows = read["params"].as_array().unwrap();
    let knob = rows.iter().find(|row| row["min"].is_number() && row["max"].is_number()).expect("a continuous parameter");
    let name = knob["name"].as_str().unwrap().to_string();
    let (low, high, was) = (knob["min"].as_f64().unwrap(), knob["max"].as_f64().unwrap(), knob["value"].as_f64().unwrap());
    let target = if (was - high).abs() > (was - low).abs() { high } else { low };

    let set = project(&mut h, ProjectAction::SetInstrumentParams { track: single, pad: None, params: vec![(name.clone(), json!(target))] }).unwrap();
    assert_eq!((set["pad"].as_u64(), set["set"][0]["value"].as_f64(), set["set"][0]["was"].as_f64()), (Some(1), Some(target), Some(was)));
    let again = project(&mut h, ProjectAction::InstrumentParams { track: single, pad: None }).unwrap();
    assert_eq!(param(&again["params"], &name)["value"].as_f64(), Some(target));
    // The user's undo takes the pad edit back, and the tool can set it again.
    let undone = matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_));
    let after_undo = project(&mut h, ProjectAction::InstrumentParams { track: single, pad: None }).unwrap();
    assert!(undone && param(&after_undo["params"], &name)["value"].as_f64() == Some(was), "undo={undone}, value={}", param(&after_undo["params"], &name)["value"]);
    project(&mut h, ProjectAction::SetInstrumentParams { track: single, pad: None, params: vec![(name.clone(), json!(target))] }).unwrap();

    // Tuning a pad.
    let tuned = project(&mut h, ProjectAction::Transpose { track: single, pad: None, semitones: -5.0 }).unwrap();
    assert_eq!((tuned["pad"].as_u64(), tuned["transpose_semitones"].as_f64(), tuned["was"].as_f64()), (Some(1), Some(-5.0), Some(0.0)));
    assert_eq!(project(&mut h, ProjectAction::InstrumentParams { track: single, pad: None }).unwrap()["transpose_semitones"], -5.0);

    // A step of the rack's pattern locking a pad setting.
    let locked = project(
        &mut h,
        ProjectAction::WritePattern { track: single, steps: None, rate: None, clear: false, notes: vec![json!({ "step": 3, "locks": { name.clone(): was } })], pad: None },
    )
    .unwrap();
    let step = locked["notes"].as_array().unwrap().iter().find(|note| note["step"] == 3).expect("step 3 is on");
    assert_eq!(step["locks"][&name].as_f64(), Some(was));

    // Several pads: it must be told which, and says what there is.
    let which = project(&mut h, ProjectAction::InstrumentParams { track: kit, pad: None }).unwrap_err();
    assert!(which.contains("`pad`") && which.contains("1 ") && which.contains("2 "), "{which}");
    assert_eq!(project(&mut h, ProjectAction::InstrumentParams { track: kit, pad: Some(1) }).unwrap()["pad"], 2);
    assert!(project(&mut h, ProjectAction::InstrumentParams { track: kit, pad: Some(7) }).unwrap_err().contains("pads are"));
    // A plain track has no pads to name.
    assert!(project(&mut h, ProjectAction::Transpose { track: 0, pad: Some(0), semitones: 1.0 }).unwrap_err().contains("not a rack"));
}

#[test]
fn the_live_endpoint_is_off_until_the_user_sets_its_option() {
    use crate::agent_pane::endpoint::{wanted, OPTION};
    // The whole UI, as the app boots it: the pane's module declares the option.
    let mut h = Harness::with_root(UiRoot::Distro);
    assert_eq!(h.editor.runtime().state_value(OPTION), Some(Value::Bool(false)), "declared, and off");
    assert!(!wanted(&h.editor));
    h.eval(&format!("(setopt {OPTION} true)"));
    assert!(wanted(&h.editor));
    h.eval(&format!("(setopt {OPTION} false)"));
    assert!(!wanted(&h.editor));
}

#[test]
fn the_pane_draws_a_card_for_each_outside_agents_tried_forms_and_mix_changes() {
    let mut h = Harness::with_root(UiRoot::Distro);
    let shown = |h: &mut Harness, code: &str| {
        let value = h.eval(code);
        h.editor.runtime().format_value(&value)
    };
    let outside = "(list (dict :client \"codex\" :tried (list (dict :label \"def shade\" :open false))))";
    let cards = shown(&mut h, &format!("(eseq.agent-pane/artifacts-view (list) (list) {outside})"));
    assert!(cards.contains("codex is trying in the app"), "{cards}");
    assert!(cards.contains("agent-pane-tried-codex") && cards.contains("agent-pane-keep-codex"), "{cards}");
    let own = shown(&mut h, "(eseq.agent-pane/artifacts-view (list) (list (dict :label \"def shade\" :open false)) (list))");
    assert!(own.contains("Trying in the app") && own.contains("\"agent-pane-keep\""), "{own}");

    let channels = "(list (dict :channel \"track 4 (Kick)\" :count 1 :effects (list (dict :effect \"\" :added false :removed false :copied false :sets (list (dict :name \"volume\" :was \"-12\" :now \"-9\"))))))";
    let changes = shown(&mut h, &format!("(eseq.agent-pane/changes-card {channels} \"agent-pane-changes-codex\" \"Changes to your mix by codex\")"));
    assert!(changes.contains("Changes to your mix by codex") && changes.contains("agent-pane-changes-codex-change-0-0"), "{changes}");
    let own = shown(&mut h, &format!("(eseq.agent-pane/changes-card {channels} \"agent-pane-changes\" \"Changes to your mix\")"));
    assert!(own.contains("agent-pane-change-0-0"), "the pane's own card keeps its keys: {own}");
    // The Keep of an outside agent's card names it.
    assert_eq!(shown(&mut h, "(get (eseq.agent-pane/tried-payload \"codex\" nil) :client)"), "\"codex\"");
    assert_eq!(shown(&mut h, "(len (eseq.agent-pane/tried-payload nil nil))"), "0");
}

#[test]
fn the_apps_lisp_tools_change_the_users_project_within_their_reach() {
    use crate::agent_pane::lisp_tools::{call, specs};
    use sequencer::agent::harness::{live_host, LiveHost};
    // The whole UI, as the app boots it: the pane's module loads the registry.
    let mut h = Harness::with_root(UiRoot::Distro);
    h.sync();
    let listed: Json = serde_json::from_str(&specs(&mut h.editor).unwrap()).unwrap();
    let names: Vec<&str> = listed.as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
    for name in ["track_names", "find_sounds", "add_sound_track", "set_tempo", "module_kinds", "add_module"] {
        assert!(names.contains(&name), "{name} is listed: {names:?}");
    }
    let bpm = |h: &Harness| h.app.state.transport.bpm.load(Ordering::Relaxed);
    let (tempo, tracks) = (bpm(&h), h.app.tracks.len());
    assert_ne!(tempo, 97);

    // At the reach a pane starts with, reading tools run and the rest are refused.
    assert_eq!(*LiveHost::reach_for_tests(live_host()), "mix");
    assert!(call(&mut h.editor, "track_names", &json!({})).unwrap().starts_with("0  "));
    assert!(call(&mut h.editor, "module_kinds", &json!({})).unwrap().contains("jaki  alez.jaki.kind\n"));
    let sounds = call(&mut h.editor, "find_sounds", &json!({ "all": "role:kick", "limit": 1 })).unwrap();
    assert!(sounds.contains("(load: \"Drums/808 Kick/\")"), "{sounds}");
    for (name, input) in [
        ("set_tempo", json!({ "bpm": 97 })),
        ("add_module", json!({ "kind": "jaki" })),
        ("add_sound_track", json!({ "instrument": "Drums/808 Kick/" })),
    ] {
        let refused = call(&mut h.editor, name, &input).unwrap_err();
        assert!(refused.contains("write patterns or add tracks"), "{name}: {refused}");
    }
    h.drain();
    assert_eq!((bpm(&h), h.app.tracks.len()), (tempo, tracks), "a refused call changes nothing");

    // With parts allowed they act on this project, as the user's own edits do.
    *LiveHost::reach_for_tests(live_host()) = "parts".to_string();
    assert_eq!(call(&mut h.editor, "set_tempo", &json!({ "bpm": 97 })).unwrap(), "Tempo set to 97 BPM.");
    h.drain();
    assert_eq!(bpm(&h), 97);
    h.undo();
    assert_eq!(bpm(&h), tempo, "the user can undo it");
    assert_eq!(call(&mut h.editor, "set_tempo", &json!({ "bpm": 97 })).unwrap(), "Tempo set to 97 BPM.");
    assert!(call(&mut h.editor, "set_tempo", &json!({ "bpm": 900 })).unwrap().starts_with("The tempo was not changed: 900"));
    h.drain();
    assert_eq!(bpm(&h), 97);

    let modules = crate::host_commands::instances::instance_ids(&h.app);
    assert_eq!(call(&mut h.editor, "add_module", &json!({ "kind": "Jaki" })).unwrap(), "Adding a jaki module from alez.jaki.kind.");
    h.drain();
    assert_eq!(crate::host_commands::instances::instance_ids(&h.app).difference(&modules).count(), 1, "a jaki was added");
    assert!(call(&mut h.editor, "add_module", &json!({ "kind": "nope" })).unwrap().starts_with("No kind named nope."));
    h.drain();
    assert_eq!(crate::host_commands::instances::instance_ids(&h.app).len(), modules.len() + 1);

    // The instrument compiles in the background, so only the command the
    // browser's own Add sends is checked here, not the new track.
    let adding = call(&mut h.editor, "add_sound_track", &json!({ "instrument": "Drums/808 Kick/", "preset": "Spinz Slide" })).unwrap();
    assert_eq!(adding, "Adding a track: Drums/808 Kick/ at preset Spinz Slide");
    let queued: Vec<String> = h
        .editor
        .drain_host_commands()
        .into_iter()
        .filter_map(|command| match command {
            HostCommand::Custom { name, payload } if name == "add-track-instrument" => Some(h.editor.runtime().format_value(&payload)),
            _ => None,
        })
        .collect();
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert!(queued[0].contains("\"Drums/808 Kick/\"") && queued[0].contains("\"Spinz Slide\""), "{queued:?}");
    *LiveHost::reach_for_tests(live_host()) = "mix".to_string();
}
