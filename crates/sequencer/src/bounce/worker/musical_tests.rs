//! Small saved songs with audible expectations, exercised through Save and export.
use super::*;
use crate::app::App;
use crate::audio::engine;
use crate::bounce::session::WorkerEngine;
use crate::project::ProjectFile;
use crate::sequencer::{ArrClip, ProjectArrangement, StepParam, TrackOutput};
use std::sync::Arc;

const SAMPLE_RATE: u32 = 48_000;
const FRAMES_PER_BEAT: usize = 24_000; // 120 BPM

fn saved_song(folder: &Path, configure: impl FnOnce(&mut App)) -> ProjectFile {
    let sample_path = folder.join("pulse.wav");
    write_pulse(&sample_path, 440.0);
    let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
    let engine = &owner.0;
    let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
        engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
    app.graph_controller().add_track(&sample_path).unwrap();
    app.state.pattern.patterns[0].set_step_active(0, true);
    set_clips(&app, 2.0, &[(0.0, 2.0)]);
    configure(&mut app);
    let project = app.capture_project("musical-export-fixture").unwrap();
    assert_eq!(project.bpm, 120);
    project
}

fn write_pulse(path: &Path, frequency: f32) {
    let mut sample = hound::WavWriter::create(path, hound::WavSpec {
        channels: 2, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }).unwrap();
    // Twenty milliseconds: separate hits cannot overlap without an effect.
    for frame in 0..960 {
        let value = 0.2 * (std::f32::consts::TAU * frequency * frame as f32 / SAMPLE_RATE as f32).cos();
        sample.write_sample(value).unwrap();
        sample.write_sample(value * 0.5).unwrap();
    }
    sample.finalize().unwrap();
}

fn set_clips(app: &App, end: f64, ranges: &[(f64, f64)]) {
    let pattern = app.state.capture_project_scenes().scenes[0].cells[0].unwrap();
    let mut arrangement = ProjectArrangement::new(app.state.active_track_count(), end);
    for &(start, end) in ranges {
        let id = arrangement.allocate_clip_id().unwrap();
        arrangement.track_lanes[0].push(ArrClip::new(id, start, end, Some(pattern.0)));
    }
    app.state.set_committed_arrangement(Some(arrangement)).unwrap();
}

fn render(folder: &Path, name: &str, project: &ProjectFile,
    selection: Option<(f64, f64)>, tail_seconds: f64,
) -> Vec<f32> {
    let path = folder.join(format!("{name}.json"));
    serde_json::to_writer(File::create(&path).unwrap(), project).unwrap();
    let destination = folder.join(format!("{name}.wav"));
    let options = ExportOptions {
        project: path, destination: destination.clone(), sample_rate: SAMPLE_RATE,
        tail_seconds, selection, replace: false, cancel_path: None, analysis_path: None,
        target: BounceTarget::Master,
    };
    let summary = export_project(&options, &BounceCancellation::default(), |_| {}).unwrap();
    let mut wav = hound::WavReader::open(destination).unwrap();
    assert_eq!(wav.spec().channels, 2);
    assert_eq!(wav.spec().sample_rate, SAMPLE_RATE);
    let samples: Vec<f32> = wav.samples::<f32>().collect::<Result<_, _>>().unwrap();
    assert_eq!(samples.len(), summary.frames as usize * 2);
    assert!(samples.iter().all(|sample| sample.is_finite()));
    samples
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |peak, sample| peak.max(sample.abs()))
}

#[track_caller]
fn assert_audio_matches(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len());
    let difference = actual.iter().zip(expected)
        .map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
    assert!(difference < 1e-6, "maximum sample difference: {difference}");
}

#[test]
fn saved_clip_restart_preserves_sub_block_timing_and_silent_gap() {
    let folder = tempfile::tempdir().unwrap();
    let second_beat = 0.75037;
    let project = saved_song(folder.path(), |app| {
        set_clips(app, 1.25, &[(0.0, 0.25), (second_beat, 1.0)]);
    });
    let audio = render(folder.path(), "clips", &project, None, 0.0);
    assert_eq!(audio.len(), 30_000 * 2);
    let second_frame = (second_beat * FRAMES_PER_BEAT as f64).ceil() as usize;
    assert_ne!(second_frame % engine::ENGINE_BLOCK_FRAMES, 0);
    let onset = |frames: &[f32]| frames.chunks_exact(2)
        .position(|frame| peak(frame) > 1e-6).expect("clip must sound");
    let first_onset = onset(&audio[..2_000 * 2]);
    let second_onset = onset(&audio[2_000 * 2..]) + 2_000;
    assert_eq!(second_onset - first_onset, second_frame,
        "clip restart must land on its authored sample, not the next DSP block");
    assert!(peak(&audio[..960 * 2]) > 0.01);
    assert!(peak(&audio[2_000 * 2..second_frame * 2]) < 1e-7, "gap must stay silent");
    assert!(peak(&audio[(second_frame + 2_000) * 2..]) < 1e-7,
        "no extra notes after the final clip");
}

/// The same one-beat pattern three times, with automation slowing the attack
/// of the second only until its 20 ms hits all but vanish: its first note is
/// already quiet, a p-lock inside it stays loud, and the third is the pattern
/// as it was. The attack is fixed at each note's start, so a value that
/// arrives late misses the note.
#[test]
fn saved_automation_shapes_only_its_span_and_yields_to_a_plock() {
    const ATTACK: usize = 0;
    let folder = tempfile::tempdir().unwrap();
    let song = |automated: Option<(f64, f64)>| {
        saved_song(folder.path(), |app| {
            app.state.pattern.patterns[0].set_step_active(2, true);
            app.state.pattern.track_params[0].set_num_steps(4);
            app.state.pattern.instrument_slots[0].set_plock(2, ATTACK, 0.0);
            set_clips(app, 3.0, &[(0.0, 1.0), (1.0, 2.0), (2.0, 3.0)]);
            if let Some(span) = automated {
                let target = crate::process::ParamTarget::InstrumentParam {
                    param: "attack".into(),
                    param_id: None,
                };
                let points = vec![crate::sequencer::ScenePushPoint { beat: 0.0, value: 400.0 }];
                app.automation_write(0, &target, span, points).unwrap();
            }
        })
    };
    let plain = render(folder.path(), "plain", &song(None), None, 0.0);
    let shaped = render(folder.path(), "automated", &song(Some((1.0, 2.0))), None, 0.0);
    let note = |audio: &[f32], step: usize| {
        let start = step * FRAMES_PER_BEAT / 4;
        peak(&audio[start * 2..(start + 2_000) * 2])
    };
    for step in [0, 2, 4, 6, 8, 10] {
        assert!(note(&plain, step) > 0.01, "step {step} sounds: {}", note(&plain, step));
    }
    let ratios: Vec<f32> = [0, 2, 4, 6, 8, 10]
        .map(|step| note(&shaped, step) / note(&plain, step))
        .to_vec();
    assert!(ratios[2] < 0.2, "the span's first note is quiet: {ratios:?}");
    for (index, what) in [(0, "before"), (1, "before"), (3, "the p-lock"), (4, "after"), (5, "after")] {
        assert!((ratios[index] - 1.0).abs() < 0.05, "{what} plays as written: {ratios:?}");
    }

    // From the top: the first note is scheduled before the song clock runs.
    let opening = render(folder.path(), "opening", &song(Some((0.0, 1.0))), None, 0.0);
    let first = note(&opening, 0) / note(&plain, 0);
    assert!(first < 0.2, "the song's first note is quiet: {first}");
    assert!((note(&opening, 4) / note(&plain, 4) - 1.0).abs() < 0.05);
}

