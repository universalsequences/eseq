use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::*;
use crate::app::test_rig::Rig;

/// A mono 16-bit WAV of `frames` frames at `rate`, each sample unique so
/// two files never hash alike.
fn write_wav(dir: &Path, name: &str, frames: usize, rate: u32) -> PathBuf {
    let path = dir.join(name);
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for n in 0..frames {
        writer.write_sample(((n % 1000) as i16 - 500) * 20).unwrap();
    }
    writer.finalize().unwrap();
    path
}

struct Fixture {
    rig: Rig,
    dir: tempfile::TempDir,
    track: usize,
}

fn fixture() -> Fixture {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let app = rig.app();
    app.set_audio_store_dir(dir.path().join("store"));
    app.state.transport.bpm.store(120, Ordering::Relaxed);
    let track = app.add_audio_track().unwrap();
    Fixture { rig, dir, track }
}

fn lane(app: &App, track: usize) -> Vec<AudioRegion> {
    app.state
        .with_committed_arrangement(|arr| arr.map(|arr| arr.audio_lane(track).to_vec()))
        .unwrap_or_default()
}

fn player_slot(app: &App, track: usize) -> usize {
    app.graph.track_node_ids[track].audio_player.expect("audio track has a player").slot
}

#[test]
fn an_audio_track_has_a_player_and_an_empty_clip_lane() {
    let mut f = fixture();
    let app = f.rig.app();
    assert!(app.is_audio_track(f.track));
    assert_eq!(app.graph.track_instrument_types[f.track], InstrumentType::Audio);
    player_slot(app, f.track);
    let clips = app
        .require_arrangement()
        .map(|arr| arr.track_lanes[f.track].len())
        .unwrap();
    assert_eq!(clips, 0);
}

#[test]
fn dropping_samples_lays_regions_end_to_end_in_one_undo_step() {
    let mut f = fixture();
    let one_second = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let half_second = write_wav(f.dir.path(), "b.wav", 22_050, 44_100);
    let app = f.rig.app();
    let ids = app.audio_regions_drop(f.track, 4.0, &[one_second, half_second]).unwrap();
    assert_eq!(ids.len(), 2);

    // 120 bpm: one second is two beats, half a second one beat.
    let regions = lane(app, f.track);
    let spans: Vec<_> = regions.iter().map(|r| (r.id, r.start_beat, r.end_beat, r.source_offset)).collect();
    assert_eq!(spans, vec![(ids[0], 4.0, 6.0, 0), (ids[1], 6.0, 7.0, 0)]);

    // Both files were copied into the store under their content hash.
    let stored: Vec<_> = std::fs::read_dir(f.dir.path().join("store"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(stored.len(), 2, "{stored:?}");
    assert!(stored.iter().all(|name| name.len() == 64 + 4 && name.ends_with(".wav")));

    crate::app::edit::undo(app);
    assert!(lane(app, f.track).is_empty(), "one undo removes the whole drop");
    crate::app::edit::redo(app);
    assert_eq!(lane(app, f.track).len(), 2);
}

#[test]
fn dropping_on_a_non_audio_track_is_refused() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 4_800, 48_000);
    let app = f.rig.app();
    let midi = app.graph_controller().add_empty_track().unwrap();
    let error = app.audio_regions_drop(midi, 0.0, &[wav]).unwrap_err();
    assert!(error.contains("not an audio track"), "{error}");
}

#[test]
fn sync_publishes_the_regions_and_follows_edits() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    let slot = player_slot(app, f.track);
    app.sync_audio_track_playback();
    assert!(app.audio_players.published(slot).is_some_and(|p| p.regions.is_empty()));

    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    app.sync_audio_track_playback();
    let published = app.audio_players.published(slot).unwrap();
    assert_eq!(published.regions.len(), 1);
    assert_eq!((published.regions[0].start_beat, published.regions[0].end_beat), (0.0, 2.0));
    assert_eq!(published.regions[0].pcm.frames(), 48_000);

    app.audio_region_update(id, AudioRegionPatch { muted: Some(true), ..Default::default() }, false).unwrap();
    app.sync_audio_track_playback();
    assert!(app.audio_players.published(slot).unwrap().regions.is_empty(), "muted regions are silent");
}

#[test]
fn moving_resizing_splitting_and_deleting_regions() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];

    app.audio_region_place(id, 8.0, None, Place::Move).unwrap();
    assert_eq!(lane(app, f.track)[0].start_beat, 8.0);

    // Trim the left edge by one beat: the audio under the rest stays put.
    app.audio_region_resize(id, 9.0, 16.0).unwrap();
    let region = lane(app, f.track)[0].clone();
    assert_eq!((region.start_beat, region.end_beat, region.source_offset), (9.0, 16.0, 24_000));

    let tail = app.audio_region_split(id, 12.0).unwrap();
    let regions = lane(app, f.track);
    assert_eq!(regions.len(), 2);
    assert_eq!((regions[1].id, regions[1].start_beat, regions[1].source_offset), (tail, 12.0, 96_000));

    let copy = app.audio_region_duplicate(tail).unwrap();
    let regions = lane(app, f.track);
    assert_eq!(regions.len(), 3);
    assert_eq!((regions[2].id, regions[2].start_beat), (copy, 16.0));

    app.audio_regions_delete(&[id, copy]).unwrap();
    let ids: Vec<_> = lane(app, f.track).iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![tail]);
}

#[test]
fn a_moved_region_truncates_what_it_lands_on() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    let ids = app.audio_regions_drop(f.track, 0.0, &[wav.clone(), wav]).unwrap();
    // Two 8-beat regions at [0, 8) and [8, 16); move the second to beat 4.
    app.audio_region_place(ids[1], 4.0, None, Place::Move).unwrap();
    let spans: Vec<_> = lane(app, f.track).iter().map(|r| (r.id, r.start_beat, r.end_beat)).collect();
    assert_eq!(spans, vec![(ids[0], 0.0, 4.0), (ids[1], 4.0, 12.0)]);
}

#[test]
fn audio_tracks_and_regions_survive_save_and_load() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 2.0, &[wav]).unwrap()[0];
    app.audio_region_update(
        id,
        AudioRegionPatch { gain_db: Some(-6.0), fade_in_seconds: Some(0.01), ..Default::default() },
        false,
    )
    .unwrap();
    let saved = app.capture_project("audio-roundtrip").unwrap();
    assert!(matches!(saved.tracks[f.track].kind, crate::project::ProjectTrackKind::Audio));
    let before = lane(app, f.track);

    f.rig.reload("audio-roundtrip", saved);
    let app = f.rig.app();
    assert!(app.is_audio_track(f.track));
    assert_eq!(lane(app, f.track), before);
    let slot = player_slot(app, f.track);
    let published = app.audio_players.published(slot).expect("load publishes");
    assert_eq!(published.regions.len(), 1, "the source decoded from the store");
    assert!((published.regions[0].gain - 0.501).abs() < 1e-3);
}

#[test]
fn deleting_an_audio_track_drops_its_lane_and_undo_brings_both_back() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    app.graph_controller().add_empty_track().unwrap();
    app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap();
    let before = lane(app, f.track);

    app.delete_track_recorded(f.track).unwrap();
    assert!(!app.is_audio_track(f.track));
    assert!(app
        .state
        .with_committed_arrangement(|arr| arr.unwrap().audio_lanes.iter().all(Vec::is_empty)));

    crate::app::edit::undo(app);
    assert!(app.is_audio_track(f.track), "undo restores an audio track, not an empty one");
    assert_eq!(lane(app, f.track), before);
    app.sync_audio_track_playback();
    let slot = player_slot(app, f.track);
    assert_eq!(app.audio_players.published(slot).unwrap().regions.len(), 1);
}

#[test]
fn the_clip_window_slips_the_audio_under_a_fixed_start() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 4.0, &[wav]).unwrap()[0];
    // Play 1.5 s from 0.5 s in: the region stays at beat 4 and lasts 3 beats.
    app.audio_region_set_window(id, 0.5, 1.5, false).unwrap();
    let region = lane(app, f.track)[0].clone();
    assert_eq!((region.start_beat, region.end_beat, region.source_offset), (4.0, 7.0, 24_000));
    let error = app.audio_region_set_window(id, 5.0, 1.0, false).unwrap_err();
    assert!(error.contains("past the end"), "{error}");
}

#[test]
fn a_live_gain_drag_is_one_undo_step() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 4_800, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    for gain in [-1.0, -2.0, -3.0] {
        app.audio_region_update(id, AudioRegionPatch { gain_db: Some(gain), ..Default::default() }, true).unwrap();
    }
    assert_eq!(lane(app, f.track)[0].gain_db, -3.0);
    crate::app::edit::undo(app);
    assert_eq!(lane(app, f.track)[0].gain_db, 0.0, "the whole drag undoes at once");
    assert_eq!(lane(app, f.track).len(), 1, "and the drop before it stays");
}

