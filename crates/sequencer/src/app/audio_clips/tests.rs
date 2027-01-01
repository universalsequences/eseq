use std::sync::atomic::Ordering;

use crate::app::test_rig::Rig;
use crate::sequencer::AudioClip;

fn audio_rig() -> (Rig, usize) {
    let mut rig = Rig::new();
    let app = rig.app();
    app.state.transport.bpm.store(120, Ordering::Relaxed);
    let track = app.add_audio_track().unwrap();
    (rig, track)
}

#[test]
fn audio_clips_survive_save_and_load_with_their_slot_row() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let id = app.audio_clip_track_id(track).expect("audio track id");
    let placed = app.audio_clips.store.create(id, |clip| AudioClip {
        name: "Stem".into(),
        // Past the project's last scene: a slot all the same.
        slot: Some(40),
        loop_end: 48_000,
        ..AudioClip::new(clip, "samples/abcdef0123456789.wav")
    });
    let loose = app.audio_clips.store.create(id, |clip| AudioClip::new(clip, "/tmp/x.wav"));
    let project = app.capture_project("clips").unwrap();
    assert_eq!(project.audio_clips.len(), 2);
    assert_eq!(project.audio_clips[0].scene, Some(40));

    rig.reload("clips", project);
    let app = rig.app();
    let id = app.audio_clip_track_id(track).expect("audio track id survives");
    let store = app.audio_clip_store();
    assert_eq!(store.get(id, placed).map(|c| (c.slot, c.loop_end, c.name.as_str())), Some((Some(40), 48_000, "Stem")));
    assert_eq!(store.get(id, loose).map(|c| c.slot), Some(None));
}

fn for_scene(
    app: &crate::app::App,
    track: usize,
    row: usize,
) -> Option<crate::sequencer::AudioClipId> {
    let scene = app.state.with_project_scenes(|scenes| scenes.scene_id(row))?;
    app.audio_clip_store().clip_for_scene(app.audio_clip_track_id(track)?, scene)
}

/// Two scenes, a track with clip A in row 0 and B in row 1.
fn two_scenes_two_clips() -> (
    Rig,
    usize,
    crate::sequencer::AudioClipId,
    crate::sequencer::AudioClipId,
) {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    while app.state.scene_count() < 2 {
        app.state.with_scenes_mut(|scenes| scenes.new_scene());
    }
    let id = app.audio_clip_track_id(track).unwrap();
    let a = app.audio_clips.store.create(id, |clip| AudioClip {
        slot: Some(0),
        ..AudioClip::new(clip, "/tmp/a.wav")
    });
    let b = app.audio_clips.store.create(id, |clip| AudioClip {
        slot: Some(1),
        ..AudioClip::new(clip, "/tmp/b.wav")
    });
    (rig, track, a, b)
}

/// A clip's row never ties it to a scene: only a launch does, and a stop
/// unties. Ties save as scene rows and load back as ties.
#[test]
fn scenes_play_only_their_ties_and_ties_survive_save_and_load() {
    let (mut rig, track, a, b) = two_scenes_two_clips();
    let app = rig.app();
    assert_eq!(
        (for_scene(app, track, 0), for_scene(app, track, 1)),
        (None, None),
        "rows tie nothing"
    );
    // Scene 1 is current: B launched there is its clip now.
    app.audio_clip_tie_to_current_scene(track, Some(b)).unwrap();
    assert_eq!(
        (for_scene(app, track, 0), for_scene(app, track, 1)),
        (Some(b), None)
    );
    let project = app.capture_project("ties").unwrap();
    let tied = |clip| {
        project
            .audio_clips
            .iter()
            .find(|c| c.id == clip)
            .unwrap()
            .tied_scenes
            .clone()
    };
    assert_eq!((tied(a), tied(b)), (vec![], vec![0]));

    rig.reload("ties", project);
    let app = rig.app();
    assert_eq!(
        (for_scene(app, track, 0), for_scene(app, track, 1)),
        (Some(b), None),
        "no legacy row ties"
    );
    assert_eq!(app.audio_clip_current_launch(track), None, "loading arms nothing");
    // Play on the empty arrangement latches the scene saved current, and
    // its tied clip plays with its patterns.
    app.song_transport_play(false).unwrap();
    assert_eq!(
        app.audio_clip_current_launch(track).map(|launch| launch.clip),
        Some(b.0),
        "the scene it was saved on plays its tie at Play"
    );
    app.song_transport_stop().unwrap();
    // Launching A in scene 1 moves the tie; stopping unties.
    app.audio_clip_tie_to_current_scene(track, Some(a)).unwrap();
    assert_eq!(for_scene(app, track, 0), Some(a));
    app.audio_clip_tie_to_current_scene(track, None).unwrap();
    assert_eq!(for_scene(app, track, 0), None);
}

/// Launches and stops while an arrangement pass records play but leave the
/// scenes' ties as they were set up.
#[test]
fn launches_while_recording_leave_the_ties_alone() {
    let (mut rig, track, a, b) = two_scenes_two_clips();
    let app = rig.app();
    app.audio_clip_tie_to_current_scene(track, Some(a)).unwrap();
    app.begin_clip_capture(0.0);
    app.audio_clip_tie_to_current_scene(track, Some(b)).unwrap();
    app.audio_clip_tie_to_current_scene(track, None).unwrap();
    assert_eq!(for_scene(app, track, 0), Some(a));
    app.discard_clip_capture();
    app.audio_clip_tie_to_current_scene(track, Some(b)).unwrap();
    assert_eq!(
        for_scene(app, track, 0),
        Some(b),
        "playing, not recording: launches tie again"
    );
}

/// A launched session clip overrides its audio track's arrangement: the
/// track shows as overridden (`track.latched`) beside the MIDI latch, and
/// Back to Song, global or per track, stops the clip so the regions play.
#[test]
fn back_to_song_stops_the_session_clips_that_override_audio_tracks() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let other = app.add_audio_track().unwrap();
    let clip = app.audio_clip_create(track, &plate(), "Plate", None, None).unwrap();
    let theirs = app.audio_clip_create(other, &plate(), "Plate", None, None).unwrap();
    assert_eq!(app.state.arrangement_override_mask(), 0);
    app.audio_clip_launch(track, Some(clip), super::ClipLaunchOptions::now()).unwrap();
    app.audio_clip_launch(other, Some(theirs), super::ClipLaunchOptions::now()).unwrap();
    assert_eq!(app.audio_session_override_tracks(), vec![track, other]);
    assert_eq!(app.state.arrangement_override_mask(), 1 << track | 1 << other);
    app.back_to_song_track(track).unwrap();
    assert_eq!(app.audio_clip_current_launch(track).map(|launch| launch.clip), Some(0), "stopped");
    assert_eq!(app.audio_session_override_tracks(), vec![other], "the other plays on");
    app.back_to_song().unwrap();
    assert!(app.audio_session_override_tracks().is_empty());
    assert_eq!(app.state.arrangement_override_mask(), 0);
}

/// The slot rows of `track`'s clips, by clip name.
fn rows(app: &crate::app::App, track: usize) -> Vec<(String, Option<usize>)> {
    let id = app.audio_clip_track_id(track).unwrap();
    let mut rows: Vec<_> = app.audio_clip_store().clips(id).iter().map(|c| (c.name.clone(), c.slot)).collect();
    rows.sort_by_key(|(_, slot)| *slot);
    rows
}

#[test]
fn duplicate_puts_the_copy_under_the_clip_and_moves_the_rest_down() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let a = app.audio_clip_create(track, "/tmp/a.wav", "A", Some(0), None).unwrap();
    app.audio_clip_create(track, "/tmp/b.wav", "B", Some(1), None).unwrap();
    app.audio_clip_create(track, "/tmp/c.wav", "C", Some(3), None).unwrap();
    app.audio_clip_edit(track, a, |clip| clip.gain_db = -6.0).unwrap();
    let copy = app.audio_clip_duplicate(track, a).unwrap();
    assert_eq!(
        rows(app, track),
        vec![("A".into(), Some(0)), ("A".into(), Some(1)), ("B".into(), Some(2)), ("C".into(), Some(4))]
    );
    let id = app.audio_clip_track_id(track).unwrap();
    assert_eq!(app.audio_clip_store().get(id, copy).map(|c| c.gain_db), Some(-6.0), "the copy keeps the settings");
    assert_eq!(app.audio_clip_selection(), Some((id, copy)), "the copy is selected");
}

#[test]
fn a_copied_clip_pastes_into_any_audio_tracks_slot_replacing_its_clip() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let other = app.add_audio_track().unwrap();
    let a = app.audio_clip_create(track, "/tmp/a.wav", "A", Some(0), None).unwrap();
    app.audio_clip_create(other, "/tmp/b.wav", "B", Some(2), None).unwrap();
    assert!(app.audio_clip_paste(other, Some(2)).is_err(), "nothing copied yet");
    app.audio_clip_copy(track, a).unwrap();
    // The original may go: the clipboard holds its settings.
    app.audio_clip_delete(track, a).unwrap();
    let pasted = app.audio_clip_paste(other, Some(2)).unwrap();
    assert_eq!(rows(app, other), vec![("A".into(), Some(2))], "B is replaced");
    let second = app.audio_clip_paste(other, Some(7)).unwrap();
    assert_eq!(rows(app, other), vec![("A".into(), Some(2)), ("A".into(), Some(7))]);
    let id = app.audio_clip_track_id(other).unwrap();
    assert_ne!(pasted, second);
    assert_eq!(app.audio_clip_selection(), Some((id, second)), "the last paste is selected");
}

#[test]
fn a_new_project_starts_with_no_clips() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    app.audio_clip_create(track, "/tmp/a.wav", "A", Some(0), None).unwrap();
    app.start_new_project();
    let fresh = app.add_audio_track().unwrap();
    let id = app.audio_clip_track_id(fresh).unwrap();
    assert!(app.audio_clip_store().clips(id).is_empty(), "the old project's clips are gone");
    assert!(app.audio_clip_store().is_empty());
    assert_eq!(app.audio_clip_selection(), None);
}

#[test]
fn only_audio_tracks_have_clip_ids() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let other = app.graph_controller().add_empty_track().unwrap();
    assert!(app.audio_clip_track_id(track).is_some());
    assert!(app.audio_clip_track_id(other).is_none());
}

/// The bundled plate impulse as an absolute path (the clip source).
fn plate() -> String {
    std::fs::canonicalize(crate::app::test_rig::PLATE).unwrap().to_string_lossy().into_owned()
}