/// The mixer's automation is in an export: a span turned down and panned
/// hard left, then the track as it was.
#[test]
fn saved_mixer_automation_is_heard_in_an_export() {
    use crate::process::ParamTarget;
    let folder = tempfile::tempdir().unwrap();
    let song = |automated: bool| {
        saved_song(folder.path(), |app| {
            app.state.pattern.track_params[0].set_num_steps(4);
            set_clips(app, 3.0, &[(0.0, 1.0), (1.0, 2.0), (2.0, 3.0)]);
            let volume = app.state.pattern.track_params[0].get_volume();
            let lanes = [(ParamTarget::TrackVolume, volume - 20.0 / 66.0), (ParamTarget::TrackPan, -1.0)];
            for (target, value) in lanes.into_iter().filter(|_| automated) {
                let points = vec![crate::sequencer::ScenePushPoint { beat: 0.0, value }];
                app.automation_write(0, &target, (0.5, 1.5), points).unwrap();
            }
        })
    };
    let plain = render(folder.path(), "plain", &song(false), None, 0.0);
    let mixed = render(folder.path(), "mixed", &song(true), None, 0.0);
    let side = |audio: &[f32], beat: usize, side: usize| {
        let start = beat * FRAMES_PER_BEAT;
        let frames = audio[start * 2..(start + 2_000) * 2].chunks(2);
        frames.map(|frame| frame[side].abs()).fold(0.0, f32::max)
    };
    for beat in [0, 2] {
        for channel in [0, 1] {
            let ratio = side(&mixed, beat, channel) / side(&plain, beat, channel);
            assert!((ratio - 1.0).abs() < 0.05, "beat {beat} plays as written: {ratio}");
        }
    }
    let (left, right) = (side(&mixed, 1, 0) / side(&plain, 1, 0), side(&mixed, 1, 1) / side(&plain, 1, 1));
    assert!((0.05..0.25).contains(&left), "20 dB down: {left}");
    assert!(right < 0.02, "panned left: {right}");
}

/// So is a group's volume, in a project saved and opened again.
#[test]
fn saved_group_automation_is_heard_in_an_export() {
    use crate::process::ParamTarget;
    let folder = tempfile::tempdir().unwrap();
    let song = |automated: bool| {
        saved_song(folder.path(), |app| {
            app.state.pattern.track_params[0].set_num_steps(4);
            app.graph_controller().add_blank_sampler_track().unwrap();
            let bus = app.group_tracks_recorded(vec![0, 1]).unwrap();
            set_clips(app, 3.0, &[(0.0, 1.0), (1.0, 2.0), (2.0, 3.0)]);
            if automated {
                let points = vec![crate::sequencer::ScenePushPoint { beat: 0.0, value: 0.0 }];
                app.automation_write(bus, &ParamTarget::TrackVolume, (0.5, 1.5), points).unwrap();
            }
        })
    };
    let plain = render(folder.path(), "plain", &song(false), None, 0.0);
    let mixed = render(folder.path(), "mixed", &song(true), None, 0.0);
    let hit = |audio: &[f32], beat: usize| {
        let start = beat * FRAMES_PER_BEAT;
        peak(&audio[start * 2..(start + 2_000) * 2])
    };
    for beat in [0, 2] {
        let ratio = hit(&mixed, beat) / hit(&plain, beat);
        assert!((ratio - 1.0).abs() < 0.05, "beat {beat} plays as written: {ratio}");
    }
    let ratio = hit(&mixed, 1) / hit(&plain, 1);
    assert!(ratio < 0.02, "the group is down: {ratio}");
}

#[test]
fn saved_velocity_lock_scales_one_note_and_restores_the_next() {
    let folder = tempfile::tempdir().unwrap();
    let reference = saved_song(folder.path(), |app| {
        for step in [2, 3] { app.state.pattern.patterns[0].set_step_active(step, true); }
    });
    let locked = saved_song(folder.path(), |app| {
        for step in [2, 3] { app.state.pattern.patterns[0].set_step_active(step, true); }
        app.state.set_step_param(0, 2, StepParam::Velocity, 0.25);
    });
    let normal = render(folder.path(), "normal", &reference, None, 0.0);
    let quiet = render(folder.path(), "locked", &locked, None, 0.0);
    let note = |step: usize| {
        let start = step * FRAMES_PER_BEAT / 4;
        start * 2..(start + 2_000) * 2
    };
    for step in [0, 3] {
        assert!(peak(&normal[note(step)]) > 0.01);
        assert_audio_matches(&quiet[note(step)], &normal[note(step)]);
    }
    let expected: Vec<_> = normal[note(2)].iter().map(|sample| sample * 0.25).collect();
    assert!(peak(&expected) > 0.002, "locked note must remain audible");
    assert_audio_matches(&quiet[note(2)], &expected);
}

#[test]
fn selected_export_preserves_bus_delay_history_and_tail() {
    let folder = tempfile::tempdir().unwrap();
    let project = saved_song(folder.path(), |app| {
        let bus = app.add_bus_channel("Echo");
        app.set_track_output_all_scenes_unrecorded(0, TrackOutput::Bus(bus));
        let index = app.buses.iter().position(|channel| channel.id == bus).unwrap();
        let slot = app.add_builtin_bus_effect_sync(index, "Str8 Delay").unwrap();
        let descriptor = crate::effects::EffectDescriptor::builtin_insert("Str8 Delay").unwrap();
        for (name, value) in [("wet", 1.0), ("feedback", 0.5), ("left sync", 0.0),
            ("right sync", 0.0), ("left time", 250.0), ("right time", 250.0),
            ("mod amount", 0.0)] {
            let param = descriptor.params.iter().position(|param| param.name == name).unwrap();
            app.set_bus_effect_param(index, slot, param, value).unwrap();
        }
    });
    let full = render(folder.path(), "whole", &project, None, 0.25);
    // No notes in this selected range: all its audio must come from the earlier hit.
    // Both ends fall between DSP block boundaries. The source note is long finished.
    let selected = render(folder.path(), "excerpt", &project, Some((0.4001, 1.5001)), 0.25);
    let first = (0.4001 * FRAMES_PER_BEAT as f64).ceil() as usize;
    let end = (1.5001 * FRAMES_PER_BEAT as f64).ceil() as usize;
    let tail = SAMPLE_RATE as usize / 4;
    assert_eq!(selected.len(), (end - first + tail) * 2);
    assert_audio_matches(&selected, &full[first * 2..(end + tail) * 2]);
    assert!(peak(&selected[..(end - first) * 2]) > 0.001, "prefix must prime the delay");
    assert!(peak(&selected[(end - first) * 2..]) > 0.001, "tail must preserve echoes");
}

fn saved_layer_rack(folder: &Path, configure: impl FnOnce(&mut App)) -> ProjectFile {
    let second = folder.join("second.wav");
    write_pulse(&second, 733.0);
    saved_song(folder, |app| {
        app.graph_controller().group_track_to_instrument_rack(0).unwrap();
        assert_eq!(app.graph_controller().add_sampler_slot_to_rack(0, &second).unwrap(), 1);
        configure(app);
    })
}

#[test]
fn saved_layer_rack_sums_slots_and_preserves_gain_mute_and_solo() {
    let folder = tempfile::tempdir().unwrap();
    let first = saved_layer_rack(folder.path(), |app| {
        assert!(app.set_rack_slot_mute(0, 1, true));
    });
    let second = saved_layer_rack(folder.path(), |app| {
        assert!(app.set_rack_slot_mute(0, 0, true));
    });
    let both = saved_layer_rack(folder.path(), |_| {});
    let solo = saved_layer_rack(folder.path(), |app| {
        assert!(app.set_rack_slot_solo(0, 1, true));
    });
    let quieter = saved_layer_rack(folder.path(), |app| {
        assert!(app.set_rack_slot_gain(0, 1, 0.25));
    });
    let a = render(folder.path(), "first-slot", &first, None, 0.0);
    let b = render(folder.path(), "second-slot", &second, None, 0.0);
    assert!(peak(&a) > 0.01 && peak(&b) > 0.01, "both source slots must sound");
    assert!(a.iter().zip(&b).any(|(a, b)| (a - b).abs() > 0.01),
        "different samples must retain their independent identities");
    let sum: Vec<_> = a.iter().zip(&b).map(|(a, b)| a + b).collect();
    assert_audio_matches(&render(folder.path(), "both-slots", &both, None, 0.0), &sum);
    assert_audio_matches(&render(folder.path(), "solo-second", &solo, None, 0.0), &b);
    let scaled: Vec<_> = a.iter().zip(&b).map(|(a, b)| a + b * 0.25).collect();
    assert_audio_matches(&render(folder.path(), "slot-gain", &quieter, None, 0.0), &scaled);
}