#[test]
fn pasting_regions_keeps_their_spacing_in_one_undo_step() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    let other = app.add_audio_track().unwrap();
    let ids = app.audio_regions_drop(f.track, 0.0, &[wav.clone()]).unwrap();
    let second = app.audio_regions_drop(f.track, 8.0, &[wav]).unwrap();
    let both = [ids[0], second[0]];
    let pasted = app.audio_regions_paste(&both, 16.0, Some(other)).unwrap();
    let starts: Vec<_> = lane(app, other).iter().map(|r| (r.id, r.start_beat)).collect();
    assert_eq!(starts, vec![(pasted[0], 16.0), (pasted[1], 24.0)]);
    crate::app::edit::undo(app);
    assert!(lane(app, other).is_empty());
}

#[test]
fn region_delete_cuts_a_hole_and_duplicate_ripples_the_audio_lane() {
    use crate::app::song_region::SongRegionSelection;
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap();
    // One 8-beat region; delete beats 2-4 out of it.
    app.set_song_region(SongRegionSelection::new(f.track, f.track, 2.0, 4.0));
    app.song_region_delete().unwrap();
    let spans: Vec<_> = lane(app, f.track).iter().map(|r| (r.start_beat, r.end_beat, r.source_offset)).collect();
    assert_eq!(spans, vec![(0.0, 2.0, 0), (4.0, 8.0, 96_000)]);

    // Duplicate beats 4-6 in place: the slice repeats at 6 and what followed
    // slides right by two beats, still playing the same audio.
    app.set_song_region(SongRegionSelection::new(f.track, f.track, 4.0, 6.0));
    app.song_region_duplicate().unwrap();
    let spans: Vec<_> = lane(app, f.track).iter().map(|r| (r.start_beat, r.end_beat, r.source_offset)).collect();
    assert_eq!(
        spans,
        vec![(0.0, 2.0, 0), (4.0, 6.0, 96_000), (6.0, 8.0, 96_000), (8.0, 10.0, 144_000)]
    );
}

/// An arrangement holding only audio is still an arrangement: Play plays it
/// instead of latching the session scene over every lane (which dims them).
#[test]
fn play_with_only_audio_ahead_does_not_latch_the_scene() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    app.graph_controller().add_empty_track().unwrap();
    app.audio_regions_drop(f.track, 4.0, &[wav]).unwrap();
    app.set_arrangement_cursor(2.0, 0);
    app.song_transport_play(false).unwrap();
    assert_eq!(app.state.song_manual_latch_mask(), 0, "no lane is latched over the arrangement");
    app.song_transport_stop().unwrap();
}

#[test]
fn a_looping_region_keeps_its_window_while_it_grows() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    app.audio_region_set_window(id, 1.0, 1.0, false).unwrap();
    app.audio_region_set_loop(id, true).unwrap();
    let region = lane(app, f.track)[0].clone();
    assert_eq!((region.loop_start, region.loop_end), (48_000, 96_000));
    // Growing it past the window repeats the loop instead of running on.
    app.audio_region_resize(id, 0.0, 16.0).unwrap();
    // The clip window now edits the loop and leaves the length alone.
    app.audio_region_set_window(id, 0.5, 0.5, false).unwrap();
    let region = lane(app, f.track)[0].clone();
    assert_eq!((region.loop_start, region.loop_end, region.end_beat), (24_000, 48_000, 16.0));
    app.sync_audio_track_playback();
    let slot = player_slot(app, f.track);
    let published = app.audio_players.published(slot).unwrap();
    assert_eq!(published.regions[0].loop_window, Some((24_000.0, 48_000.0)));
}

#[test]
fn pitch_speeds_playback_and_shortens_a_set_window() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    app.audio_region_update(id, AudioRegionPatch { transpose: Some(12.0), ..Default::default() }, false).unwrap();
    // An octave up plays a one-second window in half a second: one beat.
    app.audio_region_set_window(id, 0.0, 1.0, false).unwrap();
    assert_eq!(lane(app, f.track)[0].end_beat, 1.0);
    app.sync_audio_track_playback();
    let slot = player_slot(app, f.track);
    assert!((app.audio_players.published(slot).unwrap().regions[0].step - 2.0).abs() < 1e-9);
}

/// The clip editor's range copies any stretch of the source, including audio
/// the region does not play: here the region plays 0.5-1.0 s and the copy
/// takes 2.0-3.0 s, pasting as a 2-beat region (120 bpm) from 2.0 s in.
#[test]
fn a_source_range_outside_the_window_copies_and_pastes() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    app.audio_region_set_window(id, 0.5, 0.5, false).unwrap();
    let clipboard = app.audio_source_range_copy(id, 2.0, 3.0).unwrap();
    assert_eq!(clipboard.len_beats, 2.0);
    app.song_region_paste(&clipboard, 4.0).unwrap();
    let spans: Vec<_> =
        lane(app, f.track).iter().map(|r| (r.start_beat, r.end_beat, r.source_offset)).collect();
    assert_eq!(spans, vec![(0.0, 1.0, 24_000), (4.0, 6.0, 96_000)]);
    assert!(app.audio_source_range_copy(id, 3.0, 3.0).is_err());
}

/// A scene launch overrides the session tracks but never an audio track: its
/// only content is the timeline, so its lane stays unlatched (undimmed). A
/// project of only audio tracks latches nothing, so Back to Arrangement
/// stays off.
#[test]
fn a_scene_launch_never_latches_an_audio_track() {
    use crate::quantized_launch::PatternLaunchTarget;
    let mut f = fixture();
    let app = f.rig.app();
    app.sync_audio_track_playback();
    app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
    assert_eq!(app.state.song_manual_latch_mask(), 0, "only an audio track: nothing latched");
    assert!(!app.state.song_scene_latch(), "and no scene latch");

    let session = app.graph_controller().add_empty_track().unwrap();
    app.sync_audio_track_playback();
    app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
    let mask = app.state.song_manual_latch_mask();
    assert_eq!(mask >> f.track & 1, 0, "the audio track stays on the timeline");
    assert_eq!(mask >> session & 1, 1, "the session track latches");
    assert!(app.state.song_scene_latch());
}

/// An audio track has ONE mixer state, not one per scene: a volume set while
/// stopped survives Play and Stop, even when the arrangement plays a scene
/// whose cell on the track remembers another volume.
#[test]
fn an_audio_track_volume_set_while_stopped_survives_play_and_stop() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    app.set_arrangement_view_visible(true);
    app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap();
    app.sync_audio_track_playback();
    // Scene 0 gets a cell on the audio track remembering volume 0.9.
    app.state.pattern.track_params[f.track].set_volume(0.9);
    assert!(app.state.save_current_pattern_snapshot(
        app.tracks.len(),
        &app.graph.track_buffer_ids,
        &app.graph.track_sample_rates,
        &app.tracks,
        &app.graph.track_instrument_types,
    ));
    app.arr_scene_event_insert(0.0, 0).unwrap();

    for view in [true, false] {
        app.set_arrangement_view_visible(view);
        crate::app::try_apply_command(app, crate::app::AppCommand::SetTrackVolume { track: f.track, value: 0.3 })
            .unwrap();
        app.song_transport_play(false).unwrap();
        app.sync_track_sound_bindings();
        assert_eq!(
            app.state.pattern.track_params[f.track].get_volume(),
            0.3,
            "Play keeps it (arrangement view {view})"
        );
        app.song_transport_stop().unwrap();
        app.sync_track_sound_bindings();
        assert_eq!(
            app.state.pattern.track_params[f.track].get_volume(),
            0.3,
            "Stop keeps it (arrangement view {view})"
        );
    }
}

/// After a scene launch (which latches session tracks), a volume set while
/// stopped on an audio track still survives Play: the audio track never
/// latched, so nothing re-launches a scene cell's mixer over it.
#[test]
fn an_audio_track_volume_survives_play_after_a_scene_launch() {
    use crate::quantized_launch::PatternLaunchTarget;
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    app.set_arrangement_view_visible(true);
    app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap();
    app.sync_audio_track_playback();
    app.state.pattern.track_params[f.track].set_volume(0.9);
    assert!(app.state.save_current_pattern_snapshot(
        app.tracks.len(),
        &app.graph.track_buffer_ids,
        &app.graph.track_sample_rates,
        &app.tracks,
        &app.graph.track_instrument_types,
    ));
    app.arr_scene_event_insert(0.0, 0).unwrap();
    app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
    app.sync_track_sound_bindings();
    crate::app::try_apply_command(app, crate::app::AppCommand::SetTrackVolume { track: f.track, value: 0.3 })
        .unwrap();
    app.song_transport_play(false).unwrap();
    app.sync_track_sound_bindings();
    assert_eq!(app.state.pattern.track_params[f.track].get_volume(), 0.3, "Play keeps it");
    app.song_transport_stop().unwrap();
    app.sync_track_sound_bindings();
    assert_eq!(app.state.pattern.track_params[f.track].get_volume(), 0.3, "Stop keeps it");
}