#[test]
fn a_launch_publishes_to_the_tracks_player_once_its_source_decodes() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let clip = app.audio_clip_create(track, &plate(), "Plate", None, None).unwrap();
    let options = super::ClipLaunchOptions {
        start_frame: Some(100.0),
        loop_window: Some((100.0, 4100.0)),
        sample_bpm: Some(94.0),
        quantize: Some(crate::quantized_launch::LaunchQuantize::Quarter),
        ..Default::default()
    };
    let token = app.audio_clip_launch(track, Some(clip), options).unwrap();
    let board = &app.state.audio_player_slots().board;
    assert!(board.status(track).pending(), "pending from the call");
    app.sync_audio_clips();
    let slot = app.graph.track_node_ids[track].audio_player.unwrap().slot;
    let published = app.audio_players.published_session(slot).expect("published at once");
    let launch = published.launch.expect("the launch");
    assert_eq!((launch.token, launch.clip, launch.start_frame, launch.loop_window), (token, clip.0, 100.0, (100.0, 4100.0)));
    assert_eq!(launch.sample_bpm, 94.0);
    app.audio_clips.wait_for_decodes();
    app.sync_audio_clips();
    let published = app.audio_players.published_session(slot).unwrap();
    assert_eq!(published.sources.iter().map(|s| s.clip).collect::<Vec<_>>(), vec![clip.0], "its source is resident");
    // The board indexes the clip for audio-clip-ensure.
    assert_eq!(app.state.audio_player_slots().board.find(track, &plate()), Some(clip.0));
    // A stop is a launch of nothing; deleting the clip launched stops too.
    app.audio_clip_delete(track, clip).unwrap();
    app.sync_audio_clips();
    let launch = app.audio_players.published_session(slot).unwrap().launch.unwrap();
    assert_eq!(launch.clip, 0);
    assert!(app.state.audio_player_slots().board.find(track, &plate()).is_none());
}

#[test]
fn launching_a_missing_clip_or_on_a_note_track_is_an_error_that_settles() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let other = app.graph_controller().add_empty_track().unwrap();
    assert!(app.audio_clip_create(other, &plate(), "", None, None).is_err());
    assert!(app.audio_clip_launch(track, Some(crate::sequencer::AudioClipId(999)), Default::default()).is_err());
    assert!(!app.state.audio_player_slots().board.status(track).pending());
}

#[test]
fn a_loop_is_given_the_whole_bar_tempo_nearest_the_detected_one() {
    use super::clip_tempo_guess;
    // 2 s: 1 bar at 120 or 2 bars at 240 (too fast): 120.
    assert_eq!(clip_tempo_guess(2.0, 0.0), Some(120.0));
    // 5.4545 s at a detected 88: 2 bars = 88 BPM.
    let guess = clip_tempo_guess(4.0 * 2.0 * 60.0 / 88.0, 88.4).unwrap();
    assert!((guess - 88.0).abs() < 0.01, "{guess}");
    // A detection off by double still lands on whole bars nearest it.
    let guess = clip_tempo_guess(4.0 * 2.0 * 60.0 / 88.0, 176.0).unwrap();
    assert!((guess - 176.0).abs() < 0.01, "{guess}");
    // Long audio keeps the detection, folded into 70..=180.
    assert_eq!(clip_tempo_guess(200.0, 200.0), Some(100.0));
    assert_eq!(clip_tempo_guess(200.0, 0.0), None);
}

/// A 48 kHz mono click every `every` frames, `frames` long.
fn write_clicks(dir: &std::path::Path, frames: usize, every: usize) -> String {
    let path = dir.join("clicks.wav");
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for n in 0..frames {
        writer.write_sample(if n % every < 200 { 20_000i16 } else { 0 }).unwrap();
    }
    writer.finalize().unwrap();
    path.display().to_string()
}

#[test]
fn a_clips_source_is_analysed_for_onsets_and_a_dropped_clip_takes_its_tempo() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let dir = tempfile::tempdir().unwrap();
    // 2 s of clicks every 0.5 s: one bar at 120.
    let wav = write_clicks(dir.path(), 96_000, 24_000);
    let seeded = app.audio_clip_create(track, &wav, "Loop", Some(0), None).unwrap();
    let kept = app.audio_clip_create(track, &wav, "Set", Some(1), None).unwrap();
    let unasked = app.audio_clip_create(track, &wav, "Follow", Some(2), None).unwrap();
    app.audio_clip_guess_tempo(track, seeded).unwrap();
    app.audio_clip_guess_tempo(track, kept).unwrap();
    app.audio_clip_edit(track, kept, |clip| clip.warp.sample_bpm = Some(93.0)).unwrap();
    app.audio_clip_preload(&wav);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.audio_clip_onsets(&wav).is_none() && std::time::Instant::now() < deadline {
        app.audio_clips.wait_for_decodes();
        app.sync_audio_clips();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let (onsets, rate) = app.audio_clip_onsets(&wav).expect("analysed");
    assert_eq!(rate, 48_000);
    let onsets = onsets.to_vec();
    assert!(onsets.len() >= 4, "a click every half second: {onsets:?}");
    assert!(onsets.windows(2).all(|pair| pair[0] < pair[1]), "sorted");
    let id = app.audio_clip_track_id(track).unwrap();
    let bpm = |app: &crate::app::App, clip| app.audio_clip_store().get(id, clip).unwrap().warp.sample_bpm;
    assert_eq!(bpm(app, seeded), Some(120.0), "a dropped clip with no tempo is seeded");
    assert_eq!(bpm(app, kept), Some(93.0), "a tempo set before analysis is kept");
    assert_eq!(bpm(app, unasked), None, "a clip that did not ask keeps following the project");
    // A clip dropped once the source is analysed takes the guess at once.
    let later = app.audio_clip_create(track, &wav, "Later", Some(3), None).unwrap();
    app.audio_clip_guess_tempo(track, later).unwrap();
    assert_eq!(bpm(app, later), Some(120.0));
}

fn write_stereo_tone_wav(dir: &std::path::Path, name: &str, frames: usize, value: f32) -> String {
    let path = dir.join(name);
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for n in 0..frames {
        let ramp = value * (0.2 + 0.8 * (n as f32 / frames.max(1) as f32));
        writer.write_sample(ramp).unwrap();
        writer.write_sample(-ramp).unwrap();
    }
    writer.finalize().unwrap();
    path.display().to_string()
}

#[test]
fn clip_sculpting_warp_fold_wet_stamp_and_atomic_undo_work_end_to_end() {
    use crate::instruments::warp_map::WarpMarker;
    use crate::sequencer::{ClipEditOp, EdgeMode, FadeDirection, RegionWarp, WarpMode};

    let (mut rig, track) = audio_rig();
    let dir = tempfile::tempdir().unwrap();
    let vocal_wav = write_stereo_tone_wav(dir.path(), "vocal.wav", 48_000, 0.25);
    let kick_wav = write_stereo_tone_wav(dir.path(), "kick.wav", 12_000, 0.5);

    let app = rig.app();
    app.set_audio_store_dir(dir.path().join("store"));
    let track_id = app.audio_clip_track_id(track).unwrap();
    let vocal = app.audio_clip_create(track, &vocal_wav, "Vocal", Some(0), None).unwrap();
    let kick = app.audio_clip_create(track, &kick_wav, "Kick", Some(1), None).unwrap();
    app.audio_clip_preload(&vocal_wav);
    app.audio_clip_preload(&kick_wav);
    app.audio_clips.wait_for_decodes();
    app.sync_audio_clips();

    // Give vocal active Beats 82% decay + 2 warp markers.
    app.audio_clip_edit(track, vocal, |c| {
        c.warp = RegionWarp {
            enabled: true,
            mode: WarpMode::Beats,
            sample_bpm: Some(120.0),
            anchor_frame: 0,
            preserve: 4,
            fill: 1,
            decay: 0.82,
            markers: vec![
                WarpMarker { frame: 0.0, beat: 0.0 },
                WarpMarker { frame: 24_000.0, beat: 1.0 },
            ],
        };
    })
    .unwrap();
    app.sync_audio_clips();

    // Copy a 0.2s slice from kick clip into the Slice Clipboard.
    let (dur, label) = app.audio_clip_copy_slice(track, kick, 0.0, 0.2).unwrap();
    assert!((dur - 0.2).abs() < 1e-3);
    assert_eq!(label, "Kick");
    assert!(app.audio_clip_has_slice_clipboard());

    // Begin Wet-Stamp Paste-Mix onto warped vocal: folds Warp₁ cleanly; cancelling restores original warp!
    app.audio_clip_stamp_begin(track, vocal, 0.25, None, false).unwrap();
    assert!(app.audio_clip_store().get(track_id, vocal).unwrap().warp.markers.is_empty());
    assert_eq!(app.audio_clip_store().get(track_id, vocal).unwrap().edits.len(), 1);
    app.audio_clip_stamp_update(Some(0.35), Some(-3.0), Some(-2.0), Some(true), Some(4.0)).unwrap();
    app.audio_clip_stamp_cancel();
    let after_cancel = app.audio_clip_store().get(track_id, vocal).unwrap();
    assert_eq!(after_cancel.warp.markers.len(), 2, "cancel restores pre-fold warp markers");
    assert!((after_cancel.warp.decay - 0.82).abs() < 1e-5);
    assert!(after_cancel.edits.is_empty());

    // Begin again, slide, and commit Wet-Stamp Paste-Mix.
    app.audio_clip_stamp_begin(track, vocal, 0.25, None, false).unwrap();
    app.audio_clip_stamp_update(Some(0.3), Some(0.0), Some(0.0), Some(false), Some(2.0)).unwrap();
    app.audio_clip_stamp_commit().unwrap();
    let committed = app.audio_clip_store().get(track_id, vocal).unwrap().clone();
    assert_eq!(committed.edits.len(), 2, "Warp₁ + PasteMix");
    assert!(matches!(committed.edits[0].op, ClipEditOp::Warp { .. }));
    assert!(matches!(committed.edits[1].op, ClipEditOp::PasteMix { .. }));
    assert!(committed.warp.markers.is_empty());
    assert_eq!(committed.warp.decay, 0.0);

    // Subsequent Reverse while top warp is identity adds NO junk Warp op.
    app.audio_clip_reverse_range(track, vocal, 0.05, 0.2, EdgeMode::MicroFade).unwrap();
    assert_eq!(app.audio_clip_store().get(track_id, vocal).unwrap().edits.len(), 3);

    // Historical Warp₁ decay edit (82% -> 40%) re-evaluates cleanly.
    let warp_edit_id = committed.edits[0].id;
    app.audio_clip_update_warp_edit(track, vocal, warp_edit_id, None, None, None, Some(0.40), None).unwrap();
    if let ClipEditOp::Warp { warp, .. } = &app.audio_clip_store().get(track_id, vocal).unwrap().edits[0].op {
        assert!((warp.decay - 0.40).abs() < 1e-5);
    } else {
        panic!("expected Warp op at index 0");
    }

    // Fade + Extract selection to next empty slot (slot 2).
    app.audio_clip_fade_range(track, vocal, 0.0, 0.1, FadeDirection::Out).unwrap();
    let extracted = app.audio_clip_extract_selection(track, vocal, 0.1, 0.4).unwrap();
    assert_eq!(app.audio_clip_store().get(track_id, extracted).unwrap().slot, Some(2));

    // Undo unwinds back step-by-step all the way to pre-fold original Warp!
    assert!(app.audio_clip_undo().unwrap()); // undo Fade
    assert!(app.audio_clip_undo().unwrap()); // undo Warp₁ decay tweak
    assert!(app.audio_clip_undo().unwrap()); // undo Reverse
    assert!(app.audio_clip_undo().unwrap()); // undo PasteMix + unfold Warp₁!
    let unfolded = app.audio_clip_store().get(track_id, vocal).unwrap();
    assert!(unfolded.edits.is_empty());
    assert_eq!(unfolded.warp.markers.len(), 2, "Cmd+Z unfolds Warp₁ back into live clip.warp");
    assert!((unfolded.warp.decay - 0.82).abs() < 1e-5);
}

