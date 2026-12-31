//! Session audio clips from Lisp and in the mixer's cells
//! (docs/audio-session-clips-spec.md §7, §9): the natives answer at call
//! time, and an audio track's cells are its clips, launched and stopped by
//! the same cell commands as a note track's.

use super::views::{distro, widgets_with_prop};
use super::*;

const REFER: &str = "(import eseq.kinds :refer (track launch-cell! stop-track-cell!))";

/// A 16-bit mono WAV of `frames` frames at 48 kHz.
fn write_wav(dir: &std::path::Path, name: &str, frames: usize) -> String {
    let path = dir.join(name);
    let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for n in 0..frames {
        writer.write_sample(((n % 480) as i16 - 240) * 50).unwrap();
    }
    writer.finalize().unwrap();
    path.display().to_string()
}

impl Harness {
    fn clips_eval(&mut self, code: &str) -> Value {
        let source = format!("{REFER}\n{code}");
        let value = self
            .editor
            .runtime_mut()
            .eval_str(&source)
            .unwrap_or_else(|error| panic!("{code}: {error:?}"))
            .unwrap_or(Value::Nil);
        self.drain();
        self.app.sync_audio_track_playback();
        self.sync();
        value
    }

    fn launch_now(&self, track: usize) -> Option<(u64, u64)> {
        self.app.audio_clip_current_launch(track).map(|launch| (launch.token, launch.clip))
    }
}

fn num(value: Value) -> f64 {
    match value {
        Value::Number(n) => n,
        other => panic!("not a number: {other:?}"),
    }
}

