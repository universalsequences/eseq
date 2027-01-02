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

    /// Settle until `track`'s shown clip lasts `seconds` (a committed edit
    /// renders on a worker); returns the length it ended at.
    fn clip_duration_settle(&mut self, track: usize, source: &str, seconds: f64) -> f64 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            self.clip_view_settle(source);
            let duration = num(self.eval(&format!(
                "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {track})))) c.duration)"
            )));
            if (duration - seconds).abs() < 1e-2 || std::time::Instant::now() > deadline {
                return duration;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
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
    // Warped, the ruler counts the clip's own sample BPM; unwarped, it still
    // keeps the musical bar/beat grid and grid snapping at the project tempo
    // (120 BPM) without showing warp markers or stretching audio.
    let ruler = |h: &Harness| {
        let wave = h
            .clip_view_widgets()
            .into_iter()
            .find(|widget| widget.get("key") == Some(&Value::String("audio-clip-waveform".into())))
            .expect("the waveform");
        let Some(Value::Map(ruler)) = wave.get("time-ruler").cloned() else { panic!("time-ruler") };
        let mode = ruler["mode"].borrow().clone();
        let bpm = ruler.get("bpm").map(|bpm| bpm.borrow().clone());
        let snap = wave.get("snap-to-grid").cloned();
        let markers = wave.get("warp-markers").cloned();
        (mode, bpm, snap, markers)
    };
    let (m, b, snap, markers) = ruler(&h);
    assert_eq!((m, b), (Value::Keyword("tempo".into()), Some(Value::Number(90.0))));
    assert_eq!(snap, Some(Value::Bool(true)));
    assert!(matches!(markers, Some(Value::List(_))));
    h.eval(&format!(r#"(eseq.audio-clip/set-clip-warp! (eseq.audio-clip/session-clip (eseq.kinds/track {t})) "off")"#));
    h.clip_view_settle(&hit_wav);
    let (m, b, snap, markers) = ruler(&h);
    assert_eq!((m, b), (Value::Keyword("tempo".into()), Some(Value::Number(120.0))));
    assert_eq!(snap, Some(Value::Bool(true)));
    assert_eq!(markers, Some(Value::Nil));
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
    let playing = h.eval(&format!("(let ((x (eseq.kinds/track {t}))) x.clip-playing)"));
    let shown_pos = h.eval(&format!("(let ((x (eseq.kinds/track {t}))) x.shown-session-position)"));
    let keys: Vec<_> = h.clip_view_widgets().iter().filter_map(|w| w.get("key").cloned()).collect();
    eprintln!("CLIPVIEW playing {playing:?} shown_pos {shown_pos:?} position {:?} keys {keys:?}", h.eval(&format!("(let ((x (eseq.kinds/track {t}))) x.session-position)")));
    assert_eq!(playing, Value::Bool(true), "the clip plays");
    assert!(matches!(shown_pos, Value::Number(n) if n >= 0.0), "shown-session-position tracks the playing shown clip: {shown_pos:?}");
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

    // End-to-end slice playhead telemetry: pushing a real reverse slice into
    // the audio graph node updates both Clip View's bindable `t.shown-slice-*`
    // fields and the mixer clip cell's `cell.slicing`, and clearing on stop
    // resets both.
    let clip_id = clip as u64;
    let pushed = h.app.state.audio_player_slots().push_slice(
        t,
        sequencer::audio_track::SliceStart {
            sample_time: rendered as u64,
            clip: clip_id,
            start_frame: 12_000.0,
            frames: 24_000.0,
            limit_frame: 0.0,
            max_host_frames: 0,
            max_seconds: 0.0,
            rate: -1.0,
            gain: 1.0,
            fade_in_seconds: 0.002,
            fade_out_seconds: 0.002,
            audition: false,
            source_slot: 0,
            cut: false,
        },
    );
    assert!(pushed, "slice should enqueue onto audio track slot");
    for _ in 0..4 {
        pump.render(&mut out);
        rendered += block;
    }
    h.tick();
    let slice_pos = num(h.eval(&format!("(let ((x (eseq.kinds/track {t}))) x.shown-slice-position)")));
    let slice_start = num(h.eval(&format!("(let ((x (eseq.kinds/track {t}))) x.shown-slice-start)")));
    let slice_end = num(h.eval(&format!("(let ((x (eseq.kinds/track {t}))) x.shown-slice-end)")));
    let slice_rate = num(h.eval(&format!("(let ((x (eseq.kinds/track {t}))) x.shown-slice-rate)")));
    assert!((slice_start - 0.25).abs() < 0.01, "slice start ~0.25s: {slice_start}");
    assert!((slice_end - 0.75).abs() < 0.01, "slice end ~0.75s: {slice_end}");
    assert!(slice_pos > 0.25 && slice_pos < 0.75, "slice playhead inside span: {slice_pos}");
    assert_eq!(slice_rate, -1.0, "reverse slice reports negative direction");
    assert_eq!(
        h.eval(&format!("(let ((x (eseq.kinds/track {t})) (c (first x.cells))) c.slicing)")),
        Value::Bool(true),
        "cell.slicing lights up for the clip sounded by slice voices"
    );

    h.eval("(seq-set-playing false)");
    h.drain();
    h.tick();
    for _ in 0..4 {
        pump.render(&mut out);
    }
    h.tick();
    assert_eq!(
        h.eval(&format!(
            "(let ((x (eseq.kinds/track {t}))) \
               (list x.shown-slice-position x.shown-slice-start x.shown-slice-end x.shown-slice-rate))"
        )),
        h.eval("(list -1 -1 -1 1)"),
        "shown-slice-* resets once transport stops"
    );
    assert_eq!(
        h.eval(&format!("(let ((x (eseq.kinds/track {t})) (c (first x.cells))) c.slicing)")),
        Value::Bool(false),
        "cell.slicing clears once transport stops"
    );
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
    assert!(up_h < 16.0 && up_h >= 8.5, "leaves room for two clip rows + chrome inside 16-row mixer: {up_h}");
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
        let Value::List(rows) = h.eval(&format!("(eseq.mixer/clip-slot-rows {height} 1)")) else {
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
    // The scene plays it, as after a launch from the mixer: what a second
    // click on the button gives Play back.
    h.app.audio_clip_tie_to_current_scene(t, Some(clip)).unwrap();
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
    let held = |h: &mut Harness| h.eval_all(&format!("(let ((x (track {t}))) x.held)"));
    assert_eq!(held(&mut h), Value::Bool(true), "and holds the track on the arrangement");
    click(&mut h, &format!("back-to-song-{t}"));
    assert_eq!(held(&mut h), Value::Bool(false), "a second click lets go");
    click(&mut h, &format!("back-to-song-{t}"));
    assert_eq!(held(&mut h), Value::Bool(true), "stopped and unlit, it holds ahead of time");
    launch(&mut h);
    assert_eq!(held(&mut h), Value::Bool(false), "a launch ends the hold");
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
    // with the Snap dropdown on the right and no redundant Bake/×2 buttons;
    // Edits drawer starts collapsed.
    assert!(h.clip_view_has("audio-clip-toolbar"));
    assert!(h.clip_view_has("audio-clip-default-bar"));
    assert!(h.clip_view_has("audio-clip-snap-mode"));
    assert!(!h.clip_view_has("audio-clip-bake-next"), "Resample lives in context menu, not toolbar");
    assert!(!h.clip_view_has("audio-clip-double-loop"), "×2 Loop lives in context menu, not toolbar");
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

    // Wet-Stamp staging panel & compact toolbar controls + waveform all measure finite nonzero rects.
    assert!(h.clip_view_has("audio-clip-stamp-panel"));
    assert!(h.clip_view_has("audio-clip-stamp-to-track"));
    assert_rects(
        &mut h,
        "*piano-roll*",
        &[
            "audio-clip-toolbar",
            "audio-clip-stamp-bar",
            "audio-clip-stamp-panel",
            "audio-clip-stamp-gain",
            "audio-clip-stamp-pan",
            "audio-clip-stamp-pitch",
            "audio-clip-stamp-fade",
            "audio-clip-stamp-in",
            "audio-clip-stamp-len",
            "audio-clip-stamp-warp",
            "audio-clip-stamp-commit",
            "audio-clip-stamp-cancel",
            "audio-clip-stamp-rev",
            "audio-clip-stamp-copy",
            "audio-clip-stamp-to-track",
            "audio-clip-snap-mode",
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
    assert!(!h.clip_view_has("audio-clip-stamp-panel"));

    // Re-enter Paste Mix and click "To Track" (`audio-clip-stamp-to-track`) ->
    // spawns a new audio track, switches selection to it, and exits stamp mode cleanly.
    let tracks_before = h.app.tracks.len();
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :set-cursor :time 0.5))
           (eseq.audio-clip/region-paste-mix-key))"
    ));
    h.clip_view_settle(&loop_wav);
    assert!(h.clip_view_has("audio-clip-stamp-panel"));
    assert!(h.clip_view_has("audio-clip-stamp-to-track"));
    h.eval("(host-command \"audio-clip-stamp-to-track\" (dict))");
    h.drain();
    h.sync();
    h.show_all();
    assert_eq!(h.app.tracks.len(), tracks_before + 1, "To Track spawns a new audio track");
    assert!(!h.clip_view_has("audio-clip-stamp-panel"), "To Track exits stamp panel");
    assert!(h.clip_view_has("audio-clip-default-bar"), "To Track returns to default toolbar");
    // Return to original Vocal clip for the Edits drawer checks below.
    h.eval(&format!("(audio-clip-select! {t} {vocal})"));
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {t}))"));
    h.clip_view_settle(&loop_wav);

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
    assert!(h.clip_view_has("audio-clip-range-lift"), "contextual Edit Selection button shown for active range");
    h.editor.set_layout_viewport(200, 45);
    h.editor.switch_active_tile_to_buffer_named("*piano-roll*");
    let layout = h.editor.widget_layout().expect("piano-roll widget layout");
    fn find_rect(node: &eseqlisp::layout::LayoutNode, key: &str) -> Option<eseqlisp::layout::Rect> {
        if node.props.get("key") == Some(&Value::String(key.to_string())) {
            return Some(node.rect);
        }
        node.children.iter().find_map(|c| find_rect(c, key))
    }
    let lift_rect = find_rect(&layout, "audio-clip-range-lift").expect("edit selection button rect");
    assert!(lift_rect.width > 0.0 && lift_rect.height > 0.0, "edit selection button has nonzero rect: {lift_rect:?}");
    let rev_rect = find_rect(&layout, "audio-clip-range-rev").expect("reverse icon button rect");
    assert!(rev_rect.width > 0.0 && rev_rect.height > 0.0, "reverse icon button has nonzero rect: {rev_rect:?}");
    let sil_rect = find_rect(&layout, "audio-clip-range-silence").expect("silence icon button rect");
    assert!(sil_rect.width > 0.0 && sil_rect.height > 0.0, "silence icon button has nonzero rect: {sil_rect:?}");
    let dup_rect = find_rect(&layout, "audio-clip-range-dup").expect("duplicate icon button rect");
    assert!(dup_rect.width > 0.0 && dup_rect.height > 0.0, "duplicate icon button has nonzero rect: {dup_rect:?}");
    let snap_rect = find_rect(&layout, "audio-clip-snap-mode").expect("snap dropdown rect");
    assert!(snap_rect.width > 0.0 && snap_rect.height > 0.0, "snap dropdown has nonzero rect: {snap_rect:?}");
    assert!(snap_rect.col > dup_rect.col + dup_rect.width, "snap dropdown sits on right side of toolbar");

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

    // With no range selected, redundant toolbar buttons stay hidden and the Snap dropdown remains visible.
    let layout_default = h.editor.widget_layout().expect("default toolbar layout");
    assert!(find_rect(&layout_default, "audio-clip-double-loop").is_none());
    assert!(find_rect(&layout_default, "audio-clip-bake-next").is_none());
    let snap_default = find_rect(&layout_default, "audio-clip-snap-mode").expect("snap dropdown rect");
    assert!(snap_default.width > 0.0 && snap_default.height > 0.0, "snap dropdown has nonzero rect: {snap_default:?}");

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
    // Short one-shot drop defaults to slice warp "off" (untouched 1:1 audio);
    // Warp dropdown is visible, Slice BPM controls appear once Warp is enabled.
    assert_eq!(
        h.eval(&format!("(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :warp-mode))")),
        Value::String("off".into())
    );
    let drop_layout_off = h.editor.widget_layout().expect("stamp layout with warp off");
    let warp_dd_rect = find_rect(&drop_layout_off, "audio-clip-stamp-warp").expect("stamp warp dropdown rect");
    assert!(warp_dd_rect.width > 0.0 && warp_dd_rect.height > 0.0, "stamp warp dropdown nonzero: {warp_dd_rect:?}");
    assert!(find_rect(&drop_layout_off, "audio-clip-stamp-bpm").is_none(), "slice BPM hidden when slice warp is off");

    // Enabling per-slice Beats warp + Slice BPM stretches ONLY this imported
    // slice (240 BPM on 120 BPM canvas doubles 0.25s hit to 0.5s) and shows
    // the BPM / ÷2 / ×2 controls with finite nonzero rects!
    h.eval("(host-command \"audio-clip-stamp-update\" (dict :warp-mode \"beats\" :slice-bpm 240))");
    h.clip_view_settle(&vocal_wav);
    let warped_len = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :length-sec))"
    )));
    assert!((warped_len - 0.5).abs() < 2e-2, "240 BPM slice on 120 BPM canvas stretches 0.25s -> 0.5s, got {warped_len}");
    let drop_layout_on = h.editor.widget_layout().expect("stamp layout with warp on");
    for key in ["audio-clip-stamp-bpm", "audio-clip-stamp-bpm-half", "audio-clip-stamp-bpm-double"] {
        let r = find_rect(&drop_layout_on, key).unwrap_or_else(|| panic!("missing {key} rect"));
        assert!(r.width > 0.0 && r.height > 0.0, "{key} has nonzero rect: {r:?}");
    }
    // Turn slice warp back off before continuing the copy/paste checks below.
    h.eval("(host-command \"audio-clip-stamp-update\" (dict :warp-mode \"off\"))");
    h.clip_view_settle(&vocal_wav);

    // Tweak the active wet stamp, focus a toolbar picker (NOT the waveform!),
    // and invoke real macOS Edit -> Copy (`perform_edit_action("copy")`) BEFORE
    // committing -> commit -> move cursor -> press real `Cmd+Shift+V` KeyEvent!
    h.eval("(host-command \"audio-clip-stamp-update\" (dict :pan -0.75 :transpose -7 :reversed true :gain-db -4.5 :length-sec 0.12))");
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
           (eseq.audio-clip/waveform-action c (dict :type :set-cursor :time 0.25)))"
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
    assert!(
        (num(h.eval(&format!("(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :pan))"))) - -0.75).abs() < 1e-3
    );
    assert_eq!(
        h.eval(&format!("(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :reversed))")),
        Value::Bool(true)
    );
    let pasted_len = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :length-sec))"
    )));
    assert!((pasted_len - 0.12).abs() < 1e-2, "pasted copy keeps length-sec ~0.12, got {pasted_len}");

    // Committing the Wet Stamp advances `audio-clip.cursor` to the end of the
    // stamped region (0.25 + 0.12 = 0.37 s), so a second Cmd+Shift+V immediately
    // stages the next copy right after it!
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :commit-stamp)))"
    ));
    h.clip_view_settle(&vocal_wav);
    let cursor_after_stamp = num(h.eval("(let ((ac eseq.audio-clip/audio-clip)) ac.cursor)"));
    assert!(
        (cursor_after_stamp - (0.25 + pasted_len)).abs() < 1e-2,
        "commit advances cursor to end of stamped region (~{}), got {cursor_after_stamp}",
        0.25 + pasted_len
    );
    h.editor.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('v'),
        crossterm::event::KeyModifiers::SUPER | crossterm::event::KeyModifiers::SHIFT,
    ));
    h.clip_view_settle(&vocal_wav);
    let next_stamp_start = num(h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t})))) (get c.stamp :start))"
    )));
    assert!(
        (next_stamp_start - cursor_after_stamp).abs() < 1e-2,
        "consecutive Paste Mix lands right after previous stamp ({cursor_after_stamp}), got {next_stamp_start}"
    );

    // Cancel stamp, then Paste Overwrite (Cmd+V) twice in a row -> cursor marches forward each time!
    h.eval("(host-command \"audio-clip-stamp-cancel\" (dict))");
    h.clip_view_settle(&vocal_wav);
    h.eval(&format!(
        "(let ((c (eseq.audio-clip/session-clip (eseq.kinds/track {t}))))
           (eseq.audio-clip/waveform-action c (dict :type :set-cursor :time 0.5)))"
    ));
    h.clip_view_settle(&vocal_wav);
    assert!(h.editor.perform_edit_action("paste"), "first Paste Overwrite");
    h.clip_view_settle(&vocal_wav);
    let cursor_after_p1 = num(h.eval("(let ((ac eseq.audio-clip/audio-clip)) ac.cursor)"));
    assert!(
        (cursor_after_p1 - (0.5 + pasted_len)).abs() < 1e-2,
        "first Paste Overwrite advances cursor to ~{}, got {cursor_after_p1}",
        0.5 + pasted_len
    );
    assert!(h.editor.perform_edit_action("paste"), "second consecutive Paste Overwrite");
    h.clip_view_settle(&vocal_wav);
    let cursor_after_p2 = num(h.eval("(let ((ac eseq.audio-clip/audio-clip)) ac.cursor)"));
    assert!(
        (cursor_after_p2 - (0.5 + 2.0 * pasted_len)).abs() < 2e-2,
        "second Paste Overwrite marches cursor to ~{}, got {cursor_after_p2}",
        0.5 + 2.0 * pasted_len
    );

    // Press real Cmd+D KeyEvent -> doubles the 2.0 s clip to 4.0 s!
    h.editor.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('d'),
        crossterm::event::KeyModifiers::SUPER,
    ));
    let doubled_dur = h.clip_duration_settle(t, &vocal_wav, 4.0);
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
    let undone_dur = h.clip_duration_settle(t, &vocal_wav, 2.0);
    assert!((undone_dur - 2.0).abs() < 1e-2, "app-native Undo restores 2.0s duration, got {undone_dur}");
}