#[test]
fn bake_clip_dry_and_with_fx_and_group_resample_land_in_target_slots() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let wav_a = write_stereo_tone_wav(dir.path(), "a.wav", 24_000, 0.3); // 1 beat at 120 BPM
    let wav_b = write_stereo_tone_wav(dir.path(), "b.wav", 48_000, 0.2); // 2 beats at 120 BPM

    // Build project, run synchronous Dry Bake, add Space Echo + PasteMix edit,
    // and capture immutable offline specs for Post-FX Bake & Group Resample.
    // Drop `rig` before running isolated offline renders so two C audiograph
    // engines are never active in the same process (production uses the
    // dedicated `metal_seq clip-bake-worker` subprocess).
    let (bake_project, bake_spec, group_project, group_spec) = {
        let (mut rig, track_a) = audio_rig();
        let app = rig.app();
        app.set_audio_store_dir(store_dir.clone());
        let track_b = app.add_audio_track().unwrap();
        let tid_a = app.audio_clip_track_id(track_a).unwrap();

        let clip_a = app.audio_clip_create(track_a, &wav_a, "Layer A", Some(0), None).unwrap();
        let clip_b = app.audio_clip_create(track_b, &wav_b, "Layer B", Some(0), None).unwrap();
        app.audio_clip_preload(&wav_a);
        app.audio_clip_preload(&wav_b);
        app.audio_clips.wait_for_decodes();
        app.sync_audio_clips();

        // Dry bake lands immediately in slot 1 of track_a.
        let dry_id = app.audio_clip_bake(track_a, clip_a, false, false).unwrap().expect("dry bake is sync");
        let dry_clip = app.audio_clip_store().get(tid_a, dry_id).unwrap();
        assert_eq!(dry_clip.slot, Some(1));
        assert!(app.audio_clip_effective_pcm(dry_clip).unwrap().frames() >= 23_900);

        // Copy slice from clip_b, paste-mix into clip_a, and add Space Echo to track_a.
        app.audio_clip_copy_slice(track_b, clip_b, 0.0, 0.25).unwrap();
        app.audio_clip_stamp_begin(track_a, clip_a, 0.1, None, false).unwrap();
        app.audio_clip_stamp_commit().unwrap();
        app.add_builtin_effect_sync(track_a, "Space Echo").unwrap();
        app.sync_audio_clips();

        let (bake_project, bake_spec, _, target_slot, _, _) =
            app.build_clip_bake_spec(track_a, clip_a, true).unwrap();
        assert_eq!(target_slot, 2, "next empty slot below dry bake is slot 2");

        // Group track_a + track_b and build Group Resample spec.
        let _bus_id = app.group_tracks_recorded(vec![track_a, track_b]).unwrap();
        let group_id = app.groups.last().unwrap().id;
        app.audio_clip_launch(track_a, Some(clip_a), crate::app::audio_clips::ClipLaunchOptions::now()).unwrap();
        app.audio_clip_launch(track_b, Some(clip_b), crate::app::audio_clips::ClipLaunchOptions::now()).unwrap();
        app.sync_audio_clips();

        let (group_project, group_spec, _, _) =
            app.build_group_resample_spec(group_id, track_a, 1, true).unwrap();
        (bake_project, bake_spec, group_project, group_spec)
    };

    // Isolated Post-FX Bake with Space Echo + PasteMix edit.
    let (baked_samples, baked_sr) =
        crate::app::audio_clips::bake::run_offline_bake_isolated(bake_project, &bake_spec).unwrap();
    assert_eq!(baked_sr, 48_000);
    let peak = baked_samples.iter().fold(0.0f32, |a, &v| a.max(v.abs()));
    assert!(peak > 0.05, "post-FX Space Echo bake captured audible audio (peak={peak})");

    // Isolated Group Resample across track_a + track_b (longest loop = 2 beats = 48_000 frames).
    let (group_samples, group_sr) =
        crate::app::audio_clips::bake::run_offline_bake_isolated(group_project, &group_spec).unwrap();
    assert_eq!(group_sr, 48_000);
    let group_frames = group_samples.len() / 2;
    assert!((group_frames as i64 - 48_000).abs() <= 64, "captured longest loop: {group_frames}");
    let group_peak = group_samples.iter().fold(0.0f32, |a, &v| a.max(v.abs()));
    assert!(group_peak > 0.05, "group resample captured combined audio (peak={group_peak})");

    // Verify landing rendered PCM back into a fresh App slot cleanly.
    let (mut rig, track_a) = audio_rig();
    let app = rig.app();
    app.set_audio_store_dir(store_dir);
    let tid_a = app.audio_clip_track_id(track_a).unwrap();
    let landed = app
        .land_baked_clip_pcm(tid_a, Some(2), false, true, true, 120, "Layer A [bake]", baked_samples, baked_sr)
        .unwrap();
    assert_eq!(app.audio_clip_store().ids_in_slot(tid_a, 2), vec![landed]);
    assert!(app.audio_clip_effective_pcm(app.audio_clip_store().get(tid_a, landed).unwrap()).is_some());
}