#[test]
fn saved_rack_slot_delay_preserves_dry_sibling_and_selected_tail() {
    let folder = tempfile::tempdir().unwrap();
    let dry = saved_layer_rack(folder.path(), |app| {
        assert!(app.set_rack_slot_mute(0, 1, true));
    });
    let echo = saved_layer_rack(folder.path(), |app| {
        let slot = app.add_builtin_rack_slot_effect_sync(0, 1, "Str8 Delay").unwrap();
        let descriptor = crate::effects::EffectDescriptor::builtin_insert("Str8 Delay").unwrap();
        for (name, value) in [("wet", 1.0), ("feedback", 0.5), ("left sync", 0.0),
            ("right sync", 0.0), ("left time", 250.0), ("right time", 250.0),
            ("mod amount", 0.0)] {
            let param = descriptor.params.iter().position(|param| param.name == name).unwrap();
            app.set_rack_slot_effect_param(0, 1, slot, param, value).unwrap();
        }
    });
    let mut wet_only = echo.clone();
    wet_only.patterns[0].rack_tracks[0].as_mut().unwrap().slots[0].mute = true;
    let wet_audio = render(folder.path(), "wet-slot", &wet_only, None, 0.25);
    let dry_audio = render(folder.path(), "dry-sibling", &dry, None, 0.25);
    let full = render(folder.path(), "rack-echo", &echo, None, 0.25);
    // The wet/dry control smooths from its initial value. Compare complete
    // independent branches so startup smoothing is included in the reference.
    assert!(peak(&dry_audio[..2_000 * 2]) > 0.01);
    let sum: Vec<_> = dry_audio.iter().zip(&wet_audio).map(|(a, b)| a + b).collect();
    assert_audio_matches(&full, &sum);
    assert!(peak(&dry_audio[2_000 * 2..]) < 1e-7);
    assert!(peak(&full[10_000 * 2..]) > 0.001, "slot 1's delay must reach the rack mix");
    let selected = render(folder.path(), "rack-excerpt", &echo, Some((0.4001, 1.5001)), 0.25);
    let first = (0.4001 * FRAMES_PER_BEAT as f64).ceil() as usize;
    let end = (1.5001 * FRAMES_PER_BEAT as f64).ceil() as usize;
    assert_audio_matches(&selected, &full[first * 2..(end + 12_000) * 2]);
    assert!(peak(&selected[(end - first) * 2..]) > 0.001, "rack echo must survive range end");
}

#[test]
fn saved_drum_rack_routes_both_member_lanes_through_its_bus() {
    let folder = tempfile::tempdir().unwrap();
    let second = folder.path().join("drum-second.wav");
    write_pulse(&second, 733.0);
    let build = |grouped: bool| saved_song(folder.path(), |app| {
        assert_eq!(app.graph_controller().add_track(&second).unwrap(), 1);
        app.state.pattern.patterns[1].set_step_active(4, true);
        let scenes = app.state.capture_project_scenes();
        let mut arrangement = ProjectArrangement::new(2, 2.0);
        for track in 0..2 {
            let id = arrangement.allocate_clip_id().unwrap();
            arrangement.track_lanes[track].push(ArrClip::new(id, 0.0, 2.0,
                Some(scenes.scenes[0].cells[track].unwrap().0)));
        }
        app.state.set_committed_arrangement(Some(arrangement)).unwrap();
        if grouped {
            let (group, _) = app.create_drum_rack_recorded(Some("Drums".into())).unwrap();
            app.attach_track_to_group(0, group, Some(crate::sequencer::DRUM_RACK_FIRST_PAD_NOTE)).unwrap();
            app.attach_track_to_group(1, group, Some(crate::sequencer::DRUM_RACK_FIRST_PAD_NOTE + 2)).unwrap();
        }
    });
    let loose = build(false);
    let rack = build(true);
    let reference = render(folder.path(), "loose-drums", &loose, None, 0.0);
    assert!(peak(&reference[..2_000 * 2]) > 0.01, "first drum must sound");
    assert!(peak(&reference[24_000 * 2..26_000 * 2]) > 0.01, "second drum must sound");
    assert_audio_matches(&render(folder.path(), "drum-rack", &rack, None, 0.0), &reference);
    // Mutate the saved bus value: reloading must apply it to every rack member.
    let mut muted = rack.clone();
    let bus = muted.groups.iter().find(|group| group.is_rack()).unwrap().bus_id;
    muted.buses.iter_mut().find(|channel| channel.id == bus).unwrap().mute = true;
    assert!(peak(&render(folder.path(), "muted-drums", &muted, None, 0.0)) < 1e-7,
        "neither drum may bypass the rack bus");
}

#[test]
fn saved_muted_layer_rack_is_silent_from_the_first_sample() {
    let folder = tempfile::tempdir().unwrap();
    let project = saved_layer_rack(folder.path(), |app| {
        set_clips(app, 2.0, &[(0.0, 2.0)]);
        assert!(app.set_rack_slot_mute(0, 0, true));
        assert!(app.set_rack_slot_mute(0, 1, true));
    });
    let audio = render(folder.path(), "muted-at-start", &project, None, 0.0);
    assert!(peak(&audio) < 1e-7,
        "saved muted slots must never leak into the export, peak={}", peak(&audio));
}

#[test]
fn saved_scene_routing_changes_preserve_compensated_audio_and_tail() {
    use crate::sequencer::{SceneEvent, TrackSendSnapshot};
    let folder = tempfile::tempdir().unwrap();
    let mut bus_a = crate::sequencer::BusId::MIX;
    let mut bus_b = bus_a;
    let mut project = saved_song(folder.path(), |app| {
        bus_a = app.add_bus_channel("A");
        bus_b = app.add_bus_channel("B");
        let latent_bus = app.add_bus_channel("Latent");
        app.graph_controller().add_blank_sampler_track().unwrap();
        let index = app.buses.iter().position(|bus| bus.id == latent_bus).unwrap();
        app.add_builtin_bus_effect_sync(index, crate::effects::filter_table::NAME).unwrap();
        app.set_track_output_all_scenes_unrecorded(1, TrackOutput::Bus(latent_bus));
        for step in 0..16 { app.state.pattern.patterns[0].set_step_active(step, true); }
        // The second track is silent; its bus's spectral effect requires 2048
        // samples of compensation on the audible, otherwise dry paths.
        app.set_track_output_all_scenes_unrecorded(0, TrackOutput::Bus(bus_a));
    });
    project.patterns.truncate(1);
    project.patterns.push(project.patterns[0].clone());
    project.scene_banks.clear();
    project.track_sounds.clear();
    let boundary = 0.75037; // The preceding note is still inside the PDC ring.
    let mut arrangement = ProjectArrangement::new(2, 2.25);
    arrangement.scene_lane = vec![SceneEvent { start_beat: 0.0, scene: 0 },
        SceneEvent { start_beat: boundary, scene: 1 }];
    for (start, end, pattern) in [(0.0, boundary, 1), (boundary, 2.0, 2)] {
        let id = arrangement.allocate_clip_id().unwrap();
        arrangement.track_lanes[0].push(ArrClip::new(id, start, end, Some(pattern)));
    }
    project.arrangement = Some(arrangement);
    let reference = render(folder.path(), "fixed-routing-reference", &project, None, 0.1);
    assert!(peak(&reference) > 0.01);
    project.patterns[1].bus_patterns.iter_mut().find(|bus| bus.id == bus_a.0).unwrap()
        .output = crate::project::BusOutput::Bus(bus_b.0);
    let rerouted = render(folder.path(), "bus-rerouted", &project, None, 0.1);
    assert_audio_matches(&rerouted, &reference);
    project.patterns[1].track_params[0].output = TrackOutput::Mix.into();
    assert_audio_matches(&render(folder.path(), "primary-rerouted", &project, None, 0.1), &reference);

    // A send absent in scene zero opens in scene one. Its node ids must be
    // prepared before the scheduler snapshots, and its delay history must
    // already be warm. With dry buses it adds another copy of the same note.
    project.patterns[1].track_params[0].sends = vec![TrackSendSnapshot { destination: bus_b, amount: 1.0 }.into()];
    let sent = render(folder.path(), "later-send", &project, None, 0.1);
    let late_note = 30_000 * 2..32_000 * 2;
    assert!(peak(&reference[late_note.clone()]) > 0.01);
    let doubled: Vec<_> = reference[late_note.clone()].iter().map(|sample| sample * 2.0).collect();
    assert_audio_matches(&sent[late_note], &doubled);
    let excerpt = render(folder.path(), "routing-excerpt", &project, Some((0.9, 1.9)), 0.1);
    assert_audio_matches(&excerpt, &sent[21_600 * 2..50_400 * 2]);

    project.patterns[0].track_params[0].sends = project.patterns[1].track_params[0].sends.clone();
    project.patterns[1].track_params[0].sends.clear();
    let closed = render(folder.path(), "removed-send", &project, None, 0.1);
    assert_audio_matches(&closed[30_000 * 2..32_000 * 2], &reference[30_000 * 2..32_000 * 2]);
}