/// Double-clicking any clip (session audio clip, session MIDI/pattern clip pad,
/// or arrangement clip) reveals the clip editor (`*piano-roll*`) for that clip,
/// bringing up the lower tile even when it was hidden (whether it was last
/// showing `*fx*` or `*piano-roll*`).
#[test]
fn double_clicking_clip_reveals_clip_editor_even_when_lower_panel_hidden() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let audio_t = h.app.add_audio_track().unwrap();
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(eseq.seq-layout/apply-fx-layout)");
    h.eval("(eseq.seq-panels/seq-hide-fx-panel)");
    h.drain();
    h.sync();

    let clip_id = num(h.eval(&format!(
        r#"(audio-clip-create {audio_t} "{wav}" :name "Vocal Loop" :scene 0)"#
    ))) as u64;
    h.eval(&format!(r#"(audio-clip-preload "{wav}")"#));
    h.clip_view_settle(&wav);

    let midi_pid = num(h.eval("(let ((t (eseq.kinds/track 0))) (let ((c (first t.cells))) c.pid))")) as u64;
    let audio_slot_key = format!("audio-clip-slot-{audio_t}-0-name");
    let midi_cell_key = "pattern-clip-slot-0-0-name".to_string();

    fn find_rect(node: &eseqlisp::layout::LayoutNode, key: &str) -> Option<eseqlisp::layout::Rect> {
        if node.props.get("key") == Some(&Value::String(key.to_string())) {
            return Some(node.rect);
        }
        node.children.iter().find_map(|c| find_rect(c, key))
    }

    let locate_in_mixer = |h: &mut Harness, key: &str| -> (f32, f32) {
        let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 70);
        let tile = frame
            .tiles
            .iter()
            .find(|t| t.frame.buffer_name == "*mixer*")
            .expect("*mixer* tile visible");
        let layout = tile.frame.widget_layout.as_deref().expect("mixer layout");
        let rect = find_rect(layout, key).unwrap_or_else(|| panic!("missing widget {key}"));
        assert!(rect.width > 0.0 && rect.height > 0.0, "{key} has nonzero rect: {rect:?}");
        let scroll_top = tile.frame.widget_scroll_top + tile.frame.text_scroll_top as f32;
        let scroll_left = tile.frame.widget_layout_scroll_left;
        (
            tile.body_rect.col + rect.col - scroll_left + rect.width * 0.5,
            tile.body_rect.row + rect.row - scroll_top + rect.height * 0.5,
        )
    };

    let click_at = |h: &mut Harness, col: f32, row: f32| {
        for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
            h.editor.handle_tiled_mouse_precise(
                MouseEvent {
                    kind,
                    column: col.floor() as u16,
                    row: row.floor() as u16,
                    modifiers: KeyModifiers::NONE,
                },
                col,
                row,
                0,
            );
        }
        h.drain();
        h.app.sync_audio_clips();
        h.sync();
        h.editor.runtime_mut().run_reactive_cycle();
        h.editor.refresh_runtime_side_effects();
        let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 70);
    };

    let assert_piano_roll_tile_visible = |h: &mut Harness, context: &str| {
        h.editor.refresh_runtime_side_effects();
        let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 70);
        let pr_tile = frame
            .tiles
            .iter()
            .find(|t| t.frame.buffer_name == "*piano-roll*")
            .unwrap_or_else(|| panic!("{context}: *piano-roll* tile must be visible"));
        assert!(
            pr_tile.rect.width > 1.0 && pr_tile.rect.height > 1.0,
            "{context}: *piano-roll* tile must have finite nonzero rect: {:?}",
            pr_tile.rect
        );
        assert_eq!(
            h.eval("eseq.seq-core-state/lower-panel-visible"),
            Value::Bool(true),
            "{context}: lower-panel-visible must be true"
        );
        assert_eq!(
            h.eval("eseq.seq-step-tabs/lower-panel-buffer"),
            Value::String("*piano-roll*".into()),
            "{context}: lower-panel-buffer must be *piano-roll*"
        );
    };

    // ── 1. Session audio clip: hidden from *fx* AND hidden from *piano-roll* ──
    for prev_lower in ["*fx*", "*piano-roll*"] {
        // Deselect the clip and select track 0 first so the first click on the
        // audio clip's unkeyed label triggers a subtree re-render.
        h.eval(&format!("(audio-clip-select! {audio_t} nil)"));
        h.eval("(eseq.sequencer/select-track-for-edit (track 0))");
        h.eval(&format!(
            "(do (set! eseq.seq-step-tabs/lower-panel-buffer \"{prev_lower}\") \
                 (eseq.seq-panels/seq-hide-fx-panel))"
        ));
        h.clip_view_settle(&wav);
        assert_eq!(h.eval("eseq.seq-core-state/lower-panel-visible"), Value::Bool(false));

        let (col, row) = locate_in_mixer(&mut h, &audio_slot_key);
        click_at(&mut h, col, row);
        click_at(&mut h, col, row);
        h.clip_view_settle(&wav);

        assert_piano_roll_tile_visible(&mut h, &format!("audio clip double-click (hidden from {prev_lower})"));
        assert_eq!(
            h.app.audio_clip_shown(audio_t),
            Some(AudioClipId(clip_id)),
            "audio clip must be selected in Clip View"
        );
        assert!(h.clip_view_has("audio-clip-editor"), "audio clip editor must render");
    }

    // ── 2. Session MIDI/pattern clip pad: hidden from *fx* AND hidden from *piano-roll* ──
    for prev_lower in ["*fx*", "*piano-roll*"] {
        h.eval(&format!("(eseq.sequencer/select-track-for-edit (track {audio_t}))"));
        h.eval(&format!(
            "(do (set! eseq.seq-step-tabs/lower-panel-buffer \"{prev_lower}\") \
                 (eseq.seq-panels/seq-hide-fx-panel))"
        ));
        h.clip_view_settle(&wav);
        assert_eq!(h.eval("eseq.seq-core-state/lower-panel-visible"), Value::Bool(false));

        let (col, row) = locate_in_mixer(&mut h, &midi_cell_key);
        click_at(&mut h, col, row);
        click_at(&mut h, col, row);
        h.clip_view_settle(&wav);

        assert_piano_roll_tile_visible(&mut h, &format!("MIDI clip pad double-click (hidden from {prev_lower})"));
        assert_eq!(
            num(h.eval("(let ((x eseq.kinds/selection)) (let ((s x.track)) s.index))")),
            0.0,
            "MIDI clip pad double-click must select its track"
        );
        assert!(h.clip_view_has("note-grid-timeline"), "MIDI piano roll note grid must render");
    }

    // ── 3. Arrangement clips (audio region & MIDI clip): hidden from *piano-roll* ──
    h.eval("(eseq.seq-panels/seq-open-arrangement)");
    let region_id = h
        .app
        .audio_regions_drop(audio_t, 0.0, &[std::path::PathBuf::from(&wav)])
        .unwrap()[0];
    h.eval("(eseq.seq-panels/seq-hide-fx-panel)");
    h.clip_view_settle(&wav);
    assert_eq!(h.eval("eseq.seq-core-state/lower-panel-visible"), Value::Bool(false));
    h.eval(&format!(
        "(eseq.arrangement/audio-lane-action {audio_t} (dict :type :double-click-item :ids (list {}) :time 0))",
        region_id.0
    ));
    h.clip_view_settle(&wav);
    assert_piano_roll_tile_visible(&mut h, "arrangement audio clip double-click (hidden from *piano-roll*)");
    assert!(h.clip_view_has("audio-clip-editor"), "arrangement audio clip editor must render");
    assert_eq!(
        h.eval("(let ((c eseq.audio-clip/audio-clip)) c.region)"),
        Value::Number(region_id.0 as f64),
        "arrangement audio clip editor must bind the double-clicked region"
    );

    // Arrangement MIDI clip while lower panel is hidden from *piano-roll*.
    h.eval(&format!(
        r#"(host-command "arrangement-pattern-place" (dict :track 0 :pattern-id {midi_pid} :track-id (let ((t (eseq.kinds/track 0))) t.tid) :start-beat 0))"#
    ));
    h.eval("(eseq.seq-panels/seq-hide-fx-panel)");
    h.clip_view_settle(&wav);
    assert_eq!(h.eval("eseq.seq-core-state/lower-panel-visible"), Value::Bool(false));
    let arr_clip_cid = num(h.eval("(let ((t (eseq.kinds/track 0))) (let ((c (first t.clips))) c.cid))")) as u64;
    h.eval(&format!(
        "(eseq.arrangement/track-action 0 (dict :type :double-click-item :ids (list {arr_clip_cid}) :time 0))"
    ));
    h.clip_view_settle(&wav);
    assert_piano_roll_tile_visible(&mut h, "arrangement MIDI clip double-click (hidden from *piano-roll*)");
    assert!(h.clip_view_has("note-grid-timeline"), "arrangement MIDI piano roll must render");
}

