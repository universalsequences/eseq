//! Spores with real stems through the real audio callback (eseq-j4q6.33).
//!
//! The kind tests stub the library and record clip launches; this one plays
//! a session: the production natives read a sample library of split songs,
//! each stem becomes a session audio clip on its rig track
//! (docs/audio-session-clips-spec.md), decoded in the background and
//! launched on the audio thread's bar boundaries, and
//! a `HeadlessPump` runs the playback callback and the scheduler between UI
//! frames, as the device stream would. Taps on the rig's tracks and group
//! buses record what each one sends to the mix.
//!
//! Ignored by default: it needs a library holding Madvillain's "Accordion",
//! "Rainbows" and "Money Folder" split into stems, named by
//! `ESEQ_TEST_SAMPLE_LIBRARY` (a copy, never the live `.local/`):
//!
//! ```sh
//! ESEQ_TEST_SAMPLE_LIBRARY=/path/to/library-copy cargo nextest run -p sequencer \
//!   --run-ignored only -E 'test(spores_live_audio)'
//! ```

use super::views::distro;
use super::*;
use sequencer::audio::HeadlessPump;
use std::os::raw::{c_int, c_void};

const SR: f64 = 44_100.0;
const ACCORDION: &str = "a56b351e64727571d67a4bc5faf4705c006248f67948adc31ec75dae21844f71";
const RAINBOWS: &str = "93815a87c08656fced84cf70fafcf6745798c3a2fcfafbfc66da940257689b2e";
const MONEY_FOLDER: &str = "2713ab99c870a52850de81bd819547106ac7c45c168f07a3c431e4b435851623";

// ── A recording sink ─────────────────────────────────────────────────────

/// Everything a tap has heard, interleaved stereo. Boxed: the node holds
/// its address.
#[derive(Default)]
struct Recording {
    samples: Vec<f32>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TapState {
    rec: *mut Recording,
}

unsafe extern "C" fn tap_init(state: *mut c_void, _sr: c_int, _max: c_int, initial: *const c_void) {
    let init = std::ptr::read_unaligned(initial.cast::<TapState>());
    std::ptr::write_unaligned(state.cast::<TapState>(), init);
}

unsafe extern "C" fn tap_process(
    inp: *const *mut f32,
    _out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let rec = &mut *std::ptr::read_unaligned(state.cast::<TapState>()).rec;
    let n = nframes.max(0) as usize;
    if sequencer::effects::silence::inputs_silent() {
        rec.samples.extend(std::iter::repeat(0.0).take(2 * n));
        return;
    }
    let left = std::slice::from_raw_parts(*inp.add(0), n);
    let right = std::slice::from_raw_parts(*inp.add(1), n);
    for i in 0..n {
        rec.samples.push(left[i]);
        rec.samples.push(right[i]);
    }
}

fn add_tap(lg: sequencer::audiograph::LiveGraphPtr, source: i32, rec: &mut Box<Recording>) {
    use sequencer::audiograph as g;
    let initial = TapState { rec: &mut **rec as *mut Recording };
    let vtable = g::NodeVTable { process: Some(tap_process), init: Some(tap_init), ..g::NodeVTable::default() };
    let name = std::ffi::CString::new(format!("spores_live_tap_{source}")).unwrap();
    unsafe {
        let id = g::add_node(
            lg.0,
            vtable,
            std::mem::size_of::<TapState>(),
            name.as_ptr(),
            2,
            0,
            (&initial as *const TapState).cast(),
            std::mem::size_of::<TapState>(),
        );
        assert!(id >= 0, "tap node");
        g::add_node_to_watchlist(lg.0, id);
        assert!(g::graph_connect(lg.0, source, 0, id, 0) && g::graph_connect(lg.0, source, 1, id, 1));
    }
}

// ── The live session ─────────────────────────────────────────────────────

struct Live {
    h: Harness,
    pump: HeadlessPump,
    id: u64,
    frame: u64,
    t0: std::time::Instant,
    rendered: u64,
    master: Vec<f32>,
    /// (name, recording) per tapped track or bus.
    taps: Vec<(String, Box<Recording>)>,
}

impl Live {
    fn eval(&mut self, code: &str) -> Value {
        self.h.eval(&format!("(import alez.spores.play :as play)\n(import alez.spores.rig :as rig)\n(let ((s (instance-ref {}))) {code})", self.id))
    }