/// eseq-a921: an effect parameter locked on one region is published with
/// the region (its graph target and the track value it reverts to), the
/// other region locks nothing, undo removes the lock, and a copy carries it.
#[test]
fn a_region_lock_is_published_with_its_region_and_undoes() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    let slot = app.add_builtin_effect_sync(f.track, "Reverb").unwrap();
    let ids = app.audio_regions_drop(f.track, 0.0, &[wav.clone(), wav]).unwrap();
    let base = app.state.pattern.effect_chains[f.track][slot].defaults.get(0);
    let locked = if base > 0.5 { 0.1 } else { 0.9 };
    app.audio_region_set_effect_locks(f.track, &ids[..1], slot, &[(0, Some(locked))], false).unwrap();
    assert_eq!(app.audio_region_effect_locks(f.track, slot, 0), vec![(ids[0], locked)]);
    app.sync_audio_track_playback();
    let player = player_slot(app, f.track);
    let playback = app.audio_players.published(player).expect("published");
    assert_eq!(playback.lock_params.len(), 1);
    assert_eq!(playback.lock_params[0].base, base, "reverts to the track value");
    assert_eq!(playback.regions[0].locks, vec![(0, locked)]);
    assert!(playback.regions[1].locks.is_empty());

    // A track-value edit republishes the value the lock reverts to.
    app.state.pattern.effect_chains[f.track][slot].defaults.set(0, 0.42);
    app.sync_audio_track_playback();
    let playback = app.audio_players.published(player).unwrap();
    assert_eq!(playback.lock_params[0].base, 0.42);

    // Undo clears it; the parameter stays in the snapshot so it reverts.
    crate::app::edit::undo(app);
    assert!(app.audio_region_effect_locks(f.track, slot, 0).is_empty());
    app.sync_audio_track_playback();
    let playback = app.audio_players.published(player).unwrap();
    assert!(playback.regions.iter().all(|region| region.locks.is_empty()));
    assert_eq!(playback.lock_params.len(), 1, "an earlier lock still reverts");

    // Copy/paste carries the lock.
    crate::app::edit::redo(app);
    let copied = app.audio_region_place(ids[0], 8.0, None, Place::Copy).unwrap();
    assert!(app.audio_region_effect_locks(f.track, slot, 0).contains(&(copied, locked)));
}

/// One 4-second file split at beat 4 (120 bpm): two abutting regions with
/// audio on both sides of the cut, as chopping a recording leaves them.
fn chopped(f: &mut Fixture) -> (ClipId, ClipId) {
    let wav = write_wav(f.dir.path(), "long.wav", 4 * 48_000, 48_000);
    let app = f.rig.app();
    let head = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    let tail = app.audio_region_split(head, 4.0).unwrap();
    (head, tail)
}

#[test]
fn fade_handles_set_length_and_shape_without_overlapping() {
    let mut f = fixture();
    let (head, _) = chopped(&mut f);
    let app = f.rig.app();
    // One beat (half a second) of fade-in, then a curve whose midpoint sits
    // at three quarters.
    app.audio_region_fade(head, FadeHandle::In, 1.0, true).unwrap();
    app.audio_region_fade(head, FadeHandle::InCurve, 0.75, true).unwrap();
    let region = lane(app, f.track)[0].clone();
    assert_eq!(region.fade_in_seconds, 0.5);
    let power = fade_curve_power(region.fade_in_curve);
    assert!((crate::sequencer::fade_shape(0.5, power) - 0.75).abs() < 1e-3);
    // A fade-out can only take what the fade-in leaves (the head is 2 s).
    app.audio_region_fade(head, FadeHandle::Out, -10.0, true).unwrap();
    assert_eq!(lane(app, f.track)[0].fade_out_seconds, 1.5);
    crate::app::edit::undo(app);
    let undone = lane(app, f.track)[0].clone();
    assert_eq!((undone.fade_in_seconds, undone.fade_out_seconds), (0.0, 0.0), "the whole drag is one step");
}

#[test]
fn a_fade_in_dragged_over_the_region_before_crossfades_into_it() {
    let mut f = fixture();
    let (head, tail) = chopped(&mut f);
    let app = f.rig.app();
    // Dragged a beat left of the tail's start: a half-second crossfade made
    // of the tail's own audio from before the cut.
    app.audio_region_fade(tail, FadeHandle::In, 3.0, false).unwrap();
    let regions = lane(app, f.track);
    assert_eq!((regions[1].crossfade_pre_seconds, regions[1].fade_in_seconds), (0.5, 0.0));
    let views = app.audio_region_views();
    let views = &views[f.track];
    assert_eq!(views[1].crossfade, Some((1.0, 0.0)), "in beats");
    assert_eq!(views[0].crossfade_next_pre, Some(1.0), "the head shows where it starts");

    // The player hears it: the tail pre-rolls a second of host frames.
    app.sync_audio_track_playback();
    let published = app.audio_players.published(player_slot(app, f.track)).unwrap();
    assert_eq!((published.regions[1].xfade_pre, published.regions[1].xfade_post), (24_000.0, 0.0));

    // The crossfade's start handle (on the head) widens it, but never past
    // the audio before the tail's start.
    app.audio_region_fade(head, FadeHandle::CrossfadeStart, -50.0, false).unwrap();
    assert_eq!(lane(app, f.track)[1].crossfade_pre_seconds, 2.0, "all of the head");

    // Dragging the head's fade-out right past its end crossfades over the
    // head's own audio past the cut instead.
    app.audio_region_fade(head, FadeHandle::Out, 4.5, false).unwrap();
    let regions = lane(app, f.track);
    assert_eq!((regions[1].crossfade_pre_seconds, regions[1].crossfade_post_seconds), (0.0, 0.25));
}

#[test]
fn whole_files_side_by_side_have_nothing_to_crossfade_with() {
    let mut f = fixture();
    let a = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let b = write_wav(f.dir.path(), "b.wav", 48_001, 48_000);
    let app = f.rig.app();
    let ids = app.audio_regions_drop(f.track, 0.0, &[a, b]).unwrap();
    // The second file starts at its first frame: no audio before it.
    app.audio_region_fade(ids[1], FadeHandle::In, 1.0, false).unwrap();
    let regions = lane(app, f.track);
    assert_eq!((regions[1].crossfade_pre_seconds, regions[1].fade_in_seconds), (0.0, 0.0));
    assert_eq!(app.audio_region_views()[f.track][1].crossfade, None);
}

#[test]
fn a_split_leaves_the_fade_in_on_the_head_and_the_fade_out_on_the_tail() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "long.wav", 4 * 48_000, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    app.audio_region_fade(id, FadeHandle::In, 1.0, false).unwrap();
    app.audio_region_fade(id, FadeHandle::Out, 7.0, false).unwrap();
    app.audio_region_split(id, 4.0).unwrap();
    let regions = lane(app, f.track);
    assert_eq!((regions[0].fade_in_seconds, regions[0].fade_out_seconds), (0.5, 0.0));
    assert_eq!((regions[1].fade_in_seconds, regions[1].fade_out_seconds), (0.0, 0.5));
}

/// Cutting the middle out of a faded region (eseq: deleted slices left a
/// fade curve over empty timeline): the head drops the fade-out, as a split
/// does, and the shorter tail's fade-out shrinks to fit inside it.
#[test]
fn a_cut_through_a_long_fade_out_keeps_each_fade_inside_its_piece() {
    let mut f = fixture();
    let long = write_wav(f.dir.path(), "long.wav", 4 * 48_000, 48_000);
    let short = write_wav(f.dir.path(), "short.wav", 48_000, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[long]).unwrap()[0];
    // 120 bpm, 8 beats: a fade-out from beat 1 lasts 3.5 s.
    app.audio_region_fade(id, FadeHandle::Out, 1.0, false).unwrap();
    assert_eq!(lane(app, f.track)[0].fade_out_seconds, 3.5);
    // A one-second file dropped at beat 3 clears [3, 5): head [0, 3), tail [5, 8).
    let cut = app.audio_regions_drop(f.track, 3.0, &[short]).unwrap()[0];
    app.audio_regions_delete(&[cut]).unwrap();
    let regions = lane(app, f.track);
    assert_eq!(regions.len(), 2);
    assert_eq!(regions[0].fade_out_seconds, 0.0, "the head's end is a cut");
    assert_eq!(regions[1].fade_out_seconds, 1.5, "the tail's fade fits its 1.5 s");
}