#[test]
fn unified_mixer_clip_slots_share_scroll_group_move_and_preserve_scene_ties() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let audio_t = h.app.add_audio_track().unwrap();
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(eseq.seq-layout/apply-fx-layout)");
    h.eval("(eseq.seq-panels/seq-hide-fx-panel)");
    h.drain();
    h.sync();

    let _clip_id = num(h.eval(&format!(
        r#"(audio-clip-create {audio_t} "{wav}" :name "Vocal Loop" :scene 0)"#
    ))) as u64;
    h.eval(&format!(r#"(audio-clip-preload "{wav}")"#));
    // Clone scene 0 -> scene 1 so MIDI track 0 has two clips in slots 0 and 1.
    h.command("clone-pattern", Value::Nil);
    h.clip_view_settle(&wav);

    let mut keyed = Vec::new();
    widgets_with_prop(&h.buffer_tree("*mixer*").0, "key", &mut keyed);
    let audio_scroll = keyed
        .iter()
        .find(|w| w.get("key") == Some(&Value::String(format!("audio-clip-slots-{audio_t}"))))
        .expect("audio clip scroll");
    let midi_scroll = keyed
        .iter()
        .find(|w| w.get("key") == Some(&Value::String("pattern-clip-slots-0".into())))
        .expect("midi clip scroll");
    assert_eq!(
        audio_scroll.get("scroll-group"),
        Some(&Value::String("mixer-clip-slots".into()))
    );
    assert_eq!(
        midi_scroll.get("scroll-group"),
        Some(&Value::String("mixer-clip-slots".into())),
        "audio and MIDI tracks must share the exact same scroll group"
    );

    // Verify horizontal alignment of row 0 between MIDI track 0 and Audio track.
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 70);
    let mixer_tile = frame
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile");
    let layout = mixer_tile.frame.widget_layout.as_deref().expect("mixer layout");
    fn find_rect(node: &eseqlisp::layout::LayoutNode, key: &str) -> Option<eseqlisp::layout::Rect> {
        if node.props.get("key") == Some(&Value::String(key.to_string())) {
            return Some(node.rect);
        }
        node.children.iter().find_map(|c| find_rect(c, key))
    }
    let midi_r0 = find_rect(layout, "pattern-clip-slot-0-0").expect("midi row 0");
    let audio_r0 = find_rect(layout, &format!("audio-clip-slot-{audio_t}-0")).expect("audio row 0");
    assert!(midi_r0.width > 0.0 && midi_r0.height > 0.0);
    assert!(
        (midi_r0.row - audio_r0.row).abs() < 1e-2 && (midi_r0.height - audio_r0.height).abs() < 1e-2,
        "MIDI row 0 and Audio row 0 must align: midi={midi_r0:?}, audio={audio_r0:?}"
    );

    // Record scene ties before moving clips around.
    let scene0_pid = h.app.state.scene_track_pattern_id(0, 0).expect("scene 0 pattern");
    let scene1_pid = h.app.state.scene_track_pattern_id(1, 0).expect("scene 1 pattern");
    assert_ne!(scene0_pid, scene1_pid);

    // Drag clip 1 (slot 0) -> empty slot 2.
    h.eval(&format!(
        "(eseq.mixer/move-dropped-pattern-clip (eseq.kinds/track 0) 2 (dict :payload (dict :pattern-id {})))",
        scene0_pid.0
    ));
    h.drain();
    h.sync();

    let slot_of = |h: &Harness, pid: sequencer::sequencer::PatternId| -> Option<usize> {
        h.app
            .state
            .track_pattern_cells(0)
            .into_iter()
            .find(|c| c.pattern_id == pid)
            .and_then(|c| c.slot)
    };
    assert_eq!(slot_of(&h, scene0_pid), Some(2), "clip 1 moved to empty slot 2");
    assert_eq!(slot_of(&h, scene1_pid), Some(1), "clip 2 stayed in slot 1");
    assert_eq!(
        h.app.state.scene_track_pattern_id(0, 0),
        Some(scene0_pid),
        "moving clip 1 must not alter scene 0's tie"
    );
    assert_eq!(
        h.app.state.scene_track_pattern_id(1, 0),
        Some(scene1_pid),
        "moving clip 1 must not alter scene 1's tie"
    );

    // Swap clip 1 (slot 2) onto clip 2 (slot 1).
    h.eval(&format!(
        "(eseq.mixer/move-dropped-pattern-clip (eseq.kinds/track 0) 1 (dict :payload (dict :pattern-id {})))",
        scene0_pid.0
    ));
    h.drain();
    h.sync();
    assert_eq!(slot_of(&h, scene0_pid), Some(1), "clip 1 swapped into slot 1");
    assert_eq!(slot_of(&h, scene1_pid), Some(2), "clip 2 swapped into slot 2");
    assert_eq!(h.app.state.scene_track_pattern_id(0, 0), Some(scene0_pid));
    assert_eq!(h.app.state.scene_track_pattern_id(1, 0), Some(scene1_pid));
}