    fn eval_str(&mut self, code: &str) -> String {
        match self.eval(code) {
            Value::String(s) => s,
            other => format!("{other:?}"),
        }
    }

    fn num(&mut self, code: &str) -> f64 {
        match self.eval(code) {
            Value::Number(n) => n,
            other => panic!("{code}: {other:?}"),
        }
    }

    /// One UI frame (1/60 s of audio): instance ticks, host commands, the
    /// production reactive tick, then the audio that frame's time covers.
    fn frame(&mut self) {
        self.frame += 1;
        let now = self.t0 + std::time::Duration::from_secs_f64(self.frame as f64 / 60.0);
        self.h.editor.runtime_mut().run_instance_ticks(now);
        self.h.drain();
        self.h.tick();
        self.h.show_all();
        self.h.drain();
        let target = (self.frame as f64 * SR / 60.0) as u64;
        let block = self.pump.block_frames();
        let mut out = vec![0.0f32; block * 2];
        while self.rendered < target {
            self.pump.render(&mut out);
            self.master.extend_from_slice(&out);
            self.rendered += block as u64;
        }
    }

    fn run(&mut self, seconds: f64) {
        for _ in 0..(seconds * 60.0).round() as usize {
            self.frame();
        }
    }

    fn run_until(&mut self, seconds: f64, mut done: impl FnMut(&mut Self) -> bool) -> bool {
        for _ in 0..(seconds * 60.0).round() as usize {
            self.frame();
            if done(self) {
                return true;
            }
        }
        false
    }

    fn tap(&self, name: &str) -> &[f32] {
        &self.taps.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("tap {name}")).1.samples
    }

    /// (applied, applied-beat) of track t's last clip launch.
    fn status(&mut self, track: usize) -> (f64, f64) {
        let v = self.eval(&format!("(let ((st (audio-clip-status {track}))) (list st.applied st.applied-beat st.requested))"));
        match v {
            Value::List(items) => {
                let n = |i: usize| match &*items[i].borrow() { Value::Number(n) => *n, _ => -1.0 };
                (n(0), n(1))
            }
            other => panic!("status: {other:?}"),
        }
    }
}

fn start() -> Option<Live> {
    let root = std::env::var_os("ESEQ_TEST_SAMPLE_LIBRARY")?;
    assert!(std::path::Path::new(&root).join("samples.db").is_file(), "no samples.db in {root:?}");
    let mut h = distro();
    // The event loop has ticked long before anyone creates an instance; the
    // first tick replaces the instance list (a project open).
    h.tick();
    h.eval("(import alez.spores.kind)");
    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command("instance-create", map_value([("kind", Value::String("alez/spores:spores".to_string()))]));
    let id = *crate::host_commands::instances::instance_ids(&h.app).difference(&before).next().expect("spores");
    let pump = HeadlessPump::new(
        h.app.graph.lg,
        h.shared.state.clone(),
        SR as u32,
        h.app.master_recorder.clone(),
        h.app.graph.bus_effect_runtime.clone(),
    );
    let mut live = Live {
        h, pump, id, frame: 0, t0: std::time::Instant::now(), rendered: 0,
        master: Vec::new(), taps: Vec::new(),
    };
    let built = live.run_until(8.0, |l| l.num("s.rig-stage") == 5.0);
    assert!(built, "rig never built: stage {}", live.num("s.rig-stage"));
    Some(live)
}