#[test]
fn lift_selection_move_pitch_undo_and_browser_sample_drop_wet_stamp() {
    use crate::sequencer::{ClipEditOp, EdgeMode};
    let (mut rig, track) = audio_rig();
    let dir = tempfile::tempdir().unwrap();
    let base_wav = write_stereo_tone_wav(dir.path(), "base.wav", 48_000, 0.4); // 1.0 s
    let drop_wav = write_stereo_tone_wav(dir.path(), "snare.wav", 9_600, 0.5); // 0.2 s

    let app = rig.app();
    app.set_audio_store_dir(dir.path().join("store"));
    let track_id = app.audio_clip_track_id(track).unwrap();
    let clip_id = app.audio_clip_create(track, &base_wav, "Vocal", Some(0), None).unwrap();
    app.audio_clip_preload(&base_wav);
    app.audio_clips.wait_for_decodes();
    app.sync_audio_clips();

    // Lift [0.1, 0.3) -> move to 0.55 s and pitch down -5 st live while wet.
    app.audio_clip_lift_range(track, clip_id, 0.1, 0.3, EdgeMode::MicroFade).unwrap();
    app.audio_clip_stamp_update(Some(0.55), None, Some(-5.0), None, None).unwrap();
    let clip = app.audio_clip_store().get(track_id, clip_id).unwrap();
    let stamp = app.audio_clip_stamp_view(clip).expect("lift stamp active");
    assert!(stamp.is_lift, "lifted stamp sets is_lift");
    assert!((stamp.transpose - -5.0).abs() < 1e-4);

    // Live preview silences original hole [0.14..0.26s] and adds lifted slice at 0.55s.
    let wet_pcm = app.audio_clip_effective_pcm(clip).unwrap();
    let hole_peak = (6_720..12_480).fold(0.0f32, |m, f| m.max(wet_pcm.samples[f * 2].abs()));
    assert!(hole_peak < 1e-3, "original hole should be silent while lifted, peak={hole_peak}");

    // Commit -> single atomic PasteMix edit with cut_range set.
    app.audio_clip_stamp_commit().unwrap();
    let committed = app.audio_clip_store().get(track_id, clip_id).unwrap();
    assert_eq!(committed.edits.len(), 1);
    assert!(matches!(
        committed.edits[0].op,
        ClipEditOp::PasteMix { cut_range: Some(_), transpose, .. } if (transpose - -5.0).abs() < 1e-4
    ));
    let edit_id = committed.edits[0].id;

    // Bypassing that single Lift edit restores the original audio in the hole!
    app.audio_clip_toggle_edit_bypass(track, clip_id, edit_id).unwrap();
    let bypassed_pcm = app.audio_clip_effective_pcm(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    let restored_peak = (6_720..12_480).fold(0.0f32, |m, f| m.max(bypassed_pcm.samples[f * 2].abs()));
    assert!(restored_peak > 0.1, "bypassing lift restores original audio, peak={restored_peak}");

    // Undo unwinds un-bypass, bypass, and then removes the Lift edit atomically.
    app.audio_clip_toggle_edit_bypass(track, clip_id, edit_id).unwrap();
    assert!(app.audio_clip_undo().unwrap()); // undo un-bypass
    assert!(app.audio_clip_undo().unwrap()); // undo bypass
    assert!(app.audio_clip_undo().unwrap()); // undo Lift
    assert!(app.audio_clip_store().get(track_id, clip_id).unwrap().edits.is_empty());

    // Drag-and-drop sample file from browser directly into Wet-Stamp Paste-Mix at 0.4 s.
    app.audio_clip_stamp_from_file(track, clip_id, &drop_wav, "Crisp Snare", 0.4).unwrap();
    let clip = app.audio_clip_store().get(track_id, clip_id).unwrap();
    let drop_stamp = app.audio_clip_stamp_view(clip).expect("browser drop stamp active");
    assert!(!drop_stamp.is_lift);
    assert_eq!(drop_stamp.label, "Crisp Snare");
    assert!((drop_stamp.start - 0.4).abs() < 1e-3);
    assert!((drop_stamp.end - 0.6).abs() < 1e-3);

    // Trim the right half off (0.6 -> 0.5 s) -> trim_end = 0.5, start stays 0.4.
    app.audio_clip_stamp_apply(crate::app::audio_clips::StampUpdate {
        trim_end_sec: Some(0.5),
        ..Default::default()
    }).unwrap();
    let trimmed_end = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert!((trimmed_end.start - 0.4).abs() < 1e-3);
    assert!((trimmed_end.end - 0.5).abs() < 1e-3);
    assert!((trimmed_end.trim_end - 0.5).abs() < 1e-2);

    // Trim the left edge in (0.4 -> 0.45 s) -> end stays pinned at 0.5, trim_start = 0.25!
    app.audio_clip_stamp_apply(crate::app::audio_clips::StampUpdate {
        trim_start_sec: Some(0.45),
        ..Default::default()
    }).unwrap();
    let trimmed_both = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert!((trimmed_both.start - 0.45).abs() < 1e-3);
    assert!((trimmed_both.end - 0.5).abs() < 1e-3);
    assert!((trimmed_both.trim_start - 0.25).abs() < 1e-2);

    app.audio_clip_stamp_commit().unwrap();
    let after_drop = app.audio_clip_store().get(track_id, clip_id).unwrap();
    assert_eq!(after_drop.edits.len(), 1);
    assert!(matches!(
        after_drop.edits[0].op,
        ClipEditOp::PasteMix { cut_range: None, trim_start, trim_end, .. }
            if (trim_start - 0.25).abs() < 1e-2 && (trim_end - 0.5).abs() < 1e-2
    ));

    // Dropping a super-long sample (4.0 s) onto a 1.0 s clip at 0.4 s auto-fits
    // its right trim handle to the clip's end (1.0 s, length = 0.6 s) while
    // keeping all 4.0 s available to slip (`In`) or resize (`Len`) from the toolbar.
    let long_wav = write_stereo_tone_wav(dir.path(), "long_track.wav", 192_000, 0.35);
    app.audio_clip_stamp_from_file(track, clip_id, &long_wav, "Long Track", 0.4).unwrap();
    let long_stamp = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert!((long_stamp.start - 0.4).abs() < 1e-3);
    assert!((long_stamp.end - 1.0).abs() < 1e-3, "expected auto-fit to clip end 1.0, got {}", long_stamp.end);
    assert!((long_stamp.in_sec - 0.0).abs() < 1e-3);
    assert!((long_stamp.length_sec - 0.6).abs() < 1e-3);
    assert!((long_stamp.full_dur_sec - 4.0).abs() < 1e-3);

    // Slipping `In` to 1.5 s keeps `start` (0.4 s) and `length_sec` (0.6 s) fixed.
    app.audio_clip_stamp_apply(crate::app::audio_clips::StampUpdate {
        slip_in_sec: Some(1.5),
        ..Default::default()
    }).unwrap();
    let slipped = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert!((slipped.start - 0.4).abs() < 1e-3);
    assert!((slipped.end - 1.0).abs() < 1e-3);
    assert!((slipped.in_sec - 1.5).abs() < 1e-2);
    assert!((slipped.length_sec - 0.6).abs() < 1e-2);

    // Tweaking `Len` to 0.25 s keeps `in_sec` (1.5 s) and `start` (0.4 s) fixed.
    app.audio_clip_stamp_apply(crate::app::audio_clips::StampUpdate {
        length_sec: Some(0.25),
        ..Default::default()
    }).unwrap();
    let resized = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert!((resized.start - 0.4).abs() < 1e-3);
    assert!((resized.end - 0.65).abs() < 1e-2);
    assert!((resized.in_sec - 1.5).abs() < 1e-2);
    assert!((resized.length_sec - 0.25).abs() < 1e-2);

    // Edit gain/pan/pitch/reverse/fade on the live wet stamp, then Copy (Cmd+C)
    // BEFORE committing -> commit -> Paste Mix at 0.1 s carries the exact copy!
    app.audio_clip_stamp_apply(crate::app::audio_clips::StampUpdate {
        gain_db: Some(-3.0),
        pan: Some(1.0),
        transpose: Some(-5.0),
        reversed: Some(true),
        fade_ms: Some(8.0),
        ..Default::default()
    }).unwrap();
    // Verify stereo balance pan: hard right (`pan = +1.0`) adds signal ONLY to Right channel!
    let pre_pan_clip = app.audio_clip_store().get(track_id, clip_id).unwrap().clone();
    let panned_pcm = app.audio_clip_effective_pcm(&pre_pan_clip).unwrap();
    // Base clip has identical L and R (mono tone written to both channels); hard-right
    // paste adds energy only to R, so R - L peak inside [0.45, 0.55) is non-zero!
    let lr_diff = (22_000..26_000).fold(0.0f32, |m, f| {
        m.max((panned_pcm.samples[f * 2 + 1] - panned_pcm.samples[f * 2]).abs())
    });
    assert!(lr_diff > 0.05, "hard-right pan should separate R from L, lr_diff={lr_diff}");

    let before_copy = app.audio_clip_stamp_view(&pre_pan_clip).unwrap();
    let (copied_dur, copied_label) = app.audio_clip_stamp_copy().unwrap();
    assert_eq!(copied_label, "Long Track");
    assert!((copied_dur - before_copy.length_sec).abs() < 1e-4);
    app.audio_clip_stamp_commit().unwrap();

    app.audio_clip_stamp_begin(track, clip_id, 0.1, None, false).unwrap();
    let pasted = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert_eq!(pasted.label, "Long Track");
    assert!((pasted.start - 0.1).abs() < 1e-3);
    assert!((pasted.gain_db - -3.0).abs() < 1e-3);
    assert!((pasted.pan - 1.0).abs() < 1e-3);
    assert!((pasted.transpose - -5.0).abs() < 1e-3);
    assert!(pasted.reversed);
    assert!((pasted.fade_ms - 8.0).abs() < 1e-3);
    assert!((pasted.trim_start - before_copy.trim_start).abs() < 1e-4);
    assert!((pasted.trim_end - before_copy.trim_end).abs() < 1e-4);
    assert!((pasted.in_sec - before_copy.in_sec).abs() < 1e-3);
    assert!((pasted.length_sec - before_copy.length_sec).abs() < 1e-3);
    assert!(eseqlisp::audio::sample::get_registered_sample(&pasted.buffer_key).is_some());
    app.audio_clip_stamp_cancel();

    // Non-destructive Duplicate op:
    // 1. No range -> doubles the entire clip (1.0 s -> 2.0 s) and loop_end.
    app.audio_clip_edit(track, clip_id, |c| {
        c.looping = true;
        c.loop_start = 0;
        c.loop_end = 48_000;
    }).unwrap();
    app.audio_clip_duplicate_range(track, clip_id, None, EdgeMode::HardCut).unwrap();
    let doubled_clip = app.audio_clip_store().get(track_id, clip_id).unwrap().clone();
    assert_eq!(doubled_clip.loop_end, 96_000, "doubling loop doubles loop_end");
    let doubled_pcm = app.audio_clip_effective_pcm(&doubled_clip).unwrap();
    assert_eq!(doubled_pcm.frames(), 96_000, "doubling 1.0s clip produces 2.0s buffer");
    assert!((doubled_pcm.samples[1000] - doubled_pcm.samples[48_000 * 2 + 1000]).abs() < 1e-5);
    let dup_edit_id = doubled_clip.edits.last().unwrap().id;
    assert!(matches!(doubled_clip.edits.last().unwrap().op, ClipEditOp::Duplicate { .. }));

    // Bypassing Duplicate restores original 1.0 s buffer length; Undo reverts loop_end too.
    app.audio_clip_toggle_edit_bypass(track, clip_id, dup_edit_id).unwrap();
    let bypassed_pcm = app.audio_clip_effective_pcm(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert_eq!(bypassed_pcm.frames(), 48_000, "bypassing Duplicate restores 1.0s length");
    assert!(app.audio_clip_undo().unwrap()); // undo bypass
    assert!(app.audio_clip_undo().unwrap()); // undo Duplicate
    assert_eq!(app.audio_clip_store().get(track_id, clip_id).unwrap().loop_end, 48_000);

    // 2. Explicit sub-range [0.25, 0.50) -> grows 1.0 s clip to 1.25 s (60_000 frames).
    let history_before = app.history.undo_len();
    app.audio_clip_duplicate_range(track, clip_id, Some((0.25, 0.50)), EdgeMode::MicroFade).unwrap();
    assert_eq!(app.history.undo_len(), history_before + 1, "clip sculpting records directly into unified app.history");
    let sub_clip = app.audio_clip_store().get(track_id, clip_id).unwrap().clone();
    assert_eq!(sub_clip.loop_end, 60_000);
    let sub_pcm = app.audio_clip_effective_pcm(&sub_clip).unwrap();
    assert_eq!(sub_pcm.frames(), 60_000);

    // Unified app::edit::undo / redo (used by global Cmd+Z / Cmd+Shift+Z)
    // undoes & redoes Paste Overwrite and Duplicate cleanly!
    app.audio_clip_paste_overwrite(track, clip_id, 0.0).unwrap();
    assert_eq!(app.history.undo_len(), history_before + 2);
    let undo_move = match crate::app::edit::undo(app) {
        crate::app::history::HistoryReplay::Applied(mv) => mv,
        other => panic!("expected Paste Overwrite undo via app::edit::undo, got {other:?}"),
    };
    assert_eq!(undo_move.label, "Paste Overwrite");
    assert_eq!(app.audio_clip_store().get(track_id, clip_id).unwrap().edits.len(), sub_clip.edits.len());

    let redo_move = match crate::app::edit::redo(app) {
        crate::app::history::HistoryReplay::Applied(mv) => mv,
        other => panic!("expected Paste Overwrite redo via app::edit::redo, got {other:?}"),
    };
    assert_eq!(redo_move.label, "Paste Overwrite");
    assert_eq!(app.audio_clip_store().get(track_id, clip_id).unwrap().edits.len(), sub_clip.edits.len() + 1);
}

#[test]
fn one_shot_clip_drop_defaults_unwarped_and_per_slice_warp_is_independent() {
    use crate::sequencer::{EdgeMode, SliceWarpMode};
    use super::looks_like_one_shot;

    // One-shot vs loop classification.
    assert!(looks_like_one_shot(0.35, 1, 0.0), "short kick < 1.2s is a one-shot");
    assert!(looks_like_one_shot(1.5, 1, 160.0), "1.5s booming kick with 1 onset is a one-shot");
    assert!(!looks_like_one_shot(2.0, 4, 120.0), "2s 4-onset drum loop is a loop");

    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let dir = tempfile::tempdir().unwrap();
    app.set_audio_store_dir(dir.path().join("store"));

    // 0.4 s one-shot kick (19_200 frames @ 48 kHz) dropped with guess-tempo.
    let kick_wav = write_stereo_tone_wav(dir.path(), "kick.wav", 19_200, 0.6);
    // 2.0 s rhythmic loop (clicks every 0.5 s = 4 onsets @ 120 BPM).
    let loop_wav = write_clicks(dir.path(), 96_000, 24_000);

    let kick_id = app.audio_clip_create(track, &kick_wav, "Kick", Some(0), None).unwrap();
    app.audio_clip_guess_tempo(track, kick_id).unwrap();
    app.audio_clip_preload(&kick_wav);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.audio_clip_onsets(&kick_wav).is_none() && std::time::Instant::now() < deadline {
        app.audio_clips.wait_for_decodes();
        app.sync_audio_clips();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let track_id = app.audio_clip_track_id(track).unwrap();
    let kick_clip = app.audio_clip_store().get(track_id, kick_id).unwrap().clone();
    assert!(!kick_clip.warp.enabled, "one-shot kick should default to Warp Off");
    assert!(!kick_clip.looping, "one-shot kick should default to unlooped");
    assert_eq!(kick_clip.warp.sample_bpm, None);

    // Silence and duplicate the kick clip into a 1-bar silence canvas (unwarped!),
    // then drag both a one-shot kick and a rhythmic loop onto it.
    app.audio_clip_silence_range(track, kick_id, 0.0, 0.4, EdgeMode::HardCut).unwrap();
    app.audio_clip_duplicate_range(track, kick_id, None, EdgeMode::HardCut).unwrap();
    app.audio_clip_duplicate_range(track, kick_id, None, EdgeMode::HardCut).unwrap();
    app.audio_clip_duplicate_range(track, kick_id, None, EdgeMode::HardCut).unwrap();

    // Dragging a short kick onto the waveform defaults to SliceWarpMode::Off (1:1 untouched).
    app.audio_clip_stamp_from_file(track, kick_id, &kick_wav, "Kick", 0.0).unwrap();
    let kick_stamp = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, kick_id).unwrap()).unwrap();
    assert_eq!(kick_stamp.warp_mode, SliceWarpMode::Off);
    assert!((kick_stamp.length_sec - 0.4).abs() < 1e-2, "kick stays natural 0.4s, got {}", kick_stamp.length_sec);

    // Turning slice warp to Beats @ 240 BPM on a 120 BPM project stretches ONLY
    // this slice 2x (0.4s -> 0.8s) even while the host clip has warp.enabled == false!
    app.audio_clip_stamp_apply(super::StampUpdate {
        warp_mode: Some(SliceWarpMode::Beats),
        slice_bpm: Some(240.0),
        ..Default::default()
    }).unwrap();
    let stretched = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, kick_id).unwrap()).unwrap();
    assert_eq!(stretched.warp_mode, SliceWarpMode::Beats);
    assert!((stretched.length_sec - 0.8).abs() < 1e-2, "240 BPM on 120 BPM canvas stretches 0.4s -> 0.8s, got {}", stretched.length_sec);
    assert!(!app.audio_clip_store().get(track_id, kick_id).unwrap().warp.enabled, "host clip warp stays off");
    app.audio_clip_stamp_cancel();

    // Dragging a multi-onset 2.0s loop onto the waveform auto-enables SliceWarpMode::Beats @ 120 BPM.
    app.audio_clip_stamp_from_file(track, kick_id, &loop_wav, "DrumLoop", 0.0).unwrap();
    let loop_stamp = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, kick_id).unwrap()).unwrap();
    assert_eq!(loop_stamp.warp_mode, SliceWarpMode::Beats);
    assert!((loop_stamp.slice_bpm - 120.0).abs() < 1.0, "guessed ~120 BPM for 2s loop, got {}", loop_stamp.slice_bpm);
    app.audio_clip_stamp_cancel();
}