#[test]
fn mixer_clip_shortcuts_duplicate_copy_paste_delete_work_for_audio_and_midi_clips() {
    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "loop.wav", 48_000);
    let audio_t = h.app.add_audio_track().unwrap();
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(eseq.seq-layout/apply-fx-layout)");
    h.eval("(eseq.seq-panels/seq-hide-fx-panel)");
    h.drain();
    h.sync();

    let clip_id = num(h.eval(&format!(
        r#"(audio-clip-create {audio_t} "{wav}" :name "Vocal Loop" :scene 0)"#
    ))) as u64;
    h.eval(&format!(r#"(audio-clip-preload "{wav}")"#));
    h.clip_view_settle(&wav);
    h.editor.switch_active_tile_to_buffer_named("*mixer*");

    // ── 1. MIDI clip: select -> Cmd+D -> BS -> Cmd+C -> select empty slot -> Cmd+V ──
    let midi_pid = h.app.state.scene_track_pattern_id(0, 0).expect("midi pattern 1");
    h.eval("(let ((t (eseq.kinds/track 0))) (let ((c (first t.cells))) (set! c.selected true)))");
    h.drain();
    h.sync();
    let before_midi = h.app.state.track_pattern_cells(0).len();

    // Cmd+D duplicates into slot 1 without touching scene 0 tie.
    h.eval("(eseq.mixer/seq-duplicate)");
    h.drain();
    h.sync();
    let cells_after_dup = h.app.state.track_pattern_cells(0);
    assert_eq!(cells_after_dup.len(), before_midi + 1, "Cmd+D duplicated MIDI clip");
    assert_eq!(
        h.app.state.scene_track_pattern_id(0, 0),
        Some(midi_pid),
        "Cmd+D must not overwrite scene 0's tie"
    );
    let dup_cell = cells_after_dup
        .iter()
        .find(|c| c.pattern_id != midi_pid)
        .expect("duplicated cell");
    assert_eq!(dup_cell.slot, Some(1), "duplicate lands in slot below");

    // Backspace deletes the newly selected duplicate.
    assert_eq!(h.eval(r#"(eseq.mixer/handle-key "BS" "")"#), Value::Bool(true));
    h.drain();
    h.sync();
    assert_eq!(
        h.app.state.track_pattern_cells(0).len(),
        before_midi,
        "Backspace deleted the duplicated MIDI clip"
    );

    // Cmd+C copies original MIDI clip; select empty slot 3 -> Cmd+V pastes at slot 3.
    h.eval("(let ((t (eseq.kinds/track 0))) (let ((c (first t.cells))) (set! c.selected true)))");
    h.drain();
    h.sync();
    h.eval("(eseq.mixer/copy-selected-clip)");
    h.drain();
    h.sync();
    h.eval("(let ((s eseq.mixer/clip-slot-selection)) (set! s.track (eseq.kinds/track 0)) (set! s.row 3))");
    h.eval("(eseq.mixer/paste-in-mixer)");
    h.drain();
    h.sync();
    let cells_after_paste = h.app.state.track_pattern_cells(0);
    assert!(
        cells_after_paste.iter().any(|c| c.slot == Some(3)),
        "Cmd+V pasted MIDI clip into empty slot 3: {cells_after_paste:?}"
    );

    // ── 2. Audio clip: select -> Cmd+D -> BS -> Cmd+C -> select empty slot -> Cmd+V ──
    let audio_track_id = h.app.audio_clip_track_id(audio_t).expect("audio track id");
    h.eval(&format!("(audio-clip-select! {audio_t} {clip_id})"));
    h.clip_view_settle(&wav);
    let before_audio = h.app.audio_clip_store().clips(audio_track_id).len();

    h.eval("(eseq.mixer/seq-duplicate)");
    h.clip_view_settle(&wav);
    assert_eq!(
        h.app.audio_clip_store().clips(audio_track_id).len(),
        before_audio + 1,
        "Cmd+D duplicated audio clip"
    );

    // Backspace deletes the duplicated (selected) audio clip.
    assert_eq!(h.eval(r#"(eseq.mixer/handle-key "BS" "")"#), Value::Bool(true));
    h.clip_view_settle(&wav);
    assert_eq!(
        h.app.audio_clip_store().clips(audio_track_id).len(),
        before_audio,
        "Backspace deleted the duplicated audio clip"
    );

    // Cmd+C copies audio clip; select empty slot 2 -> Cmd+V pastes at slot 2.
    h.eval(&format!("(audio-clip-select! {audio_t} {clip_id})"));
    h.clip_view_settle(&wav);
    h.eval("(eseq.mixer/copy-selected-clip)");
    h.clip_view_settle(&wav);
    h.eval(&format!(
        "(let ((s eseq.mixer/clip-slot-selection)) (set! s.track (eseq.kinds/track {audio_t})) (set! s.row 2))"
    ));
    h.eval("(eseq.mixer/paste-in-mixer)");
    h.clip_view_settle(&wav);
    assert!(
        h.app
            .audio_clip_store()
            .clips(audio_track_id)
            .iter()
            .any(|c| c.slot == Some(2)),
        "Cmd+V pasted audio clip into empty slot 2"
    );
}

#[test]
fn clip_stop_row_shows_mini_arrangement_timeline_or_session_pie() {
    let mut h = distro();
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(set! eseq.seq-core-state/sequencer-panel-visible false)");
    h.eval("(set! eseq.seq-core-state/lower-panel-visible false)");
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();

    let midi_pid = num(h.eval("(let ((t (eseq.kinds/track 0))) (let ((c (first t.cells))) c.pid))")) as u64;
    // Place a MIDI clip on the arrangement timeline for track 0.
    h.eval(&format!(
        r#"(host-command "arrangement-pattern-place" (dict :track 0 :pattern-id {midi_pid} :track-id (let ((t (eseq.kinds/track 0))) t.tid) :start-beat 0))"#
    ));
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();

    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 50);
    let mixer_tile = frame
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile");
    let layout = mixer_tile.frame.widget_layout.as_deref().expect("mixer layout");
    fn find_node<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if node.props.get("key") == Some(&Value::String(key.to_string())) {
            return Some(node);
        }
        node.children.iter().find_map(|c| find_node(c, key))
    }
    let status_vp = eseqlisp::widget_render::WidgetViewport {
        cell_w: 8.0,
        cell_h: 16.0,
        vp_w: 1440.0,
        vp_h: 800.0,
        time_seconds: 0.0,
        focused_widget_id: None,
        focused_branch: false,
        scroll_top: 0.0,
        overlay_viewport_bottom: 800.0,
        scroll_left: 0.0,
        inherited_hover: false,
    };
    use eseqlisp::widget_render::WidgetDefinition;
    let status_stopped = find_node(layout, "mixer-clip-status-0")
        .expect("track must render mixer-clip-status-0");
    assert!(
        status_stopped.rect.width > 0.0 && status_stopped.rect.height > 0.0,
        "clip status must have finite nonzero rect: {:?}",
        status_stopped.rect
    );
    let stopped_prims = eseqlisp::widget_render::clip_status::CLIP_STATUS_WIDGET
        .build_primitives("clip-status", status_stopped, status_vp);
    assert!(
        stopped_prims.iter().any(|p| matches!(p, eseqlisp::widget_render::GpuPrimitive::Rect(_))),
        "unlatched track with arrangement clip must draw mini arrangement timeline while stopped"
    );
    assert!(
        !stopped_prims.iter().any(|p| matches!(p, eseqlisp::widget_render::GpuPrimitive::ForegroundMesh(_))),
        "stopped track must not draw session pie progress"
    );

    // When playing a session clip (transport playing without song authority),
    // session-progress populates and the pie progress replaces the mini timeline
    // purely via bound props with ZERO mixer relayout.
    let layout_rev_before = mixer_tile.frame.widget_layout_cache_key;
    h.app
        .state
        .transport
        .playing
        .store(true, std::sync::atomic::Ordering::Relaxed);
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let progress = h.eval("(let ((t (eseq.kinds/track 0))) t.session-progress)");
    assert!(
        matches!(progress, Value::Map(_)),
        "playing MIDI session track must publish session-progress: {progress:?}"
    );
    let frame_playing = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 50);
    let mixer_playing = frame_playing
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile while playing");
    assert_eq!(
        mixer_playing.frame.widget_layout_cache_key, layout_rev_before,
        "starting playback must not bump *mixer* layout revision"
    );
    let layout_playing = mixer_playing
        .frame
        .widget_layout
        .as_deref()
        .expect("mixer layout while playing");
    let status_playing = find_node(layout_playing, "mixer-clip-status-0")
        .expect("track must keep mixer-clip-status-0 while playing");
    let playing_prims = eseqlisp::widget_render::clip_status::CLIP_STATUS_WIDGET
        .build_primitives("clip-status", status_playing, status_vp);
    assert!(
        playing_prims.iter().any(|p| matches!(p, eseqlisp::widget_render::GpuPrimitive::ForegroundMesh(_))),
        "playing a session clip must draw the session pie progress"
    );
    assert!(
        !playing_prims.iter().any(|p| matches!(p, eseqlisp::widget_render::GpuPrimitive::Rect(_))),
        "playing a session clip must replace the mini arrangement timeline"
    );
}

#[test]
fn mixer_play_stop_loop_wrap_and_context_menus_trigger_zero_relayouts() {
    let mut h = distro();
    while h.app.tracks.len() < 14 {
        h.app.graph_controller().add_empty_track().expect("add");
    }
    let num_tracks = h.app.tracks.len();
    for ti in 0..num_tracks {
        let base_pid = h
            .app
            .state
            .track_pattern_cells(ti)
            .first()
            .expect("base pattern")
            .pattern_id;
        for _ in 0..9 {
            h.app
                .state
                .duplicate_track_pattern_to_next_slot(
                    ti,
                    base_pid,
                    num_tracks,
                    &h.app.graph.track_buffer_ids,
                    &h.app.graph.track_sample_rates,
                    &h.app.tracks,
                    &h.app.graph.track_instrument_types,
                )
                .expect("duplicate pattern");
        }
    }
    // Enable both clips AND devices in the mixer (the heavy DOM configuration).
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-project-show-clips true)");
    h.eval("(set! eseq.seq-core-state/mixer-project-show-devices true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(set! eseq.seq-core-state/sequencer-panel-visible false)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();

    let frame0 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let mixer0 = frame0
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile");
    let mixer_layout0 = mixer0.frame.widget_layout.as_deref().expect("mixer layout");
    let mut retained = eseqlisp::widget_render::retained_scene::RetainedScene::default();
    let vp = eseqlisp::widget_render::WidgetViewport {
        cell_w: 8.0,
        cell_h: 16.0,
        vp_w: 1600.0,
        vp_h: 960.0,
        time_seconds: 0.0,
        focused_widget_id: None,
        focused_branch: false,
        scroll_top: 0.0,
        overlay_viewport_bottom: 960.0,
        scroll_left: 0.0,
        inherited_hover: false,
    };
    let visible = eseqlisp::layout::Rect {
        col: 0.0,
        row: 0.0,
        width: 200.0,
        height: 60.0,
    };
    let _cold = retained.prepare(
        mixer_layout0,
        mixer0.frame.widget_layout_cache_key,
        mixer0.frame.widget_content_cache_key,
        &mixer0.frame.dirty_widget_ids,
        vp,
        visible,
    );
    let base_layout_rev = mixer0.frame.widget_layout_cache_key;

    // 1. Stopped -> Playing transition: zero relayouts, zero subtree reruns, zero RetainedScene reindex.
    let before_play = h.editor.runtime().ui_work_counters();
    h.app
        .state
        .transport
        .playing
        .store(true, std::sync::atomic::Ordering::Relaxed);
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame_play = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let after_play = h.editor.runtime().ui_work_counters();
    let mixer_play = frame_play
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile on play");
    let prep_play = retained.prepare(
        mixer_play.frame.widget_layout.as_deref().expect("mixer layout"),
        mixer_play.frame.widget_layout_cache_key,
        mixer_play.frame.widget_content_cache_key,
        &mixer_play.frame.dirty_widget_ids,
        vp,
        visible,
    );
    assert_eq!(after_play.full_buffer_reruns - before_play.full_buffer_reruns, 0, "play must not rerun any full buffer");
    assert_eq!(after_play.subtree_reruns - before_play.subtree_reruns, 0, "play must not rerun any subtree");
    assert_eq!(after_play.relayout_full - before_play.relayout_full, 0, "play must not full-relayout");
    assert_eq!(mixer_play.frame.widget_layout_cache_key, base_layout_rev, "play must not bump *mixer* layout revision");
    assert_eq!(prep_play.reindexed_nodes, 0, "play must not reindex *mixer* RetainedScene");

    // 2. Steady-state loop pass wraps (pass 0 -> pass 1 -> pass 10): zero relayouts, zero subtree reruns.
    let before_wrap = h.editor.runtime().ui_work_counters();
    for beat in [4.5_f64, 40.5_f64] {
        h.app.state.audio_player_slots().clock.publish(0, beat, 0.0, true);
        h.sync();
        h.show_all();
        h.editor.refresh_runtime_side_effects();
        let frame_wrap = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
        let mixer_wrap = frame_wrap
            .tiles
            .iter()
            .find(|t| t.frame.buffer_name == "*mixer*")
            .expect("*mixer* tile on wrap");
        let prep_wrap = retained.prepare(
            mixer_wrap.frame.widget_layout.as_deref().expect("mixer layout"),
            mixer_wrap.frame.widget_layout_cache_key,
            mixer_wrap.frame.widget_content_cache_key,
            &mixer_wrap.frame.dirty_widget_ids,
            vp,
            visible,
        );
        assert_eq!(mixer_wrap.frame.widget_layout_cache_key, base_layout_rev, "loop wrap must not bump layout revision");
        assert_eq!(prep_wrap.reindexed_nodes, 0, "loop wrap must not reindex *mixer* RetainedScene");
    }
    let after_wrap = h.editor.runtime().ui_work_counters();
    assert_eq!(after_wrap.full_buffer_reruns - before_wrap.full_buffer_reruns, 0, "loop wrap must not rerun any full buffer");
    assert_eq!(after_wrap.subtree_reruns - before_wrap.subtree_reruns, 0, "loop wrap must not rerun any subtree");

    // 3. Playing -> Stopped transition: zero relayouts, zero subtree reruns, zero RetainedScene reindex.
    let before_stop = h.editor.runtime().ui_work_counters();
    h.app
        .state
        .transport
        .playing
        .store(false, std::sync::atomic::Ordering::Relaxed);
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame_stop = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let after_stop = h.editor.runtime().ui_work_counters();
    let mixer_stop = frame_stop
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile on stop");
    let prep_stop = retained.prepare(
        mixer_stop.frame.widget_layout.as_deref().expect("mixer layout"),
        mixer_stop.frame.widget_layout_cache_key,
        mixer_stop.frame.widget_content_cache_key,
        &mixer_stop.frame.dirty_widget_ids,
        vp,
        visible,
    );
    assert_eq!(after_stop.full_buffer_reruns - before_stop.full_buffer_reruns, 0, "stop must not rerun any full buffer");
    assert_eq!(after_stop.subtree_reruns - before_stop.subtree_reruns, 0, "stop must not rerun any subtree");
    assert_eq!(mixer_stop.frame.widget_layout_cache_key, base_layout_rev, "stop must not bump *mixer* layout revision");
    assert_eq!(prep_stop.reindexed_nodes, 0, "stop must not reindex *mixer* RetainedScene");

    // 4. Right-clicking a track strip (opens `track-context-menu` with Clips/Devices checkmarks):
    // must NOT re-evaluate `mixer-body`, must NOT bump layout revision, and must NOT reindex RetainedScene.
    let before_strip_menu = h.editor.runtime().ui_work_counters();
    h.eval("(eseq.mixer/open-strip-menu (dict :at (dict :col 10 :row 10)) (eseq.kinds/track 0) nil)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame_menu = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let after_strip_menu = h.editor.runtime().ui_work_counters();
    let mixer_menu = frame_menu
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile with strip menu");
    let prep_menu = retained.prepare(
        mixer_menu.frame.widget_layout.as_deref().expect("mixer layout"),
        mixer_menu.frame.widget_layout_cache_key,
        mixer_menu.frame.widget_content_cache_key,
        &mixer_menu.frame.dirty_widget_ids,
        vp,
        visible,
    );
    assert_eq!(after_strip_menu.full_buffer_reruns - before_strip_menu.full_buffer_reruns, 0, "strip right-click must not rerun mixer-body");
    assert_eq!(mixer_menu.frame.widget_layout_cache_key, base_layout_rev, "strip right-click must not bump *mixer* layout revision");
    assert_eq!(prep_menu.reindexed_nodes, 0, "strip right-click must not reindex *mixer* RetainedScene");
    assert!(!prep_menu.overlay.is_empty(), "strip right-click must paint the context menu overlay");
    h.eval("(set! eseq.mixer/strip-menu.open false)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame_close = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let mixer_close = frame_close.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let _ = retained.prepare(
        mixer_close.frame.widget_layout.as_deref().unwrap(),
        mixer_close.frame.widget_layout_cache_key,
        mixer_close.frame.widget_content_cache_key,
        &mixer_close.frame.dirty_widget_ids,
        vp,
        visible,
    );

    // 5. Right-clicking mixer ground (opens `mixer-settings-menu` with Clips/Devices checkmarks):
    let before_settings_menu = h.editor.runtime().ui_work_counters();
    h.eval("(eseq.view-kit/open-menu! eseq.mixer/mixer-settings-menu (dict :at (dict :col 12 :row 12)))");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame_settings = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let after_settings_menu = h.editor.runtime().ui_work_counters();
    let mixer_settings = frame_settings
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile with settings menu");
    let prep_settings = retained.prepare(
        mixer_settings.frame.widget_layout.as_deref().expect("mixer layout"),
        mixer_settings.frame.widget_layout_cache_key,
        mixer_settings.frame.widget_content_cache_key,
        &mixer_settings.frame.dirty_widget_ids,
        vp,
        visible,
    );
    assert_eq!(after_settings_menu.full_buffer_reruns - before_settings_menu.full_buffer_reruns, 0, "mixer settings right-click must not rerun mixer-body");
    assert_eq!(mixer_settings.frame.widget_layout_cache_key, base_layout_rev, "mixer settings right-click must not bump *mixer* layout revision");
    assert_eq!(prep_settings.reindexed_nodes, 0, "mixer settings right-click must not reindex *mixer* RetainedScene");
    assert!(!prep_settings.overlay.is_empty(), "mixer settings right-click must paint the context menu overlay");
}

#[test]
fn clip_stop_row_shows_active_pattern_and_rack_clip_numbers_without_relayout() {
    let mut h = distro();
    let (gid, _) = h.app.create_drum_rack_recorded(Some("Kit".into())).expect("add drum rack");
    let pad_track = h.app.graph_controller().add_blank_sampler_track().expect("pad track");
    h.app
        .assign_rack_pad_track_recorded(gid, sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE, pad_track)
        .expect("assign rack pad");
    h.app
        .convert_rack_to_clips_recorded(gid)
        .expect("convert rack to clips");
    h.share_buses_and_groups();
    h.drain();
    h.sync();
    // Clone 2 more scenes so Bank A has 3 scenes (clips 1..3 on the drum rack),
    // give track 0 distinct patterns (1, 2, 3) on scenes 0..2, and switch back to scene 0.
    for _ in 0..2 {
        h.command("clone-pattern", Value::Nil);
    }
    let base_pid = h
        .app
        .state
        .track_pattern_cells(0)
        .first()
        .expect("base pattern")
        .pattern_id;
    let num_tracks = h.app.tracks.len();
    let mut scene_pids = vec![base_pid];
    for _ in 0..2 {
        let pid = h
            .app
            .state
            .duplicate_track_pattern_to_next_slot(
                0,
                base_pid,
                num_tracks,
                &h.app.graph.track_buffer_ids,
                &h.app.graph.track_sample_rates,
                &h.app.tracks,
                &h.app.graph.track_instrument_types,
            )
            .expect("duplicate pattern");
        scene_pids.push(pid);
    }
    h.app.state.with_scenes_mut(|scenes| {
        scenes.set_cell(1, 0, scene_pids[1]);
        scenes.set_cell(2, 0, scene_pids[2]);
    });
    let expected_scene2_pid = scene_pids[2].0.to_string();
    h.share_buses_and_groups();
    h.eval("(host-command \"switch-pattern\" (dict :idx 0 :quantize \"off\"))");
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-project-show-clips true)");
    h.eval("(set! eseq.seq-core-state/mixer-project-show-devices true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(set! eseq.seq-core-state/sequencer-panel-visible false)");
    h.eval("(set! eseq.seq-core-state/lower-panel-visible false)");
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();

    fn find_node<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if node.props.get("key") == Some(&Value::String(key.to_string())) {
            return Some(node);
        }
        node.children.iter().find_map(|c| find_node(c, key))
    }
    let vp = eseqlisp::widget_render::WidgetViewport {
        cell_w: 8.0,
        cell_h: 16.0,
        vp_w: 1600.0,
        vp_h: 960.0,
        time_seconds: 0.0,
        focused_widget_id: None,
        focused_branch: false,
        scroll_top: 0.0,
        overlay_viewport_bottom: 960.0,
        scroll_left: 0.0,
        inherited_hover: false,
    };
    use eseqlisp::widget_render::WidgetDefinition;
    let status_texts = |layout: &eseqlisp::layout::LayoutNode, key: &str| -> Vec<String> {
        let node = find_node(layout, key).unwrap_or_else(|| panic!("missing {key}"));
        assert!(
            node.rect.width > 0.0 && node.rect.height > 0.0,
            "{key} must have finite nonzero rect: {:?}",
            node.rect
        );
        eseqlisp::widget_render::clip_status::CLIP_STATUS_WIDGET
            .build_primitives("clip-status", node, vp)
            .into_iter()
            .filter_map(|p| match p {
                eseqlisp::widget_render::GpuPrimitive::ProportionalText(t) => Some(t.text),
                _ => None,
            })
            .collect()
    };

    // Stopped on scene 0: track 0 shows pattern "1" and drum rack shows clip "1".
    let frame0 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let mixer0 = frame0.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let layout0 = mixer0.frame.widget_layout.as_deref().unwrap();
    let base_layout_rev = mixer0.frame.widget_layout_cache_key;
    assert_eq!(status_texts(layout0, "mixer-clip-status-0"), vec!["1"]);
    let rack_key = format!("mixer-rack-clip-status-{gid}");
    assert_eq!(status_texts(layout0, &rack_key), vec!["1"]);

    // Switch to scene 2 (distinct pattern on track 0, clip 3 on drum rack) and play:
    // track 0 shows dimmed pattern id left of pie pass & length, drum rack shows "3",
    // with ZERO *mixer* layout revision bump.
    h.eval("(host-command \"switch-pattern\" (dict :idx 2 :quantize \"off\" :now true))");
    h.app
        .state
        .transport
        .playing
        .store(true, std::sync::atomic::Ordering::Relaxed);
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame1 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let mixer1 = frame1.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let layout1 = mixer1.frame.widget_layout.as_deref().unwrap();
    assert_eq!(
        mixer1.frame.widget_layout_cache_key, base_layout_rev,
        "switching scene/pattern and playing must not bump *mixer* layout revision"
    );
    let t0_playing = status_texts(layout1, "mixer-clip-status-0");
    assert_eq!(
        t0_playing.first().map(String::as_str),
        Some(expected_scene2_pid.as_str()),
        "track 0 should show scene 2's pattern id left of pie: {t0_playing:?}"
    );
    assert_eq!(t0_playing.len(), 3, "playing track 0 should show [pattern, passes, length]: {t0_playing:?}");
    assert_eq!(status_texts(layout1, &rack_key), vec!["3"]);

    // Launch rack clip 2 -> rack status updates to "2"; silence rack -> hides number.
    h.eval(&format!(
        "(let ((g (first (filter (lambda (x) (= x.gid {gid})) (eseq.kinds/groups)))))
           (eseq.kinds/launch-rack-clip! (nth g.clips 1)))"
    ));
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame2 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let mixer2 = frame2.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let layout2 = mixer2.frame.widget_layout.as_deref().unwrap();
    assert_eq!(status_texts(layout2, &rack_key), vec!["2"]);

    h.eval(&format!(
        "(let ((g (first (filter (lambda (x) (= x.gid {gid})) (eseq.kinds/groups)))))
           (eseq.kinds/silence-rack! g))"
    ));
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame3 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    let mixer3 = frame3.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let layout3 = mixer3.frame.widget_layout.as_deref().unwrap();
    assert!(
        status_texts(layout3, &rack_key).is_empty(),
        "silenced rack must hide clip number"
    );
}