/// Tap each rig track and group bus where it leaves for the mix.
fn tap_rig(live: &mut Live) {
    let tracks: Vec<usize> = (0..8).map(|k| live.num(&format!("(let ((t (rig/rig-track s {k}))) t.index)")) as usize).collect();
    let lg = live.h.app.graph.lg;
    let names = ["drums A", "bass A", "drums B", "bass B", "vocals A", "vocals B", "synths A", "synths B"];
    for (k, index) in tracks.iter().enumerate() {
        let source = live.h.app.graph.track_node_ids[*index].pdc_id;
        let mut rec = Box::<Recording>::default();
        add_tap(lg, source, &mut rec);
        live.taps.push((names[k].to_string(), rec));
    }
    // Each card's group bus, by the group holding its base track.
    for (card, k) in [("rhythm", 0), ("vocals", 4), ("synths", 6)] {
        let group = live.h.app.groups.iter().find(|g| g.members.contains(&tracks[k])).expect("card group");
        let nodes = live.h.app.graph.bus_node_ids.iter().find(|n| n.id.0 == group.bus_id).expect("bus nodes");
        let mut rec = Box::<Recording>::default();
        add_tap(lg, nodes.pdc_id, &mut rec);
        live.taps.push((format!("{card} bus"), rec));
    }
}

// ── Measures ─────────────────────────────────────────────────────────────

fn mono(stereo: &[f32]) -> Vec<f32> {
    stereo.chunks_exact(2).map(|f| 0.5 * (f[0] + f[1])).collect()
}

