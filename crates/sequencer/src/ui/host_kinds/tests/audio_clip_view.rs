//! The Clip View of session audio clips (docs/audio-session-clips-spec.md
//! §7.1): with no arrangement region bound, the lower panel's audio clip
//! editor shows the audio track's session clip — the one launched or
//! clicked last — with its whole source as a waveform, and its warp edits
//! write back to the clip.

use super::views::{distro, widgets_with_prop};
use super::*;
use sequencer::sequencer::{AudioClipId, WarpMode};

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
    fn clip_view_widgets(&self) -> Vec<HashMap<String, Value>> {
        let mut keyed = Vec::new();
        widgets_with_prop(&self.buffer_tree("*piano-roll*").0, "key", &mut keyed);
        keyed
    }

    fn clip_view_has(&self, key: &str) -> bool {
        self.clip_view_widgets().iter().any(|widget| widget.get("key") == Some(&Value::String(key.to_string())))
    }

    /// Apply what Lisp queued, land clip decodes and re-render, until
    /// `source` is decoded (or a deadline passes).
    fn clip_view_settle(&mut self, source: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            self.drain();
            self.app.sync_audio_clips();
            if self.app.audio_clip_source_info(source).is_some() || std::time::Instant::now() > deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        self.app.sync_audio_track_playback();
        self.sync();
        self.show_all();
        self.drain();
        self.sync();
        self.show_all();
    }
}

fn num(value: Value) -> f64 {
    match value {
        Value::Number(n) => n,
        other => panic!("not a number: {other:?}"),
    }
}