#[test]
fn async_clip_eval_worker_coalesces_rapid_complex_bpm_tweaks_and_lands_latest() {
    use crate::sequencer::SliceWarpMode;
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let dir = tempfile::tempdir().unwrap();
    app.set_audio_store_dir(dir.path().join("store"));
    let base_wav = write_stereo_tone_wav(dir.path(), "base_2s.wav", 48_000 * 2, 0.0);
    let melody_wav = write_stereo_tone_wav(dir.path(), "melody.wav", 48_000 * 2, 0.5);

    let clip_id = app.audio_clip_create(track, &base_wav, "Base", Some(0), None).unwrap();
    app.audio_clip_preload(&base_wav);
    app.audio_clips.wait_for_decodes();
    app.sync_audio_clips();
    let track_id = app.audio_clip_track_id(track).unwrap();

    // Switch clip eval worker to live async mode (as used by metal_seq).
    app.audio_clips.eval_worker.synchronous = false;

    app.audio_clip_stamp_from_file(track, clip_id, &melody_wav, "Melody", 0.0)
        .unwrap();
    // Rapidly scrub BPM across 20 values in Complex mode (simulating a fast number-picker drag).
    for step in 0..20 {
        let bpm = 100.0 + step as f32 * 2.0; // ends at 138.0 BPM
        app.audio_clip_stamp_apply(super::StampUpdate {
            warp_mode: Some(SliceWarpMode::Complex),
            slice_bpm: Some(bpm),
            ..Default::default()
        })
        .unwrap();
    }
    let clip = app.audio_clip_store().get(track_id, clip_id).unwrap().clone();
    let view = app.audio_clip_stamp_view(&clip).expect("stamp view updates immediately");
    assert!((view.slice_bpm - 138.0).abs() < 1e-3);

    // Poll until background worker finishes the latest coalesced live-slice job.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while (super::decoding() || !app.audio_clip_live_overlay_ready(clip_id))
        && std::time::Instant::now() < deadline
    {
        app.sync_audio_clips();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    app.sync_audio_clips();
    assert!(!super::sculpt::evals_in_flight(), "worker should drain cleanly");
    assert!(
        !app.audio_clips.rendered.contains_key(&clip_id),
        "live stamp staging should use O(1) live_overlay without cloning the base clip into rendered"
    );
    let rendered = app.audio_clip_effective_pcm(&clip).expect("rendered pcm landed");
    let peak = rendered.samples.iter().map(|v| v.abs()).fold(0.0_f32, f32::max);
    assert!(peak > 0.1, "expected audible Complex paste-mix render, peak={peak}");
    app.audio_clip_stamp_cancel();
}

#[test]
fn edit_selection_gain_drag_uses_o1_live_overlay_without_cloning_base_clip_or_rebuilding_waveform() {
    use crate::sequencer::EdgeMode;

    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let dir = tempfile::tempdir().unwrap();
    app.set_audio_store_dir(dir.path().join("store"));
    let base_wav = write_stereo_tone_wav(dir.path(), "song_4s.wav", 48_000 * 4, 0.5);

    let clip_id = app.audio_clip_create(track, &base_wav, "Song", Some(0), None).unwrap();
    app.audio_clip_preload(&base_wav);
    app.audio_clips.wait_for_decodes();
    app.sync_audio_clips();
    let track_id = app.audio_clip_track_id(track).unwrap();

    // Use async worker mode (production behavior) to confirm zero background jobs
    // and zero full-clip clones occur while dragging Gain/Pan/Position.
    app.audio_clips.eval_worker.synchronous = false;

    let clip_before = app.audio_clip_store().get(track_id, clip_id).unwrap().clone();
    let base_wf_key = app.audio_clip_effective_waveform_key(&clip_before);

    // Lift [1.0s, 2.0s) in Edit Selection.
    app.audio_clip_lift_range(track, clip_id, 1.0, 2.0, EdgeMode::MicroFade)
        .unwrap();
    assert!(
        !app.audio_clips.rendered.contains_key(&clip_id),
        "Edit Selection must not clone the host clip into rendered"
    );
    assert!(
        app.audio_clip_live_overlay_ready(clip_id),
        "identity Edit Selection lift prepares live_overlay immediately"
    );
    let initial_prep_ptr = app
        .audio_clips
        .active_stamp
        .as_ref()
        .and_then(|s| s.prepared.as_ref())
        .map(|(_, samples, _)| samples.as_ptr() as usize)
        .expect("prepared slice present");

    // Drag Gain 50 times + Pan + Position (simulating a fast number-picker drag).
    for step in 0..50 {
        let gain_db = -18.0 + step as f32 * 0.5;
        let pan = -1.0 + step as f32 * 0.04;
        let at_sec = 1.0 + step as f64 * 0.01;
        app.audio_clip_stamp_apply(super::StampUpdate {
            gain_db: Some(gain_db),
            pan: Some(pan),
            at_sec: Some(at_sec),
            ..Default::default()
        })
        .unwrap();
        let clip_now = app.audio_clip_store().get(track_id, clip_id).unwrap();
        assert_eq!(
            app.audio_clip_effective_waveform_key(clip_now),
            base_wf_key,
            "base waveform registry key must stay constant during Gain/Pan/Position drag"
        );
        assert!(
            !app.audio_clips.rendered.contains_key(&clip_id),
            "full host clip must never be cloned during Gain/Pan/Position drag"
        );
        assert!(
            !app.audio_clips.eval_worker.has_pending_work(),
            "Gain/Pan/Position drag must not spawn background worker jobs"
        );
    }

    let final_prep_ptr = app
        .audio_clips
        .active_stamp
        .as_ref()
        .and_then(|s| s.prepared.as_ref())
        .map(|(_, samples, _)| samples.as_ptr() as usize)
        .expect("prepared slice still cached");
    assert_eq!(
        initial_prep_ptr, final_prep_ptr,
        "prepared slice Arc must be reused with zero reallocation across Gain/Pan/Position drags"
    );

    let clip_staged = app.audio_clip_store().get(track_id, clip_id).unwrap().clone();
    let stamp_view = app.audio_clip_stamp_view(&clip_staged).expect("stamp view");
    assert!(stamp_view.live_preview, "live_preview enabled for GPU cut-hole rendering");
    assert!((stamp_view.cut_start.unwrap() - 1.0).abs() < 1e-3);
    assert!((stamp_view.cut_end.unwrap() - 2.0).abs() < 1e-3);

    // Capture live preview PCM before commit, then commit and confirm bit-accurate match.
    let live_pcm = app.audio_clip_effective_pcm(&clip_staged).unwrap();
    app.audio_clip_stamp_commit().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while (super::decoding() || !app.audio_clips.rendered.contains_key(&clip_id))
        && std::time::Instant::now() < deadline
    {
        app.sync_audio_clips();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    app.sync_audio_clips();
    let clip_committed = app.audio_clip_store().get(track_id, clip_id).unwrap().clone();
    let committed_pcm = app.audio_clip_effective_pcm(&clip_committed).unwrap();
    assert_eq!(live_pcm.frames(), committed_pcm.frames());
    let max_diff = live_pcm
        .samples
        .iter()
        .zip(committed_pcm.samples.iter())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_diff < 1e-5,
        "live SessionLiveOverlay must match committed PasteMix audio sample-for-sample, max_diff={max_diff}"
    );
}

#[test]
fn stamp_to_new_track_splits_paste_mix_and_lift_with_sample_exact_sum_and_phase_sync() {
    use crate::sequencer::{EdgeMode, SliceWarpMode};
    let (mut rig, track_a) = audio_rig();
    let app = rig.app();
    let dir = tempfile::tempdir().unwrap();
    app.set_audio_store_dir(dir.path().join("store"));
    // 4-second host clip with a 2-second loop window [1.0s..3.0s], plus a 0.5s donor slice.
    let host_wav = write_stereo_tone_wav(dir.path(), "host_4s.wav", 48_000 * 4, 0.25);
    let donor_wav = write_stereo_tone_wav(dir.path(), "donor_hit.wav", 48_000 / 2, 0.6);

    let clip_a = app.audio_clip_create(track_a, &host_wav, "Host", Some(2), None).unwrap();
    app.audio_clip_preload(&host_wav);
    app.audio_clips.wait_for_decodes();
    app.sync_audio_clips();
    let track_a_id = app.audio_clip_track_id(track_a).unwrap();

    // Configure non-zero loop window [1.0s..3.0s], start inside loop at 1.5s, clip gain & mixer params.
    app.audio_clip_edit(track_a, clip_a, |c| {
        c.looping = true;
        c.loop_start = 48_000;
        c.loop_end = 48_000 * 3;
        c.start_frame = 48_000 + 24_000;
        c.gain_db = -3.0;
        c.transpose = 2.0;
    })
    .unwrap();
    app.state.pattern.track_params[track_a].set_volume(0.65);
    app.state.pattern.track_params[track_a].set_pan(-0.35);
    app.state.pattern.track_params[track_a].solo.store(true, std::sync::atomic::Ordering::Relaxed);

    // Stage a Paste Mix inside the loop window at 1.25s with non-trivial gain, pan, pitch, reverse, fade, and trim.
    app.audio_clip_stamp_from_file(track_a, clip_a, &donor_wav, "Donor Hit", 1.25)
        .unwrap();
    app.audio_clip_stamp_apply(super::StampUpdate {
        gain_db: Some(-4.0),
        pan: Some(0.5),
        transpose: Some(5.0),
        reversed: Some(true),
        fade_ms: Some(4.0),
        length_sec: Some(0.3),
        warp_mode: Some(SliceWarpMode::Off),
        ..Default::default()
    })
    .unwrap();

    // Snapshot the exact mixed audio inside the loop window [1.0s..3.0s] while staged.
    let clip_staged = app.audio_clip_store().get(track_a_id, clip_a).unwrap().clone();
    let expected_mixed_loop = app
        .audio_clip_effective_pcm(&clip_staged)
        .expect("staged pcm")
        .samples[48_000 * 2..48_000 * 3 * 2]
        .to_vec();

    // Drive the live audio graph on track A so its real audio node records playing_clip & anchor_beat.
    app.audio_clip_launch(track_a, Some(clip_a), super::ClipLaunchOptions::now())
        .unwrap();
    app.sync_audio_clips();
    let clock = &app.state.audio_player_slots().clock;
    clock.publish(0, 4.5, 1.0 / 24_000.0, true);
    let play_serial = clock.read().play_serial;
    let slot_a = app.graph.track_node_ids[track_a].audio_player.unwrap().slot;
    let mut mix_out = [0.0f32; 64 * 2];
    unsafe {
        assert!(crate::audiograph::prepare_graph_for_render(app.graph.lg.0));
        crate::audiograph::process_next_block(app.graph.lg.0, mix_out.as_mut_ptr(), 64);
    }
    let status_a = app.audio_players.session_status(slot_a);
    assert_eq!(status_a.playing_clip, clip_a.0);

    // Split Paste Mix onto a new audio track without stopping transport.
    let res = app.audio_clip_stamp_to_new_track().expect("stamp to new track");
    assert_ne!(res.new_track, track_a);
    assert_eq!(app.tracks[res.new_track], "Donor Hit");
    assert!((app.state.pattern.track_params[res.new_track].get_volume() - 0.65).abs() < 1e-6);
    assert!((app.state.pattern.track_params[res.new_track].get_pan() - -0.35).abs() < 1e-6);
    assert!(app.state.pattern.track_params[res.new_track].solo.load(std::sync::atomic::Ordering::Relaxed));

    // New clip mirrors scene slot, loop window, start offset, clip gain, and transpose.
    let track_b_id = app.audio_clip_track_id(res.new_track).unwrap();
    let clip_b = app.audio_clip_store().get(track_b_id, res.new_clip_id).unwrap().clone();
    assert_eq!(clip_b.slot, Some(2));
    assert!(clip_b.looping);
    assert_eq!(clip_b.loop_start, 0);
    assert_eq!(clip_b.loop_end, 48_000 * 2);
    assert_eq!(clip_b.start_frame, 24_000);
    assert!((clip_b.gain_db - -3.0).abs() < 1e-6);
    assert!((clip_b.transpose - 2.0).abs() < 1e-6);

    // New track launched immediately with sync_anchor locked to Track A's active play pass.
    let launch_b = app.audio_clip_current_launch(res.new_track).expect("new track launched");
    assert_eq!(launch_b.clip, res.new_clip_id.0);
    assert_eq!(launch_b.sync_anchor, Some((play_serial, status_a.anchor_beat)));

    // Track A is restored cleanly (no edits left behind) and Track A + Track B sums sample-for-sample
    // to the exact staged Paste-Mix audio inside the loop window!
    let clip_a_after = app.audio_clip_store().get(track_a_id, clip_a).unwrap().clone();
    assert!(clip_a_after.edits.is_empty(), "Paste Mix split leaves source clip untouched");
    let pcm_a = app.audio_clip_effective_pcm(&clip_a_after).unwrap();
    let pcm_b = app.audio_clip_effective_pcm(&clip_b).unwrap();
    assert_eq!(pcm_b.frames(), 48_000 * 2);
    let a_loop = &pcm_a.samples[48_000 * 2..48_000 * 3 * 2];
    let max_sum_err = a_loop
        .iter()
        .zip(pcm_b.samples.iter())
        .zip(expected_mixed_loop.iter())
        .map(|((a, b), exp)| ((a + b) - exp).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_sum_err < 1e-5,
        "Track A + Track B must equal committed Paste Mix sample-for-sample, max_err={max_sum_err}"
    );

    // Now test Edit Selection (Lift) -> To Track: source clip keeps the silence cut,
    // new track gets only the edited lifted slice, and their sum matches the committed lift!
    app.audio_clip_lift_range(track_a, clip_a, 1.5, 1.75, EdgeMode::MicroFade).unwrap();
    app.audio_clip_stamp_apply(super::StampUpdate {
        gain_db: Some(2.0),
        transpose: Some(-3.0),
        ..Default::default()
    })
    .unwrap();
    let lift_staged = app.audio_clip_store().get(track_a_id, clip_a).unwrap().clone();
    let expected_lift_loop = app
        .audio_clip_effective_pcm(&lift_staged)
        .expect("lift staged pcm")
        .samples[48_000 * 2..48_000 * 3 * 2]
        .to_vec();

    let lift_res = app.audio_clip_stamp_to_new_track().expect("lift to new track");
    let clip_a_cut = app.audio_clip_store().get(track_a_id, clip_a).unwrap().clone();
    assert_eq!(clip_a_cut.edits.len(), 1, "Lift split leaves Silence cut on source clip");
    let track_c_id = app.audio_clip_track_id(lift_res.new_track).unwrap();
    let clip_c = app.audio_clip_store().get(track_c_id, lift_res.new_clip_id).unwrap().clone();
    let pcm_a_cut = app.audio_clip_effective_pcm(&clip_a_cut).unwrap();
    let pcm_c = app.audio_clip_effective_pcm(&clip_c).unwrap();
    let a_cut_loop = &pcm_a_cut.samples[48_000 * 2..48_000 * 3 * 2];
    let lift_sum_err = a_cut_loop
        .iter()
        .zip(pcm_c.samples.iter())
        .zip(expected_lift_loop.iter())
        .map(|((a, c), exp)| ((a + c) - exp).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        lift_sum_err < 1e-5,
        "Silenced Track A + Lifted Track C must equal committed Lift sample-for-sample, max_err={lift_sum_err}"
    );
}

#[test]
fn audio_clip_dry_resample_bakes_crazy_warp_markers_transpose_and_gain() {
    use crate::instruments::sample_core::decode_stereo;
    use crate::instruments::warp_map::WarpMarker;
    use crate::sequencer::WarpMode;

    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    // 1.0 s at 48 kHz = 2 beats at 120 BPM, amplitude 0.6.
    let wav = write_stereo_tone_wav(dir.path(), "loop.wav", 48_000, 0.6);

    let (mut rig, track) = audio_rig();
    let app = rig.app();
    app.set_audio_store_dir(store_dir);

    let clip_id = app.audio_clip_create(track, &wav, "Crazy Loop", Some(0), None).unwrap();
    // Apply crazy warp markers: stretch the first 0.25 s (12k frames) across 3 beats (1.5 s)
    // and compress the remaining 0.75 s into 1 beat (0.5 s) => 4 beats = 2.0 s = 96,000 frames!
    // Also set -6 dB gain (~0.5x amplitude) and Repitch mode.
    // Deliberately do NOT preload or select the clip first to prove on-demand decode works.
    app.audio_clip_edit(track, clip_id, |c| {
        c.warp.enabled = true;
        c.warp.mode = WarpMode::Repitch;
        c.warp.sample_bpm = Some(120.0);
        c.warp.markers = vec![
            WarpMarker { frame: 0.0, beat: 0.0 },
            WarpMarker { frame: 12_000.0, beat: 3.0 },
            WarpMarker { frame: 48_000.0, beat: 4.0 },
        ];
        c.gain_db = -6.0;
        c.looping = true;
        c.loop_start = 0;
        c.loop_end = 48_000;
    })
    .unwrap();

    let (path, title) = app
        .audio_clip_dry_resample_to_path(track, clip_id)
        .expect("dry resample session clip");
    assert_eq!(title, "Crazy Loop [dry]");
    assert!(path.is_file(), "dry resampled WAV should exist on disk: {}", path.display());
    assert_ne!(path.to_string_lossy(), wav, "should be a newly rendered WAV, not the raw source");

    let decoded = decode_stereo(&path).expect("decode resampled wav");
    let frames = decoded.samples.len() / 2;
    assert!(
        (frames as i64 - 96_000).abs() <= 64,
        "warped 4-beat dry resample should be ~96,000 frames (got {frames})"
    );
    let peak = decoded.samples.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    // 0.6 * 10^(-6/20) ~= 0.3007
    assert!(
        (peak - 0.3007).abs() < 0.03,
        "-6 dB gain should be baked into dry resample (peak={peak})"
    );

    // Also verify Beats and Complex modes with transpose produce the same 4-beat warped length.
    for mode in [WarpMode::Beats, WarpMode::Complex] {
        app.audio_clip_edit(track, clip_id, |c| {
            c.warp.mode = mode;
            c.transpose = 5.0;
        })
        .unwrap();
        let (mode_path, _) = app
            .audio_clip_dry_resample_to_path(track, clip_id)
            .expect("dry resample in Beats/Complex mode");
        let mode_decoded = decode_stereo(&mode_path).expect("decode Beats/Complex wav");
        let mode_frames = mode_decoded.samples.len() / 2;
        assert!(
            (mode_frames as i64 - 96_000).abs() <= 64,
            "{mode:?} warped 4-beat dry resample should be ~96,000 frames (got {mode_frames})"
        );
    }

    // Source clip itself stays completely untouched.
    let tid = app.audio_clip_track_id(track).unwrap();
    let stored = app.audio_clip_store().get(tid, clip_id).unwrap();
    assert_eq!(stored.warp.markers.len(), 3);
    assert_eq!(stored.name, "Crazy Loop");
}

#[test]
fn audio_region_dry_resample_bakes_warp_markers_reverse_and_gain() {
    use crate::instruments::sample_core::decode_stereo;
    use crate::instruments::warp_map::WarpMarker;
    use crate::sequencer::WarpMode;

    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("store");
    let wav = write_stereo_tone_wav(dir.path(), "region.wav", 48_000, 0.8);

    let (mut rig, track) = audio_rig();
    let app = rig.app();
    app.set_audio_store_dir(store_dir);

    let region_id = app
        .audio_regions_drop(track, 0.0, &[std::path::PathBuf::from(&wav)])
        .expect("drop audio region")[0];
    app.audio_region_update(
        region_id,
        crate::app::audio_tracks::AudioRegionPatch {
            name: Some("Warped Region".into()),
            gain_db: Some(-6.0),
            warp_enabled: Some(true),
            warp_mode: Some(WarpMode::Repitch),
            sample_bpm: Some(120.0),
            warp_markers: Some(vec![
                WarpMarker { frame: 0.0, beat: 0.0 },
                WarpMarker { frame: 12_000.0, beat: 3.0 },
                WarpMarker { frame: 48_000.0, beat: 4.0 },
            ]),
            ..Default::default()
        },
        false,
    )
    .expect("edit audio region");
    // Extend region end to 4 beats so all 4 warped beats play, then reverse it.
    app.audio_region_resize(region_id, 0.0, 4.0).expect("resize audio region");
    app.audio_region_update(
        region_id,
        crate::app::audio_tracks::AudioRegionPatch {
            reversed: Some(true),
            ..Default::default()
        },
        false,
    )
    .expect("reverse audio region");

    let (path, title) = app
        .audio_region_dry_resample_to_path(region_id)
        .expect("dry resample arrangement region");
    assert_eq!(title, "Warped Region [dry]");
    assert!(path.is_file());
    let decoded = decode_stereo(&path).expect("decode resampled region wav");
    let frames = decoded.samples.len() / 2;
    assert!(
        (frames as i64 - 96_000).abs() <= 64,
        "4-beat arrangement region dry resample should be ~96,000 frames (got {frames})"
    );
    let peak = decoded.samples.iter().map(|s| s.abs()).fold(0.0_f32, f32::max);
    // 0.8 * 10^(-6/20) ~= 0.4009
    assert!(
        (peak - 0.4009).abs() < 0.04,
        "-6 dB gain should be baked into dry resampled region (peak={peak})"
    );
}

/// docs/audio-slice-events-spec.md: a Lisp sequencer fires 0.3 second
/// slices of a clip straight onto its audio track, with no sampler. Each
/// starts on the exact sample its beat falls on and lasts exactly its
/// length, through the real scheduler, callback and track graph.
#[test]
fn a_lisp_slice_sequencer_plays_clip_slices_on_an_audio_track_to_the_sample() {
    let (mut rig, track) = audio_rig();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_stereo_tone_wav(dir.path(), "stem.wav", 48_000 * 4, 0.5);
    let app = rig.app();
    let clip = app.audio_clip_create(track, &wav, "Stem", None, None).unwrap();
    // Every beat: 0.3 s (14 400 frames) of the stem, a tenth of a second
    // further in each time, cut hard so the edges are exact.
    app.state.set_scratch_source(format!(
        r#"(def-sequencer "chops"
             :resolution :4
             :tick (seq-emit-slice :track {track} :clip {} :offset (* 4800 (gen-tick)) :len 14400 :fade 0))"#,
        clip.0
    ));
    app.audio_clip_preload(&wav);
    app.audio_clips.wait_for_decodes();
    app.sync_audio_clips();
    app.state.transport.playing.store(true, Ordering::Relaxed);
    app.state.publish_scheduler_snapshot();
    rig.render();

    const BEAT: usize = 24_000;
    const SLICE: usize = 14_400;
    let engine = rig.engine();
    let block = engine.block_size;
    let frames = (BEAT * 4).div_ceil(block) * block;
    let mut session = crate::audio::offline::OfflineAudioSession::new(engine, frames as u64).unwrap();
    let mut output = vec![0.0f32; block * 2];
    let mut left = Vec::with_capacity(frames);
    for start in (0..frames).step_by(block) {
        session.render_block(start as u64, &mut output).unwrap();
        left.extend(output.chunks_exact(2).map(|frame| frame[0]));
    }
    drop(session);
    left.truncate(BEAT * 4);

    // The sounding stretches of the output, as `start..end`.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (index, sample) in left.iter().enumerate() {
        if *sample == 0.0 {
            continue;
        }
        match runs.last_mut() {
            Some((_, end)) if *end == index => *end = index + 1,
            _ => runs.push((index, index + 1)),
        }
    }
    let expected: Vec<(usize, usize)> = (0..4).map(|beat| (beat * BEAT, beat * BEAT + SLICE)).collect();
    assert_eq!(runs, expected, "each slice starts on its beat's sample and lasts 0.3 s");
    // Each one reads 4 800 frames further into the stem, whose level rises
    // along it: the first frame of slice n is the stem's frame 4 800 n.
    let level = |frame: usize| 0.2 + 0.8 * frame as f32 / (48_000.0 * 4.0);
    for beat in 1..4 {
        let ratio = left[beat * BEAT] / left[0];
        let expected = level(4_800 * beat) / level(0);
        assert!((ratio - expected).abs() < 1e-3, "slice {beat}: {ratio} vs {expected}");
    }
    let slot = rig.app().graph.track_node_ids[track].audio_player.unwrap().slot;
    let report = rig.app().audio_players.slice_report(slot).unwrap();
    assert!(report.started() >= 4 && report.dropped() == 0, "{} started, {} dropped", report.started(), report.dropped());
}