fn rms(x: &[f32]) -> f64 {
    if x.is_empty() { return 0.0; }
    (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

fn db(x: f64) -> f64 { 20.0 * x.max(1e-9).log10() }

/// The stem file of `hash`, mono.
fn stem_mono(hash: &str) -> Vec<f32> {
    let root = std::path::PathBuf::from(std::env::var_os("ESEQ_TEST_SAMPLE_LIBRARY").unwrap());
    let path = std::fs::read_dir(root.join("samples")).unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.file_stem().and_then(|s| s.to_str()) == Some(hash))
        .unwrap_or_else(|| panic!("stem {hash}"));
    let s = sequencer::instruments::sample_core::decode_stereo(&path).expect("decode");
    assert_eq!(s.sample_rate, 44_100);
    mono(&s.samples)
}

/// Normalised cross-correlation of `out[a..a+n]` against `src[b+lag..]` for
/// lag in ±max: (best lag, its correlation).
fn best_lag(out: &[f32], a: usize, src: &[f32], b: usize, n: usize, max: i64) -> (i64, f64) {
    let x = &out[a..a + n];
    let ex = x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>().sqrt();
    let mut best = (0, -2.0);
    for lag in -max..=max {
        let start = b as i64 + lag;
        if start < 0 || start as usize + n > src.len() { continue; }
        let y = &src[start as usize..start as usize + n];
        let ey = y.iter().map(|v| (*v as f64).powi(2)).sum::<f64>().sqrt();
        let dot: f64 = x.iter().zip(y).map(|(a, b)| *a as f64 * *b as f64).sum();
        let c = dot / (ex * ey).max(1e-12);
        if c > best.1 { best = (lag, c); }
    }
    best
}

/// Within a sample of a bar line (4/4).
fn on_bar(beat: f64) -> bool {
    (beat / 4.0 - (beat / 4.0).round()).abs() < 1e-4
}

/// The largest sample-to-sample jump in `x[a..b]` (mono).
fn max_delta(x: &[f32], a: usize, b: usize) -> f64 {
    x[a.max(1)..b.min(x.len())].iter().zip(&x[a.max(1) - 1..]).map(|(v, p)| (*v - *p).abs() as f64).fold(0.0, f64::max)
}

#[test]
#[ignore = "needs ESEQ_TEST_SAMPLE_LIBRARY with real split songs"]
fn spores_live_audio_plays_real_stems_in_time_through_the_rig() {
    let Some(mut live) = start() else { return };
    for (hash, title) in [(ACCORDION, "Accordion"), (RAINBOWS, "Rainbows"), (MONEY_FOLDER, "Money Folder")] {
        assert_eq!(live.eval(&format!("(play/add-song! s \"{hash}\" \"{title}\")")), Value::Bool(true), "{title}");
    }
    live.run(0.2);
    tap_rig(&mut live);
    let session = live.eval_str("(str \"bpm \" (let ((tr eseq.kinds/transport)) tr.bpm) \" songs \" (map |x| (list x.title x.bpm x.key) (get s.session :songs)) \" options \" (map |c| (map |o| (if o (list o.song o.stems) nil) c.options) (get s.session :cards)))");
    eprintln!("session: {session}");

    // Adding the songs launched every base slot (stopped: current for Play).
    // Play starts them all from the top on Play's first frame.
    // Launches follow the transport's launch quantize: a bar here.
    live.eval("(host-command \"set-scene-launch-quantize\" \"1 bar\")");
    live.eval("(seq-set-playing true)");
    let applied = live.run_until(20.0, |l| [0usize, 1, 4, 6].iter().all(|&k| {
        let t = l.num(&format!("(let ((t (rig/rig-track s {k}))) t.index)")) as usize;
        l.status(t).0 > 0.0
    }));
    assert!(applied, "the base stems never landed");

    // The tab's waveforms draw the playhead, moving as the song plays.
    let tab = sequencer::lisp_host::instance_view_buffer_name("spores", "spores 1");
    live.h.eval(&format!("(set-layout (list :buf \"{tab}\" :hide-status true))"));
    live.h.editor.set_layout_viewport(180, 56);
    let playhead = |l: &Live| {
        let mut waves = Vec::new();
        super::views::widgets_with_prop(&l.h.buffer_tree(&tab).0, "playhead-time", &mut waves);
        let rhythm = waves.iter().find(|w| w.get("debug-name") == Some(&Value::String("spores-wave-Rhythm".into())));
        match rhythm.and_then(|w| w.get("playhead-time")) {
            Some(Value::Number(t)) => *t,
            other => panic!("no Rhythm waveform playhead: {other:?}"),
        }
    };
    live.run(0.5);
    let p0 = playhead(&live);
    live.run(1.0);
    let p1 = playhead(&live);
    eprintln!("Rhythm waveform playhead {p0:.2}s -> {p1:.2}s");
    assert!(p0 >= 0.0 && (p1 - p0 - 1.0).abs() < 0.2, "the waveform playhead follows the song: {p0} -> {p1}");
    let tracks: Vec<usize> = (0..8).map(|k| live.num(&format!("(let ((t (rig/rig-track s {k}))) t.index)")) as usize).collect();
    let land: Vec<(f64, f64)> = tracks.iter().map(|&t| live.status(t)).collect();
    eprintln!("landed: {land:?} at render frame {}", live.rendered);
    live.run(26.0);

    // Every base stem plays its file from the first downbeat as if it had
    // started on Play's first frame, whenever its buffer finished loading.
    let start_s = 2.05; // Accordion's first downbeat: where the base slots start.
    let mut lags = Vec::new();
    for (k, role, hash) in [(0usize, "drums", "cdc711fadf19326cb58311d3a1567315e5ca29c5b4e291e85054421edd1f45b5"),
                            (1, "bass", "da52678f4a0426b43ee6302dd897cf91fd19a8dadbc4403b588c067c953d900e"),
                            (4, "vocals", "b8a2710435e33e24fa4b76030b5ce438360d93a591d63a3ab1e23dbd8e919caf"),
                            (6, "other", "c6b030cc4fc604b5f3b3e4840aff9cd097bec78b335f759ced83b27c1bce2935")] {
        let name = live.taps[k].0.clone();
        let out = mono(live.tap(&name));
        let src = stem_mono(hash);
        for at in [3.0, 21.0, 24.0] {
            let a = (at * SR) as usize;
            let b = (start_s * SR) as usize + a;
            let level = db(rms(&src[b..b + 8192]));
            let (lag, c) = best_lag(&out, a, &src, b, 8192, 4096);
            eprintln!("{role:>6} {name}: out {:.1} dB file {level:.1} dB, +{at}s lag {lag} corr {c:.3}", db(rms(&out[a..a + 8192])));
            if level > -45.0 {
                lags.push((role, at, lag, c));
            }
        }
    }
    eprintln!("lags {lags:?}");
    // One constant lag per stem (the chain's PDC), no drift, and the file.
    for role in ["drums", "vocals", "other"] {
        let mine: Vec<_> = lags.iter().filter(|l| l.0 == role).collect();
        assert!(!mine.is_empty(), "{role} never audible");
        assert!(mine.iter().all(|l| l.3 > 0.95 && (l.2 - mine[0].2).abs() <= 2), "{role} drifts: {mine:?}");
    }
    // And the stems play together: one lag across all of them (every rig
    // track has the same chain), whichever decoded last.
    assert!(lags.iter().all(|l| (l.2 - lags[0].2).abs() <= 2), "stems out of sync: {lags:?}");
    assert!(land.iter().take(2).chain([&land[4], &land[6]]).all(|l| l.1 == 0.0), "all from Play's first beat: {land:?}");
    let bpm = live.num("(let ((tr eseq.kinds/transport)) tr.bpm)");
    let idx = |beat: f64| (beat * 60.0 / bpm * SR).round() as usize;

    // ── Vocals: option 2 (Rainbows) into the alt slot, as z/x/c + orb does.
    let (t_vb, t_db, t_bb, t_sa) = (tracks[5], tracks[2], tracks[3], tracks[6]);
    let asked = live.pump.transport_beats();
    let before = live.status(t_vb).0;
    live.eval("(play/choose-option! s :vocals 1)");
    assert!(live.run_until(8.0, |l| l.status(t_vb).0 != before), "vocals swap never landed");
    let (_, vb_beat) = live.status(t_vb);
    let vdown = live.num("(let ((c (play/card-of s :vocals)) (sec (play/slot-section s c :alt))) sec.downbeat)");
    live.run(4.0);
    let out = mono(live.tap("vocals B"));
    let src = stem_mono("4b3709496f0a3cbc31c93058bca30aedf307f39e14ecadf12432631dd6350978");
    let a0 = idx(vb_beat);
    let (lag, c) = best_lag(&out, a0 + SR as usize, &src, (vdown * SR) as usize + SR as usize, 8192, 4096);
    let m = mono(&live.master);
    let around = max_delta(&m, a0 - 256, a0 + 1024);
    let before_d = max_delta(&m, a0 - SR as usize, a0 - 512);
    eprintln!("vocals swap asked at beat {asked:.3}, landed {vb_beat:.4} (bar {}), alt from {vdown:.2}s: lag {lag} corr {c:.3}; master max step at swap {around:.4} vs prior second {before_d:.4}",
        vb_beat / 4.0);
    assert!(on_bar(vb_beat), "a swap lands on a bar");
    assert!(lag.abs() <= 2 && c > 0.95, "the alt plays its section from its downbeat");
    assert!(around < 2.0 * before_d, "no click at the swap");

    // ── Rhythm: option 3 (Money Folder, 92 BPM warped to 94): drums and bass
    // land together on one bar.
    let (bd, bb) = (live.status(t_db).0, live.status(t_bb).0);
    live.eval("(play/choose-option! s :rhythm 2)");
    assert!(live.run_until(8.0, |l| l.status(t_db).0 != bd && l.status(t_bb).0 != bb), "rhythm swap never landed");
    let (db_beat, bb_beat) = (live.status(t_db).1, live.status(t_bb).1);
    eprintln!("rhythm swap: drums B at beat {db_beat:.4}, bass B at {bb_beat:.4}");
    assert!(db_beat == bb_beat && on_bar(db_beat), "drums and bass land together on a bar");
    live.run(3.0);
    for name in ["drums A", "drums B", "bass B"] {
        let x = mono(live.tap(name));
        eprintln!("  {name}: last 1 s {:.1} dB", db(rms(&x[x.len() - SR as usize..])));
    }

    // ── Synths base: jump to section 3 (as q/w/e + digit does).
    let sa = live.status(t_sa).0;
    let n_secs = live.num("(len (play/slot-sections s (play/card-of s :synths) :base))");
    live.eval("(play/set-section! s :synths 2)");
    assert!(live.run_until(8.0, |l| l.status(t_sa).0 != sa), "section jump never landed");
    let (_, sa_beat) = live.status(t_sa);
    let sdown = live.num("(let ((c (play/card-of s :synths)) (sec (play/slot-section s c :base))) sec.downbeat)");
    live.run(3.0);
    let out = mono(live.tap("synths A"));
    let src = stem_mono("c6b030cc4fc604b5f3b3e4840aff9cd097bec78b335f759ced83b27c1bce2935");
    let (lag, c) = best_lag(&out, idx(sa_beat) + SR as usize, &src, (sdown * SR) as usize + SR as usize, 8192, 4096);
    eprintln!("synths section 3 of {n_secs}: landed {sa_beat:.4} (bar {}), from {sdown:.2}s: lag {lag} corr {c:.3}", sa_beat / 4.0);
    assert!(on_bar(sa_beat), "a section jump lands on a bar");
    assert!(lag.abs() <= 2 && c > 0.95, "the section plays from its downbeat");

    // Launch quantize off: a section pick switches at once, and the card
    // shows the picked section before the playhead gets there.
    live.eval("(host-command \"set-scene-launch-quantize\" \"off\")"); live.run(0.05);
    let sa = live.status(t_sa).0;
    // Off the bar, partway into it: the click's place in the beat must not matter.
    live.run(0.9);
    live.eval("(play/set-section! s :synths 4)");
    assert_eq!(live.num("(let ((sec (alez.spores.kind/shown-section s (play/card-of s :synths)))) sec.n)"), 4.0,
        "the picked section shows at once");
    assert!(live.run_until(0.3, |l| l.status(t_sa).0 != sa), "an unquantized section jump waited (a bar is ~2.6 s here)");
    let fired = live.rendered as usize;
    let (_, bar_beat) = live.status(t_sa);
    let s5 = live.num("(let ((c (play/card-of s :synths)) (sec (play/slot-section s c :base))) sec.downbeat)");
    live.run(2.0);
    // In phase: as if it had started on the bar just gone, so `x` after that
    // bar it plays the section's downbeat + x (checked after it fired).
    let x = fired - idx(bar_beat) + SR as usize / 2;
    let out = mono(live.tap("synths A"));
    let (lag, c) = best_lag(&out, idx(bar_beat) + x, &src, (s5 * SR) as usize + x, 8192, 4096);
    eprintln!("synths section 5 with launch quantize off: phase bar {bar_beat:.3}, fired {:.3}s after it: lag {lag} corr {c:.3}", (fired - idx(bar_beat)) as f64 / SR);
    assert!(on_bar(bar_beat), "an unquantized jump keeps the bar's phase");
    assert!(fired > idx(bar_beat) + (SR as usize) / 4, "it fired mid-bar, not on it");
    assert!(lag.abs() <= 2 && c > 0.95, "the section plays where it would be from the bar: lag {lag} corr {c}");
    live.eval("(host-command \"set-scene-launch-quantize\" \"1 bar\")"); live.run(0.05);

    // ── Crossfade the vocals halfway: both slots sound.
    live.eval("(play/set-xfade! s :vocals 0.5)");
    live.run(2.0);
    for name in ["vocals A", "vocals B"] {
        let x = mono(live.tap(name));
        eprintln!("  xfade 0.5 {name}: last 1 s {:.1} dB", db(rms(&x[x.len() - SR as usize..])));
    }
    let va = live.status(tracks[4]);
    // Vocals A restarted its section on the swap's bar: what does its file
    // hold over that second?
    let n = live.tap("vocals A").len() / 2;
    let src = stem_mono("b8a2710435e33e24fa4b76030b5ce438360d93a591d63a3ab1e23dbd8e919caf");
    // (No section picked: from the song's first downbeat.)
    let at = (start_s * SR) as usize + (n - SR as usize - idx(va.1));
    let file = db(rms(&src[at..at + SR as usize]));
    let x = mono(live.tap("vocals A"));
    let out = db(rms(&x[x.len() - SR as usize..]));
    eprintln!("  vocals A file over that second: {file:.1} dB");
    assert!((out - file).abs() < 12.0, "vocals A at half the crossfade: {out:.1} dB, its file {file:.1} dB");

    // ── The orb: rest, then each quadrant held, then let go.
    let fx = |live: &Live, n: usize| {
        let key = format!("spores/{}/fx-{n}", live.id);
        live.h.app.macro_engine.macros().iter().find(|m| m.key.as_deref() == Some(key.as_str())).map(|m| m.value).unwrap_or(-1.0)
    };
    let pointer = |live: &mut Live, phase: &str, x: f64, y: f64| {
        live.eval(&format!("(alez.spore.kind/spore-pointer s (dict :phase :{phase} :x {x} :y {y}))"));
    };
    let mut windows = Vec::new();
    live.run(2.0);
    let len = |live: &Live| live.tap("synths bus").len() / 2;
    windows.push(("rest".to_string(), len(&live) - 2 * SR as usize, len(&live)));
    for (q, x, y) in [("Q1 throw", 0.39, -0.39), ("Q2 filter", 0.39, 0.39), ("Q3 halftime", -0.39, 0.39), ("Q4 gate", -0.39, -0.39)] {
        pointer(&mut live, "down", 0.0, 0.0);
        live.run(0.05);
        pointer(&mut live, "drag", x, y);
        live.run(4.0);
        eprintln!("{q}: fx macros {:?}", (1..=4).map(|n| fx(&live, n)).collect::<Vec<_>>());
        windows.push((q.to_string(), len(&live) - 3 * SR as usize, len(&live)));
        pointer(&mut live, "up", x, y);
        // The spring returns the orb: watch the quadrant macros on the way.
        let mut peak = [0.0f32; 4];
        for _ in 0..120 {
            live.frame();
            for n in 1..=4 {
                peak[n - 1] = peak[n - 1].max(fx(&live, n));
            }
        }
        let orb = live.eval_str("(str s.orb-x \" \" s.orb-y)");
        eprintln!("  released: orb {orb}, fx {:?}, peaks during the return {peak:?}", (1..=4).map(|n| fx(&live, n)).collect::<Vec<_>>());
        assert!(peak.iter().all(|p| *p < 0.01), "{q}: the release spring drives no fx: {peak:?}");
        windows.push((format!("after {q}"), len(&live) - SR as usize, len(&live)));
    }

    // Bus out against the dry sum of its tracks, aligned at rest.
    let sum = |live: &Live, names: &[&str]| {
        let n = len(live);
        let mut acc = vec![0.0f32; n];
        for name in names {
            for (i, v) in mono(live.tap(name)).iter().enumerate().take(n) { acc[i] += v; }
        }
        acc
    };
    let hf = |x: &[f32]| {
        let d: f64 = x.windows(2).map(|w| ((w[1] - w[0]) as f64).powi(2)).sum();
        let e: f64 = x.iter().map(|v| (*v as f64).powi(2)).sum();
        d / e.max(1e-12)
    };
    for (bus, names) in [("rhythm bus", vec!["drums A", "bass A", "drums B", "bass B"]),
                         ("vocals bus", vec!["vocals A", "vocals B"]),
                         ("synths bus", vec!["synths A", "synths B"])] {
        let dry = sum(&live, &names);
        let wet = mono(live.tap(bus));
        let r0 = windows[0].1;
        let (lag, c0) = best_lag(&wet, r0 + 4096, &dry, r0 + 4096, 16384, 2048);
        eprintln!("{bus}: bus lags dry by {lag} (corr {c0:.3} at rest)");
        assert!(c0 > 0.95, "{bus} passes through at rest");
        for (label, a, b) in &windows {
            let (a, b) = (*a + 4096, *b - 4096);
            let w = &wet[a..b];
            let d0 = (a as i64 + lag) as usize;
            let d = &dry[d0..d0 + (b - a)];
            let dot: f64 = w.iter().zip(d).map(|(x, y)| *x as f64 * *y as f64).sum();
            let corr = dot / (rms(w) * rms(d) * w.len() as f64).max(1e-12);
            eprintln!("  {label:>18}: gain {:+.1} dB corr {corr:.3} hf {:.4} (dry hf {:.4})",
                db(rms(w)) - db(rms(d)), hf(w), hf(d));
        }
    }

    // Gate and roll against the transport grid: fold the Q4 window on the
    // 16th (gate) and on the beat (roll) from Play's first frame.
    let (_, a, b) = windows.iter().find(|w| w.0 == "Q4 gate").cloned().unwrap();
    let spb = 60.0 / bpm * SR;
    for (bus, names, period) in [("synths bus", vec!["synths A", "synths B"], 0.25),
                                 ("rhythm bus", vec!["drums A", "bass A", "drums B", "bass B"], 1.0)] {
        let dry = sum(&live, &names);
        let wet = mono(live.tap(bus));
        let mut e_w = [0.0f64; 16];
        let mut e_d = [0.0f64; 16];
        let mut dot = [0.0f64; 16];
        for i in a..b {
            let phase = ((i as f64 / spb) / period).fract();
            let k = ((phase * 16.0) as usize).min(15);
            e_w[k] += (wet[i] as f64).powi(2);
            e_d[k] += (dry[i] as f64).powi(2);
            dot[k] += wet[i] as f64 * dry[i] as f64;
        }
        let gains: Vec<String> = (0..16).map(|k| format!("{:+.0}", db((e_w[k] / e_d[k].max(1e-12)).sqrt()))).collect();
        let corrs: Vec<String> = (0..16).map(|k| format!("{:.2}", dot[k] / (e_w[k] * e_d[k]).sqrt().max(1e-12))).collect();
        eprintln!("{bus} Q4 folded on {period} beat: gain dB {gains:?}\n  corr {corrs:?}");
    }
    for (name, rec) in &live.taps {
        let m = mono(&rec.samples);
        let tail = &m[m.len().saturating_sub(5 * SR as usize)..];
        eprintln!("tap {name}: last 5 s rms {:.1} dB", db(rms(tail)));
    }
    let master = mono(&live.master);
    eprintln!("master last 5 s rms {:.1} dB", db(rms(&master[master.len() - 5 * SR as usize..])));

    // A click on a card's waveform picks the section under it.
    let picked = live.num(
        "(let ((c (play/card-of s :vocals)) (secs (play/slot-sections s c c.active)) (sec (nth secs 2))) \
           (do (play/section-at-time! s :vocals (/ (+ sec.start sec.end) 2)) \
               (let ((c2 (play/card-of s :vocals))) (if (= c2.active :base) c2.base-sec c2.alt-sec))))",
    );
    assert_eq!(picked, 2.0, "a waveform click jumps to the section under it");

    // Stop silences every stem (each clip ramps out; it stays current for
    // the next Play).
    live.run(1.0);
    live.eval("(seq-set-playing false)");
    live.run(2.0);
    let master = mono(&live.master);
    let after_stop = db(rms(&master[master.len() - SR as usize..]));
    eprintln!("master 1-2 s after Stop: {after_stop:.1} dB");
    assert!(after_stop < -70.0, "stems keep playing after Stop: {after_stop:.1} dB");
}
