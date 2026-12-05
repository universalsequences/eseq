use std::sync::atomic::Ordering;

use super::*;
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
fn audio_clips_survive_save_and_load_with_their_scene_row() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let id = app.audio_clip_track_id(track).expect("audio track id");
    let scene = app.state.with_project_scenes(|scenes| scenes.scenes[0].id);
    let placed = app.audio_clips.store.create(id, |clip| AudioClip {
        name: "Stem".into(),
        scene: Some(scene),
        loop_end: 48_000,
        ..AudioClip::new(clip, "samples/abcdef0123456789.wav")
    });
    let loose = app.audio_clips.store.create(id, |clip| AudioClip::new(clip, "/tmp/x.wav"));
    let project = app.capture_project("clips").unwrap();
    assert_eq!(project.audio_clips.len(), 2);
    assert_eq!(project.audio_clips[0].scene, Some(0));

    rig.reload("clips", project);
    let app = rig.app();
    let id = app.audio_clip_track_id(track).expect("audio track id survives");
    let scene = app.state.with_project_scenes(|scenes| scenes.scenes[0].id);
    let store = app.audio_clip_store();
    assert_eq!(store.get(id, placed).map(|c| (c.scene, c.loop_end, c.name.as_str())), Some((Some(scene), 48_000, "Stem")));
    assert_eq!(store.get(id, loose).map(|c| c.scene), Some(None));
}

#[test]
fn only_audio_tracks_have_clip_ids() {
    let (mut rig, track) = audio_rig();
    let app = rig.app();
    let other = app.graph_controller().add_empty_track().unwrap();
    assert!(app.audio_clip_track_id(track).is_some());
    assert!(app.audio_clip_track_id(other).is_none());
}