/// docs/audio-slice-events-spec.md §5: `eseq.chop` in a sequencer. A clip
/// cut in four with `chop-split` plays one chop a beat, each a sixteenth
/// long (`:dur`), and the bank wraps.
#[test]
fn a_sequencer_walks_a_bank_of_chops_with_the_chop_helpers() {
    let (mut rig, track) = audio_rig();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_stereo_tone_wav(dir.path(), "stem.wav", 48_000 * 4, 0.5);
    let app = rig.app();
    let clip = app.audio_clip_create(track, &wav, "Stem", None, None).unwrap();
    app.state.set_scratch_source(format!(
        r#"(import eseq.chop)
           (def-sequencer "chops"
             :resolution :4
             :requires (eseq.chop)
             :tick (let ((pads (eseq.chop/chop-split (eseq.chop/chop {track} {} 0 192000) 4)))
                     (eseq.chop/chop-hit (eseq.chop/chop-nth pads (gen-tick)) :dur 0.25 :fade 0)))"#,
        clip.0
    ));
    app.audio_clip_preload(&wav);
    app.audio_clips.wait_for_decodes();
    app.sync_audio_clips();
    app.state.transport.playing.store(true, Ordering::Relaxed);
    app.state.publish_scheduler_snapshot();
    rig.render();

    const BEAT: usize = 24_000;
    let engine = rig.engine();
    let block = engine.block_size;
    let frames = (BEAT * 5).div_ceil(block) * block;
    let mut session = crate::audio::offline::OfflineAudioSession::new(engine, frames as u64).unwrap();
    let mut output = vec![0.0f32; block * 2];
    let mut left = Vec::with_capacity(frames);
    for start in (0..frames).step_by(block) {
        session.render_block(start as u64, &mut output).unwrap();
        left.extend(output.chunks_exact(2).map(|frame| frame[0]));
    }
    drop(session);
    // A sixteenth (6 000 frames) on every beat, and nothing between.
    for beat in 0..5 {
        let hit = &left[beat * BEAT..beat * BEAT + 6_000];
        assert!(hit.iter().all(|sample| *sample != 0.0), "beat {beat} sounds for a sixteenth");
        assert!(left[beat * BEAT + 6_000..(beat + 1) * BEAT].iter().all(|sample| *sample == 0.0), "beat {beat} then rests");
    }
    // Chop n starts a second (48 000 frames) further into the rising stem,
    // and the fifth beat wraps to the first chop.
    let level = |frame: usize| 0.2 + 0.8 * frame as f32 / (48_000.0 * 4.0);
    for beat in 1..4 {
        let ratio = left[beat * BEAT] / left[0];
        assert!((ratio - level(48_000 * beat) / level(0)).abs() < 1e-3, "chop {beat}: {ratio}");
    }
    assert!((left[4 * BEAT] / left[0] - 1.0).abs() < 1e-3, "the bank wraps");
}