#[test]
fn the_clip_view_shows_and_edits_an_audio_tracks_session_clip() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let loop_wav = write_wav(dir.path(), "loop.wav", 96_000);
    let hit_wav = write_wav(dir.path(), "hit.wav", 24_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();

    // A clip launched from Lisp (as Spores does): the track's Clip View
    // shows it once the lower panel edits the track.
    let first = num(h.eval(&format!(r#"(let ((id (audio-clip-ensure {t} "{loop_wav}" :name "Loop"))) (audio-clip-launch {t} id) id)"#)));
    // The user selects the audio track and opens the lower editor.
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&loop_wav);
    assert!(!h.clip_view_has("audio-clip-empty"), "a track with a session clip shows it, not the placeholder");
    assert!(h.clip_view_has("audio-clip-editor"), "the Clip View draws: {:?}", h.clip_view_widgets().iter().filter_map(|w| w.get("key").cloned()).collect::<Vec<_>>());
    let wave = h
        .clip_view_widgets()
        .into_iter()
        .find(|widget| widget.get("key") == Some(&Value::String("audio-clip-waveform".into())))
        .expect("the clip's waveform");
    let Some(Value::Map(buffer)) = wave.get("buffer") else { panic!("waveform buffer: {wave:?}") };
    let Value::String(registry_key) = buffer["registry-key"].borrow().clone() else { panic!("registry key") };
    let registered = eseqlisp::audio::sample::get_registered_sample(&registry_key).expect("the source's waveform is registered");
    assert!((registered.duration_seconds - 2.0).abs() < 1e-3, "the whole source draws: {}", registered.duration_seconds);
    // The loop brace is the whole two-second source.
    assert_eq!((wave.get("selection-start"), wave.get("selection-end")), (Some(&Value::Number(0.0)), Some(&Value::Number(2.0))));
    assert_eq!(num(h.eval(&format!("(get (eseq.audio-clip/session-clip (eseq.kinds/track {t})) :id)"))), first);

    // Clicking a mixer clip cell shows that clip.
    let second = num(h.eval(&format!(r#"(audio-clip-create {t} "{hit_wav}" :name "Hit")"#)));
    h.clip_view_settle(&loop_wav);
    // From another track, the click brings the editor to this track's clip.
    h.eval("(eseq.sequencer/select-track-for-edit (track 0))");
    h.clip_view_settle(&loop_wav);
    h.eval(&format!(
        "(eseq.mixer/launch-track-pattern (first (filter |c| (= c.pid {second}) (let ((x (eseq.kinds/track {t}))) x.cells))))"
    ));
    h.clip_view_settle(&hit_wav);
    assert_eq!(num(h.eval(&format!("(get (eseq.audio-clip/session-clip (eseq.kinds/track {t})) :id)"))), second);
    assert!(h.clip_view_has("audio-clip-waveform"));

    // Warp edits in the Clip View write back to the clip, and (stopped) to
    // the launch Play will start. (The click started the transport.)
    h.eval("(seq-set-playing false)");
    h.clip_view_settle(&hit_wav);
    h.eval(&format!("(eseq.audio-clip/set-clip-bpm! (eseq.audio-clip/session-clip (eseq.kinds/track {t})) 90)"));
    h.eval(&format!(r#"(eseq.audio-clip/set-clip-warp! (eseq.audio-clip/session-clip (eseq.kinds/track {t})) "repitch")"#));
    h.clip_view_settle(&hit_wav);
    let stable = h.app.audio_clip_track_id(t).unwrap();
    let clip = h.app.audio_clip_store().get(stable, AudioClipId(second as u64)).unwrap().clone();
    assert_eq!((clip.warp.sample_bpm, clip.warp.enabled, clip.warp.mode), (Some(90.0), true, WarpMode::Repitch));
    let launch = h.app.audio_clip_current_launch(t).unwrap();
    assert_eq!((launch.clip, launch.sample_bpm), (second as u64, 90.0));
    assert_eq!(num(h.eval(&format!("(get (eseq.audio-clip/session-clip (eseq.kinds/track {t})) :sample-bpm)"))), 90.0);
    assert!(h.clip_view_has("audio-clip-warp-mode"));
    // Warped, the ruler counts the clip's bars and beats; unwarped, time.
    let ruler = |h: &Harness| {
        let wave = h
            .clip_view_widgets()
            .into_iter()
            .find(|widget| widget.get("key") == Some(&Value::String("audio-clip-waveform".into())))
            .expect("the waveform");
        let Some(Value::Map(ruler)) = wave.get("time-ruler").cloned() else { panic!("time-ruler") };
        let mode = ruler["mode"].borrow().clone();
        let bpm = ruler.get("bpm").map(|bpm| bpm.borrow().clone());
        (mode, bpm)
    };
    assert_eq!(ruler(&h), (Value::Keyword("tempo".into()), Some(Value::Number(90.0))));
    h.eval(&format!(r#"(eseq.audio-clip/set-clip-warp! (eseq.audio-clip/session-clip (eseq.kinds/track {t})) "off")"#));
    h.clip_view_settle(&hit_wav);
    assert_eq!(ruler(&h).0, Value::Keyword("seconds".into()));
    h.eval(&format!(r#"(eseq.audio-clip/set-clip-warp! (eseq.audio-clip/session-clip (eseq.kinds/track {t})) "repitch")"#));
    h.clip_view_settle(&hit_wav);
    // Dragging the loop brace (a marker drag) writes the loop on release.
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :begin-marker-drag :marker :window))
           (eseq.audio-clip/waveform-action c (dict :type :set-selection :start 0.1 :end 0.3))
           (eseq.audio-clip/waveform-action c (dict :type :end-marker-drag)))"
    ));
    h.clip_view_settle(&hit_wav);
    let clip = h.app.audio_clip_store().get(stable, AudioClipId(second as u64)).unwrap().clone();
    assert_eq!((clip.loop_start, clip.loop_end, clip.looping), (4_800, 14_400, true));
}

/// Playing, the Clip View keeps drawing its clip's waveform, with the
/// playhead bound to the track's session position.
#[test]
fn the_clip_view_keeps_its_waveform_while_the_clip_plays() {
    use sequencer::audio::HeadlessPump;
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "loop.wav", 96_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();
    num(h.eval(&format!(r#"(let ((id (audio-clip-ensure {t} "{wav}" :name "Loop"))) (audio-clip-launch {t} id) id)"#)));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&wav);
    assert!(h.clip_view_has("audio-clip-waveform"), "stopped: the waveform draws");

    let sr = 48_000.0;
    let mut pump = HeadlessPump::new(
        h.app.graph.lg,
        h.shared.state.clone(),
        sr as u32,
        h.app.master_recorder.clone(),
        h.app.graph.bus_effect_runtime.clone(),
    );
    h.eval("(seq-set-playing true)");
    let block = pump.block_frames();
    let mut out = vec![0.0f32; block * 2];
    let t0 = std::time::Instant::now();
    let mut rendered = 0usize;
    for frame in 1..=60usize {
        let now = t0 + std::time::Duration::from_secs_f64(frame as f64 / 60.0);
        h.editor.runtime_mut().run_instance_ticks(now);
        h.drain();
        h.tick();
        h.show_all();
        h.drain();
        while rendered < (frame as f64 * sr / 60.0) as usize {
            pump.render(&mut out);
            rendered += block;
        }
    }
    let playing = h.eval(&format!("(get (eseq.audio-clip/session-clip (eseq.kinds/track {t})) :playing)"));
    let keys: Vec<_> = h.clip_view_widgets().iter().filter_map(|w| w.get("key").cloned()).collect();
    eprintln!("CLIPVIEW playing {playing:?} position {:?} keys {keys:?}", h.eval(&format!("(let ((x (eseq.kinds/track {t}))) x.session-position)")));
    assert_eq!(playing, Value::Bool(true), "the clip plays");
    assert!(h.clip_view_has("audio-clip-waveform"), "playing: the waveform still draws");

    // Beats' grain, fill and decay are the clip's: set, read back, shown.
    let clip = num(h.eval(&format!("(get (eseq.audio-clip/session-clip (eseq.kinds/track {t})) :id)")));
    h.eval(&format!("(audio-clip-set! {t} {clip} :preserve 4 :fill 1 :decay 0.3)"));
    assert_eq!(
        h.eval(&format!("(let ((x (first (audio-clips {t})))) (list x.preserve x.fill x.decay))")),
        h.eval("(list 4 1 0.30000001192092896)")
    );
    h.clip_view_settle(&wav);
    let preserve = h
        .clip_view_widgets()
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String("audio-clip-warp-preserve".into())))
        .expect("the Beats grain control");
    eprintln!("CLIPVIEW preserve widget {preserve:?}");
    assert!(format!("{preserve:?}").contains("1/16"), "the grain shows 1/16");
}

/// An audio track's clip area is Ableton's slot list: a slot per scene, and
/// a sample dropped on a slot becomes a clip in that scene (named after the
/// sample); the strip itself refuses samples.
#[test]
fn a_sample_dropped_on_an_audio_tracks_clip_slot_becomes_a_session_clip() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "Wurli Piano.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.sync();
    h.show_all();
    let slot = format!("audio-clip-slot-{t}-0");
    let keys = |h: &Harness| {
        let mut keyed = Vec::new();
        widgets_with_prop(&h.buffer_tree("*mixer*").0, "key", &mut keyed);
        keyed.into_iter().filter_map(|w| match w.get("key") { Some(Value::String(k)) => Some(k.clone()), _ => None }).collect::<Vec<_>>()
    };
    assert!(keys(&h).contains(&slot), "an empty slot per scene");
    assert_eq!(
        h.eval(&format!("(str (eseq.mixer/track-drop-types (eseq.kinds/track {t})))")),
        Value::String("(\"audio-effect\" \"midi-effect\" \"effect-instance\")".into()),
        "the strip refuses samples"
    );

    h.eval(&format!(
        r#"(eseq.mixer/drop-sample-in-clip-slot (eseq.kinds/track {t}) 0 nil (dict :payload (dict :path "{wav}" :label "Wurli Piano")))"#
    ));
    h.clip_view_settle(&wav);
    let stable = h.app.audio_clip_track_id(t).unwrap();
    let clips = h.app.audio_clip_store().clips(stable).to_vec();
    assert_eq!(clips.len(), 1, "the drop made a clip");
    assert_eq!((clips[0].name.as_str(), clips[0].slot), ("Wurli Piano", Some(0)));
    assert!(h.app.audio_clip_store().clips(stable).iter().all(|c| c.source.ends_with("Wurli Piano.wav") || !c.source.is_empty()));
    assert_eq!(h.eval(&format!("(get (first (get (let ((x (eseq.kinds/track {t}))) x.audio-session) :clips)) :scene)")), Value::Number(0.0));
    h.show_all();
    assert!(keys(&h).contains(&slot));
    // Dropping again on the same slot gives its clip the new sample in
    // place: same clip, still the launch Play starts.
    let first = clips[0].id;
    h.app.audio_clip_launch(t, Some(first), Default::default()).unwrap();
    h.eval(&format!(
        r#"(let ((x (eseq.kinds/track {t}))) (eseq.mixer/drop-sample-in-clip-slot x 0 (first (eseq.mixer/audio-session-clips x)) (dict :payload (dict :path "{wav}" :label "Again"))))"#
    ));
    h.clip_view_settle(&wav);
    let clips = h.app.audio_clip_store().clips(stable).to_vec();
    assert_eq!((clips.len(), clips[0].name.as_str(), clips[0].id), (1, "Again", first));
    assert_eq!(h.app.audio_clip_current_launch(t).map(|l| l.clip), Some(first.0), "the launch stays armed");
    // The slot shows the clip's name.
    h.show_all();
    let mut labelled = Vec::new();
    widgets_with_prop(&h.buffer_tree("*mixer*").0, "key", &mut labelled);
    let slot_widget = labelled
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String(slot.clone())))
        .expect("the slot");
    assert!(format!("{slot_widget:?}").contains("\"Again\""), "the slot names its clip");

    // A drop with no row (a sample given no slot) is an unplaced clip,
    // listed under the rows; no scene is added.
    let scenes = h.app.state.scene_count();
    h.eval(&format!(
        r#"(eseq.mixer/drop-in-clip-slot (eseq.kinds/track {t}) nil nil (dict :drag-type "sample" :payload (dict :path "{wav}" :label "Fresh")))"#
    ));
    h.clip_view_settle(&wav);
    assert_eq!(h.app.state.scene_count(), scenes, "no scene was added");
    let fresh = h.app.audio_clip_store().clips(stable).iter().find(|c| c.name == "Fresh").cloned().expect("the clip");
    assert_eq!(fresh.slot, None, "the clip is unplaced");
}

/// An audio clip slot's launch button plays the clip where it sits (it does
/// not move into the current scene's row) and starts a stopped transport;
/// dragging a clip's name moves it to another slot of its own or another
/// audio track, swapping with the clip there.
#[test]
fn audio_clip_slots_launch_in_place_and_move_by_drag() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    let u = h.app.add_audio_track().unwrap();
    h.eval(r#"(host-command "clone-pattern" (dict :idx 0))"#);
    h.eval(r#"(host-command "clone-pattern" (dict :idx 0))"#);
    h.drain();
    h.sync();
    let ids: Vec<u64> = ["A", "B", "C"]
        .iter()
        .enumerate()
        .map(|(row, name)| num(h.eval(&format!(r#"(audio-clip-create {t} "{wav}" :name "{name}" :scene {row})"#))) as u64)
        .collect();
    // No clip is selected yet, so none decodes on its own.
    assert_eq!(h.app.audio_clip_shown(t), None);
    h.eval(&format!(r#"(audio-clip-preload "{wav}")"#));
    h.clip_view_settle(&wav);
    let rows = |h: &Harness, track: usize| -> Vec<(u64, Option<usize>)> {
        let stable = h.app.audio_clip_track_id(track).unwrap();
        let mut rows: Vec<_> = h
            .app
            .audio_clip_store()
            .clips(stable)
            .iter()
            .map(|c| (c.id.0, c.slot))
            .collect();
        rows.sort();
        rows
    };
    assert_eq!(rows(&h, t), vec![(ids[0], Some(0)), (ids[1], Some(1)), (ids[2], Some(2))]);
    assert!(!h.app.state.is_playing());

    // Launch C (row 2) from the stopped transport while scene 0 is current.
    h.eval(&format!(
        "(eseq.mixer/launch-track-pattern (first (filter |c| (= c.pid {}) (let ((x (eseq.kinds/track {t}))) x.cells))))",
        ids[2]
    ));
    h.clip_view_settle(&wav);
    assert_eq!(rows(&h, t), vec![(ids[0], Some(0)), (ids[1], Some(1)), (ids[2], Some(2))], "launching moves no clip");
    assert!(h.app.state.is_playing(), "the launch started the transport");
    assert_eq!(h.app.audio_clip_current_launch(t).map(|l| l.clip), Some(ids[2]));
    assert_eq!(h.app.audio_clip_shown(t), Some(AudioClipId(ids[2])), "the launched clip shows in the Clip View");

    // Clicking B's name, from another track's editor, shows B in the
    // lower panel's Clip View; the name is the clip's drag handle.
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(eseq.sequencer/select-track-for-edit (track 0))");
    h.clip_view_settle(&wav);
    let mut keyed = Vec::new();
    widgets_with_prop(&h.buffer_tree("*mixer*").0, "key", &mut keyed);
    let name = keyed
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String(format!("audio-clip-slot-{t}-1-name"))))
        .expect("B's name");
    assert_eq!(name.get("drag-type"), Some(&Value::String("audio-clip".into())));
    let on_click = name.get("on-click").cloned().expect("on-click");
    h.editor.runtime_mut().invoke(on_click, vec![Value::Nil]).expect("click");
    h.clip_view_settle(&wav);
    assert_eq!(h.app.audio_clip_shown(t), Some(AudioClipId(ids[1])));
    assert_eq!(h.eval("(let ((x eseq.kinds/selection)) (let ((s x.track)) s.index))"), Value::Number(t as f64));
    assert_eq!(num(h.eval(&format!("(get (eseq.audio-clip/session-clip (eseq.kinds/track {t})) :id)"))), ids[1] as f64);
    assert!(h.clip_view_has("audio-clip-editor"), "the lower panel shows the Clip View");

    // C dragged onto A's slot: they swap.
    let drag = |h: &mut Harness, from: usize, id: u64, to: usize, row: &str| {
        h.eval(&format!(
            r#"(eseq.mixer/drop-in-clip-slot (eseq.kinds/track {to}) {row} nil (dict :drag-type "audio-clip" :payload (dict :track {from} :id {id})))"#
        ));
        h.clip_view_settle(&wav);
    };
    drag(&mut h, t, ids[2], t, "0");
    assert_eq!(rows(&h, t), vec![(ids[0], Some(2)), (ids[1], Some(1)), (ids[2], Some(0))]);
    // B dragged to the other track's row 1.
    drag(&mut h, t, ids[1], u, "1");
    assert_eq!(rows(&h, t), vec![(ids[0], Some(2)), (ids[2], Some(0))]);
    assert_eq!(rows(&h, u), vec![(ids[1], Some(1))]);
    assert_eq!(h.app.audio_clip_shown(u), Some(AudioClipId(ids[1])));
    // One clip is selected across the tracks: B, now u's.
    assert_eq!(h.app.audio_clip_shown(t), None);
    // Clicking an empty slot (t's row 1, B's old place) selects none, and
    // the Clip View says so.
    h.show_all();
    let mut keyed = Vec::new();
    widgets_with_prop(&h.buffer_tree("*mixer*").0, "key", &mut keyed);
    let empty = keyed
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String(format!("audio-clip-slot-{t}-1"))))
        .expect("the empty slot");
    let on_click = empty.get("on-click").cloned().expect("on-click");
    h.editor.runtime_mut().invoke(on_click, vec![Value::Nil]).expect("click");
    h.clip_view_settle(&wav);
    assert_eq!(h.app.audio_clip_selection(), None);
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {u}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {u})"));
    h.clip_view_settle(&wav);
    assert!(h.clip_view_has("audio-clip-empty"), "No clip selected");

    // Dropped below the slots, a clip leaves its scene row.
    drag(&mut h, u, ids[1], u, "nil");
    assert_eq!(rows(&h, u), vec![(ids[1], None)]);
}

/// Dragging the strips' internal separator reallocates height between the
/// clips+sends region above and the meter section below without resizing the
/// outer *mixer* tile, and the project saves the meter-section height.
#[test]
fn dragging_the_mixer_divider_resizes_the_clip_area_and_saves_it() {
    let mut h = distro();
    let t = h.app.add_audio_track().unwrap();
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.sync();
    h.show_all();
    let saved_meter = |h: &mut Harness| num(h.eval("(eseq.seq-core-state/effective-meter-section-height)"));
    let live_meter = |h: &mut Harness| num(h.eval("(eseq.mixer/meter-section-height)"));
    let before = saved_meter(&mut h);
    let mut keyed = Vec::new();
    widgets_with_prop(&h.buffer_tree("*mixer*").0, "key", &mut keyed);
    let split = keyed
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String(format!("mixer-clip-split-{t}"))))
        .expect("the divider");
    let down = split.get("on-mouse-down").cloned().expect("on-mouse-down");
    let drag = split.get("on-drag").cloned().expect("on-drag");
    let up = split.get("on-mouse-up").cloned().expect("on-mouse-up");
    let at = |h: &mut Harness, row: f64| h.eval(&format!("(dict :row {row} :col 3)"));
    let e = at(&mut h, 10.0);
    h.editor.runtime_mut().invoke(down, vec![e]).expect("down");
    // Dragging DOWN shrinks the meter section (giving more room to clips above);
    // dragging UP grows it. Project state commits on release.
    for (row, expected_delta) in [(11.5, -1.5), (12.8, -2.8), (9.0, 1.0)] {
        let e = at(&mut h, row);
        h.editor.runtime_mut().invoke(drag.clone(), vec![e]).expect("drag");
        h.sync();
        h.show_all();
        assert!(
            (live_meter(&mut h) - (before + expected_delta)).abs() < 0.05,
            "{row}: live meter={}, expected={}",
            live_meter(&mut h),
            before + expected_delta
        );
        assert_eq!(saved_meter(&mut h), before, "project state waits for release");
    }
    let e = at(&mut h, 9.0);
    h.editor.runtime_mut().invoke(up, vec![e]).expect("up");
    assert!((saved_meter(&mut h) - (before + 1.0)).abs() < 0.05, "release keeps the last meter height");
    assert!((live_meter(&mut h) - (before + 1.0)).abs() < 0.05);
    // Saved with the project, and a project without it goes back to the knob.
    let saved = h.eval("(str (eseq.views/saved-state))");
    let Value::String(saved) = saved else { panic!("saved state") };
    assert!(saved.contains("eseq.mixer.meter-height"), "{saved}");
    h.eval("(run-hook eseq.views/restore-extras-hook)");
    h.eval("(set! eseq.views/opened-extras (list))");
    h.eval("(run-hook eseq.views/restore-extras-hook)");
    assert_eq!(saved_meter(&mut h), before);
}

/// Dragged far down, the internal separator shrinks the meter section all the
/// way down to its compact Ableton floor (`meter-section-min`, tiny meter +
/// shrunken mute/solo/arm); dragged far up, it leaves room for the clips
/// sliver inside the *mixer* tile without resizing the tile.
#[test]
fn the_mixer_divider_stops_before_the_meters_leave_the_strips() {
    let mut h = distro();
    let t = h.app.add_audio_track().unwrap();
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.sync();
    h.show_all();
    h.eval(r#"(set! eseq.mixer/tile-rows (lambda (b) (if (= b "*mixer*") 16 nil)))"#);
    let mut keyed = Vec::new();
    widgets_with_prop(&h.buffer_tree("*mixer*").0, "key", &mut keyed);
    let split = keyed
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String(format!("mixer-clip-split-{t}"))))
        .expect("the divider");
    let at = |h: &mut Harness, row: f64| h.eval(&format!("(dict :row {row} :col 3)"));

    // Far down -> clamps cleanly at meter-section-min (compact tiny meter + shrunken M/S/R).
    let e = at(&mut h, 10.0);
    h.editor.runtime_mut().invoke(split.get("on-mouse-down").cloned().unwrap(), vec![e]).expect("down");
    let e = at(&mut h, 200.0);
    h.editor.runtime_mut().invoke(split.get("on-drag").cloned().unwrap(), vec![e]).expect("drag");
    let e = at(&mut h, 200.0);
    h.editor.runtime_mut().invoke(split.get("on-mouse-up").cloned().unwrap(), vec![e]).expect("up");
    h.sync();
    h.show_all();
    let min_h = num(h.eval("eseq.mixer/meter-section-min"));
    let down_h = num(h.eval("(eseq.seq-core-state/effective-meter-section-height)"));
    assert!((down_h - min_h).abs() < 0.05, "dragging far down stops at compact floor {min_h}, got {down_h}");

    // Far up -> clamps cleanly inside the 16-row mixer tile (leaving room for clips + chrome).
    let e = at(&mut h, 10.0);
    h.editor.runtime_mut().invoke(split.get("on-mouse-down").cloned().unwrap(), vec![e]).expect("down");
    let e = at(&mut h, -200.0);
    h.editor.runtime_mut().invoke(split.get("on-drag").cloned().unwrap(), vec![e]).expect("drag");
    let e = at(&mut h, -200.0);
    h.editor.runtime_mut().invoke(split.get("on-mouse-up").cloned().unwrap(), vec![e]).expect("up");
    h.sync();
    h.show_all();
    let up_h = num(h.eval("(eseq.seq-core-state/effective-meter-section-height)"));
    let room_max = num(h.eval("(eseq.mixer/meter-section-room-max)"));
    assert!((up_h - room_max).abs() < 0.05, "dragging far up stops at room max {room_max}, got {up_h}");
    assert!(up_h < 16.0 && up_h >= 10.0, "leaves room for clips + badge inside 16-row mixer: {up_h}");
}

/// An audio track's slot rows are not the project's scenes: with one scene
/// they still fill the list, and go on past the last clip. The slots' menu
/// copies a clip and pastes it into another audio track's empty slot (the
/// row past the scenes), and duplicates a clip into the row under it.
#[test]
fn audio_clip_slots_fill_the_list_and_their_menu_copies_pastes_and_duplicates() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    let u = h.app.add_audio_track().unwrap();
    h.drain();
    h.sync();
    assert_eq!(h.app.state.scene_count(), 1);
    let rows = |h: &mut Harness, height: f64| -> Vec<f64> {
        let Value::List(rows) = h.eval(&format!("(eseq.mixer/audio-slot-rows {height} 1)")) else {
            panic!("rows")
        };
        rows.iter().map(|row| num(row.borrow().clone())).collect()
    };
    // 10 cells of 1.38-cell slots (a slot and its gap): 8 rows, from the
    // one scene's row 0.
    assert_eq!(rows(&mut h, 10.0), (0..8).map(f64::from).collect::<Vec<_>>());
    // A clip in u's row 12 makes room for it and one empty row under it,
    // in every audio track's list (they scroll together).
    let far = num(h.eval(&format!(r#"(audio-clip-create {u} "{wav}" :name "Far" :scene 12)"#))) as u64;
    h.drain();
    h.sync();
    assert_eq!(rows(&mut h, 10.0).last().copied(), Some(13.0));
    h.eval(&format!("(audio-clip-delete! {u} {far})"));
    h.drain();
    h.sync();

    let a = num(h.eval(&format!(r#"(audio-clip-create {t} "{wav}" :name "A" :scene 0)"#))) as u64;
    h.drain();
    h.sync();
    let clip = format!("(first (get (let ((x (eseq.kinds/track {t}))) x.audio-session) :clips))");
    let menu = |h: &mut Harness, track: usize, row: usize, clip: &str| {
        h.eval(&format!(
            "(eseq.mixer/open-audio-clip-menu (dict :at nil) (eseq.kinds/track {track}) {row} {clip})"
        ));
        assert_eq!(h.eval("(let ((m eseq.mixer/audio-clip-menu)) m.open)"), Value::Bool(true));
    };
    // Run a menu item's own action (eseq.mixer/<name>) as its item does.
    let act = |h: &mut Harness, name: &str| {
        h.eval(&format!("((eseq.mixer/audio-clip-menu-action eseq.mixer/{name}) nil)"));
        h.drain();
        h.sync();
    };
    // Copy from t's clip, paste into u's row 5 (no scene there).
    menu(&mut h, t, 0, &clip);
    act(&mut h, "copy-audio-clip");
    assert_eq!(h.eval("(let ((m eseq.mixer/audio-clip-menu)) m.open)"), Value::Bool(false));
    menu(&mut h, u, 5, "nil");
    act(&mut h, "paste-audio-clip");
    let slots = |h: &Harness, track: usize| -> Vec<(String, Option<usize>)> {
        let stable = h.app.audio_clip_track_id(track).unwrap();
        h.app.audio_clip_store().clips(stable).iter().map(|c| (c.name.clone(), c.slot)).collect()
    };
    assert_eq!(slots(&h, u), vec![("A".to_string(), Some(5))]);
    assert_eq!(h.app.state.scene_count(), 1, "no scene was added");
    // Duplicate t's clip: the copy lands in row 1.
    menu(&mut h, t, 0, &clip);
    act(&mut h, "duplicate-audio-clip");
    assert_eq!(slots(&h, t), vec![("A".to_string(), Some(0)), ("A".to_string(), Some(1))]);
    assert_eq!(h.app.audio_clip_store().clips(h.app.audio_clip_track_id(t).unwrap())[0].id.0, a);
    // Delete, from the menu on u's pasted clip.
    let pasted = format!("(first (get (let ((x (eseq.kinds/track {u}))) x.audio-session) :clips))");
    menu(&mut h, u, 5, &pasted);
    act(&mut h, "delete-audio-clip");
    assert!(slots(&h, u).is_empty());
}

#[test]
fn warp_markers_set_from_lisp_bend_the_clip_views_ruler_and_fields() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    // 4 s at 48 kHz.
    let wav = write_wav(dir.path(), "two-bars.wav", 192_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();
    let id = num(h.eval(&format!(r#"(audio-clip-create {t} "{wav}" :name "Loop")"#)));
    h.eval(&format!("(audio-clip-select! {t} {id})"));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&wav);
    // 120 BPM; bar 1 plays the first 2 s, and bar 2's four beats squeeze
    // the next 1.5 s (160 BPM).
    h.eval(&format!(
        "(audio-clip-set! {t} {id} :sample-bpm 120 :warp :beats :anchor 0
           :warp-marker-frames '((0 0) (96000 4) (168000 8)))"
    ));
    h.clip_view_settle(&wav);
    let stable = h.app.audio_clip_track_id(t).unwrap();
    let clip = h.app.audio_clip_store().get(stable, AudioClipId(id as u64)).unwrap().clone();
    assert_eq!(clip.warp.markers.len(), 3);
    assert_eq!(clip.warp.markers[2].frame, 168_000.0);
    let c = format!("(eseq.audio-clip/session-clip (eseq.kinds/track {t}))");
    // Published in seconds.
    assert_eq!(num(h.eval(&format!("(nth (nth (get {c} :warp-markers) 2) 0)"))), 3.5);
    // The waveform stretches the audio through them onto an even grid.
    let wave = h
        .clip_view_widgets()
        .into_iter()
        .find(|widget| widget.get("key") == Some(&Value::String("audio-clip-waveform".into())))
        .expect("the waveform");
    let Some(Value::List(markers)) = wave.get("warp-markers").cloned() else { panic!("waveform warp-markers") };
    assert_eq!(markers.len(), 3);
    // The view spans the clip's beats: 8 beats to 3.5 s plus the half
    // second after at the sample's own 120 BPM (1 beat), at the ruler's
    // 0.5 s a beat.
    let total = num(h.eval(&format!("(eseq.audio-clip/clip-view-duration {c})")));
    assert!((total - 9.0 * 0.5).abs() < 1e-9, "{total}");
    // The transport fields count through the markers: 2.75 s is bar 2
    // beat 3 (sixteenth 24), and bar 2 beat 3 is 2.75 s again.
    assert_eq!(num(h.eval(&format!("(eseq.audio-clip/clip-sixteenths {c} 2.75)"))), 24.0);
    assert_eq!(num(h.eval(&format!("(eseq.audio-clip/sixteenths-seconds {c} 24)"))), 2.75);
    // Moving a loop of bar 1 to start at bar 2 keeps it a bar: 1.5 s there.
    assert_eq!(num(h.eval(&format!("(eseq.audio-clip/moved-loop-end {c} 2 0 2)"))), 3.5);
    // An empty list clears them.
    h.eval(&format!("(audio-clip-set! {t} {id} :warp-marker-frames '())"));
    h.clip_view_settle(&wav);
    assert!(h.app.audio_clip_store().get(stable, AudioClipId(id as u64)).unwrap().warp.markers.is_empty());
    assert_eq!(num(h.eval(&format!("(eseq.audio-clip/clip-sixteenths {c} 2.75)"))), 22.0, "back to 120 BPM");
}

#[test]
fn the_clip_views_strip_adds_drags_and_deletes_warp_markers() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    // 4 s at 48 kHz: two bars at 120 BPM.
    let wav = write_wav(dir.path(), "two-bars.wav", 192_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();
    let id = num(h.eval(&format!(r#"(audio-clip-create {t} "{wav}" :name "Loop")"#)));
    h.eval(&format!("(audio-clip-set! {t} {id} :sample-bpm 120 :warp :beats :anchor 0)"));
    h.eval(&format!("(audio-clip-select! {t} {id})"));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&wav);
    let stable = h.app.audio_clip_track_id(t).unwrap();
    let markers = |h: &Harness| -> Vec<(f64, f64)> {
        let clip = h.app.audio_clip_store().get(stable, AudioClipId(id as u64)).unwrap().clone();
        clip.warp.markers.iter().map(|m| (m.frame, m.beat)).collect()
    };
    let act = |h: &mut Harness, event: &str| {
        h.eval(&format!(
            "(eseq.audio-clip/waveform-action (eseq.audio-clip/shown-markers (eseq.audio-clip/session-clip (eseq.kinds/track {t}))) {event})"
        ));
        h.clip_view_settle(&wav);
    };
    // The strip is the warp marker strip: the waveform gets the (empty)
    // marker list.
    let wave_prop = |h: &Harness, key: &str| {
        h.clip_view_widgets()
            .into_iter()
            .find(|widget| widget.get("key") == Some(&Value::String("audio-clip-waveform".into())))
            .expect("the waveform")
            .get(key)
            .cloned()
    };
    assert_eq!(wave_prop(&h, "warp-markers"), Some(Value::List(Vec::new())));
    // The first marker (beat 4, at 2 s) brings one at 1.1.1 on the anchor.
    act(&mut h, "(dict :type :add-warp-marker :time 2.0 :beat 4)");
    assert_eq!(markers(&h), vec![(0.0, 0.0), (96_000.0, 4.0)]);
    // A drag previews without writing, and the release writes once.
    act(&mut h, "(dict :type :move-warp-marker :index 1 :beat 3)");
    assert_eq!(markers(&h), vec![(0.0, 0.0), (96_000.0, 4.0)], "the drag only previews");
    let Some(Value::List(shown)) = wave_prop(&h, "warp-markers") else { panic!("shown markers") };
    let Value::List(moved) = shown[1].borrow().clone() else { panic!("marker") };
    assert_eq!((moved[0].borrow().clone(), moved[1].borrow().clone()), (Value::Number(2.0), Value::Number(3.0)));
    act(&mut h, "(dict :type :end-warp-marker-drag)");
    assert_eq!(markers(&h), vec![(0.0, 0.0), (96_000.0, 3.0)]);
    // A drag past a neighbour stops short of it.
    act(&mut h, "(dict :type :move-warp-marker :index 1 :beat -2)");
    act(&mut h, "(dict :type :end-warp-marker-drag)");
    assert_eq!(markers(&h)[1].1, 1.0 / 128.0);
    // Sliding moves the audio under a fixed beat.
    act(&mut h, "(dict :type :move-warp-marker :index 1 :source 1.5)");
    act(&mut h, "(dict :type :end-warp-marker-drag)");
    assert_eq!(markers(&h)[1], (72_000.0, 1.0 / 128.0));
    // Deleting leaves the 1.1.1 marker.
    act(&mut h, "(dict :type :delete-warp-marker :index 1)");
    assert_eq!(markers(&h), vec![(0.0, 0.0)]);
}

/// Ableton keeps a warped clip's loop on its bars while markers move: a
/// marker edit moves the loop's source frames so its beats stay, and the
/// view does not refit.
#[test]
fn moving_a_warp_marker_keeps_the_loop_on_its_beats_and_the_view_still() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "two-bars.wav", 192_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();
    let id = num(h.eval(&format!(r#"(audio-clip-create {t} "{wav}" :name "Loop")"#)));
    // 120 BPM, a loop over the first 3 s (beats 0..6).
    h.eval(&format!(
        "(audio-clip-set! {t} {id} :sample-bpm 120 :warp :beats :anchor 0 :loop '(0 144000)
           :warp-marker-frames '((0 0) (96000 4)))"
    ));
    h.eval(&format!("(audio-clip-select! {t} {id})"));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&wav);
    let c = format!("(eseq.audio-clip/session-clip (eseq.kinds/track {t}))");
    h.eval(&format!("(eseq.audio-clip/adopt-clip-view! {c})"));
    let view = |h: &mut Harness| {
        (num(h.eval(&format!("(eseq.audio-clip/clip-view-start {c})"))), num(h.eval(&format!("(eseq.audio-clip/clip-view-duration {c})"))))
    };
    let before = view(&mut h);
    // The last marker to beat 5: after it the audio plays at its own 120
    // BPM again, so beat 6 (the loop's end) is 0.5 s on, at 2.5 s.
    for event in ["(dict :type :move-warp-marker :index 1 :beat 5)", "(dict :type :end-warp-marker-drag)"] {
        h.eval(&format!("(eseq.audio-clip/waveform-action (eseq.audio-clip/shown-markers {c}) {event})"));
        h.clip_view_settle(&wav);
    }
    let stable = h.app.audio_clip_track_id(t).unwrap();
    let clip = h.app.audio_clip_store().get(stable, AudioClipId(id as u64)).unwrap().clone();
    assert_eq!(clip.warp.markers[1].beat, 5.0);
    assert_eq!((clip.loop_start, clip.loop_end, clip.looping), (0, 120_000, true), "the loop keeps beats 0..6");
    assert_eq!(view(&mut h), before, "the view stays where it was");

    // A..E a beat apart: C dragged most of the way to D leaves D, E and
    // the loop's source frames alone.
    h.eval(&format!(
        "(audio-clip-set! {t} {id} :loop '(0 115200) :warp-marker-frames '((0 0) (24000 1) (48000 2) (72000 3) (96000 4)))"
    ));
    h.clip_view_settle(&wav);
    for event in ["(dict :type :move-warp-marker :index 2 :beat 2.8)", "(dict :type :end-warp-marker-drag)"] {
        h.eval(&format!("(eseq.audio-clip/waveform-action (eseq.audio-clip/shown-markers {c}) {event})"));
        h.clip_view_settle(&wav);
    }
    let clip = h.app.audio_clip_store().get(stable, AudioClipId(id as u64)).unwrap().clone();
    let markers: Vec<(f64, f64)> = clip.warp.markers.iter().map(|m| (m.frame, m.beat)).collect();
    assert_eq!(markers, [(0.0, 0.0), (24_000.0, 1.0), (48_000.0, 2.8), (72_000.0, 3.0), (96_000.0, 4.0)]);
    assert_eq!((clip.loop_start, clip.loop_end), (0, 115_200), "the loop past E is untouched");
}

/// Ableton's red sixteenth: a warped loop whose length is between
/// sixteenths shows the rounded sixteenth in red, and on one it doesn't.
#[test]
fn a_loop_length_between_sixteenths_reddens_its_sixteenth() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    // 4 s at 48 kHz: at 120 BPM a sixteenth is 6 000 frames.
    let wav = write_wav(dir.path(), "two-bars.wav", 192_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();
    let id = num(h.eval(&format!(r#"(audio-clip-create {t} "{wav}" :name "Loop")"#)));
    h.eval(&format!("(audio-clip-select! {t} {id})"));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&wav);
    let sixteenth_color = |h: &mut Harness, loop_end: u64| {
        h.eval(&format!("(audio-clip-set! {t} {id} :sample-bpm 120 :warp :beats :anchor 0 :loop '(0 {loop_end}))"));
        h.clip_view_settle(&wav);
        let field = h
            .clip_view_widgets()
            .into_iter()
            .find(|widget| widget.get("key") == Some(&Value::String("audio-clip-loop-length-sixteenth".into())))
            .expect("the length's sixteenth");
        field.get("text-color").cloned()
    };
    assert_eq!(sixteenth_color(&mut h, 96_000), Some(Value::Nil), "a bar: on the grid");
    assert_eq!(sixteenth_color(&mut h, 96_600), Some(Value::Keyword("red".into())), "a tenth of a sixteenth past it");

    // From a start half a sixteenth off the grid, typing the length's
    // sixteenth makes the length whole sixteenths from that start, so it
    // is no longer red (its end is off the grid with the start).
    h.eval(&format!("(audio-clip-set! {t} {id} :loop '(3000 99600))"));
    h.clip_view_settle(&wav);
    let field = h
        .clip_view_widgets()
        .into_iter()
        .find(|widget| widget.get("key") == Some(&Value::String("audio-clip-loop-length-sixteenth".into())))
        .expect("the length's sixteenth");
    assert_eq!(field.get("text-color"), Some(&Value::Keyword("red".into())));
    let on_change = field.get("on-change").cloned().expect("on-change");
    h.editor.runtime_mut().invoke(on_change, vec![Value::Number(0.0)]).expect("type 0");
    h.clip_view_settle(&wav);
    let stable = h.app.audio_clip_track_id(t).unwrap();
    let clip = h.app.audio_clip_store().get(stable, AudioClipId(id as u64)).unwrap().clone();
    assert_eq!((clip.loop_start, clip.loop_end), (3_000, 99_000), "a bar from the start");
    let field = h
        .clip_view_widgets()
        .into_iter()
        .find(|widget| widget.get("key") == Some(&Value::String("audio-clip-loop-length-sixteenth".into())))
        .expect("the length's sixteenth");
    assert_eq!(field.get("text-color"), Some(&Value::Nil), "whole sixteenths now");
}

/// The session panel's Clip and Warp sections fold like Ableton's: a click
/// on the header hides the section's fields and keeps the header; another
/// brings them back.
#[test]
fn the_clip_and_warp_sections_fold_from_their_headers() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "two-bars.wav", 192_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();
    let id = num(h.eval(&format!(r#"(audio-clip-create {t} "{wav}" :name "Loop")"#)));
    h.eval(&format!("(audio-clip-set! {t} {id} :sample-bpm 120 :warp :beats :anchor 0)"));
    h.eval(&format!("(audio-clip-select! {t} {id})"));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&wav);
    let click = |h: &mut Harness, key: &str| {
        let header = h
            .clip_view_widgets()
            .into_iter()
            .find(|widget| widget.get("key") == Some(&Value::String(key.into())))
            .expect("the header");
        let on_click = header.get("on-click").cloned().expect("on-click");
        h.editor.runtime_mut().invoke(on_click, vec![Value::Nil, Value::Nil, Value::Nil]).expect("click");
        h.clip_view_settle(&wav);
    };
    for (header, field) in [("audio-clip-clip-label", "audio-clip-start"), ("audio-clip-warp-label", "audio-clip-warp-mode")] {
        assert!(h.clip_view_has(field), "{field} shows while open");
        click(&mut h, header);
        assert!(!h.clip_view_has(field), "{field} folds away");
        assert!(h.clip_view_has(header), "{header} stays");
        click(&mut h, header);
        assert!(h.clip_view_has(field), "{field} opens again");
    }
}

/// A session clip playing on an audio track overrides its arrangement
/// regions: the track reads as latched (its regions dim, its header's
/// return button lights), and that button, or the arrangement's Back to
/// Arrangement, stops the clip so the regions play again.
#[test]
fn a_session_clip_lights_the_tracks_return_button_and_it_hands_the_track_back() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let t = h.app.add_audio_track().unwrap();
    h.settle();
    let clip = h.app.audio_clip_create(t, &wav, "Loop", None, None).unwrap();
    let launch = |h: &mut Harness| {
        h.app
            .audio_clip_launch(t, Some(clip), sequencer::app::audio_clips::ClipLaunchOptions::now())
            .unwrap();
        h.settle();
    };
    let latched = |h: &mut Harness| h.eval_all(&format!("(let ((x (track {t}))) x.latched)"));
    let playing = |h: &Harness| h.app.audio_clip_current_launch(t).is_some_and(|l| l.clip != 0);
    let click = |h: &mut Harness, key: &str| {
        let mut keyed = Vec::new();
        widgets_with_prop(&h.buffer_tree("*arrangement*").0, "key", &mut keyed);
        let button = keyed
            .into_iter()
            .find(|w| w.get("key") == Some(&Value::String(key.to_string())))
            .unwrap_or_else(|| panic!("{key} in the arrangement"));
        let on_click = button.get("on-click").cloned().expect("on-click");
        h.editor.runtime_mut().invoke(on_click, vec![Value::Nil]).expect("click");
        h.settle();
    };
    assert_eq!(latched(&mut h), Value::Bool(false));
    launch(&mut h);
    assert_eq!(latched(&mut h), Value::Bool(true), "the clip overrides the regions");
    let manual_latch = |h: &mut Harness| h.eval("(import eseq.kinds :refer (song)) song.manual-latch");
    assert_eq!(manual_latch(&mut h), Value::Bool(true), "Back to Arrangement lights");
    click(&mut h, &format!("back-to-song-{t}"));
    assert!(!playing(&h), "the track's button stops its clip");
    assert_eq!(latched(&mut h), Value::Bool(false));
    launch(&mut h);
    click(&mut h, "arr-back-to-arrangement");
    assert!(!playing(&h), "Back to Arrangement stops it too");
    assert_eq!(manual_latch(&mut h), Value::Bool(false));
}

#[test]
fn session_clip_view_sculpting_toolbar_wet_stamp_edits_drawer_and_group_resample_pick_ui() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let loop_wav = write_wav(dir.path(), "vocal.wav", 96_000);
    let kick_wav = write_wav(dir.path(), "kick.wav", 24_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();

    let vocal = num(h.eval(&format!(r#"(audio-clip-create {t} "{loop_wav}" :name "Vocal" :scene 0)"#)));
    let kick = num(h.eval(&format!(r#"(audio-clip-create {t} "{kick_wav}" :name "Kick" :scene 1)"#)));
    h.eval(&format!("(audio-clip-select! {t} {kick})"));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&kick_wav);

    // Reserved 1-row toolbar is always present in default state (zero layout shift),
    // and Edits drawer starts collapsed.
    assert!(h.clip_view_has("audio-clip-toolbar"));
    assert!(h.clip_view_has("audio-clip-default-bar"));
    assert!(h.clip_view_has("audio-clip-snap-mode"));
    assert!(h.clip_view_has("audio-clip-bake-next"));
    assert!(h.clip_view_has("audio-clip-edits-label"));
    assert!(!h.clip_view_has("audio-clip-edits-empty"), "Edits drawer starts collapsed");

    // Select a range on Kick and press Cmd+C -> copies slice into Slice Clipboard!
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :end-range :start 0.0 :end 0.25))
           (eseq.audio-clip/region-copy-key))"
    ));
    h.clip_view_settle(&kick_wav);
    assert!(h.app.audio_clip_has_slice_clipboard(), "Cmd+C on session clip range copies slice");

    // Switch to Vocal clip and enter Wet-Stamp Paste-Mix via Cmd+Shift+V.
    h.eval(&format!("(audio-clip-select! {t} {vocal})"));
    h.clip_view_settle(&loop_wav);
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :set-cursor :time 0.5))
           (eseq.audio-clip/region-paste-mix-key))"
    ));
    h.clip_view_settle(&loop_wav);

    // Reserved toolbar transformed cleanly into the Wet-Stamp staging bar + :stamp-overlay set!
    assert!(h.clip_view_has("audio-clip-toolbar"));
    assert!(h.clip_view_has("audio-clip-stamp-bar"));
    assert!(h.clip_view_has("audio-clip-stamp-gain"));
    assert!(h.clip_view_has("audio-clip-stamp-pitch"));
    assert!(h.clip_view_has("audio-clip-stamp-commit"));
    let wave = h
        .clip_view_widgets()
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String("audio-clip-waveform".into())))
        .expect("waveform");
    assert!(matches!(wave.get("stamp-overlay"), Some(Value::Map(_))), "waveform receives :stamp-overlay");

    // Helper: assert every listed key has a finite, nonzero measured layout rect.
    let assert_rects = |h: &mut Harness, buffer: &str, keys: &[&str]| {
        h.editor.set_layout_viewport(200, 45);
        h.editor.switch_active_tile_to_buffer_named(buffer);
        let layout = h.editor.widget_layout().unwrap_or_else(|| panic!("{buffer} widget layout"));
        fn walk(node: &eseqlisp::layout::LayoutNode, key: &str) -> Option<eseqlisp::layout::Rect> {
            if node.props.get("key") == Some(&Value::String(key.to_string())) {
                return Some(node.rect);
            }
            for child in &node.children {
                if let Some(r) = walk(child, key) {
                    return Some(r);
                }
            }
            None
        }
        for key in keys {
            let r = walk(&layout, key).unwrap_or_else(|| panic!("{buffer} layout node missing for key {key}"));
            assert!(
                r.width.is_finite() && r.width > 0.0 && r.height.is_finite() && r.height > 0.0,
                "{buffer} {key} must have finite nonzero rect, got {r:?}"
            );
        }
    };

    // Wet-Stamp staging toolbar controls & waveform all measure finite nonzero rects.
    assert_rects(
        &mut h,
        "*piano-roll*",
        &[
            "audio-clip-toolbar",
            "audio-clip-stamp-bar",
            "audio-clip-stamp-gain",
            "audio-clip-stamp-pitch",
            "audio-clip-stamp-in",
            "audio-clip-stamp-len",
            "audio-clip-stamp-commit",
            "audio-clip-waveform",
        ],
    );

    // Commit stamp via :commit-stamp action -> toolbar returns to default bar, Edits count is non-zero.
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :commit-stamp)))"
    ));
    h.clip_view_settle(&loop_wav);
    assert!(h.clip_view_has("audio-clip-default-bar"));
    assert!(!h.clip_view_has("audio-clip-stamp-bar"));

    // Unfold Edits drawer via its fold header -> committed edit row renders with bypass & delete controls.
    let header = h
        .clip_view_widgets()
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String("audio-clip-edits-label".into())))
        .expect("audio-clip-edits-label");
    let on_click = header.get("on-click").cloned().expect("edits fold on-click");
    h.editor.runtime_mut().invoke(on_click, vec![Value::Nil, Value::Nil, Value::Nil]).expect("click edits header");
    h.clip_view_settle(&loop_wav);
    assert!(h.clip_view_has("audio-clip-edits-undo"));
    assert!(h.clip_view_has("audio-clip-edits-bake"));

    // Verify finite, nonzero measured layout rects for default toolbar, waveform, and Edits controls.
    assert_rects(
        &mut h,
        "*piano-roll*",
        &[
            "audio-clip-toolbar",
            "audio-clip-default-bar",
            "audio-clip-waveform",
            "audio-clip-edits-undo",
            "audio-clip-edits-bake",
        ],
    );

    // Right-click waveform body outside any range moves the cursor there and opens the context menu cleanly.
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :context-menu :time 0.75 :in-range false :at (dict :col 20 :row 8))))"
    ));
    h.clip_view_settle(&loop_wav);
    assert!(h.clip_view_has("ac-menu-paste-mix-cursor"));
    let wave = h
        .clip_view_widgets()
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String("audio-clip-waveform".into())))
        .expect("waveform");
    assert_eq!(wave.get("cursor-time"), Some(&Value::Number(0.75)));

    // Group resample target-slot pick banner appears in mixer and preserves non-collapsed mixer slots.
    let t2 = h.app.add_audio_track().unwrap();
    let _bus = h.app.group_tracks_recorded(vec![t, t2]).unwrap();
    let gid = h.app.groups.last().unwrap().id;
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.sync();
    h.show_all();
    let slot_key = format!("audio-clip-slot-{t}-0");
    assert_rects(&mut h, "*mixer*", &[&slot_key]);

    h.eval(&format!("(eseq.mixer/start-group-resample-pick! (dict :gid {gid} :name \"ResampleGrp\"))"));
    h.sync();
    h.show_all();
    assert_rects(
        &mut h,
        "*mixer*",
        &["mixer-resample-pick-banner", "mixer-resample-cancel", &slot_key],
    );

    // Pressing ESC in the mixer cancels group resample pick mode.
    assert_eq!(h.eval("(eseq.mixer/handle-key \"ESC\" \"\")"), Value::Bool(true));
    h.sync();
    h.show_all();
    let mut mixer_widgets = Vec::new();
    widgets_with_prop(&h.buffer_tree("*mixer*").0, "key", &mut mixer_widgets);
    assert!(
        !mixer_widgets.iter().any(|w| w.get("key") == Some(&Value::String("mixer-resample-pick-banner".into()))),
        "ESC dismisses Group Resample pick banner"
    );
}

