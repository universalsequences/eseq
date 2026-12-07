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

/// A recording pass counts the performer's launches: a launch and a stop
/// count; a playing clip's edit relaunch, a delete's stop and a launch that
/// fails do not.
#[test]
fn only_the_performers_launches_count() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let clip = app.audio_clip_create(track, &plate(), "Plate", None, None).unwrap();
    let count = |app: &crate::app::App| app.audio_clip_launch_requests();
    app.audio_clip_launch(track, Some(clip), super::ClipLaunchOptions::now()).unwrap();
    assert_eq!(count(app), 1);
    app.audio_clip_edit(track, clip, |c| c.gain_db = -6.0).unwrap();
    app.audio_clip_refresh_playing(track, clip).unwrap();
    assert_eq!(count(app), 1, "an edit's relaunch is no launch");
    assert!(app.audio_clip_launch(track, Some(crate::sequencer::AudioClipId(999)), Default::default()).is_err());
    assert_eq!(count(app), 1, "a failed launch is none");
    app.audio_clip_delete(track, clip).unwrap();
    assert_eq!(count(app), 1, "a delete's stop is none");
    app.audio_clip_launch(track, None, super::ClipLaunchOptions::now()).unwrap();
    assert_eq!(count(app), 2, "the performer's stop counts");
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
    app.audio_clip_stamp_update_ext(None, None, None, None, None, None, Some(0.5), None, None).unwrap();
    let trimmed_end = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert!((trimmed_end.start - 0.4).abs() < 1e-3);
    assert!((trimmed_end.end - 0.5).abs() < 1e-3);
    assert!((trimmed_end.trim_end - 0.5).abs() < 1e-2);

    // Trim the left edge in (0.4 -> 0.45 s) -> end stays pinned at 0.5, trim_start = 0.25!
    app.audio_clip_stamp_update_ext(None, None, None, None, None, Some(0.45), None, None, None).unwrap();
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
    app.audio_clip_stamp_update_ext(None, None, None, None, None, None, None, Some(1.5), None).unwrap();
    let slipped = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert!((slipped.start - 0.4).abs() < 1e-3);
    assert!((slipped.end - 1.0).abs() < 1e-3);
    assert!((slipped.in_sec - 1.5).abs() < 1e-2);
    assert!((slipped.length_sec - 0.6).abs() < 1e-2);

    // Tweaking `Len` to 0.25 s keeps `in_sec` (1.5 s) and `start` (0.4 s) fixed.
    app.audio_clip_stamp_update_ext(None, None, None, None, None, None, None, None, Some(0.25)).unwrap();
    let resized = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert!((resized.start - 0.4).abs() < 1e-3);
    assert!((resized.end - 0.65).abs() < 1e-2);
    assert!((resized.in_sec - 1.5).abs() < 1e-2);
    assert!((resized.length_sec - 0.25).abs() < 1e-2);

    // Edit gain/pitch/reverse/fade on the live wet stamp, then Copy (Cmd+C)
    // BEFORE committing -> commit -> Paste Mix at 0.1 s carries the exact copy!
    app.audio_clip_stamp_update(None, Some(-3.0), Some(-5.0), Some(true), Some(8.0)).unwrap();
    let before_copy = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    let (copied_dur, copied_label) = app.audio_clip_stamp_copy().unwrap();
    assert_eq!(copied_label, "Long Track");
    assert!((copied_dur - before_copy.length_sec).abs() < 1e-4);
    app.audio_clip_stamp_commit().unwrap();

    app.audio_clip_stamp_begin(track, clip_id, 0.1, None, false).unwrap();
    let pasted = app.audio_clip_stamp_view(app.audio_clip_store().get(track_id, clip_id).unwrap()).unwrap();
    assert_eq!(pasted.label, "Long Track");
    assert!((pasted.start - 0.1).abs() < 1e-3);
    assert!((pasted.gain_db - -3.0).abs() < 1e-3);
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