/// docs/combo-values-spec.md end to end: a sequencer plays two chops into a
/// combo, what's playing is saved as a value, and a second sequencer that
/// only names the combo plays the saved value back: the same audio.
#[test]
fn a_saved_combo_plays_back_what_was_playing_when_it_was_saved() {
    let (mut rig, track) = audio_rig();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_stereo_tone_wav(dir.path(), "stem.wav", 48_000 * 4, 0.5);
    let app = rig.app();
    let clip = app.audio_clip_create(track, &wav, "Stem", None, None).unwrap();
    app.voice_pool_ensure_recorded(2, None, None).unwrap();
    let combo = app.combo_ensure_recorded("A", None).unwrap();
    app.audio_clip_preload(&wav);
    app.audio_clips.wait_for_decodes();
    app.sync_audio_clips();
    app.state.transport.playing.store(true, Ordering::Relaxed);

    const BEAT: usize = 24_000;
    // Two beats of whatever the scratch sequencer plays.
    let play = |rig: &mut Rig, source: String| -> Vec<f32> {
        let app = rig.app();
        app.state.set_scratch_source(source);
        app.sync_voice_pool(0);
        app.state.publish_scheduler_snapshot();
        rig.render();
        let engine = rig.engine();
        let block = engine.block_size;
        let frames = (BEAT * 2).div_ceil(block) * block;
        let mut session = crate::audio::offline::OfflineAudioSession::new(engine, frames as u64).unwrap();
        let mut output = vec![0.0f32; block * 2];
        let mut left = Vec::with_capacity(frames);
        for start in (0..frames).step_by(block) {
            session.render_block(start as u64, &mut output).unwrap();
            left.extend(output.chunks_exact(2).map(|frame| frame[0]));
        }
        left.truncate(BEAT * 2);
        left
    };

    // The first second of the stem as the drums, half a second from its
    // third second as the vocals, quieter and an octave down.
    let first = play(
        &mut rig,
        format!(
            r#"(import eseq.chop)
               (def-sequencer "live"
                 :resolution :4
                 :requires (eseq.chop)
                 :tick (do
                         (eseq.chop/chop-hit (eseq.chop/chop {track} {clip} 0 48000) :combo "A" :voice :drums :dur 0.25 :fade 0)
                         (eseq.chop/chop-hit (eseq.chop/chop {track} {clip} 96000 24000) :combo "A" :voice :vocals
                                             :dur 0.25 :fade 0 :gain 0.5 :pitch -12)))"#,
            clip = clip.0
        ),
    );
    assert!(first[..6_000].iter().all(|sample| *sample != 0.0), "the combo sounds");
    // The same sequencer again: what a replay is compared with. (In a
    // second render of one test the first hit joins a block late, saved
    // combo or not, so the first render is only compared from beat 2.)
    let live = rig.app().state.scratch_source();
    let rerun = play(&mut rig, live);

    let app = rig.app();
    let saved = app.combo_save_recorded(combo, Some("groove")).unwrap();
    {
        use crate::combo_values::ValueRef;
        let values = &app.instances.voice_pool.values;
        let (_, value) = values.combo(&ValueRef::parse("groove").unwrap()).unwrap();
        let chop = |voice: &str| values.chop_by_hash(&value.chop(voice).unwrap().chop).unwrap().chop.clone();
        assert_eq!((chop("drums").start, chop("drums").len, chop("drums").rate), (0.0, 48_000.0, 1.0));
        assert_eq!((chop("vocals").start, chop("vocals").len, chop("vocals").gain), (96_000.0, 24_000.0, 0.5));
        assert!((chop("vocals").rate - 0.5).abs() < 1e-6, "an octave down, as it played");
        assert_eq!(chop("drums").source, wav);
    }

    // A sequencer that knows only the combo: it plays what the combo
    // refers to.
    let again = play(
        &mut rig,
        r#"(import eseq.chop)
           (def-sequencer "recalled"
             :resolution :4
             :requires (eseq.chop)
             :tick (eseq.chop/combo-hit (combo-saved "A") :combo "A" :dur 0.25 :fade 0))"#
            .to_string(),
    );
    let differing = |a: &[f32], b: &[f32]| a.iter().zip(b).filter(|(a, b)| (**a - **b).abs() > 1e-5).count();
    assert_eq!(differing(&rerun, &again), 0, "the saved combo plays the same audio");
    assert_eq!(differing(&first[BEAT..], &again[BEAT..]), 0, "and the same as when it was saved");
    assert!(again[BEAT..BEAT + 6_000].iter().all(|sample| *sample != 0.0));
    assert_eq!(rig.app().live_combo_value(combo).as_deref(), Some("groove"));
    assert!(saved.changed);
}