#[test]
fn clicking_mixer_clips_with_piano_roll_open_does_not_rerender_mixer_grids() {
    let mut h = distro();
    // Build a 14-track x 10-clip session with *piano-roll* open below *mixer*
    // (the exact real-world layout where clicking clips triggers `select-pattern-clip!`
    // -> `launch-track-pattern` + `selection.track` switch + `sync_host_kinds`).
    while h.app.tracks.len() < 14 {
        h.app.graph_controller().add_empty_track().expect("add");
    }
    let num_tracks = h.app.tracks.len();
    for ti in 0..num_tracks {
        let base_pid = h
            .app
            .state
            .track_pattern_cells(ti)
            .first()
            .expect("base pattern")
            .pattern_id;
        for _ in 0..9 {
            h.app
                .state
                .duplicate_track_pattern_to_next_slot(
                    ti,
                    base_pid,
                    num_tracks,
                    &h.app.graph.track_buffer_ids,
                    &h.app.graph.track_sample_rates,
                    &h.app.tracks,
                    &h.app.graph.track_instrument_types,
                )
                .expect("duplicate pattern");
        }
    }
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(set! eseq.seq-core-state/sequencer-panel-visible false)");
    h.eval("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track 5)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 50);

    // Click clip slot 2 on track 5 (same track, different pattern while stopped
    // with piano roll visible -> invokes `launch-track-pattern`).
    let mixer_revision = h.buffer_tree("*mixer*").1;
    let before_same = h.editor.runtime().ui_work_counters();
    let t0 = std::time::Instant::now();
    h.eval(
        "(let ((t (eseq.kinds/track 5)))
           (let ((c (nth t.cells 2)))
             (eseq.mixer/select-pattern-clip! t c.slot c)))",
    );
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 50);
    let same_track_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let after_same = h.editor.runtime().ui_work_counters();

    // Click clip slot 3 on track 6 (cross-track switch + `launch-track-pattern`).
    let before_cross = h.editor.runtime().ui_work_counters();
    let t1 = std::time::Instant::now();
    h.eval(
        "(let ((t (eseq.kinds/track 6)))
           (let ((c (nth t.cells 3)))
             (eseq.mixer/select-pattern-clip! t c.slot c)))",
    );
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 50);
    let cross_track_ms = t1.elapsed().as_secs_f64() * 1000.0;
    let after_cross = h.editor.runtime().ui_work_counters();

    println!(
        "14x10 clip click (piano roll open): same_track={same_track_ms:.2}ms (full={} sub={}) cross_track={cross_track_ms:.2}ms (full={} sub={})",
        after_same.full_buffer_reruns - before_same.full_buffer_reruns,
        after_same.subtree_reruns - before_same.subtree_reruns,
        after_cross.full_buffer_reruns - before_cross.full_buffer_reruns,
        after_cross.subtree_reruns - before_cross.subtree_reruns,
    );
    // Neither same-track nor cross-track clip clicks may ever re-render any
    // mixer clip grid subtree or full *mixer* buffer (only *piano-roll* / *detail-bar*
    // may update).
    assert_eq!(
        h.buffer_tree("*mixer*").1,
        mixer_revision,
        "clip clicks with piano roll open must re-render nothing in the mixer"
    );
}