#[test]
fn a_fade_in_dragged_left_crossfades_even_when_its_file_starts_at_the_cut() {
    // The left region is a trimmed file (audio past its end), the right one
    // a whole file starting at its first frame: nothing before its start.
    let mut f = fixture();
    let long = write_wav(f.dir.path(), "long.wav", 4 * 48_000, 48_000);
    let whole = write_wav(f.dir.path(), "whole.wav", 2 * 48_000, 48_000);
    let app = f.rig.app();
    let left = app.audio_regions_drop(f.track, 0.0, &[long]).unwrap()[0];
    app.audio_region_resize(left, 0.0, 4.0).unwrap();
    let right = app.audio_regions_drop(f.track, 4.0, &[whole]).unwrap()[0];
    // A beat left of the right region's start: the half-second crossfade
    // runs after the cut, over the left region's audio past its end.
    app.audio_region_fade(right, FadeHandle::In, 3.0, false).unwrap();
    let regions = lane(app, f.track);
    assert_eq!((regions[1].crossfade_pre_seconds, regions[1].crossfade_post_seconds), (0.0, 0.5));
    assert_eq!(app.audio_region_views()[f.track][1].crossfade, Some((0.0, 1.0)));
}

#[test]
fn a_multi_selection_moves_together_in_one_undo_step() {
    let mut f = fixture();
    let a = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let b = write_wav(f.dir.path(), "b.wav", 48_001, 48_000);
    let c = write_wav(f.dir.path(), "c.wav", 48_002, 48_000);
    let app = f.rig.app();
    // Three 2-beat regions end to end at 0, 2 and 4.
    let ids = app.audio_regions_drop(f.track, 0.0, &[a, b, c]).unwrap();
    // The first two move a beat right: they keep their spacing, and only
    // the unselected third one is truncated (its head, under the second).
    app.audio_regions_move(&ids[..2], 1.0, None, false).unwrap();
    // (The files differ by a frame so they store apart: round it away.)
    let round = |beat: f64| (beat * 1000.0).round() / 1000.0;
    let spans: Vec<_> =
        lane(app, f.track).iter().map(|r| (r.id, round(r.start_beat), round(r.end_beat))).collect();
    assert_eq!(spans, vec![(ids[0], 1.0, 3.0), (ids[1], 3.0, 5.0), (ids[2], 5.0, 6.0)]);
    crate::app::edit::undo(app);
    let spans: Vec<_> = lane(app, f.track).iter().map(|r| (round(r.start_beat), round(r.end_beat))).collect();
    assert_eq!(spans, vec![(0.0, 2.0), (2.0, 4.0), (4.0, 6.0)], "one undo puts all three back");
}

#[test]
fn a_fade_dragged_toward_a_neighbour_with_nothing_to_blend_keeps_its_fade() {
    let mut f = fixture();
    let a = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let b = write_wav(f.dir.path(), "b.wav", 48_001, 48_000);
    let app = f.rig.app();
    let ids = app.audio_regions_drop(f.track, 0.0, &[a, b]).unwrap();
    app.audio_region_fade(ids[0], FadeHandle::Out, 1.5, false).unwrap();
    // Neither whole file has audio past their shared edge: dragging the
    // second one's fade-in left over the first is no crossfade, and leaves
    // the first one's fade-out alone.
    app.audio_region_fade(ids[1], FadeHandle::In, 1.8, false).unwrap();
    let regions = lane(app, f.track);
    assert_eq!(regions[0].fade_out_seconds, 0.25);
    assert_eq!((regions[1].crossfade_pre_seconds, regions[1].crossfade_post_seconds), (0.0, 0.0));
}

// ── Recording (docs/audio-tracks-spec.md §12–§13) ──────────────────────────

use crate::audio_input::{output_epoch, InputRing, MonitorMode};
use crate::app::audio_tracks::recording::TakeStart;

const INPUT: &str = "Test Interface";

/// An armed audio track listening to channel 1 of a virtual stereo device
/// whose frame `f` was captured under output sample `f + 480` (10 ms).
fn armed_fixture() -> (Fixture, Arc<InputRing>) {
    let mut f = fixture();
    let track = f.track;
    let app = f.rig.app();
    let ring = app.audio_input.hub.insert_virtual(INPUT, 2, 48_000);
    output_epoch().set(0);
    ring.epoch().set(10_000_000);
    app.graph.record_armed[track] = true;
    app.set_audio_track_input(track, Some((INPUT.to_string(), 0, None))).unwrap();
    (f, ring)
}

/// Drive the app until its audio takes have landed.
fn land_takes(app: &mut App) {
    for _ in 0..500 {
        app.drive_audio_recording();
        if !app.audio_takes_pending() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the take never landed");
}

/// `frames` stereo frames of quiet noise with a click on the left at
/// frame `click`.
fn input_with_click(frames: usize, click: usize) -> Vec<f32> {
    (0..frames)
        .flat_map(|n| if n == click { [1.0, 0.0] } else { [0.001, 0.0] })
        .collect()
}

#[test]
fn a_take_lands_under_the_samples_that_were_playing_when_it_was_captured() {
    let (mut f, ring) = armed_fixture();
    let track = f.track;
    let app = f.rig.app();
    // The pass starts on output sample 48_000 at beat 4 (120 bpm: 24_000
    // samples a beat). The performer clicks along with beat 4.5: output
    // sample 60_000, captured as input frame 59_520.
    ring.write(&input_with_click(96_000, 59_520), None);
    app.begin_audio_takes();
    app.set_audio_take_start(TakeStart { sample: 48_000, beat: 4.0, beats_per_sample: 1.0 / 24_000.0 });
    app.drive_audio_recording();
    // The lane shows the take while it records, with its waveform so far.
    app.state.set_audio_rendered_sample(60_000);
    let mut shown = None;
    for _ in 0..200 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.drive_audio_recording();
        let view = app.audio_recording_views().pop().expect("a recording view");
        assert_eq!((view.track, view.start_beat, view.end_beat, view.seconds), (track, 4.0, 4.5, 0.25));
        shown = eseqlisp::audio::sample::get_registered_sample(&view.waveform_key);
        // 48_480 frames from the take's first to the newest: 484 buckets.
        if shown.as_ref().is_some_and(|sample| sample.frames == 968) {
            break;
        }
    }
    let shown = shown.expect("the take's waveform is registered while it records");
    assert_eq!((shown.frames, shown.sample_rate), (968, 960));
    assert!((shown.duration_seconds - 48_400.0 / 48_000.0).abs() < 1e-9);
    let key = shown.cache_key();
    let depth = app.history.undo_len();
    // Stop one beat in.
    app.state.set_audio_rendered_sample(72_000);
    app.finish_audio_takes();
    land_takes(app);

    let regions = lane(app, track);
    assert_eq!(regions.len(), 1);
    let region = &regions[0];
    assert_eq!((region.start_beat, region.end_beat, region.source_offset), (4.0, 5.0, 0));
    let meta = app
        .state
        .with_committed_arrangement(|arr| arr.unwrap().audio_source(region.source).cloned())
        .unwrap();
    assert_eq!((meta.frames, meta.channels, meta.sample_rate), (24_000, 1, 48_000));
    // The click is half a beat into the source: on beat 4.5.
    let pcm = &app.audio_tracks.pcm[&meta.file];
    assert_eq!(pcm.samples[12_000 * 2], 1.0);
    assert!(app.audio_tracks.store_dir().join(&meta.file).exists());
    assert_eq!(app.history.undo_len(), depth + 1, "one undo step");
    assert!(app.audio_recording_views().is_empty());
    assert!(eseqlisp::audio::sample::get_registered_sample(&key).is_none(), "the preview is dropped");
    crate::app::edit::undo(app);
    assert!(lane(app, track).is_empty());
}

#[test]
fn the_record_offset_moves_a_take_earlier_and_a_take_starts_no_earlier_than_its_input() {
    let (mut f, ring) = armed_fixture();
    let track = f.track;
    let app = f.rig.app();
    // 5 ms of converter latency the clocks do not see: 240 frames.
    app.set_audio_record_offset_ms(5.0);
    ring.write(&input_with_click(96_000, 24_240), None);
    app.begin_audio_takes();
    // Input frame f now sits under output sample f + 240. The pass starts
    // on output sample 0, 240 frames before the input's first frame: the
    // take starts at frame 0 instead, placed where that frame belongs.
    app.set_audio_take_start(TakeStart { sample: 0, beat: 0.0, beats_per_sample: 1.0 / 24_000.0 });
    app.drive_audio_recording();
    app.state.set_audio_rendered_sample(48_480);
    app.finish_audio_takes();
    land_takes(app);
    let regions = lane(app, track);
    assert_eq!(regions.len(), 1);
    // Output sample 240: 0.01 beats in.
    assert!((regions[0].start_beat - 0.01).abs() < 1e-9, "{}", regions[0].start_beat);
    let meta = app
        .state
        .with_committed_arrangement(|arr| arr.unwrap().audio_source(regions[0].source).cloned())
        .unwrap();
    assert_eq!(meta.frames, 48_240);
    assert_eq!(app.audio_tracks.pcm[&meta.file].samples[24_240 * 2], 1.0);
}