#[test]
fn audio_clips_launch_from_lisp_and_show_as_the_tracks_cells() {
    let mut h = Harness::new();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    // ensure creates once, answering at call time.
    let id = num(h.clips_eval(&format!(r#"(audio-clip-ensure {t} "{wav}" :name "Loop")"#))) as u64;
    assert_eq!(num(h.clips_eval(&format!(r#"(audio-clip-ensure {t} "{wav}")"#))) as u64, id);
    let stable = h.app.audio_clip_track_id(t).unwrap();
    assert_eq!(h.app.audio_clip_store().clips(stable).len(), 1);
    assert_eq!(h.clips_eval(&format!("(get (first (audio-clips {t})) :name)")), Value::String("Loop".into()));
    // The track's cells are its clips.
    assert_eq!(num(h.clips_eval(&format!("(len (let ((x (track {t}))) x.cells))"))), 1.0);
    assert_eq!(num(h.clips_eval(&format!("(let ((x (track {t})) (c (first x.cells))) c.pid)"))), id as f64);
    // A launch with overrides; stopped, it is current for the next Play.
    let token = num(h.clips_eval(&format!("(audio-clip-launch {t} {id} :quantize :bar :start 100 :loop (list 100 4100) :sample-bpm 94)"))) as u64;
    assert_eq!(h.launch_now(t), Some((token, id)));
    let launch = h.app.audio_clip_current_launch(t).unwrap();
    assert_eq!((launch.start_frame, launch.loop_window, launch.sample_bpm), (100.0, (100.0, 4100.0), 94.0));
    assert_eq!(h.clips_eval(&format!("(get (audio-clip-status {t}) :pending)")), Value::Bool(true));
    // Stopped, the clip Play will start is lit as if it played.
    let active = format!("(let ((x (track {t})) (c (first x.cells))) c.active)");
    assert!(!h.app.state.is_playing());
    assert_eq!(h.clips_eval(&active), Value::Bool(true));
    // The mixer's stop is a stop launch; its launch is a clip launch that
    // ties the clip to the current scene (lit as assigned), leaving its row.
    let assigned = format!("(let ((x (track {t})) (c (first x.cells))) c.assigned)");
    h.clips_eval(&format!("(stop-track-cell! (track {t}))"));
    assert_eq!(h.launch_now(t).map(|(_, clip)| clip), Some(0));
    assert_eq!(h.clips_eval(&active), Value::Bool(false));
    assert_eq!(h.clips_eval(&assigned), Value::Bool(false));
    let row = h
        .app
        .audio_clip_store()
        .get(stable, sequencer::sequencer::AudioClipId(id))
        .unwrap()
        .slot;
    h.clips_eval(&format!(
        "(let ((x (track {t}))) (launch-cell! (first x.cells)))"
    ));
    assert_eq!(h.launch_now(t).map(|(_, clip)| clip), Some(id));
    assert_eq!(
        h.app
            .audio_clip_store()
            .get(stable, sequencer::sequencer::AudioClipId(id))
            .unwrap()
            .slot,
        row
    );
    assert_eq!(h.clips_eval(&assigned), Value::Bool(true));
    // A scene launch plays the clip tied to it: stop, then launch the scene.
    h.clips_eval(&format!("(audio-clip-stop {t} :quantize :now)"));
    assert_eq!(h.launch_now(t).map(|(_, clip)| clip), Some(0));
    let current = h.app.state.current_scene_index();
    let mut payload = HashMap::new();
    payload.insert("idx".to_string(), Rc::new(RefCell::new(Value::Number(current as f64))));
    h.command("switch-pattern", Value::Map(payload));
    assert_eq!(h.launch_now(t).map(|(_, clip)| clip), Some(id));
    // Pitch is live and per track.
    h.clips_eval(&format!("(audio-track-pitch! {t} -3)"));
    assert_eq!(h.app.state.audio_player_slots().board.pitch(t), -3.0);
    // Deleting the clip stops it and empties the cells.
    h.clips_eval(&format!("(audio-clip-delete! {t} {id})"));
    assert_eq!(h.launch_now(t).map(|(_, clip)| clip), Some(0));
    assert_eq!(num(h.clips_eval(&format!("(len (let ((x (track {t}))) x.cells))"))), 0.0);
    assert_eq!(h.clips_eval(&format!("(audio-clips {t})")), Value::List(Vec::new()));
}

#[test]
fn audio_clips_list_each_clips_stored_settings_read_back_at_once() {
    let mut h = Harness::new();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    let id = num(h.clips_eval(&format!(r#"(audio-clip-ensure {t} "{wav}")"#))) as u64;
    let yes = Value::Bool(true);
    // Fresh: Beats, no sample BPM of its own, looping the whole source.
    let fresh = format!(
        r#"(let ((c (first (audio-clips {t}))))
             (and (= c.sample-bpm nil) (= c.warp "beats") c.looping (= (first c.loop) 0) (= (nth c.loop 1) 0)))"#
    );
    assert_eq!(h.clips_eval(&fresh), yes);
    // An edit reads back in the same evaluation, before the App applies it.
    let same_call = format!(
        r#"(do (audio-clip-set! {t} {id} :scene 2 :sample-bpm 87 :warp :repitch :transpose -2 :gain-db -3 :start 100 :loop (list 100 4100))
             (let ((c (first (audio-clips {t}))))
               (and (= c.scene 2) (= c.sample-bpm 87) (= c.warp "repitch") (= c.transpose -2) (= c.gain-db -3)
                    (= c.start 100) (= (first c.loop) 100) (= (nth c.loop 1) 4100) c.looping)))"#
    );
    assert_eq!(h.clips_eval(&same_call), yes);
    // The App's store agrees once it applied the edit (and the index it
    // rebuilds from it); nil clears the sample BPM.
    let stable = h.app.audio_clip_track_id(t).unwrap();
    let stored = h.app.audio_clip_store().get(stable, sequencer::sequencer::AudioClipId(id)).unwrap();
    assert_eq!(stored.slot, Some(2));
    assert_eq!(stored.warp.sample_bpm, Some(87.0));
    assert_eq!(h.clips_eval(&format!("(= (get (first (audio-clips {t})) :scene) 2)")), yes);
    assert_eq!(h.clips_eval(&format!("(= (get (first (audio-clips {t})) :sample-bpm) 87)")), yes);
    // Changing :sample-bpm without explicit :warp-marker-frames rescales existing
    // warp markers proportionally around the first marker (Ableton behaviour).
    h.clips_eval(&format!(
        r#"(audio-clip-set! {t} {id} :sample-bpm 120 :warp-marker-frames '((0 0) (96000 4) (192000 8)))"#
    ));
    h.clips_eval(&format!(r#"(audio-clip-set! {t} {id} :sample-bpm 240)"#));
    let scaled = &h.app.audio_clip_store().get(stable, sequencer::sequencer::AudioClipId(id)).unwrap().warp.markers;
    assert_eq!(
        scaled.iter().map(|m| (m.frame, m.beat)).collect::<Vec<_>>(),
        vec![(0.0, 0.0), (96_000.0, 8.0), (192_000.0, 16.0)]
    );
    h.clips_eval(&format!("(audio-clip-set! {t} {id} :sample-bpm nil :warp :off)"));
    let cleared = format!(r#"(let ((c (first (audio-clips {t})))) (and (= c.sample-bpm nil) (= c.warp "off")))"#);
    assert_eq!(h.clips_eval(&cleared), yes);
    assert_eq!(h.app.audio_clip_store().get(stable, sequencer::sequencer::AudioClipId(id)).unwrap().warp.sample_bpm, None);
}

/// Audio tracks have no steps, so the step grid leaves them out; a note
/// track beside one still shows.
#[test]
fn the_step_grid_leaves_out_audio_tracks() {
    let mut h = distro();
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();
    let mut keyed = Vec::new();
    widgets_with_prop(&h.buffer_tree("*sequencer*").0, "key", &mut keyed);
    let keys: Vec<String> = keyed
        .into_iter()
        .filter_map(|w| match w.get("key") { Some(Value::String(k)) => Some(k.clone()), _ => None })
        .collect();
    assert!(keys.contains(&"track-step-grid-0".to_string()), "the note track's row");
    assert!(!keys.contains(&format!("track-step-grid-{t}")), "no row for the audio track");
}

/// A scene plays only the clips tied to it: a clip launched by hand ties
/// it to the scene playing then, the mixer's stop unties it, and a scene
/// tied to nothing stops the track. Rows have no part.
#[test]
fn a_scene_plays_the_clip_launched_in_it_and_nothing_once_stopped() {
    let mut h = Harness::new();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    while h.app.state.scene_count() < 3 {
        h.app.state.with_scenes_mut(|scenes| scenes.new_scene());
    }
    h.sync();
    let a = num(h.clips_eval(&format!(
        r#"(audio-clip-create {t} "{wav}" :name "A" :scene 0)"#
    ))) as u64;
    let b = num(h.clips_eval(&format!(
        r#"(audio-clip-create {t} "{wav}" :name "B" :scene 1)"#
    ))) as u64;
    let scene = |h: &mut Harness, idx: usize| {
        let mut payload = HashMap::new();
        payload.insert(
            "idx".to_string(),
            Rc::new(RefCell::new(Value::Number(idx as f64))),
        );
        h.command("switch-pattern", Value::Map(payload));
        h.sync();
    };
    let launch = |h: &mut Harness, clip: u64| {
        let mut payload = HashMap::new();
        payload.insert(
            "track".to_string(),
            Rc::new(RefCell::new(Value::Number(t as f64))),
        );
        payload.insert(
            "pattern-id".to_string(),
            Rc::new(RefCell::new(Value::Number(clip as f64))),
        );
        h.command("launch-track-pattern", Value::Map(payload));
        h.sync();
    };
    let playing = |h: &Harness| h.launch_now(t).map(|(_, clip)| clip);

    // No scene tied to anything on the track yet: scenes leave it alone.
    scene(&mut h, 2);
    assert_eq!(playing(&h), None, "not the scenes' track yet");
    launch(&mut h, a);
    scene(&mut h, 0);
    assert_eq!(h.app.state.current_scene_index(), 0);
    assert_eq!(
        playing(&h),
        Some(0),
        "A's row does not make scene 1 play it"
    );
    // B, launched by hand in scene 1, is scene 1's clip from now on.
    launch(&mut h, b);
    scene(&mut h, 1);
    assert_eq!(
        playing(&h),
        Some(0),
        "scene 2 ties nothing, though B sits in its row"
    );
    scene(&mut h, 0);
    assert_eq!(playing(&h), Some(b), "scene 1 remembers B");
    scene(&mut h, 2);
    assert_eq!(playing(&h), Some(a), "scene 3 remembers A");
    // The mixer's stop unties: scene 3 plays nothing on the track now.
    h.clips_eval(&format!("(stop-track-cell! (track {t}))"));
    scene(&mut h, 0);
    assert_eq!(playing(&h), Some(b));
    scene(&mut h, 2);
    assert_eq!(playing(&h), Some(0));
}

#[test]
fn in_phase_bar_launch_anchors_to_the_current_bar_even_during_bar_one() {
    let mut h = Harness::new();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    let id = num(h.clips_eval(&format!(r#"(audio-clip-create {t} "{wav}" :name "Seg" :scene 0)"#))) as u64;
    h.app.state.transport.playing.store(true, std::sync::atomic::Ordering::Relaxed);
    // In bar 1 (beat 1.5): :in-phase true anchors to beat 0.0 and fires immediately (quantize Off).
    h.clips_eval(&format!("(audio-clip-launch {t} {id} :quantize :bar :in-phase true :from-beat 1.5)"));
    let launch = h.app.audio_clip_current_launch(t).unwrap();
    assert_eq!(launch.quantize, sequencer::quantized_launch::LaunchQuantize::Off);
    assert_eq!(launch.issued_beat, Some(0.0));
    // In bar 3 (beat 10.3): :in-phase true anchors to beat 8.0 and fires immediately.
    h.clips_eval(&format!("(audio-clip-launch {t} {id} :quantize :bar :in-phase true :from-beat 10.3)"));
    let launch = h.app.audio_clip_current_launch(t).unwrap();
    assert_eq!(launch.quantize, sequencer::quantized_launch::LaunchQuantize::Off);
    assert_eq!(launch.issued_beat, Some(8.0));
    // Without :in-phase, :quantize :bar keeps Bar quantization from beat 1.5.
    h.clips_eval(&format!("(audio-clip-launch {t} {id} :quantize :bar :in-phase false :from-beat 1.5)"));
    let launch = h.app.audio_clip_current_launch(t).unwrap();
    assert_eq!(launch.quantize, sequencer::quantized_launch::LaunchQuantize::Bar);
    assert_eq!(launch.issued_beat, Some(1.5));
}

/// docs/audio-slice-events-spec.md §5: `clip-chop` is the whole clip. A
/// clip with no loop end of its own (`:loop (0 0)`: to the source's end)
/// takes its length from the decoded source (`audio-clips`' `:frames`), and
/// is nil until that is known rather than a one-frame chop.
#[test]
fn clip_chop_spans_a_clip_with_or_without_a_loop_end() {
    let mut h = Harness::new();
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    let id = num(h.clips_eval(&format!(r#"(audio-clip-ensure {t} "{wav}")"#))) as u64;
    let chop = |h: &mut Harness| {
        let value = h.clips_eval(&format!(
            "(import eseq.chop)
             (let ((c (eseq.chop/clip-chop {t} {id})))
               (if c (str (list c.track c.clip c.offset c.len)) \"none\"))"
        ));
        match value {
            Value::String(text) => text,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(chop(&mut h), "none", "length unknown until the source is decoded");
    h.clips_eval(&format!(r#"(audio-clip-preload "{wav}")"#));
    for _ in 0..2_000 {
        h.app.sync_audio_track_playback();
        if h.app.audio_clip_source_info(&wav).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    h.app.sync_audio_track_playback();
    assert_eq!(
        h.clips_eval(&format!("(let ((c (first (audio-clips {t})))) (list c.frames c.sample-rate))")),
        h.clips_eval("(list 48000 48000)")
    );
    assert_eq!(chop(&mut h), format!("({t} {id} 0 48000)"));
    // The documented bank: sixteen equal pads, not sixteen one-frame ones.
    let pads = h.clips_eval(&format!(
        "(let ((pads (eseq.chop/chop-split (eseq.chop/clip-chop {t} {id}) 16)))
           (str (list (len pads) (get (nth pads 1) :offset) (get (nth pads 15) :len)
                      (get (eseq.chop/chop-nth pads -1) :offset) (get (eseq.chop/chop-nth pads 17) :offset))))"
    ));
    assert_eq!(pads, Value::String("(16 3000 3000 45000 3000)".into()), "and the bank wraps both ways");
    // An explicit start and loop end need no source.
    h.clips_eval(&format!("(audio-clip-set! {t} {id} :start 1000 :loop (list 1000 9000))"));
    assert_eq!(chop(&mut h), format!("({t} {id} 0 8000)"));
}
