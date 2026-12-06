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