#[test]
fn a_silent_input_records_nothing_and_says_why() {
    let (mut f, ring) = armed_fixture();
    let track = f.track;
    let app = f.rig.app();
    ring.write(&vec![0.0; 96_000 * 2], None);
    app.begin_audio_takes();
    app.set_audio_take_start(TakeStart { sample: 48_000, beat: 4.0, beats_per_sample: 1.0 / 24_000.0 });
    app.drive_audio_recording();
    app.state.set_audio_rendered_sample(72_000);
    app.finish_audio_takes();
    land_takes(app);
    assert!(lane(app, track).is_empty());
    let status = app.editor.status_message.as_ref().unwrap().0.clone();
    assert!(status.contains("silence") && status.contains("Microphone"), "{status}");
    assert_eq!(std::fs::read_dir(app.audio_tracks.store_dir()).unwrap().count(), 0, "no silent file is kept");
}

#[test]
fn only_armed_tracks_with_an_input_record_and_a_cancelled_pass_leaves_nothing() {
    let (mut f, ring) = armed_fixture();
    let track = f.track;
    let app = f.rig.app();
    let other = app.add_audio_track().unwrap();
    ring.write(&input_with_click(48_000, 100), None);
    // Disarmed: no take.
    app.graph.record_armed[track] = false;
    app.begin_audio_takes();
    assert!(!app.audio_takes_pending());
    // Armed without an input: no take either.
    app.graph.record_armed[other] = true;
    app.begin_audio_takes();
    assert!(!app.audio_takes_pending());
    // Cancel throws the audio away. (Disarming closed the device.)
    app.graph.record_armed[track] = true;
    let ring = app.audio_input.hub.insert_virtual(INPUT, 2, 48_000);
    ring.write(&input_with_click(48_000, 100), None);
    app.begin_audio_takes();
    app.set_audio_take_start(TakeStart { sample: 1_000, beat: 0.0, beats_per_sample: 1.0 / 24_000.0 });
    app.drive_audio_recording();
    assert!(app.audio_takes_pending());
    app.discard_audio_takes();
    assert!(!app.audio_takes_pending());
    std::thread::sleep(std::time::Duration::from_millis(60));
    let store = app.audio_tracks.store_dir();
    assert!(!store.exists() || std::fs::read_dir(store).unwrap().count() == 0);
    assert!(lane(app, track).is_empty());
}

#[test]
fn monitoring_follows_the_mode_and_the_arm_and_devices_close_when_unused() {
    let (mut f, ring) = armed_fixture();
    let track = f.track;
    let app = f.rig.app();
    let view = |app: &App| app.audio_input_views()[track].clone().unwrap();
    assert_eq!(view(app).input.unwrap().monitor, MonitorMode::Auto);
    assert!(view(app).monitoring, "auto: heard while armed");
    assert_eq!(view(app).status, "open");
    ring.write(&[0.5, 0.25, -0.75, 0.1], None);
    assert_eq!(app.audio_input_peak(track), Some(0.75), "the meter reads the chosen channel");
    app.set_audio_track_monitor(track, MonitorMode::Off).unwrap();
    assert!(!view(app).monitoring);
    app.set_audio_track_monitor(track, MonitorMode::In).unwrap();
    app.graph.record_armed[track] = false;
    app.sync_audio_inputs();
    assert!(view(app).monitoring, "in: heard whether armed or not");
    // Auto and disarmed: nothing listens, so the device closes.
    app.set_audio_track_monitor(track, MonitorMode::Auto).unwrap();
    assert!(!view(app).monitoring);
    assert!(app.audio_input.hub.open_names().is_empty());
    // A built-in microphone starts unmonitored; a non-audio track has no input.
    app.audio_input.hub.insert_virtual("MacBook Pro Microphone", 1, 48_000);
    app.set_audio_track_input(track, Some(("MacBook Pro Microphone".to_string(), 0, None))).unwrap();
    assert_eq!(app.audio_track_input(track).unwrap().monitor, MonitorMode::Off);
    let synth = app.graph_controller().add_empty_track().unwrap();
    assert!(app.set_audio_track_input(synth, Some((INPUT.to_string(), 0, None))).is_err());
    app.set_audio_track_input(track, None).unwrap();
    assert!(view(app).input.is_none());
}

#[test]
fn track_inputs_survive_save_and_load() {
    let (mut f, _ring) = armed_fixture();
    let track = f.track;
    let app = f.rig.app();
    app.set_audio_track_input(track, Some((INPUT.to_string(), 0, Some(1)))).unwrap();
    app.set_audio_track_monitor(track, MonitorMode::In).unwrap();
    let saved = app.audio_track_input(track).cloned().unwrap();
    let project = app.capture_project("inputs").unwrap();
    assert_eq!(project.audio_inputs.len(), 1);
    f.rig.reload("inputs", project);
    let app = f.rig.app();
    assert_eq!(app.audio_track_input(track), Some(&saved));
}

#[test]
fn a_take_starts_on_the_pass_or_where_it_was_punched_in() {
    use crate::app::audio_tracks::recording::resolve_take_start;
    use crate::sequencer::SongRenderMapping;
    let mapping = |pass_start_sample| SongRenderMapping {
        // The block at sample 60_000 starts on beat 4.5.
        beat: 4.5,
        beats_per_sample: 1.0 / 24_000.0,
        pass_start_sample,
        end_beat: 64.0,
        anchor_beat: 4.0,
        anchor_wrapped: false,
        loop_window: None,
        open_ended: true,
    };
    // Record + Play at sample 40_000: nothing until the scheduler starts
    // the pass (the song still shows the last one, from sample 9_000).
    assert_eq!(resolve_take_start(40_000, false, 9_000, 60_000, None), None);
    assert_eq!(resolve_take_start(40_000, false, 9_000, 60_000, Some(mapping(9_000))), None);
    // It starts on sample 48_000: beat 4, half a beat before this block.
    let start = resolve_take_start(40_000, false, 9_000, 60_000, Some(mapping(48_000))).unwrap();
    assert_eq!((start.sample, start.beat), (48_000, 4.0));
    // A pass the scheduler started a little before the app's own count.
    let early = resolve_take_start(40_000, false, 9_000, 60_000, Some(mapping(39_500))).unwrap();
    assert_eq!(early.sample, 39_500);
    // Punched in at sample 54_000 of a pass long under way: beat 4.25.
    let punch = resolve_take_start(54_000, true, 9_000, 60_000, Some(mapping(9_000))).unwrap();
    assert_eq!(punch.sample, 54_000);
    assert_eq!(punch.beat, 4.25);
}