/// Entering Wet-Stamp Paste-Mix while zoomed & scrolled into a warped clip
/// (triggering auto-warp fold with a different `sample_bpm`) must keep the
/// exact same musical beat range pinned in the viewport — and preserve it
/// again if the user cancels the stamp (`Esc`).
#[test]
fn wet_stamp_paste_mix_preserves_scrolled_viewport_across_warp_fold_and_cancel() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    // 4 seconds at 90 BPM = 6 beats; project is 120 BPM so entering Wet-Stamp folds warp!
    let loop_wav = write_wav(dir.path(), "song.wav", 192_000);
    let hit_wav = write_wav(dir.path(), "hit.wav", 12_000);
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();

    let song = num(h.eval(&format!(r#"(audio-clip-create {t} "{loop_wav}" :name "Song" :scene 0)"#)));
    let hit = num(h.eval(&format!(r#"(audio-clip-create {t} "{hit_wav}" :name "Hit" :scene 1)"#)));
    h.eval(&format!("(audio-clip-set! {t} {song} :sample-bpm 90 :warp :beats :anchor 0)"));
    h.eval(&format!("(audio-clip-select! {t} {hit})"));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&hit_wav);

    // Copy a slice from Hit.
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :end-range :start 0.0 :end 0.2))
           (eseq.audio-clip/region-copy-key))"
    ));
    h.clip_view_settle(&hit_wav);

    // Switch to Song, zoom in to 1 beat wide and scroll to beats [2.0, 3.0]
    // (at 90 BPM: 1.3333s .. 2.0000s).
    h.eval(&format!("(audio-clip-select! {t} {song})"));
    h.clip_view_settle(&loop_wav);
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/adopt-clip-view! c)
           (eseq.audio-clip/waveform-action c (dict :type :zoom-view :anchor-time 0.0 :factor 6.0))
           (eseq.audio-clip/waveform-action c (dict :type :scroll-view :delta-time (/ 4.0 3.0))))"
    ));
    h.clip_view_settle(&loop_wav);

    let visible_beats = |h: &mut Harness| -> (f64, f64) {
        let b0 = num(h.eval(&format!(
            "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
               (eseq.audio-clip/clip-beat c (eseq.audio-clip/clip-view-start c)))"
        )));
        let b1 = num(h.eval(&format!(
            "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
               (eseq.audio-clip/clip-beat c (+ (eseq.audio-clip/clip-view-start c) (eseq.audio-clip/clip-view-duration c))))"
        )));
        (b0, b1)
    };
    let (before_b0, before_b1) = visible_beats(&mut h);
    assert!((before_b0 - 2.0).abs() < 1e-2 && (before_b1 - 3.0).abs() < 1e-2,
        "pre-fold visible beat window should be [2, 3], got ({before_b0}, {before_b1})");

    // Enter Wet-Stamp Paste-Mix via Cmd+Shift+V (folds 90 BPM -> 120 BPM!).
    h.eval("(eseq.audio-clip/region-paste-mix-key)");
    h.clip_view_settle(&loop_wav);

    let (during_b0, during_b1) = visible_beats(&mut h);
    assert!(
        (during_b0 - before_b0).abs() < 1e-2 && (during_b1 - before_b1).abs() < 1e-2,
        "viewport must stay on beats ({before_b0}, {before_b1}) after warp fold, got ({during_b0}, {during_b1})"
    );

    // Stamp itself landed inside the visible viewport, NOT back at loop-start (0.0)!
    let stamp_start = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (get c.stamp :start))"
    )));
    let view_start = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/clip-view-start c))"
    )));
    let view_dur = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/clip-view-duration c))"
    )));
    assert!(
        stamp_start >= view_start && stamp_start <= view_start + view_dur,
        "stamp_start={stamp_start} should land inside visible viewport [{view_start}, {}]",
        view_start + view_dur
    );

    // Canceling the stamp unfolds the warp back to 90 BPM — viewport STILL stays on [2, 3]!
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :cancel-stamp)))"
    ));
    h.clip_view_settle(&loop_wav);
    let (after_b0, after_b1) = visible_beats(&mut h);
    assert!(
        (after_b0 - before_b0).abs() < 1e-2 && (after_b1 - before_b1).abs() < 1e-2,
        "viewport must stay on beats ({before_b0}, {before_b1}) after cancel unfold, got ({after_b0}, {after_b1})"
    );
}