#[test]
fn double_clicking_midi_clip_opens_piano_roll_without_playing_it() {
    let mut h = distro();
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(set! eseq.seq-core-state/lower-panel-visible false)");
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    h.drain();
    h.sync();

    let pid_a = h
        .app
        .state
        .track_pattern_cells(0)
        .first()
        .expect("clip A")
        .pattern_id;
    // Duplicate clip A -> clip B in slot 1 (non-playing).
    let pid_b = h
        .app
        .state
        .duplicate_track_pattern_to_next_slot(
            0,
            pid_a,
            h.app.tracks.len(),
            &h.app.graph.track_buffer_ids,
            &h.app.graph.track_sample_rates,
            &h.app.tracks,
            &h.app.graph.track_instrument_types,
        )
        .expect("clip B");
    // Give clip B a custom name and mark transport as playing on clip A.
    h.app
        .state
        .rename_track_pattern(0, pid_b, "Hook B".to_string());
    h.app
        .state
        .transport
        .playing
        .store(true, std::sync::atomic::Ordering::Relaxed);
    h.sync();
    h.show_all();

    let active_pid = |h: &Harness| {
        h.app
            .state
            .track_pattern_cells(0)
            .into_iter()
            .find(|c| c.active_effective)
            .map(|c| c.pattern_id)
    };
    assert_eq!(
        active_pid(&h),
        Some(pid_a),
        "clip A must initially be the active/playing clip"
    );

    // Double-click clip B while clip A is playing: must open *piano-roll*
    // focused on clip B WITHOUT launching/playing clip B!
    h.eval(&format!(
        "(let ((t (eseq.kinds/track 0)))
           (let ((c (first (filter |x| (= x.pid {}) t.cells))))
             (eseq.mixer/open-pattern-clip-editor c c.slot)))",
        pid_b.0
    ));
    h.drain();
    h.sync();
    h.show_all();

    assert_eq!(
        active_pid(&h),
        Some(pid_a),
        "double-clicking clip B must NOT launch or play clip B; clip A must remain active"
    );
    assert_eq!(
        h.app.track_edit_focus(0),
        sequencer::app::focus::EditFocus::Pattern {
            track: 0,
            pattern: pid_b,
        },
        "piano roll edit focus must point to clip B"
    );
    assert_eq!(
        h.eval("(let ((pr eseq.kinds/piano-roll)) pr.focus-kind)"),
        Value::String("pattern".into())
    );
    assert_eq!(
        h.eval("(let ((pr eseq.kinds/piano-roll)) pr.focus-label)"),
        Value::String("Hook B".into())
    );
    assert_eq!(
        h.eval("eseq.seq-core-state/lower-panel-visible"),
        Value::Bool(true),
        "double-clicking clip B must reveal *piano-roll*"
    );

    // Clicking clip B's play button IS the manual trigger that launches it and
    // clears the non-playing edit pin back to live follow (with launch quantize off
    // so it takes effect immediately without waiting for the bar boundary).
    h.eval("(let ((tr eseq.kinds/transport)) (set! tr.launch-quantize \"off\"))");
    h.drain();
    h.sync();
    h.eval(&format!(
        "(let ((t (eseq.kinds/track 0)))
           (let ((c (first (filter |x| (= x.pid {}) t.cells))))
             (eseq.mixer/launch-pattern-clip-slot! t c.slot c)))",
        pid_b.0
    ));
    h.drain();
    h.sync();
    assert_eq!(
        active_pid(&h),
        Some(pid_b),
        "clicking clip B's play button must launch clip B"
    );
    assert_eq!(
        h.app.track_edit_focus(0),
        sequencer::app::focus::EditFocus::Live { track: 0 }
    );
}

#[test]
fn scene_change_minimally_scrolls_mixer_clips_into_view() {
    let mut h = distro();
    // Create 12 scenes (rows 0..11) so rows past ~5 are scrolled out of view.
    for _ in 0..11 {
        h.command("clone-pattern", Value::Nil);
    }
    // Start back at scene 0.
    h.eval("(host-command \"switch-pattern\" (dict :idx 0 :quantize \"off\"))");
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(set! eseq.seq-core-state/sequencer-panel-visible false)");
    h.eval("(set! eseq.seq-core-state/lower-panel-visible false)");
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();

    // Render with a short mixer viewport (~28 rows total => ~6-8 clip rows visible
    // out of 12 scenes so scenes 9-11 start out of view).
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 160, 28);
    let mixer_tile = frame
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile");
    let layout = mixer_tile.frame.widget_layout.as_deref().expect("mixer layout");
    fn find_node<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        let key_prop = node.props.get("key").and_then(|v| match v {
            Value::String(s) => Some(s == key || s.ends_with(&format!("/{key}"))),
            _ => None,
        }) == Some(true);
        let stable_match = node
            .stable_key
            .as_deref()
            .is_some_and(|s| s == key || s.ends_with(&format!("/{key}")));
        if key_prop || stable_match {
            return Some(node);
        }
        node.children.iter().find_map(|c| find_node(c, key))
    }
    let scroll_node = find_node(layout, "pattern-clip-slots-0").unwrap_or_else(|| {
        let mut scrolls = Vec::new();
        fn collect_scrolls(n: &eseqlisp::layout::LayoutNode, out: &mut Vec<String>) {
            if n.widget_type == "scroll" {
                out.push(format!("{:?}/{:?}", n.props.get("key"), n.stable_key));
            }
            for c in &n.children {
                collect_scrolls(c, out);
            }
        }
        collect_scrolls(layout, &mut scrolls);
        panic!("track 0 clip scroll not found (tile rect {:?}); scrolls={scrolls:?}", mixer_tile.rect);
    });
    let scroll_key = eseqlisp::widget_render::scroll::scroll_state_key(scroll_node);
    let initial_state = eseqlisp::widget_render::scroll::get_scroll_state(scroll_key);
    assert!(
        initial_state.viewport_height > 2.0 && initial_state.content_height > initial_state.viewport_height + 2.0,
        "clip list must overflow viewport for this test: {initial_state:?}"
    );
    assert!((initial_state.offset_y - 0.0).abs() < 1e-3);

    let row1_rect = find_node(layout, "pattern-clip-slot-0-1").expect("row 1 slot").rect;
    let row10_rect = find_node(layout, "pattern-clip-slot-0-10").expect("row 10 slot").rect;
    let row1_top = row1_rect.row - scroll_node.rect.row;
    let row10_top = row10_rect.row - scroll_node.rect.row;
    let row10_bot = row10_top + row10_rect.height;

    // 1. Switch to scene 1 (already visible at offset 0) -> must NOT scroll.
    h.eval("(host-command \"switch-pattern\" (dict :idx 1 :quantize \"off\"))");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 160, 28);
    let after_visible = eseqlisp::widget_render::scroll::get_scroll_state(scroll_key);
    assert!(
        (after_visible.offset_y - 0.0).abs() < 1e-3,
        "switching to an already-visible scene must not scroll: {after_visible:?}"
    );

    // 2. Switch to scene 10 (hidden below viewport) -> must minimally scroll down
    //    so row 10 is fully viewable at the bottom edge.
    h.eval("(host-command \"switch-pattern\" (dict :idx 10 :quantize \"off\"))");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 160, 28);
    let after_down = eseqlisp::widget_render::scroll::get_scroll_state(scroll_key);
    assert!(
        after_down.offset_y > 0.5,
        "switching to offscreen scene 10 must scroll down: {after_down:?}"
    );
    assert!(
        row10_top >= after_down.offset_y - 0.02
            && row10_bot <= after_down.offset_y + after_down.viewport_height + 0.02,
        "row 10 [{row10_top}, {row10_bot}] must be visible in [{}, {}]",
        after_down.offset_y,
        after_down.offset_y + after_down.viewport_height
    );
    // Minimal scroll down from 0 means row 10 sits right at the bottom edge!
    let expected_min_down = (row10_bot - after_down.viewport_height).max(0.0);
    assert!(
        (after_down.offset_y - expected_min_down).abs() < 0.05,
        "expected minimal scroll down {expected_min_down}, got {}",
        after_down.offset_y
    );

    // 3. Switch to scene 9 (already visible at `after_down.offset_y`) -> must NOT scroll.
    h.eval("(host-command \"switch-pattern\" (dict :idx 9 :quantize \"off\"))");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 160, 28);
    let after_stay = eseqlisp::widget_render::scroll::get_scroll_state(scroll_key);
    assert!(
        (after_stay.offset_y - after_down.offset_y).abs() < 1e-3,
        "scene 9 is already visible, so scroll must stay put: before={}, after={}",
        after_down.offset_y,
        after_stay.offset_y
    );

    // 4. Switch to scene 1 (hidden above viewport) -> must minimally scroll up
    //    so row 1 sits at the top edge (`offset_y ≈ row1_top`, NOT all the way to 0!).
    h.eval("(host-command \"switch-pattern\" (dict :idx 1 :quantize \"off\"))");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 160, 28);
    let after_up = eseqlisp::widget_render::scroll::get_scroll_state(scroll_key);
    assert!(
        (after_up.offset_y - row1_top).abs() < 0.05,
        "expected minimal scroll up to row 1 (offset ~{row1_top}), got {}",
        after_up.offset_y
    );
}

#[test]
fn scene_change_scrolls_grouped_and_ungrouped_38_scenes_fully_into_view() {
    let mut h = distro();
    let g1 = h.app.graph_controller().add_blank_sampler_track().expect("g1");
    let g2 = h.app.graph_controller().add_modulator_track().expect("g2");
    let g3 = h.app.graph_controller().add_blank_sampler_track().expect("g3");
    let tail = h.app.graph_controller().add_blank_sampler_track().expect("tail");
    let _bus = h.app.group_tracks_recorded(vec![g1, g2, g3]).expect("group tracks");
    let _ = tail;
    h.drain();
    h.sync();
    // Create 24 scenes in Bank A (0..23), then 15 scenes in Bank B (24..38 -> Pattern 25..39).
    for _ in 0..23 {
        h.command("clone-pattern", Value::Nil);
    }
    h.command("copy-scene-to-new-bank", Value::Nil);
    for _ in 0..14 {
        h.command("clone-pattern", Value::Nil);
    }
    h.drain();
    h.sync();
    // View Bank B and start on scene 24 (Pattern 25).
    h.eval("(let ((bs (eseq.kinds/banks))) (when (> (len bs) 1) (eseq.scene-banks/view-scene-bank! (nth bs 1))))");
    h.eval("(host-command \"switch-pattern\" (dict :idx 24 :quantize \"off\"))");
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(set! eseq.seq-core-state/sequencer-panel-visible false)");
    h.eval("(set! eseq.seq-core-state/lower-panel-visible false)");
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();

    // Render at tall height first, then drag meter/clip divider up so clip viewport is ~5-6 rows.
    h.editor.runtime_mut().set_layout_aspect(2.0);
    let _frame0 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 42);
    h.eval("(eseq.mixer/preview-meter-section! 8.5)");
    h.drain();
    h.sync();
    h.editor.refresh_runtime_side_effects();
    let _frame_drag = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 42);
    h.eval("(eseq.mixer/commit-meter-section!)");
    h.drain();
    h.sync();
    h.editor.refresh_runtime_side_effects();
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 42);
    let mixer_tile = frame
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile");
    let layout = mixer_tile.frame.widget_layout.as_deref().expect("mixer layout");
    fn find_node<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        let key_prop = node.props.get("key").and_then(|v| match v {
            Value::String(s) => Some(s == key || s.ends_with(&format!("/{key}"))),
            _ => None,
        }) == Some(true);
        let stable_match = node
            .stable_key
            .as_deref()
            .is_some_and(|s| s == key || s.ends_with(&format!("/{key}")));
        if key_prop || stable_match {
            return Some(node);
        }
        node.children.iter().find_map(|c| find_node(c, key))
    }

    let ungrouped_scroll = find_node(layout, "pattern-clip-slots-0").expect("ungrouped scroll");
    let grouped_scroll = find_node(layout, &format!("pattern-clip-slots-{g1}")).expect("grouped scroll");
    let ug_key = eseqlisp::widget_render::scroll::scroll_state_key(ungrouped_scroll);
    let gr_key = eseqlisp::widget_render::scroll::scroll_state_key(grouped_scroll);
    let ug_s0 = eseqlisp::widget_render::scroll::get_scroll_state(ug_key);
    let gr_s0 = eseqlisp::widget_render::scroll::get_scroll_state(gr_key);
    assert!(
        ug_s0.viewport_height >= 3.0 && gr_s0.viewport_height >= 3.0,
        "expected multi-row viewports after divider drag: ug={ug_s0:?} gr={gr_s0:?}"
    );
    let r37_ug = find_node(layout, "pattern-clip-slot-0-37").expect("ug row 37").rect;
    let r37_gr = find_node(layout, &format!("pattern-clip-slot-{g1}-37")).expect("gr row 37").rect;
    let r37_ug_top = r37_ug.row - ungrouped_scroll.rect.row;
    let r37_ug_bot = r37_ug_top + r37_ug.height;
    let r37_gr_top = r37_gr.row - grouped_scroll.rect.row;
    let r37_gr_bot = r37_gr_top + r37_gr.height;

    // 1. Switch to scene 37 (Pattern 38) -> BOTH grouped and ungrouped strips must
    //    show 100% of row 37 (no sliver!).
    h.eval("(host-command \"switch-pattern\" (dict :idx 37 :quantize \"off\"))");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 42);
    let ug_s1 = eseqlisp::widget_render::scroll::get_scroll_state(ug_key);
    let gr_s1 = eseqlisp::widget_render::scroll::get_scroll_state(gr_key);
    assert!(
        r37_gr_top >= gr_s1.offset_y - 0.02
            && r37_gr_bot <= gr_s1.offset_y + gr_s1.viewport_height + 0.02,
        "grouped track row 37 [{r37_gr_top}, {r37_gr_bot}] must be fully visible in [{}, {}]",
        gr_s1.offset_y,
        gr_s1.offset_y + gr_s1.viewport_height
    );
    assert!(
        r37_ug_top >= ug_s1.offset_y - 0.02
            && r37_ug_bot <= ug_s1.offset_y + ug_s1.viewport_height + 0.02,
        "ungrouped track row 37 [{r37_ug_top}, {r37_ug_bot}] must be fully visible in [{}, {}]",
        ug_s1.offset_y,
        ug_s1.offset_y + ug_s1.viewport_height
    );

    // 2. Clone a brand-new scene (row 39) at the end of Bank B: the reveal runs
    //    after `*mixer*` lays out the new row, so row 39 is 100% visible on the
    //    very next frame!
    h.command("clone-pattern", Value::Nil);
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame_cloned = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 42);
    let mixer_cloned = frame_cloned
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile after clone");
    let layout_cloned = mixer_cloned.frame.widget_layout.as_deref().expect("mixer layout after clone");
    let gr_scroll_cloned = find_node(layout_cloned, &format!("pattern-clip-slots-{g1}")).expect("grouped scroll after clone");
    let r39_gr = find_node(layout_cloned, &format!("pattern-clip-slot-{g1}-39")).expect("gr row 39").rect;
    let r39_top = r39_gr.row - gr_scroll_cloned.rect.row;
    let r39_bot = r39_top + r39_gr.height;
    let gr_s2 = eseqlisp::widget_render::scroll::get_scroll_state(
        eseqlisp::widget_render::scroll::scroll_state_key(gr_scroll_cloned),
    );
    assert!(
        r39_top >= gr_s2.offset_y - 0.02
            && r39_bot <= gr_s2.offset_y + gr_s2.viewport_height + 0.02,
        "cloned scene row 39 [{r39_top}, {r39_bot}] must be fully visible in [{}, {}]",
        gr_s2.offset_y,
        gr_s2.offset_y + gr_s2.viewport_height
    );
}