#[test]
fn left_trim_of_transposed_region_advances_offset_by_pitched_speed() {
    let mut f = fixture();
    // 4 seconds at 48 kHz (8 beats at 120 bpm).
    let wav = write_wav(f.dir.path(), "pitched.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    // Octave up: speed = 2x, so 1 beat traverses 48_000 frames instead of 24_000.
    app.audio_region_update(id, AudioRegionPatch { transpose: Some(12.0), ..Default::default() }, false).unwrap();
    app.audio_region_resize(id, 1.0, 8.0).unwrap();
    let region = &lane(app, f.track)[0];
    assert_eq!((region.start_beat, region.end_beat), (1.0, 8.0));
    assert_eq!(region.source_offset, 48_000, "left trim must scale by region speed");
}

#[test]
fn slip_edit_shifts_source_offset_within_fixed_edges_and_coalesces_live_undo() {
    let mut f = fixture();
    // 4 seconds at 48 kHz = 192_000 frames; 1 beat at 120 bpm = 24_000 frames.
    let wav = write_wav(f.dir.path(), "slip.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    // Trim head by 2 beats -> source_offset = 48_000, span = [2.0, 8.0).
    app.audio_region_resize(id, 2.0, 8.0).unwrap();
    let depth = app.history.undo_len();
    // Slipping waveform right (+0.5 beat) pulls earlier audio in -> offset - 12_000.
    app.audio_region_slip(id, 0.5, true).unwrap();
    app.audio_region_slip(id, 0.5, true).unwrap();
    crate::app::edit::finish_active_gesture(app);
    let region = &lane(app, f.track)[0];
    assert_eq!((region.start_beat, region.end_beat), (2.0, 8.0), "edges stay fixed");
    assert_eq!(region.source_offset, 24_000);
    assert_eq!(app.history.undo_len(), depth + 1, "live slip drag coalesces into one undo step");

    // One undo reverts both live slip steps back to 48_000.
    crate::app::edit::undo(app);
    assert_eq!(lane(app, f.track)[0].source_offset, 48_000);
    crate::app::edit::redo(app);
    assert_eq!(lane(app, f.track)[0].source_offset, 24_000);

    // Slipping further right clamps at 0.
    app.audio_region_slip(id, 10.0, false).unwrap();
    assert_eq!(lane(app, f.track)[0].source_offset, 0);

    // Slipping left (-1 beat) advances source_offset by 24_000.
    app.audio_region_slip(id, -1.0, false).unwrap();
    assert_eq!(lane(app, f.track)[0].source_offset, 24_000);

    crate::app::edit::undo(app);
    assert_eq!(lane(app, f.track)[0].source_offset, 0);
}

#[test]
fn regions_move_copies_and_moves_across_audio_tracks_in_one_undo_step() {
    let mut f = fixture();
    let a = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let b = write_wav(f.dir.path(), "b.wav", 48_001, 48_000);
    let app = f.rig.app();
    let target = app.add_audio_track().unwrap();
    let ids = app.audio_regions_drop(f.track, 0.0, &[a, b]).unwrap();

    // Alt-drag copy both regions onto `target`, shifted +2 beats.
    let copied = app.audio_regions_move(&ids, 2.0, Some(target), true).unwrap();
    assert_eq!(copied.len(), 2);
    assert_eq!(lane(app, f.track).len(), 2, "originals remain on source track");
    let round = |beat: f64| (beat * 1000.0).round() / 1000.0;
    let dst_spans: Vec<_> =
        lane(app, target).iter().map(|r| (round(r.start_beat), round(r.end_beat))).collect();
    assert_eq!(dst_spans, vec![(2.0, 4.0), (4.0, 6.0)]);

    // Moving across tracks without copy removes them from source track.
    app.audio_regions_move(&ids, 0.0, Some(target), false).unwrap();
    assert!(lane(app, f.track).is_empty());
    assert_eq!(lane(app, target).len(), 3, "moved [0,2)+[2,4) occludes [2,4) leaving [4,6)");

    crate::app::edit::undo(app);
    assert_eq!(lane(app, f.track).len(), 2, "one undo restores cross-track move");
}

#[test]
fn region_rename_and_batch_mute_update_views_in_one_undo_step() {
    let mut f = fixture();
    let a = write_wav(f.dir.path(), "take1.wav", 24_000, 48_000);
    let b = write_wav(f.dir.path(), "take2.wav", 24_001, 48_000);
    let app = f.rig.app();
    let ids = app.audio_regions_drop(f.track, 0.0, &[a, b]).unwrap();

    app.audio_region_update(ids[0], AudioRegionPatch { name: Some("Chorus Vox".into()), ..Default::default() }, false).unwrap();
    let views = &app.audio_region_views()[f.track];
    assert_eq!(views[0].name, "Chorus Vox");
    assert_eq!(views[1].name, "take2");

    // Empty name clears the custom override back to the source name.
    app.audio_region_update(ids[0], AudioRegionPatch { name: Some("   ".into()), ..Default::default() }, false).unwrap();
    assert_eq!(app.audio_region_views()[f.track][0].name, "take1");

    // Batch mute updates both regions in one undo step.
    let depth = app.history.undo_len();
    app.audio_regions_update(&ids, AudioRegionPatch { muted: Some(true), ..Default::default() }, false).unwrap();
    assert!(lane(app, f.track).iter().all(|r| r.muted));
    assert_eq!(app.history.undo_len(), depth + 1);
    crate::app::edit::undo(app);
    assert!(lane(app, f.track).iter().all(|r| !r.muted));
}

#[test]
fn splitting_and_trimming_a_reversed_region_preserves_the_upper_and_lower_windows() {
    let mut f = fixture();
    // 4 seconds = 8 beats at 120 bpm, 24_000 frames per beat.
    let wav = write_wav(f.dir.path(), "rev.wav", 48_000 * 4, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    app.audio_region_update(id, AudioRegionPatch { reversed: Some(true), ..Default::default() }, false).unwrap();

    // Split [0, 8) at beat 2: head [0, 2) plays frames [144_000, 192_000) backwards,
    // tail [2, 8) plays frames [0, 144_000) backwards.
    let tail_id = app.audio_region_split(id, 2.0).unwrap();
    let regions = lane(app, f.track);
    assert_eq!(regions.len(), 2);
    assert!(regions[0].reversed && regions[1].reversed);
    assert_eq!((regions[0].id, regions[0].start_beat, regions[0].end_beat, regions[0].source_offset), (id, 0.0, 2.0, 144_000));
    assert_eq!((regions[1].id, regions[1].start_beat, regions[1].end_beat, regions[1].source_offset), (tail_id, 2.0, 8.0, 0));

    // Right-trimming the reversed tail [2, 8) -> [2, 6) drops the bottom 2 beats
    // (48_000 frames), advancing source_offset to 48_000.
    app.audio_region_resize(tail_id, 2.0, 6.0).unwrap();
    let trimmed = &lane(app, f.track)[1];
    assert_eq!((trimmed.start_beat, trimmed.end_beat, trimmed.source_offset), (2.0, 6.0, 48_000));
}

#[test]
fn normalize_sets_clip_gain_from_active_span_peak_in_one_undo_step() {
    let mut f = fixture();
    // Write a quiet 0.25-peak float WAV (-12.04 dB).
    let path = f.dir.path().join("quiet.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for _ in 0..48_000 {
        writer.write_sample(0.25_f32).unwrap();
        writer.write_sample(-0.10_f32).unwrap();
    }
    writer.finalize().unwrap();

    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[path]).unwrap()[0];
    let depth = app.history.undo_len();
    let normalized = app.audio_regions_normalize(&[id], 0.0).unwrap();
    assert_eq!(normalized, 1);
    let gain = lane(app, f.track)[0].gain_db;
    assert!((gain - 12.0412).abs() < 0.05, "expected ~+12.04 dB, got {gain}");
    assert_eq!(app.history.undo_len(), depth + 1);

    // Audition starts and stops cleanly via preview voice.
    assert!(app.audio_region_audition(id, None, false).unwrap());
    assert!(crate::audio::preview::is_playing());
    assert!(!app.audio_region_audition(id, None, true).unwrap());
    assert!(!crate::audio::preview::is_playing());

    crate::app::edit::undo(app);
    assert_eq!(lane(app, f.track)[0].gain_db, 0.0);
}

#[test]
fn warp_locks_beat_span_across_tempo_changes_scales_on_half_double_and_stretches() {
    let mut f = fixture();
    // 2 seconds at 48 kHz = 4 beats at 120 BPM.
    let wav = write_wav(f.dir.path(), "loop120.wav", 96_000, 48_000);
    let app = f.rig.app();
    app.sample_analysis = crate::analysis::AnalysisService::synchronous();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    assert!((lane(app, f.track)[0].end_beat - 4.0).abs() < 1e-6);

    // Enable Warp in Beats mode with explicit 120 BPM: beat span stays 4.0.
    app.audio_region_update(
        id,
        AudioRegionPatch {
            warp_enabled: Some(true),
            sample_bpm: Some(120.0),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    assert!(lane(app, f.track)[0].warp.enabled);
    assert!((lane(app, f.track)[0].end_beat - 4.0).abs() < 1e-6);

    // Changing project BPM to 150 must keep beat span = 4.0 AND source span_seconds = 2.0!
    app.state.transport.bpm.store(150, std::sync::atomic::Ordering::Relaxed);
    let view = &app.audio_region_views()[f.track][0];
    assert!((view.end_beat - 4.0).abs() < 1e-6);
    assert!((view.span_seconds - 2.0).abs() < 1e-6);
    assert!(view.warp_enabled);
    assert_eq!(view.warp_mode, WarpMode::Beats);

    // Verify published PlaybackRegion carries BeatsWarpConfig.
    app.sync_audio_track_playback();
    let slot = app.graph.track_node_ids[f.track].audio_player.unwrap().slot;
    let snap = app.audio_players.published(slot).expect("published");
    assert!(snap.regions[0].beats_warp.is_some());
    assert!(snap.regions[0].repitch_frames_per_beat.is_none());

    // Audition in Beats mode succeeds cleanly.
    assert!(app.audio_region_audition(id, None, false).unwrap());
    app.audio_region_audition(id, None, true).unwrap();

    // Pressing ÷2 halves sample_bpm (120 -> 60) and halves musical length (4 -> 2 beats).
    app.audio_region_update(
        id,
        AudioRegionPatch { warp_scale: Some(0.5), ..Default::default() },
        false,
    )
    .unwrap();
    assert!((lane(app, f.track)[0].warp.sample_bpm.unwrap() - 60.0).abs() < 1e-3);
    assert!((lane(app, f.track)[0].end_beat - 2.0).abs() < 1e-3);

    // Pressing ×2 restores 120 BPM and 4 beats.
    app.audio_region_update(
        id,
        AudioRegionPatch { warp_scale: Some(2.0), ..Default::default() },
        false,
    )
    .unwrap();
    assert!((lane(app, f.track)[0].warp.sample_bpm.unwrap() - 120.0).abs() < 1e-3);
    assert!((lane(app, f.track)[0].end_beat - 4.0).abs() < 1e-3);

    // Shift+drag edge stretch to 8 beats doubles sample_bpm (120 -> 240) and preserves 2.0s source span.
    app.audio_region_stretch(id, 8.0, false).unwrap();
    assert!((lane(app, f.track)[0].end_beat - 8.0).abs() < 1e-3);
    assert!((lane(app, f.track)[0].warp.sample_bpm.unwrap() - 240.0).abs() < 1e-2);
    assert!((app.audio_region_views()[f.track][0].span_seconds - 2.0).abs() < 1e-3);

    // Switch to Complex mode: PlaybackRegion uses complex_warp (pitch-independent harmonic stretch).
    app.audio_region_update(
        id,
        AudioRegionPatch { warp_mode: Some(WarpMode::Complex), ..Default::default() },
        false,
    )
    .unwrap();
    app.sync_audio_track_playback();
    let snap = app.audio_players.published(slot).expect("published");
    assert!(snap.regions[0].beats_warp.is_none());
    assert!(snap.regions[0].repitch_frames_per_beat.is_none());
    assert!(snap.regions[0].complex_warp.is_some());
    assert_eq!(app.audio_region_views()[f.track][0].warp_mode, WarpMode::Complex);

    // Switch to Re-Pitch mode: PlaybackRegion uses repitch_frames_per_beat instead of beats_warp.
    app.audio_region_update(
        id,
        AudioRegionPatch { warp_mode: Some(WarpMode::Repitch), ..Default::default() },
        false,
    )
    .unwrap();
    app.sync_audio_track_playback();
    let snap = app.audio_players.published(slot).expect("published");
    assert!(snap.regions[0].beats_warp.is_none());
    assert!(snap.regions[0].complex_warp.is_none());
    assert!(snap.regions[0].repitch_frames_per_beat.is_some());
}

#[test]
fn consolidate_merges_clips_with_gap_bakes_transforms_and_undoes_in_one_step() {
    let mut f = fixture();
    // 0.5s at 48 kHz = 1 beat at 120 BPM.
    let wav_a = write_wav(f.dir.path(), "part_a.wav", 24_000, 48_000);
    let wav_b = write_wav(f.dir.path(), "part_b.wav", 24_000, 48_000);
    let app = f.rig.app();
    app.sample_analysis = crate::analysis::AnalysisService::synchronous();
    let id_a = app.audio_regions_drop(f.track, 0.0, &[wav_a]).unwrap()[0];
    let id_b = app.audio_regions_drop(f.track, 2.0, &[wav_b]).unwrap()[0];
    app.audio_region_update(
        id_a,
        AudioRegionPatch {
            gain_db: Some(-6.0),
            reversed: Some(true),
            polarity_invert: Some(true),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    app.audio_region_update(
        id_b,
        AudioRegionPatch {
            warp_enabled: Some(true),
            sample_bpm: Some(120.0),
            ..Default::default()
        },
        false,
    )
    .unwrap();
    assert_eq!(lane(app, f.track).len(), 2);

    let (merged_id, had_locks) = app.consolidate_audio_regions(&[id_a, id_b]).unwrap();
    assert!(!had_locks);
    let merged_lane = lane(app, f.track);
    assert_eq!(merged_lane.len(), 1);
    let merged = &merged_lane[0];
    assert_eq!(merged.id, merged_id);
    assert!((merged.start_beat - 0.0).abs() < 1e-6);
    assert!((merged.end_beat - 3.0).abs() < 1e-6);
    assert_eq!(merged.gain_db, 0.0);
    assert!(!merged.reversed);
    assert!(!merged.polarity_invert);
    assert!(!merged.warp.enabled);

    // Inspect decoded consolidated PCM: active in beat 0, silent in beat 1, active in beat 2.
    let meta = app
        .state
        .with_committed_arrangement(|arr| arr.unwrap().audio_source(merged.source).cloned())
        .unwrap();
    let pcm = app.audio_tracks.pcm.get(&meta.file).expect("consolidated pcm cached");
    assert_eq!(pcm.frames(), 72_000); // 3 beats @ 120 BPM @ 48 kHz
    let rms = |start: usize, end: usize| -> f32 {
        let sum: f32 = (start..end)
            .map(|i| {
                let s = pcm.samples[i * 2];
                s * s
            })
            .sum();
        (sum / (end - start) as f32).sqrt()
    };
    assert!(rms(1_000, 20_000) > 1e-3, "beat 0 should have baked audio");
    assert!(rms(26_000, 46_000) < 1e-6, "beat 1 gap should be silent");
    assert!(rms(50_000, 70_000) > 1e-3, "beat 2 should have baked warped audio");

    // Single undo restores both original clips with their settings.
    crate::app::edit::undo(app);
    let restored = lane(app, f.track);
    assert_eq!(restored.len(), 2);
    assert!(restored[0].reversed && restored[0].polarity_invert);
    assert!(restored[1].warp.enabled);
}

#[test]
fn consolidate_refuses_offline_source_and_runs_async_background_worker() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "bg.wav", 24_000, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];

    // Background worker completes and commits via poll_audio_consolidates.
    app.start_audio_consolidate_regions(&[id]).unwrap();
    assert!(app.has_pending_audio_consolidates());
    let mut results = Vec::new();
    for _ in 0..200 {
        results.extend(app.poll_audio_consolidates());
        if !results.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(results.len(), 1);
    assert!(results[0].is_ok(), "{:?}", results[0]);
    assert!(!app.has_pending_audio_consolidates());
    assert_eq!(lane(app, f.track).len(), 1);

    // Offline source must be refused rather than baking silence.
    app.audio_tracks.pcm.clear();
    let err = app.consolidate_audio_span(f.track, 0.0, 1.0).unwrap_err();
    assert!(err.contains("offline"), "expected offline error, got: {err}");
}

#[test]
fn commit_bounced_audio_track_places_member_inside_group_and_group_bounce_outside() {
    let mut f = fixture();
    let wav_member = write_wav(f.dir.path(), "member_bounce.wav", 48_000, 48_000);
    let wav_group = write_wav(f.dir.path(), "group_bounce.wav", 48_000, 48_000);
    let app = f.rig.app();
    // Create two non-audio tracks and group them into Group G.
    let t_a = app.graph_controller().add_empty_track().unwrap();
    let t_b = app.graph_controller().add_empty_track().unwrap();
    let bus_id = app.group_tracks_recorded(vec![t_a, t_b]).unwrap();
    let group_id = app.groups.iter().find(|g| g.bus_id == bus_id.0).unwrap().id;

    // 1. Bounce member track `t_a` with mute_source = true:
    //    new audio track must live INSIDE Group G, and `t_a` must be muted.
    let member_spec = app.resolve_bounce_to_audio_track(t_a, false, 4.0, true).unwrap();
    assert_eq!(member_spec.parent_group_id, Some(group_id));
    let (new_member_track, member_clip) = app
        .commit_bounced_audio_track(&wav_member, &member_spec)
        .unwrap();
    assert!(app.is_audio_track(new_member_track));
    assert_eq!(app.tracks[new_member_track], member_spec.name);
    let group_after_member = app.groups.iter().find(|g| g.id == group_id).unwrap();
    assert!(
        group_after_member.members.contains(&new_member_track),
        "bounced member track must be placed inside its parent group"
    );
    assert!(app.state.pattern.track_params[t_a].mute.load(Ordering::Relaxed));
    assert_eq!(lane(app, new_member_track).len(), 1);
    assert_eq!(lane(app, new_member_track)[0].id, member_clip);
    assert!((lane(app, new_member_track)[0].start_beat - 4.0).abs() < 1e-6);

    // 2. Bounce Group G with mute_source = true:
    //    new audio track must live OUTSIDE Group G, and Group G's bus must be muted.
    let group_spec = app.resolve_bounce_to_audio_group(group_id, 0.0, true).unwrap();
    assert_eq!(group_spec.parent_group_id, None);
    let (new_group_track, group_clip) = app
        .commit_bounced_audio_track(&wav_group, &group_spec)
        .unwrap();
    assert!(app.is_audio_track(new_group_track));
    assert_eq!(app.tracks[new_group_track], group_spec.name);
    let group_after_bounce = app.groups.iter().find(|g| g.id == group_id).unwrap();
    assert!(
        !group_after_bounce.members.contains(&new_group_track),
        "bounced group audio track must be placed OUTSIDE the group"
    );
    let bus = app.buses.iter().find(|b| b.id == bus_id).unwrap();
    assert!(bus.mute, "group bus should be muted when mute_source is true");
    assert_eq!(lane(app, new_group_track).len(), 1);
    assert_eq!(lane(app, new_group_track)[0].id, group_clip);
}

#[test]
fn a_warped_region_with_markers_plays_through_their_map() {
    use crate::instruments::warp_map::WarpMarker;
    let pcm = Arc::new(SourcePcm { samples: vec![0.0; 2 * 400_000].into(), sample_rate: 48_000 });
    let mut region = AudioRegion::new(ClipId(1), crate::sequencer::AudioSourceId(1), 4.0, 20.0);
    region.warp.enabled = true;
    region.warp.mode = WarpMode::Beats;
    region.warp.sample_bpm = Some(120.0);
    region.source_offset = 132_000; // beat 5 of the map below
    region.loop_enabled = true;
    region.loop_start = 0;
    region.loop_end = 240_000;
    let spb = 0.5;
    // Fewer than two markers: the uniform path, untouched.
    assert!(playback_region(&region, &pcm, Arc::from([]), spb, 48_000.0).warp_map.is_none());
    // One marker: still the line, but through it (the Beats grid's anchor).
    region.warp.markers = vec![WarpMarker { frame: 30_000.0, beat: 1.0 }];
    let one = playback_region(&region, &pcm, Arc::from([]), spb, 48_000.0);
    assert!(one.warp_map.is_none());
    assert_eq!(one.beats_warp.expect("beats").anchor_frame, 6_000.0);
    region.warp.markers = vec![
        WarpMarker { frame: 0.0, beat: 0.0 },
        WarpMarker { frame: 96_000.0, beat: 4.0 },
        WarpMarker { frame: 240_000.0, beat: 8.0 },
    ];
    let warp = playback_region(&region, &pcm, Arc::from([]), spb, 48_000.0).warp_map.expect("a map");
    assert_eq!((warp.start_beat, warp.loop_beats, warp.rate), (5.0, Some((0.0, 8.0)), 1.0));
    // Reversed regions keep the uniform line (spec §3).
    region.reversed = true;
    assert!(playback_region(&region, &pcm, Arc::from([]), spb, 48_000.0).warp_map.is_none());
}

#[test]
fn stretching_a_region_with_warp_markers_scales_their_beats() {
    use crate::instruments::warp_map::WarpMarker;
    let mut f = fixture();
    // 4 seconds at 48 kHz: 8 beats at 120 BPM.
    let wav = write_wav(f.dir.path(), "two-bars.wav", 192_000, 48_000);
    let app = f.rig.app();
    app.sample_analysis = crate::analysis::AnalysisService::synchronous();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    // Bar 1 straight, the rest of the audio squeezed into bar 2 at 160.
    let markers = vec![
        WarpMarker { frame: 0.0, beat: 0.0 },
        WarpMarker { frame: 96_000.0, beat: 4.0 },
        WarpMarker { frame: 192_000.0, beat: 7.0 },
    ];
    let patch = AudioRegionPatch {
        warp_enabled: Some(true),
        sample_bpm: Some(120.0),
        warp_markers: Some(markers),
        ..Default::default()
    };
    app.audio_region_update(id, patch, false).unwrap();
    app.audio_region_resize(id, 0.0, 7.0).unwrap();
    let span = |app: &App| app.audio_region_views()[f.track][0].span_seconds;
    assert!((span(app) - 4.0).abs() < 1e-3, "7 beats of markers play all 4 s: {}", span(app));
    // Stretch to 14 beats: the same 4 s, every marker twice as far in.
    app.audio_region_stretch(id, 14.0, false).unwrap();
    let region = &lane(app, f.track)[0];
    assert!((region.end_beat - 14.0).abs() < 1e-6);
    assert_eq!(region.warp.markers.iter().map(|marker| marker.beat).collect::<Vec<_>>(), vec![0.0, 8.0, 14.0]);
    assert!((span(app) - 4.0).abs() < 1e-3, "{}", span(app));
}

/// Duplicating an audio track copies it as an audio track (no Sound round
/// trip, which audio tracks cannot make): its effects with their values, its
/// volume, its session clips in their rows and its arrangement regions, in
/// one undo step.
#[test]
fn an_audio_track_duplicates_as_itself() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    app.audio_regions_drop(f.track, 2.0, &[wav.clone()]).unwrap();
    let clip = app.audio_clip_create(f.track, &wav.display().to_string(), "Loop", Some(1), None).unwrap();
    let slot = app.add_builtin_effect_sync(f.track, "Utility").unwrap();
    let gain = app.graph.effect_descriptors[f.track][slot].params.iter().position(|p| p.name == "gain").unwrap();
    app.state.pattern.effect_chains[f.track][slot].defaults.set(gain, -6.0);
    crate::app::try_apply_command(app, crate::app::AppCommand::SetTrackVolume { track: f.track, value: 0.4 }).unwrap();
    let undo_before = app.history.undo_len();
    let name = app.tracks[f.track].clone();

    let copy = app.duplicate_track_then(f.track, |_, _| Vec::new()).expect("duplicate");

    assert!(app.is_audio_track(copy));
    assert_eq!(app.tracks[copy], format!("{name} copy"));
    assert_eq!(app.history.undo_len(), undo_before + 1, "one undo step");
    assert_eq!(app.graph.effect_descriptors[copy][slot].name, "Utility");
    assert_eq!(app.state.pattern.effect_chains[copy][slot].defaults.get(gain), -6.0, "the effect's values");
    assert_eq!(app.state.pattern.track_params[copy].get_volume(), 0.4);
    let copied: Vec<_> = app
        .audio_clip_store()
        .clips(app.audio_clip_track_id(copy).unwrap())
        .iter()
        .map(|c| (c.name.clone(), c.slot))
        .collect();
    assert_eq!(copied, vec![("Loop".to_string(), Some(1))]);
    assert_ne!(app.audio_clip_store().clips(app.audio_clip_track_id(copy).unwrap())[0].id, clip);
    let spans = |t| lane(app, t).iter().map(|r| (r.start_beat, r.end_beat)).collect::<Vec<_>>();
    assert_eq!(spans(copy), spans(f.track));
    assert!(!spans(copy).is_empty());

    let crate::app::history::HistoryReplay::Applied(step) = crate::app::edit::undo(app) else { panic!("undo") };
    assert_eq!(step.label, "Duplicate track");
    assert_eq!(app.tracks.len(), copy);
}

/// Reversing a stretch of a region gives that region its own edited source;
/// another region of the same recording keeps the original, the timeline
/// does not move, and one undo brings the original back.
#[test]
fn a_range_edit_gives_one_region_its_own_edited_source() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    let ids = app.audio_regions_drop(f.track, 0.0, &[wav.clone(), wav]).unwrap();
    let before = lane(app, f.track);
    assert_eq!(before[0].source, before[1].source);

    let samples = |app: &App, region: &AudioRegion| {
        let file = app
            .state
            .with_committed_arrangement(|arr| arr.unwrap().region_source(region).unwrap().file.clone());
        app.audio_tracks.pcm[&file].samples.to_vec()
    };
    let original = samples(app, &before[0]);
    app.audio_region_edit_range(ids[0], 0.25, 0.5, RangeEdit::Silence, EdgeMode::HardCut).unwrap();
    let after = lane(app, f.track);
    assert_ne!(after[0].source, before[0].source);
    assert_eq!(after[1], before[1], "the other region keeps the recording");
    assert_eq!(
        (after[0].start_beat, after[0].end_beat, after[0].source_offset),
        (before[0].start_beat, before[0].end_beat, before[0].source_offset)
    );
    let edited = samples(app, &after[0]);
    assert_eq!(edited.len(), original.len());
    assert!(edited[2 * 13_000..2 * 23_000].iter().all(|v| *v == 0.0), "the stretch is silent");
    assert_eq!(edited[..2 * 11_000], original[..2 * 11_000], "nothing outside it changed");
    assert_eq!(edited[2 * 25_000..], original[2 * 25_000..]);

    assert!(app.audio_region_edit_range(ids[0], 0.5, 0.5, RangeEdit::Reverse, EdgeMode::HardCut).is_err());
    crate::app::edit::undo(app);
    assert_eq!(lane(app, f.track), before);
}

/// The clip editor moves a looping region's start and its loop apart, and
/// the start never ends up past the loop.
#[test]
fn a_looping_regions_start_and_loop_move_separately() {
    let mut f = fixture();
    let wav = write_wav(f.dir.path(), "a.wav", 48_000, 48_000);
    let app = f.rig.app();
    let id = app.audio_regions_drop(f.track, 0.0, &[wav]).unwrap()[0];
    app.audio_region_set_loop(id, true).unwrap();
    let patch = |start: Option<u64>, frames: Option<(u64, u64)>| AudioRegionPatch {
        source_offset: start,
        loop_frames: frames,
        ..Default::default()
    };
    let window = |app: &App| {
        let region = lane(app, f.track)[0].clone();
        (region.source_offset, region.loop_start, region.loop_end)
    };
    app.audio_region_update(id, patch(None, Some((12_000, 36_000))), false).unwrap();
    assert_eq!(window(app), (0, 12_000, 36_000), "the start stays before the loop");
    app.audio_region_update(id, patch(Some(20_000), None), false).unwrap();
    assert_eq!(window(app), (20_000, 12_000, 36_000));
    app.audio_region_update(id, patch(None, Some((4_000, 16_000))), false).unwrap();
    assert_eq!(window(app), (4_000, 4_000, 16_000), "a start past the loop's end returns to its start");
    app.audio_region_update(id, patch(None, Some((4_000, 0))), false).unwrap();
    assert_eq!(window(app).2, 48_000, "an end of 0 is the source's end");
    assert!(app.audio_region_update(id, patch(None, Some((9_000, 9_000))), false).is_err());
}
