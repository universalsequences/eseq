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