#[test]
fn scene_change_reveals_clip_bearing_drum_rack_and_shorter_group_together() {
    let mut h = distro();
    // Group 1: a clip-bearing drum rack with 3 member tracks.
    let (rack_group_id, _) = h
        .app
        .create_drum_rack_recorded(Some("Group 1".into()))
        .expect("create drum rack");
    let r1 = h.app.graph_controller().add_blank_sampler_track().expect("r1");
    let r2 = h.app.graph_controller().add_blank_sampler_track().expect("r2");
    for (offset, track) in [(0, 0usize), (1, r1), (2, r2)] {
        h.app
            .assign_rack_pad_track_recorded(
                rack_group_id,
                sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE + offset,
                track,
            )
            .expect("assign rack pad");
    }
    h.app
        .convert_rack_to_clips_recorded(rack_group_id)
        .expect("convert rack to clips");

    // Group 2: a regular (non-rack) group with 2 member tracks.
    let g2a = h.app.graph_controller().add_blank_sampler_track().expect("g2a");
    let g2b = h.app.graph_controller().add_blank_sampler_track().expect("g2b");
    let _g2 = h.app.group_tracks_recorded(vec![g2a, g2b]).expect("group 2");
    h.share_buses_and_groups();
    h.drain();
    h.sync();

    // Clone 18 more scenes (19 scenes total: 0..18). Each clone forks the drum
    // rack's clip into a fresh rack clip + member patterns at row `scene_idx`.
    for _ in 0..18 {
        h.command("clone-pattern", Value::Nil);
    }
    // Mirror the user's real project: Group 2 only has 17 patterns (rows 0..16)
    // and reuses row 16's pattern in scenes 17 and 18, while the clip-bearing
    // drum rack (Group 1) has its own forked rack clip at row 17 in scene 17.
    h.app.state.with_scenes_mut(|scenes| {
        for track in [g2a, g2b] {
            let p16 = scenes.composed_scene_cell(16, track).expect("row 16 pattern");
            for s in [17usize, 18] {
                if let Some(old) = scenes.composed_scene_cell(s, track) {
                    scenes.set_cell(s, track, p16);
                    let _ = scenes.delete_track_pattern(track, old);
                }
            }
        }
    });
    h.share_buses_and_groups();
    h.eval("(host-command \"switch-pattern\" (dict :idx 0 :quantize \"off\"))");
    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(set! eseq.seq-core-state/sequencer-panel-visible false)");
    h.eval("(set! eseq.seq-core-state/lower-panel-visible false)");
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();

    // Size the clip area down to ~5 rows (matching the user's mixer split).
    h.editor.runtime_mut().set_layout_aspect(2.0);
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 42);
    h.eval("(eseq.mixer/preview-meter-section! 8.5)");
    h.drain();
    h.sync();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 42);
    h.eval("(eseq.mixer/commit-meter-section!)");
    h.drain();
    h.sync();
    h.editor.refresh_runtime_side_effects();
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 42);

    // Switch to scene 17: Group 1 (drum rack) plays its rack clip at row 17,
    // Group 2 plays its reused pattern at row 16.
    h.eval("(host-command \"switch-pattern\" (dict :idx 17 :quantize \"off\"))");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 42);

    // Verify the model itself reports the drum rack member's rack-composed
    // pattern as assigned & active at slot 17 (not missed due to empty raw scene.cells).
    let rack_cells = h.app.state.track_pattern_cells(r1);
    let rack_active = rack_cells
        .iter()
        .find(|c| c.assigned_to_current_scene)
        .expect("drum rack member must report an assigned pattern for scene 17");
    assert!(rack_active.active_effective, "rack member assigned cell must be active");
    assert_eq!(rack_active.slot, Some(17), "rack member scene-17 clip must sit at slot 17");

    let g2_cells = h.app.state.track_pattern_cells(g2a);
    let g2_active = g2_cells
        .iter()
        .find(|c| c.assigned_to_current_scene)
        .expect("group 2 track must report an assigned pattern for scene 17");
    assert_eq!(g2_active.slot, Some(16), "group 2 reused clip must sit at slot 16");

    let mixer_tile = frame
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .expect("*mixer* tile");
    let layout = mixer_tile.frame.widget_layout.as_deref().expect("mixer layout");
    fn find_node<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        let key_prop = node.props.get("key").and_then(|v| match v {
            Value::String(s) => Some(s == key || s.ends_with(&format!("/{key}"))),
            _ => None,
        }) == Some(true);
        let stable_match = node
            .stable_key
            .as_deref()
            .is_some_and(|s| s == key || s.ends_with(&format!("/{key}")));
        if key_prop || stable_match {
            return Some(node);
        }
        node.children.iter().find_map(|c| find_node(c, key))
    }

    let rack_scroll = find_node(layout, &format!("pattern-clip-slots-{r1}")).expect("rack scroll");
    let g2_scroll = find_node(layout, &format!("pattern-clip-slots-{g2a}")).expect("g2 scroll");
    let rack_slot = find_node(layout, &format!("pattern-clip-slot-{r1}-17")).expect("rack row 17");
    let g2_slot = find_node(layout, &format!("pattern-clip-slot-{g2a}-16")).expect("g2 row 16");

    let rack_state = eseqlisp::widget_render::scroll::get_scroll_state(
        eseqlisp::widget_render::scroll::scroll_state_key(rack_scroll),
    );
    let g2_state = eseqlisp::widget_render::scroll::get_scroll_state(
        eseqlisp::widget_render::scroll::scroll_state_key(g2_scroll),
    );
    let rack_top = rack_slot.rect.row - rack_scroll.rect.row;
    let rack_bot = rack_top + rack_slot.rect.height;
    let g2_top = g2_slot.rect.row - g2_scroll.rect.row;
    let g2_bot = g2_top + g2_slot.rect.height;

    assert!(
        rack_top >= rack_state.offset_y - 0.02
            && rack_bot <= rack_state.offset_y + rack_state.viewport_height + 0.02,
        "drum rack row 17 [{rack_top}, {rack_bot}] must be 100% visible (not 1 row off!) in [{}, {}]",
        rack_state.offset_y,
        rack_state.offset_y + rack_state.viewport_height
    );
    assert!(
        g2_top >= g2_state.offset_y - 0.02
            && g2_bot <= g2_state.offset_y + g2_state.viewport_height + 0.02,
        "group 2 row 16 [{g2_top}, {g2_bot}] must remain 100% visible alongside drum rack row 17 in [{}, {}]",
        g2_state.offset_y,
        g2_state.offset_y + g2_state.viewport_height
    );
}