#[test]
fn saved_kind_instance_plays_after_the_worker_registers_its_scratch_kind() {
    // The live UI registers kinds by evaluating Lisp; a fresh worker process
    // starts with an empty registry and must register them itself.
    const DEF_KIND: &str = "(def-kind pulse :generator (:resolution :4 :tick (seq-emit :track 0 :at 0 :vel 1 :dur 0.25)))";
    let folder = tempfile::tempdir().unwrap();
    let mut project = saved_song(folder.path(), |app| {
        let mut runtime = eseqlisp::Runtime::new();
        crate::lisp_host::register_graph_authoring_natives(&mut runtime, Arc::clone(&app.state));
        runtime.eval_str(DEF_KIND).unwrap();
        app.create_instance_recorded("scratch:pulse", crate::project::ProjectInstanceOwner::Project, None)
            .unwrap();
        app.state.set_scratch_source(format!("{DEF_KIND}\n"));
    });
    assert_eq!(project.instances.list.len(), 1);
    crate::lisp_host::clear_kind_registry();
    let audio = render(folder.path(), "kind-instance", &project, None, 0.0);
    // The pattern's only step is beat 0; the :4 generator also fires on beat 1.
    let beat_one = FRAMES_PER_BEAT * 2..(FRAMES_PER_BEAT + 4_000) * 2;
    assert!(peak(&audio[beat_one]) > 0.01, "the instance's beat-1 note is missing");

    // Without the defining source the kind never registers: fail loudly
    // instead of exporting the song without that sequencer's notes.
    crate::lisp_host::clear_kind_registry();
    project.scratch = Default::default();
    let path = folder.path().join("kind-missing.json");
    serde_json::to_writer(File::create(&path).unwrap(), &project).unwrap();
    let options = ExportOptions {
        project: path, destination: folder.path().join("kind-missing.wav"),
        sample_rate: SAMPLE_RATE, tail_seconds: 0.0, selection: None,
        replace: false, cancel_path: None, analysis_path: None,
        target: BounceTarget::Master,
    };
    let error = export_project(&options, &BounceCancellation::default(), |_| {}).unwrap_err();
    assert_eq!(error.stage(), ExportStage::Preparation);
    assert!(error.to_string().contains("scratch:pulse"), "{error}");
}


/// An audio track region renders through the export: silent before its
/// start, its source from the authored sample on (docs/audio-tracks-spec.md
/// §9.2).
#[test]
fn saved_audio_region_plays_from_its_start_beat() {
    audio_region_export(true);
}

/// The same with no scene events: an arrangement of nothing but audio still
/// plays.
#[test]
fn an_audio_only_arrangement_plays() {
    audio_region_export(false);
}

fn audio_region_export(with_scene: bool) {
    let folder = tempfile::tempdir().unwrap();
    // SAFETY: nextest runs each test in its own process.
    unsafe { std::env::set_var("ESEQ_AUDIO_STORE_DIR", folder.path().join("audio")) };
    let source = folder.path().join("tone.wav");
    let mut writer = hound::WavWriter::create(&source, hound::WavSpec {
        channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }).unwrap();
    for frame in 0..12_000 {
        let value = 0.5 * (std::f32::consts::TAU * 220.0 * frame as f32 / SAMPLE_RATE as f32).sin();
        writer.write_sample(value).unwrap();
    }
    writer.finalize().unwrap();

    let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
    let engine = &owner.0;
    let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
        engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
    app.graph_controller().add_empty_track().unwrap();
    let track = app.add_audio_track().unwrap();
    let mut arrangement = ProjectArrangement::new(2, 4.0);
    if !with_scene {
        arrangement.scene_lane.clear();
    }
    app.state.set_committed_arrangement(Some(arrangement)).unwrap();
    app.audio_regions_drop(track, 1.0, &[source]).unwrap();
    let project = app.capture_project("audio-region-export").unwrap();
    drop(app);
    // The worker pool is process-global (`g_engine`): the export below starts
    // its own engine, so this one must be stopped first, as `saved_song` does
    // by returning. Two live pools re-init the shared session mutex under
    // parked workers and deadlock the export's `engine_stop_workers`.
    drop(owner);

    let audio = render(folder.path(), "audio", &project, None, 0.0);
    let onset = audio.chunks_exact(2).position(|frame| peak(frame) > 1e-6).expect("the region sounds");
    assert!((FRAMES_PER_BEAT..FRAMES_PER_BEAT + 3).contains(&onset),
        "the region starts on its beat: onset {onset}");
    let body = &audio[(FRAMES_PER_BEAT + 2_000) * 2..(FRAMES_PER_BEAT + 10_000) * 2];
    assert!(peak(body) > 0.2, "the source plays at level: {}", peak(body));
    let after = &audio[(FRAMES_PER_BEAT + 12_100) * 2..];
    assert!(peak(after) < 1e-6, "silence past the source's end: {}", peak(after));
}

/// docs/audio-slice-events-spec.md §3: a sequencer's clip slices are part of
/// the export. The worker loads the sources of the audio tracks' clips, so
/// each slice sounds on its beat's sample for exactly its length.
#[test]
fn a_slice_sequencer_plays_its_clip_slices_in_the_export() {
    let folder = tempfile::tempdir().unwrap();
    // SAFETY: nextest runs each test in its own process.
    unsafe { std::env::set_var("ESEQ_AUDIO_STORE_DIR", folder.path().join("audio")) };
    let source = folder.path().join("stem.wav");
    let mut writer = hound::WavWriter::create(&source, hound::WavSpec {
        channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }).unwrap();
    for _ in 0..SAMPLE_RATE {
        writer.write_sample(0.5_f32).unwrap();
    }
    writer.finalize().unwrap();

    let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
    let engine = &owner.0;
    let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
        engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
    app.graph_controller().add_empty_track().unwrap();
    let track = app.add_audio_track().unwrap();
    app.state.set_committed_arrangement(Some(ProjectArrangement::new(2, 4.0))).unwrap();
    let clip = app.audio_clip_create(track, &source.to_string_lossy(), "Stem", None, None).unwrap();
    // Every beat: a tenth of a second of the stem, cut hard.
    app.state.set_scratch_source(format!(
        "(def-sequencer \"chops\" :resolution :4 \
           :tick (seq-emit-slice :track {track} :clip {} :len 4800 :fade 0))\n",
        clip.0
    ));
    let project = app.capture_project("slice-export").unwrap();
    drop(app);
    drop(owner);

    let audio = render(folder.path(), "slices", &project, None, 0.0);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (index, frame) in audio.chunks_exact(2).enumerate() {
        if peak(frame) == 0.0 {
            continue;
        }
        match runs.last_mut() {
            Some((_, end)) if *end == index => *end = index + 1,
            _ => runs.push((index, index + 1)),
        }
    }
    let expected: Vec<(usize, usize)> =
        (0..4).map(|beat| (beat * FRAMES_PER_BEAT, beat * FRAMES_PER_BEAT + 4_800)).collect();
    assert_eq!(runs, expected);
}