/// Swapping stems in and out does not grow memory: a clip's decoded source
/// is freed when its last clip is deleted, by the cache, by the track's
/// player and by a pool voice that played it (docs/voice-pool-spec.md).
/// Before, a deleted clip's source stayed decoded until the next project
/// load, so each of these rounds would have added a stem.
#[test]
fn swapping_stems_in_and_out_keeps_decoded_audio_flat() {
    let (mut rig, track) = audio_rig();
    let dir = tempfile::tempdir().unwrap();
    let app = rig.app();
    app.voice_pool_ensure_recorded(2, None, None).unwrap();
    let combo = app.combo_ensure_recorded("verse", None).unwrap();
    app.state.transport.playing.store(true, Ordering::Relaxed);
    app.state.publish_scheduler_snapshot();
    const FRAMES: usize = 48_000;
    let stem_bytes = FRAMES * 2 * std::mem::size_of::<f32>();
    let mut dropped = Vec::new();
    let mut peak = (0usize, 0usize);
    for round in 0..8 {
        let wav = write_stereo_tone_wav(dir.path(), &format!("stem-{round}.wav"), FRAMES, 0.25);
        let app = rig.app();
        let clip = app.audio_clip_create(track, &wav, "Stem", None, None).unwrap();
        app.audio_clip_launch(track, Some(clip), super::ClipLaunchOptions::default()).unwrap();
        app.audio_clips.wait_for_decodes();
        app.sync_audio_clips();
        let slot = app.graph.track_node_ids[track].audio_player.unwrap().slot;
        assert_eq!(app.audio_players.published_session(slot).unwrap().sources.len(), 1, "round {round}: playing");
        // A chop of it claims a pool voice, held like a looping card's.
        let slots = app.state.audio_player_slots();
        slots.pool.hold(combo, "stem", 0, |track| slots.slice_activity(track)).unwrap();
        let resident = app.audio_clip_resident_audio();
        peak = (peak.0.max(resident.0), peak.1.max(resident.1));
        dropped.push(std::sync::Arc::downgrade(app.audio_clips.pcm.get(&wav).unwrap()));

        // The stem is swapped out: its voice goes back to the pool and its
        // clip is deleted.
        slots.pool.release(combo, None);
        app.audio_clip_delete(track, clip).unwrap();
        app.sync_audio_clips();
        assert_eq!(app.audio_clip_resident_audio(), (0, 0), "round {round}: nothing decoded is kept");
        // The player's old snapshot goes once the audio thread is past it.
        rig.render();
        let engine = rig.engine();
        let block = engine.block_size;
        // Each offline session counts rendered samples from zero: render
        // further than the last round did, past the retire stamp.
        let blocks = round + 2;
        let mut session = crate::audio::offline::OfflineAudioSession::new(engine, (block * blocks) as u64).unwrap();
        let mut output = vec![0.0f32; block * 2];
        for index in 0..blocks {
            session.render_block((index * block) as u64, &mut output).unwrap();
        }
        drop(session);
        rig.app().sync_audio_clips();
        assert!(dropped[round].upgrade().is_none(), "round {round}: the stem's audio is freed");
    }
    assert_eq!(peak, (1, stem_bytes), "never more than the one stem in play");
}

#[test]
fn app_publishes_follow_chain_and_remaps_explicit_follow_on_track_copy() {
    use crate::app::audio_clips::ClipLaunchOptions;
    use crate::sequencer::ClipFollowAction;

    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_stereo_tone_wav(dir.path(), "seg.wav", 48_000, 0.25);
    let app = rig.app();
    let track = app.add_audio_track().unwrap();
    let a = app.audio_clip_create(track, &wav, "Seg 0", Some(0), None).unwrap();
    let b = app.audio_clip_create(track, &wav, "Seg 1", Some(1), None).unwrap();
    app.audio_clip_edit(track, a, |c| {
        c.looping = false;
        c.follow = ClipFollowAction::Clip(b);
    })
    .unwrap();
    app.audio_clip_edit(track, b, |c| {
        c.looping = false;
        c.follow = ClipFollowAction::Clip(a);
    })
    .unwrap();
    app.audio_clip_launch(track, Some(a), ClipLaunchOptions::now()).unwrap();
    app.wait_for_audio_clip_decodes();
    app.sync_audio_clips();

    let slot = app.graph.track_node_ids[track].audio_player.unwrap().slot;
    let published = app.audio_players.published_session(slot).expect("published session");
    let launch = published.launch.expect("launch");
    assert_eq!(launch.clip, a.0);
    assert!(!launch.looping);
    assert_eq!(launch.follow_clip, b.0);
    assert_eq!(published.follow_clips.len(), 2);
    let follow_a = published.follow_clips.iter().find(|c| c.clip == a.0).unwrap();
    let follow_b = published.follow_clips.iter().find(|c| c.clip == b.0).unwrap();
    assert_eq!(follow_a.follow_clip, b.0);
    assert_eq!(follow_b.follow_clip, a.0);

    // Duplicating the track remaps explicit Clip(id) follow targets to the new track's ids.
    let copy_track = app.add_audio_track().unwrap();
    app.audio_clips_copy_track(track, copy_track).unwrap();
    let copy_id = app.audio_clip_track_id(copy_track).unwrap();
    let copied = app.audio_clip_store().clips(copy_id);
    assert_eq!(copied.len(), 2);
    assert_eq!(copied[0].follow, ClipFollowAction::Clip(copied[1].id));
    assert_eq!(copied[1].follow, ClipFollowAction::Clip(copied[0].id));
}