/// Selecting a range exposes the contextual `Lift / Move` toolbar button,
/// `Cmd+X` lifts the selection into Wet-Stamp mode (`LIFT · ...`), and
/// dropping a browser sample onto the waveform enters Wet-Stamp Paste-Mix at
/// the drop coordinate.
#[test]
fn lift_selection_toolbar_shortcut_and_browser_sample_drop_on_waveform() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let vocal_wav = write_wav(dir.path(), "vocal.wav", 96_000); // 2.0 s
    let hit_wav = write_wav(dir.path(), "browser-kick.wav", 12_000); // 0.25 s
    let t = h.app.add_audio_track().unwrap();
    h.sync();
    h.show_all();

    let vocal = num(h.eval(&format!(r#"(audio-clip-create {t} "{vocal_wav}" :name "Vocal" :scene 0)"#)));
    h.eval(&format!("(audio-clip-select! {t} {vocal})"));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.eval(&format!("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track {t})"));
    h.clip_view_settle(&vocal_wav);

    // Drag a range -> contextual Lift / Move button appears in the reserved toolbar.
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :end-range :start 0.25 :end 0.75)))"
    ));
    h.clip_view_settle(&vocal_wav);
    assert!(h.clip_view_has("audio-clip-range-lift"), "contextual Lift / Move button shown for active range");
    h.editor.set_layout_viewport(200, 45);
    h.editor.switch_active_tile_to_buffer_named("*piano-roll*");
    let layout = h.editor.widget_layout().expect("piano-roll widget layout");
    fn find_rect(node: &eseqlisp::layout::LayoutNode, key: &str) -> Option<eseqlisp::layout::Rect> {
        if node.props.get("key") == Some(&Value::String(key.to_string())) {
            return Some(node.rect);
        }
        node.children.iter().find_map(|c| find_rect(c, key))
    }
    let lift_rect = find_rect(&layout, "audio-clip-range-lift").expect("lift button rect");
    assert!(lift_rect.width > 0.0 && lift_rect.height > 0.0, "lift button has nonzero rect: {lift_rect:?}");
    let dup_rect = find_rect(&layout, "audio-clip-range-dup").expect("duplicate range button rect");
    assert!(dup_rect.width > 0.0 && dup_rect.height > 0.0, "duplicate range button has nonzero rect: {dup_rect:?}");

    // Real macOS Edit -> Copy (`perform_edit_action("copy")`) copies the active
    // range even when no widget is focused in `*piano-roll*`!
    assert!(h.editor.focused_widget_id().is_none(), "no widget focused before Edit > Copy");
    assert!(h.editor.perform_edit_action("copy"), "Edit > Copy dispatches to audio-clip-mode");
    h.clip_view_settle(&vocal_wav);
    assert_eq!(
        h.eval(&format!("(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) c.has-slice-clipboard)")),
        Value::Bool(true),
        "perform_edit_action(copy) populates slice clipboard"
    );

    // Cmd+X lifts the range into Wet-Stamp mode (is-lift = true).
    assert_eq!(h.eval("(eseq.audio-clip/region-lift-key)"), Value::Bool(true));
    h.clip_view_settle(&vocal_wav);
    assert!(h.clip_view_has("audio-clip-stamp-bar"));
    assert_eq!(
        h.eval(&format!("(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :is-lift))")),
        Value::Bool(true)
    );
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :commit-stamp)))"
    ));
    h.clip_view_settle(&vocal_wav);

    // With no range selected, the `×2 Loop` button is shown with a nonzero rect.
    let layout_default = h.editor.widget_layout().expect("default toolbar layout");
    let dbl_rect = find_rect(&layout_default, "audio-clip-double-loop").expect("double loop button rect");
    assert!(dbl_rect.width > 0.0 && dbl_rect.height > 0.0, "double loop button has nonzero rect: {dbl_rect:?}");

    // Drop a sample from the browser onto the waveform at u = 0.5 -> enters Wet-Stamp Paste-Mix at 1.0 s.
    let drop_box = h
        .clip_view_widgets()
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String("audio-clip-waveform-drop".into())))
        .expect("waveform drop target box");
    assert!(drop_box.contains_key("on-drop"), "waveform drop box exposes :on-drop");
    h.eval(&format!(
        r#"(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
             (eseq.audio-clip/drop-sample-on-waveform c
               (dict :u 0.5 :payload (dict :path "{hit_wav}" :label "BrowserKick"))))"#
    ));
    h.clip_view_settle(&vocal_wav);
    assert!(h.clip_view_has("audio-clip-stamp-bar"));
    assert_eq!(
        h.eval(&format!("(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :is-lift))")),
        Value::Bool(false)
    );
    let drop_start = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :start))"
    )));
    assert!((drop_start - 1.0).abs() < 1e-2, "u=0.5 on 2.0s clip drops stamp at ~1.0s, got {drop_start}");

    // Tweak the active wet stamp, focus a toolbar picker (NOT the waveform!),
    // and invoke real macOS Edit -> Copy (`perform_edit_action("copy")`) BEFORE
    // committing -> commit -> move cursor -> press real `Cmd+Shift+V` KeyEvent!
    h.eval("(host-command \"audio-clip-stamp-update\" (dict :transpose -7 :reversed true :gain-db -4.5 :length-sec 0.12))");
    h.clip_view_settle(&vocal_wav);
    let _ = h.editor.widget_layout();
    assert!(
        h.editor.focus_widget_by_stable_key(
            "eseq.audio-clip/audio-clip-stamp-pitch",
            Some("number-picker"),
        ),
        "focus toolbar pitch picker"
    );
    assert!(
        h.editor.perform_edit_action("copy"),
        "Edit > Copy while toolbar picker is focused still copies active wet stamp"
    );
    h.clip_view_settle(&vocal_wav);
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :commit-stamp)))"
    ));
    h.clip_view_settle(&vocal_wav);
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :click :time 0.25)))"
    ));
    h.clip_view_settle(&vocal_wav);

    // Real Cmd+Shift+V KeyEvent (`SUPER | SHIFT` -> `S-s-v`) enters Wet-Stamp Paste-Mix!
    h.editor.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('v'),
        crossterm::event::KeyModifiers::SUPER | crossterm::event::KeyModifiers::SHIFT,
    ));
    h.clip_view_settle(&vocal_wav);
    assert!(h.clip_view_has("audio-clip-stamp-bar"), "real Cmd+Shift+V enters Wet-Stamp Paste-Mix");
    assert_eq!(
        num(h.eval(&format!("(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :transpose))"))),
        -7.0
    );
    assert_eq!(
        h.eval(&format!("(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :reversed))")),
        Value::Bool(true)
    );
    let pasted_len = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :length-sec))"
    )));
    assert!((pasted_len - 0.12).abs() < 1e-2, "pasted copy keeps length-sec ~0.12, got {pasted_len}");

    // Cancel stamp, then press real Cmd+D KeyEvent -> doubles the 2.0 s clip to 4.0 s!
    h.eval("(host-command \"audio-clip-stamp-cancel\" (dict))");
    h.clip_view_settle(&vocal_wav);
    h.editor.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('d'),
        crossterm::event::KeyModifiers::SUPER,
    ));
    h.clip_view_settle(&vocal_wav);
    let doubled_dur = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) c.duration)"
    )));
    assert!((doubled_dur - 4.0).abs() < 1e-2, "Cmd+D doubles 2.0s clip to 4.0s, got {doubled_dur}");

    // Global app-native Cmd+Z (`sequencer_history_shortcut` -> `app::edit::undo`)
    // undoes the Duplicate directly in `*piano-roll*` back to 2.0 s!
    let cmd_z = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('z'),
        crossterm::event::KeyModifiers::SUPER,
    );
    assert_eq!(
        crate::sequencer_history_shortcut(&h.editor, &cmd_z),
        Some(crate::SequencerHistoryShortcut::Undo),
        "Cmd+Z resolves to app-native Undo in Clip View"
    );
    assert!(matches!(
        sequencer::app::edit::undo(&mut h.app),
        sequencer::app::history::HistoryReplay::Applied(_)
    ));
    h.clip_view_settle(&vocal_wav);
    let undone_dur = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) c.duration)"
    )));
    assert!((undone_dur - 2.0).abs() < 1e-2, "app-native Undo restores 2.0s duration, got {undone_dur}");
}