/// docs/voice-pool-spec.md: a sequencer plays the chops of a combo on pool
/// voices. Each chop has a strip of its own (the drums' fader is down, the
/// vocals are muted from the third beat) and every voice feeds the combo's
/// bus: with the bus muted the combo is silent and a slice played straight
/// on the clip's track is not.
#[test]
fn a_combo_plays_its_chops_on_pool_voices_with_their_own_strips_through_its_bus() {
    let folder = tempfile::tempdir().unwrap();
    // SAFETY: nextest runs each test in its own process.
    unsafe { std::env::set_var("ESEQ_AUDIO_STORE_DIR", folder.path().join("audio")) };
    let source = folder.path().join("stem.wav");
    let mut writer = hound::WavWriter::create(&source, hound::WavSpec {
        channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }).unwrap();
    for _ in 0..SAMPLE_RATE {
        writer.write_sample(0.5_f32).unwrap();
    }
    writer.finalize().unwrap();

    let project_with = |bus_muted: bool| {
        let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
        let engine = &owner.0;
        let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
            engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
        app.graph_controller().add_empty_track().unwrap();
        let track = app.add_audio_track().unwrap();
        app.state.set_committed_arrangement(Some(ProjectArrangement::new(2, 4.0))).unwrap();
        let clip = app.audio_clip_create(track, &source.to_string_lossy(), "Stem", None, None).unwrap();
        assert_eq!(app.voice_pool_ensure_recorded(2, None, None).unwrap(), 2);
        app.combo_ensure_recorded("verse", None).unwrap();
        if bus_muted {
            let bus = app.combo_named("verse").unwrap().bus;
            app.buses.iter_mut().find(|channel| channel.id.0 == bus).unwrap().mute = true;
        }
        // Every beat: a tenth of a second of drums, half a beat later a
        // twentieth of vocals, and a fortieth straight on the clip's track.
        app.state.set_scratch_source(format!(
            "(def-sequencer \"verse\" :resolution :4 \
               :tick (do \
                 (combo-voice-set! \"verse\" :drums :level 0.5) \
                 (combo-voice-set! \"verse\" :vocals :mute (>= (gen-tick) 2)) \
                 (seq-emit-slice :track {track} :clip {clip} :combo \"verse\" :voice :drums :len 4800 :fade 0) \
                 (seq-emit-slice :track {track} :clip {clip} :combo \"verse\" :voice :vocals :at 0.5 :len 2400 :fade 0) \
                 (seq-emit-slice :track {track} :clip {clip} :at 0.75 :len 1200 :fade 0)))\n",
            clip = clip.0
        ));
        app.capture_project("combo-export").unwrap()
    };
    let runs_of = |audio: &[f32]| {
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for (index, frame) in audio.chunks_exact(2).enumerate() {
            // A muted strip ramps down to a residue far below any signal.
            if peak(frame) < 1e-6 {
                continue;
            }
            match runs.last_mut() {
                Some((_, end)) if *end == index => *end = index + 1,
                _ => runs.push((index, index + 1)),
            }
        }
        runs
    };
    let direct = |beat: usize| (beat * FRAMES_PER_BEAT + 18_000, beat * FRAMES_PER_BEAT + 19_200);

    let audio = render(folder.path(), "combo", &project_with(false), None, 0.0);
    let mut expected = Vec::new();
    for beat in 0..4 {
        let start = beat * FRAMES_PER_BEAT;
        expected.push((start, start + 4_800));
        if beat < 2 {
            expected.push((start + 12_000, start + 14_400));
        }
        expected.push(direct(beat));
    }
    assert_eq!(runs_of(&audio), expected);
    // The drums' strip is at half the fader, the vocals' at unity: the same
    // source, the same bus, two levels.
    let drums = peak(&audio[100 * 2..4_000 * 2]);
    let vocals = peak(&audio[12_100 * 2..14_000 * 2]);
    let ratio = crate::mixer_volume::fader_to_gain(0.5)
        / crate::mixer_volume::fader_to_gain(crate::mixer_volume::default_fader());
    assert!(vocals > 0.1, "the vocals sound: {vocals}");
    assert!((drums / vocals - ratio).abs() < 1e-3, "drums {drums}, vocals {vocals}, fader ratio {ratio}");

    // The combo's bus muted: its voices are silent, the track is not.
    let audio = render(folder.path(), "combo-bus-muted", &project_with(true), None, 0.0);
    assert_eq!(runs_of(&audio), (0..4).map(direct).collect::<Vec<_>>());
}

/// The slices of a sculpted clip export as edited: the worker waits for the
/// clip's edit render before the first block, where the live app would land
/// it a few frames later.
#[test]
fn a_sliced_clip_with_edits_exports_its_edited_audio() {
    let folder = tempfile::tempdir().unwrap();
    // SAFETY: nextest runs each test in its own process.
    unsafe { std::env::set_var("ESEQ_AUDIO_STORE_DIR", folder.path().join("audio")) };
    let source = folder.path().join("stem.wav");
    let mut writer = hound::WavWriter::create(&source, hound::WavSpec {
        channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }).unwrap();
    for _ in 0..SAMPLE_RATE {
        writer.write_sample(0.5_f32).unwrap();
    }
    writer.finalize().unwrap();

    let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
    let engine = &owner.0;
    let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
        engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
    app.graph_controller().add_empty_track().unwrap();
    let track = app.add_audio_track().unwrap();
    app.state.set_committed_arrangement(Some(ProjectArrangement::new(2, 4.0))).unwrap();
    let clip = app.audio_clip_create(track, &source.to_string_lossy(), "Stem", None, None).unwrap();
    app.load_audio_clip_sources().unwrap();
    // Silence the first twentieth of a second, cut hard.
    app.audio_clip_silence_range(track, clip, 0.0, 0.05, crate::sequencer::EdgeMode::HardCut).unwrap();
    app.state.set_scratch_source(format!(
        "(def-sequencer \"chops\" :resolution :4 \
           :tick (seq-emit-slice :track {track} :clip {} :len 4800 :fade 0))\n",
        clip.0
    ));
    let project = app.capture_project("edited-slice-export").unwrap();
    drop(app);
    drop(owner);

    let audio = render(folder.path(), "edited-slices", &project, None, 0.0);
    for beat in 0..4 {
        let start = beat * FRAMES_PER_BEAT;
        let silenced = &audio[start * 2..(start + 2_300) * 2];
        assert!(peak(silenced) < 1e-6, "beat {beat}: the silenced head stays silent: {}", peak(silenced));
        let body = &audio[(start + 2_500) * 2..(start + 4_700) * 2];
        assert!(body.chunks_exact(2).all(|frame| frame[0].abs() > 0.2), "beat {beat}: then the stem");
    }
}

/// eseq-a921, through the real audio callback: an effect parameter locked
/// on the second of two regions changes only that region's audio. A render
/// without the lock matches it up to the locked region's start.
#[test]
fn a_region_lock_changes_only_its_region_in_the_export() {
    fn export(lock: bool) -> Vec<f32> {
        let folder = tempfile::tempdir().unwrap();
        // SAFETY: nextest runs each test in its own process.
        unsafe { std::env::set_var("ESEQ_AUDIO_STORE_DIR", folder.path().join("audio")) };
        let source = folder.path().join("tone.wav");
        let mut writer = hound::WavWriter::create(&source, hound::WavSpec {
            channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        }).unwrap();
        for frame in 0..24_000 {
            let value = 0.5 * (std::f32::consts::TAU * 220.0 * frame as f32 / SAMPLE_RATE as f32).sin();
            writer.write_sample(value).unwrap();
        }
        writer.finalize().unwrap();
        let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
        let engine = &owner.0;
        let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
            engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
        app.graph_controller().add_empty_track().unwrap();
        let track = app.add_audio_track().unwrap();
        let mut arrangement = ProjectArrangement::new(2, 4.0);
        arrangement.scene_lane.clear();
        app.state.set_committed_arrangement(Some(arrangement)).unwrap();
        let slot = app.add_builtin_effect_sync(track, "Reverb").unwrap();
        let ids = app.audio_regions_drop(track, 0.0, &[source.clone(), source]).unwrap();
        let mix = app.graph.effect_descriptors[track][slot]
            .params
            .iter()
            .position(|param| param.name == "mix")
            .expect("reverb mix");
        let base = app.state.pattern.effect_chains[track][slot].defaults.get(mix);
        if lock {
            let locked = if base > 0.5 { 0.0 } else { 1.0 };
            app.audio_region_set_effect_locks(track, &ids[1..], slot, &[(mix, Some(locked))], false).unwrap();
        }
        let project = app.capture_project("region-lock-export").unwrap();
        drop(app);
        drop(owner);
        render(folder.path(), "audio", &project, None, 0.0)
    }
    let plain = export(false);
    let locked = export(true);
    assert_eq!(plain.len(), locked.len());
    // Region 1 is beats 0..1, region 2 beats 1..2 (half a second each at 120).
    let second = FRAMES_PER_BEAT;
    let split = plain.iter().zip(&locked).position(|(a, b)| a != b).map(|index| index / 2);
    assert!(
        split.is_some_and(|frame| frame + 512 >= second),
        "the unlocked region renders the same: first difference at frame {split:?}, region 2 at {second}"
    );
    let body = (second + 4_000) * 2..(second + 20_000) * 2;
    let difference = plain[body.clone()]
        .iter()
        .zip(&locked[body])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(difference > 0.01, "the locked region sounds different: {difference}");
}