#[test]
fn dragging_audio_clip_into_sampler_dry_resamples_warp_markers_across_targets() {
    let dir = tempfile::tempdir().unwrap();
    let wav = write_wav(dir.path(), "WarpClip.wav", 48_000); // 1.0 s = 2 beats at 120 BPM
    let init_wav = write_wav(dir.path(), "Initial.wav", 12_000);
    let mut h = distro();
    h.app.set_audio_store_dir(dir.path().join("store"));
    h.app.state.transport.bpm.store(120, std::sync::atomic::Ordering::Relaxed);

    // Add a real sampler track and an audio track with a warped session clip.
    let sampler_track = h
        .app
        .graph_controller()
        .add_track(std::path::Path::new(&init_wav))
        .expect("add sampler track");
    let audio_track = h.app.add_audio_track().unwrap();
    let clip_id = h
        .app
        .audio_clip_create(audio_track, &wav, "WarpClip", Some(0), None)
        .unwrap();
    h.app
        .audio_clip_edit(audio_track, clip_id, |c| {
            c.warp.enabled = true;
            c.warp.mode = sequencer::sequencer::WarpMode::Repitch;
            c.warp.sample_bpm = Some(120.0);
            c.warp.markers = vec![
                sequencer::instruments::warp_map::WarpMarker { frame: 0.0, beat: 0.0 },
                sequencer::instruments::warp_map::WarpMarker { frame: 12_000.0, beat: 3.0 },
                sequencer::instruments::warp_map::WarpMarker { frame: 48_000.0, beat: 4.0 },
            ];
            c.looping = true;
            c.loop_start = 0;
            c.loop_end = 48_000;
        })
        .unwrap();
    h.app.audio_clip_select(audio_track, clip_id).unwrap();
    h.clip_view_settle(&wav);
    h.sync();
    h.show_all();

    let list_has = |val: Option<&Value>, needle: &str| -> bool {
        matches!(
            val,
            Some(Value::List(items))
                if items.iter().any(|it| matches!(&*it.borrow(), Value::String(s) if s == needle))
        )
    };
    let eval_str = |h: &mut Harness, code: &str| match h.eval(code) {
        Value::String(s) => s,
        other => panic!("expected string from {code}, got {other:?}"),
    };

    // 1. UI drop-types & Clip View drag handle checks on rendered widget trees.
    assert!(
        eval_str(&mut h, &format!("(str (eseq.mixer/track-drop-types (eseq.kinds/track {sampler_track})))"))
            .contains("audio-clip"),
        "sampler mixer strip should accept audio-clip drops"
    );
    assert!(
        !eval_str(&mut h, &format!("(str (eseq.mixer/track-drop-types (eseq.kinds/track {audio_track})))"))
            .contains("audio-clip"),
        "audio track mixer strip should keep refusing audio-clip drops so clip slots own slot moves"
    );

    let mut seq_keyed = Vec::new();
    widgets_with_prop(&h.buffer_tree("*sequencer*").0, "key", &mut seq_keyed);
    let sampler_row = seq_keyed
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String(format!("track-drop-{sampler_track}"))))
        .expect("sampler track row in *sequencer*");
    assert!(
        list_has(sampler_row.get("drop-types"), "audio-clip")
            && list_has(sampler_row.get("drop-types"), "audio-region"),
        "sampler sequencer row should accept audio-clip and audio-region drops: {:?}",
        sampler_row.get("drop-types")
    );

    h.eval(&format!("(eseq.sequencer/select-track-for-edit (eseq.kinds/track {sampler_track}))"));
    h.sync();
    h.show_all();
    let mut fx_widgets = Vec::new();
    widgets_with_prop(&h.buffer_tree("*fx*").0, "debug-name", &mut fx_widgets);
    let sampler_panel = fx_widgets
        .into_iter()
        .find(|w| w.get("debug-name") == Some(&Value::String("sampler-panel".into())))
        .expect("sampler-panel in *fx*");
    assert!(
        list_has(sampler_panel.get("drop-types"), "audio-clip")
            && list_has(sampler_panel.get("drop-types"), "audio-region"),
        "sampler-panel should accept audio-clip and audio-region drops: {:?}",
        sampler_panel.get("drop-types")
    );

    // Clip View name header should be draggable with :drag-type "audio-clip".
    h.eval(&format!("(eseq.sequencer/select-track-for-edit (eseq.kinds/track {audio_track}))"));
    h.sync();
    h.show_all();
    let mut keyed = Vec::new();
    widgets_with_prop(&h.buffer_tree("*piano-roll*").0, "key", &mut keyed);
    let drag_header = keyed
        .into_iter()
        .find(|w| w.get("key") == Some(&Value::String("audio-clip-name-drag".into())))
        .expect("Clip View audio-clip-name-drag handle");
    assert_eq!(
        drag_header.get("drag-type"),
        Some(&Value::String("audio-clip".into()))
    );

    // 2. Drop the warped audio clip onto existing sampler track 0.
    h.eval(&format!(
        r#"(eseq.browser/drop-sound-on-track (dict :drag-type "audio-clip" :payload (dict :track {audio_track} :id {}) :target (dict :kind "sampler-panel" :track {sampler_track})))"#,
        clip_id.0
    ));
    h.drain();
    h.sync();

    let loaded_path = h
        .app
        .sampler_path_ref_for_track(sampler_track)
        .cloned()
        .expect("sampler track should have loaded dry-resampled path");
    assert_ne!(
        loaded_path,
        std::path::PathBuf::from(&wav),
        "sampler should load the dry-resampled WAV, not the raw unwarped source"
    );
    let decoded = sequencer::instruments::sample_core::decode_stereo(&loaded_path)
        .expect("decode sampler's dry-resampled wav");
    let frames = decoded.samples.len() / 2;
    assert!(
        (frames as i64 - 96_000).abs() <= 64,
        "sampler should hear the warped 4-beat dry resample (~96,000 frames, got {frames})"
    );

    // 3. Drop the warped audio clip onto the mixer's new-track drop zone.
    let tracks_before = h.app.tracks.len();
    h.eval(&format!(
        r#"(eseq.mixer/drop-sample-new-track (dict :drag-type "audio-clip" :payload (dict :track {audio_track} :id {})))"#,
        clip_id.0
    ));
    h.drain();
    h.sync();
    assert_eq!(
        h.app.tracks.len(),
        tracks_before + 1,
        "dropping an audio clip on the new-track zone should create a new sampler track"
    );
    let new_track = h.app.tracks.len() - 1;
    assert!(h.app.is_sampler_track(new_track));
    assert_eq!(
        h.app.sampler_path_ref_for_track(new_track),
        Some(&loaded_path),
        "content-addressed dry resample should land cleanly on the new sampler track"
    );

    // 4. Drop an arrangement audio region onto sampler track 0.
    let region_id = h
        .app
        .audio_regions_drop(audio_track, 0.0, &[std::path::PathBuf::from(&wav)])
        .expect("drop audio region")[0];
    h.app
        .audio_region_update(
            region_id,
            sequencer::app::audio_tracks::AudioRegionPatch {
                warp_enabled: Some(true),
                warp_mode: Some(sequencer::sequencer::WarpMode::Repitch),
                sample_bpm: Some(120.0),
                warp_markers: Some(vec![
                    sequencer::instruments::warp_map::WarpMarker { frame: 0.0, beat: 0.0 },
                    sequencer::instruments::warp_map::WarpMarker { frame: 24_000.0, beat: 2.5 },
                    sequencer::instruments::warp_map::WarpMarker { frame: 48_000.0, beat: 3.0 },
                ]),
                ..Default::default()
            },
            false,
        )
        .expect("edit region warp markers");
    h.app
        .audio_region_resize(region_id, 0.0, 3.0)
        .expect("resize region to 3 beats");
    h.eval(&format!(
        r#"(eseq.browser/drop-sound-on-track (dict :drag-type "audio-region" :payload (dict :region {}) :target (dict :kind "sampler-panel" :track {sampler_track})))"#,
        region_id.0
    ));
    h.drain();
    h.sync();
    let region_loaded_path = h
        .app
        .sampler_path_ref_for_track(sampler_track)
        .cloned()
        .expect("sampler track should have loaded dry-resampled region path");
    let region_decoded =
        sequencer::instruments::sample_core::decode_stereo(&region_loaded_path)
            .expect("decode sampler's dry-resampled region wav");
    let region_frames = region_decoded.samples.len() / 2;
    let region_seconds = region_frames as f64 / f64::from(region_decoded.sample_rate.max(1));
    assert!(
        (region_seconds - 1.5).abs() < 0.01,
        "sampler should hear the warped 3-beat arrangement region (~1.5s, got {region_seconds:.4}s / {region_frames} frames @ {}Hz)",
        region_decoded.sample_rate
    );
}

#[test]
fn typing_in_sample_browser_with_many_audio_clips_does_not_rebuild_mixer_or_full_browser() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut h = distro();
    let dir = tempfile::tempdir().unwrap();
    h.app.set_audio_store_dir(dir.path().join("store"));
    let wav = write_wav(dir.path(), "loop.wav", 48_000);

    let mut db = sequencer::sample_db::SampleDb::open_in_memory().unwrap();
    let song_hash = "0000000000000000000000000000000000000000000000000000000000000001";
    let drums_hash = "0000000000000000000000000000000000000000000000000000000000000002";
    let vocals_hash = "0000000000000000000000000000000000000000000000000000000000000003";
    db.insert_sample_with_tags(song_hash, Some("Kick Split Song"), &[]).unwrap();
    db.insert_stem_sample(drums_hash, Some("Kick Split Song (drums)"), &[], song_hash, "drums", "htdemucs").unwrap();
    db.insert_stem_sample(vocals_hash, Some("Kick Split Song (vocals)"), &[], song_hash, "vocals", "htdemucs").unwrap();
    for i in 0..500 {
        db.insert_sample_with_tags(&format!("hash{i:04}"), Some(&format!("Kick Sample {i}")), &[]).unwrap();
    }
    let browser = std::rc::Rc::new(std::cell::RefCell::new(
        crate::browser::DebouncedSampleBrowser::new(db, std::time::Duration::ZERO),
    ));
    crate::browser::register_sample_browser_native(h.editor.runtime_mut(), browser.clone());

    for ti in 0..8 {
        let track = h.app.add_audio_track().unwrap();
        for slot in 0..32 {
            h.app.audio_clip_create(
                track,
                &wav,
                &format!("Amaarae - Big Steppa · Seg {slot} Track {ti}"),
                Some(slot),
                None,
            ).unwrap();
        }
    }

    h.eval("(set! eseq.seq-core-state/mixer-show-clip-grid true)");
    h.eval("(set! eseq.seq-core-state/mixer-project-show-clips true)");
    h.eval("(set! eseq.seq-core-state/mixer-project-show-devices false)");
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(set! eseq.seq-core-state/sequencer-panel-visible false)");
    h.eval("(set! eseq.seq-core-state/browser-visible true)");
    h.eval("(eseq.browser/select-tab \"samples\")");
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    h.drain();
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();

    while browser.borrow().is_pending() {
        crate::browser::publish_sample_browser_results(&mut h.editor, &browser).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    let frame0 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 220, 65);
    let tile_names: Vec<_> = frame0.tiles.iter().map(|t| t.frame.buffer_name.as_str()).collect();
    let browser_tile = frame0.tiles.iter().find(|t| t.frame.buffer_name == "*samples*")
        .unwrap_or_else(|| panic!("*samples* tile missing; tiles={tile_names:?}"));
    let browser_tile_id = browser_tile.tile_id;
    let browser_layout = browser_tile.frame.widget_layout.as_deref().expect("browser layout");
    fn find_key_suffix<'a>(n: &'a eseqlisp::layout::LayoutNode, suffix: &str) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if n.stable_key.as_deref().is_some_and(|k| k.ends_with(suffix)) {
            return Some(n);
        }
        n.children.iter().find_map(|c| find_key_suffix(c, suffix))
    }
    // Verify split-song stem nesting happens directly inside DebouncedSampleBrowser
    // without Lisp-side nest-song-stems mapping over all rows.
    let samples_tree = find_key_suffix(browser_layout, "/samples-tab-tree").expect("samples-tab-tree");
    let Value::List(tree_items) = &samples_tree.props["items"] else { panic!("items list"); };
    let song_item = tree_items
        .iter()
        .find(|item| matches!(&*item.borrow(), Value::Map(m) if m.get("label").is_some_and(|v| *v.borrow() == Value::String("Kick Split Song".into()))))
        .expect("split song row");
    let Value::Map(song_map) = &*song_item.borrow() else { panic!("song map"); };
    let Value::List(stem_kids) = &*song_map["children"].borrow() else { panic!("nested stem children"); };
    assert_eq!(stem_kids.len(), 2, "split song should nest its 2 stems in canonical order");
    assert_eq!(*song_map["activate-parent"].borrow(), Value::Bool(true));
    assert_eq!(*song_map["auto-expand"].borrow(), Value::Bool(false));

    let search_node = find_key_suffix(browser_layout, "/search-input").expect("search-input");
    let search_key = search_node.stable_key.clone().expect("stable key");
    h.editor.switch_active_tile(browser_tile_id);
    assert!(h.editor.focus_widget_by_stable_key(&search_key, Some("text-input")));

    let vp = eseqlisp::widget_render::WidgetViewport {
        cell_w: 8.0, cell_h: 16.0, vp_w: 1760.0, vp_h: 1040.0,
        time_seconds: 0.0, focused_widget_id: h.editor.focused_widget_id(),
        focused_branch: false, scroll_top: 0.0, overlay_viewport_bottom: 1040.0,
        scroll_left: 0.0, inherited_hover: false,
    };
    let visible = eseqlisp::layout::Rect { col: 0.0, row: 0.0, width: 220.0, height: 65.0 };

    let mut scenes: HashMap<u32, eseqlisp::widget_render::retained_scene::RetainedScene> = HashMap::new();
    let frame_warm = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 220, 65);
    for t in &frame_warm.tiles {
        if let Some(layout) = t.frame.widget_layout.as_deref() {
            let _ = scenes.entry(t.tile_id).or_default().prepare(
                layout, t.frame.widget_layout_cache_key, t.frame.widget_content_cache_key,
                &t.frame.dirty_widget_ids, vp, visible,
            );
        }
    }

    let mixer_rev0 = frame_warm.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*")
        .map(|t| (t.frame.widget_layout_cache_key, t.frame.widget_content_cache_key));
    for ch in "kick".chars() {
        let work0 = h.editor.runtime().ui_work_counters();
        h.editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        let work_after_key = h.editor.runtime().ui_work_counters();
        assert_eq!(
            work_after_key.full_buffer_reruns - work0.full_buffer_reruns,
            0,
            "typing '{ch}' must never rerun the full *samples* buffer"
        );
        assert_eq!(
            work_after_key.subtree_reruns - work0.subtree_reruns,
            1,
            "typing '{ch}' must only rerun browser-search-header while debouncing, not browser-active-tab-panel"
        );

        while browser.borrow().is_pending() {
            crate::browser::publish_sample_browser_results(&mut h.editor, &browser).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 220, 65);
        let work1 = h.editor.runtime().ui_work_counters();

        assert_eq!(
            work1.full_buffer_reruns - work0.full_buffer_reruns,
            0,
            "publishing results for '{ch}' must update browser subtrees, never rerun the full *samples* buffer"
        );
        let mixer_tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("*mixer*");
        assert_eq!(
            Some((mixer_tile.frame.widget_layout_cache_key, mixer_tile.frame.widget_content_cache_key)),
            mixer_rev0,
            "typing '{ch}' in sample search must not invalidate *mixer*"
        );
        let mixer_prep = scenes.entry(mixer_tile.tile_id).or_default().prepare(
            mixer_tile.frame.widget_layout.as_deref().expect("mixer layout"),
            mixer_tile.frame.widget_layout_cache_key,
            mixer_tile.frame.widget_content_cache_key,
            &mixer_tile.frame.dirty_widget_ids,
            vp,
            visible,
        );
        assert_eq!(mixer_prep.rebuilt_nodes, 0, "typing '{ch}' must not repaint any *mixer* nodes");
        assert_eq!(mixer_prep.reindexed_nodes, 0, "typing '{ch}' must not reindex *mixer*");
    }
}