#[test]
fn bounce_target_isolates_track_and_bakes_group_effects_without_cross_leaking() {
    let folder = tempfile::tempdir().unwrap();
    // Two distinct tones: Track 0 plays at beat 0, Track 1 at beat 1 (both in Group G),
    // and loose Track 2 plays at beat 2 (outside Group G).
    let make_tone = |name: &str, freq: f32| {
        let path = folder.path().join(name);
        let mut writer = hound::WavWriter::create(&path, hound::WavSpec {
            channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        }).unwrap();
        for frame in 0..8_000 {
            let value = 0.5 * (std::f32::consts::TAU * freq * frame as f32 / SAMPLE_RATE as f32).sin();
            writer.write_sample(value).unwrap();
        }
        writer.finalize().unwrap();
        path
    };
    let tone0 = make_tone("t0.wav", 440.0);
    let tone1 = make_tone("t1.wav", 880.0);
    let tone2 = make_tone("t2.wav", 220.0);

    let (project, group_bus_id) = {
        let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
        let engine = &owner.0;
        let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
            engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
        app.graph_controller().add_track(&tone0).unwrap();
        app.graph_controller().add_track(&tone1).unwrap();
        app.graph_controller().add_track(&tone2).unwrap();
        app.state.pattern.patterns[0].set_step_active(0, true); // beat 0
        app.state.pattern.patterns[1].set_step_active(4, true); // beat 1
        app.state.pattern.patterns[2].set_step_active(8, true); // beat 2

        // Put a wet Reverb on Track 0 (track-level FX).
        let t0_rev = app.add_builtin_effect_sync(0, "Reverb").unwrap();
        let t0_mix = app.graph.effect_descriptors[0][t0_rev]
            .params.iter().position(|p| p.name == "mix").unwrap();
        crate::app::edit::try_apply_command(
            &mut app,
            crate::app::AppCommand::SetEffectParam { track: 0, slot_idx: t0_rev, param_idx: t0_mix, value: 0.7 },
        ).unwrap();

        // Group tracks 0 & 1 and add a heavy Compressor on the group bus (group-level FX).
        let bus_id = app.group_tracks_recorded(vec![0, 1]).unwrap();
        let bus_idx = app.buses.iter().position(|b| b.id == bus_id).unwrap();
        let grp_comp = app.add_builtin_bus_effect_sync(bus_idx, "Compressor").unwrap();
        for (pname, val) in [("threshold", -40.0_f32), ("ratio", 10.0_f32)] {
            let pidx = app.buses[bus_idx].effect_descriptors[grp_comp]
                .params.iter().position(|p| p.name == pname).unwrap();
            app.set_bus_effect_param(bus_idx, grp_comp, pidx, val).unwrap();
        }

        let scenes = app.state.capture_project_scenes();
        let mut arrangement = ProjectArrangement::new(3, 3.0);
        for track in 0..3 {
            let pat = scenes.scenes[0].cells[track].unwrap();
            let cid = arrangement.allocate_clip_id().unwrap();
            arrangement.track_lanes[track].push(crate::sequencer::ArrClip::new(cid, 0.0, 3.0, Some(pat.0)));
        }
        app.state.set_committed_arrangement(Some(arrangement)).unwrap();
        let project = app.capture_project("bounce-target-test").unwrap();
        (project, bus_id.0)
    };

    let render_target = |name: &str, proj: &crate::project::ProjectFile, target: BounceTarget| -> Vec<f32> {
        let path = folder.path().join(format!("{name}.json"));
        serde_json::to_writer(File::create(&path).unwrap(), proj).unwrap();
        let destination = folder.path().join(format!("{name}.wav"));
        let options = ExportOptions {
            project: path,
            destination: destination.clone(),
            sample_rate: SAMPLE_RATE,
            tail_seconds: 0.0,
            selection: None,
            replace: true,
            cancel_path: None,
            analysis_path: None,
            target,
        };
        export_project(&options, &BounceCancellation::default(), |_| {}).unwrap();
        let mut wav = hound::WavReader::open(destination).unwrap();
        wav.samples::<f32>().collect::<Result<_, _>>().unwrap()
    };

    // 1. Track 0 post-FX (even when muted in the saved project):
    //    - hears Track 0 + its own Reverb (differs from pre-FX)
    //    - is bit-for-bit identical when Track 1, Track 2, and Group G's Compressor
    //      are muted/removed (proving ZERO leakage from sibling tracks, loose tracks,
    //      or the parent group's effects!).
    let mut muted_t0 = project.clone();
    muted_t0.patterns[0].track_params[0].mute = true;
    let t0_post = render_target("t0-post", &muted_t0, BounceTarget::Track { index: 0, pre_fx: false });
    let t0_pre = render_target("t0-pre", &muted_t0, BounceTarget::Track { index: 0, pre_fx: true });

    let mut isolated_t0 = project.clone();
    isolated_t0.patterns[0].track_params[1].mute = true;
    isolated_t0.patterns[0].track_params[2].mute = true;
    isolated_t0.buses.iter_mut().find(|b| b.id == group_bus_id).unwrap().effect_slots.clear();
    let t0_post_isolated = render_target("t0-isolated", &isolated_t0, BounceTarget::Track { index: 0, pre_fx: false });

    let beat0 = 0..FRAMES_PER_BEAT * 2;
    let beat1 = FRAMES_PER_BEAT * 2..FRAMES_PER_BEAT * 4;
    let beat2 = FRAMES_PER_BEAT * 4..FRAMES_PER_BEAT * 6;
    assert!(peak(&t0_post[beat0.clone()]) > 0.01, "Track 0 post-FX must sound even if muted");
    assert!(peak(&t0_pre[beat0.clone()]) > 0.01, "Track 0 pre-FX must sound");
    // Pre-FX has no reverb tail after 8,000 frames; post-FX reverb rings past frame 12,000!
    assert!(peak(&t0_pre[12_000 * 2..20_000 * 2]) < 1e-5, "pre-FX must exclude track reverb tail");
    assert!(peak(&t0_post[12_000 * 2..20_000 * 2]) > 1e-4, "post-FX must include track reverb tail");
    assert!(peak(&t0_pre[beat1.clone()]) < 1e-5, "Track 0 pre-FX must not leak Track 1");
    assert!(peak(&t0_pre[beat2.clone()]) < 1e-5, "Track 0 pre-FX must not leak Track 2");
    assert_audio_matches(&t0_post, &t0_post_isolated);

    // 2. Group bounce (even when group bus is muted):
    //    - hears BOTH Track 0 (beat 0) AND Track 1 (beat 1)
    //    - bakes the group Compressor (beat 1 peak is compressed below dry Track 1)
    //    - is bit-for-bit identical when loose Track 2 is muted (ZERO cross-leakage!).
    let mut muted_grp = project.clone();
    muted_grp.buses.iter_mut().find(|b| b.id == group_bus_id).unwrap().mute = true;
    let grp = render_target("grp", &muted_grp, BounceTarget::Group { bus_id: group_bus_id });
    let mut grp_no_t2_proj = muted_grp.clone();
    grp_no_t2_proj.patterns[0].track_params[2].mute = true;
    let grp_no_t2 = render_target("grp-no-t2", &grp_no_t2_proj, BounceTarget::Group { bus_id: group_bus_id });
    let t1_only = render_target("t1-only", &project, BounceTarget::Track { index: 1, pre_fx: false });
    assert!(peak(&grp[beat0.clone()]) > 0.01, "Group bounce must hear member Track 0");
    assert!(peak(&grp[beat1.clone()]) > 0.01, "Group bounce must hear member Track 1");
    assert!(
        peak(&grp[beat1.clone()]) < peak(&t1_only[beat1.clone()]) * 0.75,
        "Group bounce must bake group bus Compressor (grp={} vs dry t1={})",
        peak(&grp[beat1.clone()]),
        peak(&t1_only[beat1.clone()]),
    );
    assert_audio_matches(&grp, &grp_no_t2);
}

/// docs/audio-slice-events-spec.md §6: a project with a Spores instance in
/// Hit mode exports. The spores kind module needs the editor, so the worker
/// registers the kind from its `def-kind` form's playing slots
/// (`PackageKind::needs_ui`) and the instance's generator fires the card's
/// hits into the bounce.
#[test]
fn a_spores_instance_in_hit_mode_plays_its_hits_in_the_export() {
    use crate::process::ProcessLiteral as L;
    let folder = tempfile::tempdir().unwrap();
    // SAFETY: nextest runs each test in its own process.
    unsafe { std::env::set_var("ESEQ_AUDIO_STORE_DIR", folder.path().join("audio")) };
    let source = folder.path().join("stem.wav");
    let mut writer = hound::WavWriter::create(&source, hound::WavSpec {
        channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }).unwrap();
    for _ in 0..SAMPLE_RATE {
        writer.write_sample(0.5_f32).unwrap();
    }
    writer.finalize().unwrap();

    let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
    let engine = &owner.0;
    let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
        engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
    app.graph_controller().add_empty_track().unwrap();
    let track = app.add_audio_track().unwrap();
    app.state.set_committed_arrangement(Some(ProjectArrangement::new(2, 4.0))).unwrap();
    let clip = app.audio_clip_create(track, &source.to_string_lossy(), "Section", None, None).unwrap();
    // The kind as the live UI would have registered it, then one instance
    // whose document holds a card in Hit mode: an eighth of the two-beat
    // section on every beat.
    let stub = crate::lisp_host::headless_kind_source("alez.spores.kind").expect("spores plays and needs the UI");
    let mut runtime = eseqlisp::Runtime::new();
    crate::lisp_host::register_graph_authoring_natives(&mut runtime, Arc::clone(&app.state));
    runtime.eval_str(&stub).unwrap();
    let id = app
        .create_instance_recorded("alez/spores:spores", crate::project::ProjectInstanceOwner::Project, None)
        .unwrap();
    let map = |pairs: Vec<(&str, L)>| L::Map(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect());
    let chop = map(vec![
        ("track", L::Number(track as f64)), ("clip", L::Number(clip.0 as f64)),
        ("offset", L::Number(0.0)), ("len", L::Number(48_000.0)),
    ]);
    let bank = map(vec![("full", chop.clone()), ("pads", L::List(vec![chop]))]);
    let hit_brick = map(vec![
        ("type", L::String("chop".into())), ("pad", L::Number(0.0)),
        ("rev", L::Bool(false)), ("stutter", L::Bool(false)), ("pitch", L::Number(0.0)),
    ]);
    let rest_brick = map(vec![("type", L::String("rest".into()))]);
    let card = map(vec![
        ("on", L::Bool(true)), ("rate", L::Number(2.0)), ("len", L::Number(2.0)),
        ("swing", L::Number(50.0)), ("pitch", L::Number(0.0)),
        ("steps", L::List(vec![hit_brick, rest_brick])),
        ("banks", L::List(vec![bank])),
    ]);
    app.state
        .write_current_scene_slot(crate::lisp_host::instance_document_slot(id, "hits"), L::List(vec![card]))
        .unwrap();
    // The session that made it imported the kind's module.
    app.state.set_scratch_source("(import alez.spores.kind)\n".to_string());
    let project = app.capture_project("spores-hit-export").unwrap();
    drop(app);
    drop(owner);
    crate::lisp_host::clear_kind_registry();

    let audio = render(folder.path(), "spores-hits", &project, None, 0.0);
    for beat in 0..4 {
        let start = beat * FRAMES_PER_BEAT;
        let body = &audio[(start + 500) * 2..(start + 11_500) * 2];
        assert!(body.chunks_exact(2).all(|frame| frame[0].abs() > 0.2), "beat {beat} sounds for an eighth");
        let rest = &audio[(start + 12_000) * 2..(start + FRAMES_PER_BEAT) * 2];
        assert!(peak(rest) < 1e-6, "beat {beat} then rests: {}", peak(rest));
    }
}

/// docs/combo-recording-spec.md end to end. An arrangement pass records
/// what a sequencer fires (into a combo and straight on a track) and what
/// is launched and recalled by hand, as references to saved values. The
/// export of the saved project then plays what the pass played: with the
/// sequencer still in the project (the recorded region has the combo, so
/// nothing doubles) and with the sequencer gone (the lane alone).
#[test]
fn a_recorded_pass_of_combos_and_slices_exports_as_it_was_played() {
    use crate::app::combo_lane::ComboLaunch;
    use crate::app::combo_values::{ChopSource, ChopSpec, ComboChopSpec};
    use crate::audio::offline::OfflineAudioSession;
    use crate::combo_values::ValueRef;
    use crate::sequencer::{ComboEventKind, ComboLaneTarget, SongPlaybackNotice};

    let folder = tempfile::tempdir().unwrap();
    // SAFETY: nextest runs each test in its own process.
    unsafe { std::env::set_var("ESEQ_AUDIO_STORE_DIR", folder.path().join("audio")) };
    let source = folder.path().join("stem.wav");
    let mut writer = hound::WavWriter::create(&source, hound::WavSpec {
        channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }).unwrap();
    // A ramp: every span of it is its own audio.
    for frame in 0..SAMPLE_RATE * 2 {
        writer.write_sample(0.1 + 0.8 * frame as f32 / (SAMPLE_RATE * 2) as f32).unwrap();
    }
    writer.finalize().unwrap();

    let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
    let engine = &owner.0;
    let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
        engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
    app.graph_controller().add_empty_track().unwrap();
    let track = app.add_audio_track().unwrap();
    app.state.set_committed_arrangement(Some(ProjectArrangement::new(2, 4.0))).unwrap();
    let clip = app.audio_clip_create(track, &source.to_string_lossy(), "Stem", None, None).unwrap();
    app.load_audio_clip_sources().unwrap();
    assert_eq!(app.voice_pool_ensure_recorded(3, None, None).unwrap(), 3);
    let combo = app.combo_ensure_recorded("A", None).unwrap();
    let span = |voice: &str, offset: f64, len: f64, mute: bool| ComboChopSpec {
        voice: voice.to_string(),
        chop: ChopSource::Span(ChopSpec { track, clip: clip.0, offset, len, rate: 1.0, pitch: 0.0, gain: 1.0 }),
        mute,
        level: None,
    };
    // "one" is a pad; "two" another pad, with the hat muted.
    let one = app.combo_save_chops_recorded(None, &[span("pad", 24_000.0, 4_800.0, false)], Some("one")).unwrap();
    let two = app
        .combo_save_chops_recorded(
            None,
            &[span("pad", 48_000.0, 4_800.0, false), span("hat", 0.0, 2_400.0, true)],
            Some("two"),
        )
        .unwrap();
    let name = |text: &str| ValueRef::parse(text).unwrap();
    app.combo_recall_recorded(combo, &name("one")).unwrap();
    // Every beat a hat into the combo and, half a beat later, a slice
    // straight on the clip's track.
    app.state.set_scratch_source(format!(
        "(def-sequencer \"chops\" :resolution :4 \
           :tick (do \
             (seq-emit-slice :track {track} :clip {clip} :combo \"A\" :voice :hat :len 2400 :fade 0) \
             (seq-emit-slice :track {track} :clip {clip} :at 0.5 :offset 9600 :len 1200 :fade 0)))\n",
        clip = clip.0
    ));
    app.load_audio_clip_sources().unwrap();
    app.sync_voice_pool(0);
    engine.state.set_scheduler_lookahead_samples(2 * engine.block_size as u64);

    // The pass: four beats of arrangement capture, played by hand on top.
    engine.state.set_scheduler_rendered_beats(0.0);
    app.set_arrangement_view_visible(true);
    engine.state.transport.record_into_takes.store(true, std::sync::atomic::Ordering::Relaxed);
    app.song_transport_play(true).unwrap();
    engine.state.publish_scheduler_snapshot();
    let block = engine.block_size;
    // Stop lands on a block, a little past the fourth beat.
    let frames = (FRAMES_PER_BEAT * 4).div_ceil(block) * block;
    let stopped = frames as f64 / FRAMES_PER_BEAT as f64;
    let mut played = Vec::with_capacity(frames * 2);
    {
        let mut session = OfflineAudioSession::new(engine, u64::MAX / 2).unwrap();
        let mut output = vec![0.0f32; block * 2];
        let at = |beats: f64| ((beats * FRAMES_PER_BEAT as f64) as usize / block * block) as u64;
        for start in (0..frames as u64).step_by(block) {
            session
                .render_block_with_controls(start, &mut output, |frame| {
                    for notice in engine.state.drain_song_playback_notices() {
                        if let SongPlaybackNotice::RowApplied(row) = notice {
                            app.drain_due_mixer_controls(row.effective_sample);
                            app.mirror_song_row_applied(&row).map_err(std::io::Error::other)?;
                        }
                    }
                    if frame == at(1.25) {
                        let (_, fired) = app
                            .combo_launch_recorded(combo, &name("one"), ComboLaunch { dur: None, fade_in: 0.0, fade_out: 0.0 })
                            .unwrap();
                        assert_eq!(fired, 1);
                    }
                    if frame == at(2.25) {
                        app.combo_recall_recorded(combo, &name("two")).unwrap();
                    }
                    if frame == at(3.25) {
                        let (_, fired) = app
                            .combo_launch_recorded(combo, &name("two"), ComboLaunch { dur: Some(0.1), fade_in: 0.0, fade_out: 0.0 })
                            .unwrap();
                        assert_eq!(fired, 2);
                    }
                    app.drive_arrangement_params_at_sample(frame);
                    let outcome = app.drain_due_mixer_controls(frame);
                    assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
                    Ok(())
                })
                .unwrap();
            played.extend_from_slice(&output);
        }
    }
    let status = app.song_transport_stop().unwrap();
    assert!(status.as_deref().is_some_and(|status| status.contains("combo event")), "{status:?}");

    // What the pass left on the lane: references, no audio.
    let arrangement = engine.state.committed_arrangement().unwrap();
    let track_id = app.audio_clip_track_id(track).unwrap().0;
    let region = |target| arrangement.combo_lane.iter().find(|region| region.target == target).unwrap();
    let straight = region(ComboLaneTarget::Track(track_id));
    assert_eq!(straight.start_beat, 0.5);
    // Stop is read off the record clock: within a block of the last one rendered.
    let last_block = stopped - block as f64 / FRAMES_PER_BEAT as f64;
    assert!(straight.end_beat >= last_block, "the pass's end: {}", straight.end_beat);
    assert_eq!(straight.events.iter().map(|event| event.beat).collect::<Vec<_>>(), vec![0.0, 1.0, 2.0, 3.0]);
    let values = &app.instances.voice_pool.values;
    for event in &straight.events {
        let ComboEventKind::Slice { voice, chop, .. } = &event.kind else { panic!("a slice: {event:?}") };
        assert_eq!(voice, &None);
        let saved = &values.chop_by_hash(chop).expect("the chop is a saved value").chop;
        assert_eq!((saved.start, saved.len), (9_600.0, 1_200.0));
    }
    let in_combo = region(ComboLaneTarget::Combo(combo));
    assert_eq!(in_combo.start_beat, 0.0);
    assert_eq!(in_combo.end_beat, straight.end_beat);
    let kinds: Vec<(String, f64)> = in_combo
        .events
        .iter()
        .map(|event| {
            let kind = match &event.kind {
                ComboEventKind::Recall { value } if *value == one.hash => "recall one",
                ComboEventKind::Recall { value } if *value == two.hash => "recall two",
                ComboEventKind::Launch { value, dur: None, .. } if *value == one.hash => "launch one",
                ComboEventKind::Launch { value, dur: Some(_), .. } if *value == two.hash => "launch two",
                ComboEventKind::Slice { voice: Some(voice), .. } if voice == "hat" => "hat",
                other => panic!("unexpected {other:?}"),
            };
            (kind.to_string(), event.beat)
        })
        .collect();
    let ahead = 2.0 * block as f64 / FRAMES_PER_BEAT as f64;
    let beat_of = |beats: f64| at_block(beats, block) as f64 / FRAMES_PER_BEAT as f64;
    let expected = vec![
        // The value the combo had when the pass began.
        ("recall one".to_string(), 0.0),
        ("hat".to_string(), 0.0),
        ("hat".to_string(), 1.0),
        ("recall one".to_string(), beat_of(1.25)),
        ("launch one".to_string(), beat_of(1.25) + ahead),
        ("hat".to_string(), 2.0),
        ("recall two".to_string(), beat_of(2.25)),
        ("hat".to_string(), 3.0),
        ("recall two".to_string(), beat_of(3.25)),
        ("launch two".to_string(), beat_of(3.25) + ahead),
    ];
    assert_eq!(kinds.len(), expected.len(), "{kinds:?}");
    for ((kind, beat), (want, at)) in kinds.iter().zip(&expected) {
        assert_eq!(kind, want, "{kinds:?}");
        assert!((beat - at).abs() < 1e-9, "{kind} at {beat}, expected {at}");
    }

    // The pass was heard: the hats until the recall muted them, the pads.
    let left = |audio: &[f32], frame: usize| audio[frame * 2];
    assert!(left(&played, 100) > 0.05, "the first hat");
    assert!(left(&played, FRAMES_PER_BEAT / 2 + 100) > 0.05, "the first straight slice");
    let launched = at_block(1.25, block) + 2 * block;
    assert!(left(&played, launched + 100) > 0.2, "the launched pad: {}", left(&played, launched + 100));
    assert!(left(&played, 3 * FRAMES_PER_BEAT + 1_000).abs() < 1e-4, "the hat is muted after the recall");

    // One undo step takes the recording back, values and all; redo returns it.
    assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
    assert!(engine.state.committed_arrangement().unwrap().combo_lane.is_empty());
    assert!(app.instances.voice_pool.values.chops().all(|(_, chop)| chop.chop.start != 9_600.0));
    assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
    assert_eq!(engine.state.committed_arrangement().unwrap().combo_lane.len(), 2);

    let project = app.capture_project("recorded-combos").unwrap();
    drop(app);
    drop(owner);

    let differing = |audio: &[f32]| {
        assert!(audio.len() >= FRAMES_PER_BEAT * 4 * 2, "the export covers the pass: {}", audio.len());
        audio.iter().zip(&played).filter(|(a, b)| (**a - **b).abs() > 1e-5).count()
    };
    // With the sequencer still there: the region has the combo and the
    // track, so the recording plays once.
    let audio = render(folder.path(), "recorded", &project, None, 0.0);
    assert_eq!(differing(&audio), 0, "the export plays the pass");
    // Without it: the lane alone plays the pass.
    let mut alone = project.clone();
    alone.scratch.buffer.clear();
    alone.scratch.evaluated_buffer = None;
    let audio = render(folder.path(), "recorded-alone", &alone, None, 0.0);
    assert_eq!(differing(&audio), 0, "the lane plays the pass with no sequencer");
}

fn at_block(beats: f64, block: usize) -> usize {
    (beats * FRAMES_PER_BEAT as f64) as usize / block * block
}

/// docs/combo-values-spec.md in an export: a sequencer that names only a
/// combo plays the saved value the combo refers to, and one that names a
/// saved chop plays it, from the worker's first block.
#[test]
fn a_sequencer_that_plays_saved_values_exports() {
    use crate::app::combo_values::{ChopSource, ChopSpec, ComboChopSpec};
    use crate::combo_values::ValueRef;

    let folder = tempfile::tempdir().unwrap();
    // SAFETY: nextest runs each test in its own process.
    unsafe { std::env::set_var("ESEQ_AUDIO_STORE_DIR", folder.path().join("audio")) };
    let source = folder.path().join("stem.wav");
    let mut writer = hound::WavWriter::create(&source, hound::WavSpec {
        channels: 1, sample_rate: SAMPLE_RATE, bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }).unwrap();
    for _ in 0..SAMPLE_RATE {
        writer.write_sample(0.5_f32).unwrap();
    }
    writer.finalize().unwrap();

    let owner = WorkerEngine(engine::init_headless_engine(SAMPLE_RATE, 2).unwrap());
    let engine = &owner.0;
    let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, SAMPLE_RATE,
        engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
    app.graph_controller().add_empty_track().unwrap();
    let track = app.add_audio_track().unwrap();
    app.state.set_committed_arrangement(Some(ProjectArrangement::new(2, 4.0))).unwrap();
    let clip = app.audio_clip_create(track, &source.to_string_lossy(), "Stem", None, None).unwrap();
    app.load_audio_clip_sources().unwrap();
    assert_eq!(app.voice_pool_ensure_recorded(2, None, None).unwrap(), 2);
    let combo = app.combo_ensure_recorded("A", None).unwrap();
    let spec = |offset: f64, len: f64| ChopSpec { track, clip: clip.0, offset, len, rate: 1.0, pitch: 0.0, gain: 1.0 };
    app.combo_save_chops_recorded(
        Some(combo),
        &[ComboChopSpec { voice: "drums".into(), chop: ChopSource::Span(spec(0.0, 4_800.0)), mute: false, level: None }],
        Some("groove"),
    )
    .unwrap();
    app.combo_recall_recorded(combo, &ValueRef::parse("groove").unwrap()).unwrap();
    app.chop_save_recorded(&spec(9_600.0, 1_200.0), Some("tick")).unwrap();
    // Every beat the combo's saved value and, half a beat later, the saved
    // chop on its clip's track.
    app.state.set_scratch_source(
        r#"(import eseq.chop)
           (def-sequencer "saved"
             :resolution :4
             :requires (eseq.chop)
             :tick (do
                     (eseq.chop/combo-hit (combo-saved "A") :combo "A" :fade 0)
                     (eseq.chop/chop-hit (chop-value "tick") :at 0.5 :fade 0)))"#
            .to_string(),
    );
    let project = app.capture_project("saved-values-export").unwrap();
    drop(app);
    drop(owner);

    let audio = render(folder.path(), "saved-values", &project, None, 0.0);
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (index, frame) in audio.chunks_exact(2).enumerate() {
        if peak(frame) < 1e-6 {
            continue;
        }
        match runs.last_mut() {
            Some((_, end)) if *end == index => *end = index + 1,
            _ => runs.push((index, index + 1)),
        }
    }
    let expected: Vec<(usize, usize)> = (0..4)
        .flat_map(|beat| {
            let start = beat * FRAMES_PER_BEAT;
            [(start, start + 4_800), (start + 12_000, start + 13_200)]
        })
        .collect();
    assert_eq!(runs, expected);
}
