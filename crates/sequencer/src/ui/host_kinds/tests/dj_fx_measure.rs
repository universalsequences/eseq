//! Measurements for the Spores DJ FX spec, slice 0 (eseq-j4q6.40.1;
//! results in docs/spores-dj-fx-measurements.md).
//!
//! A steady two-sine generator feeds a bus; a tap records the bus output
//! (post-FX, post-fader) while a `HeadlessPump` runs the real audio
//! callback between UI frames, as the device stream would. Measured:
//!
//! 1. adding / disabling / enabling / deleting a bus effect on the live bus:
//!    UI-thread cost of the host command, audio blocks until the graph edit
//!    is applied, and a click score at the edit;
//! 2. render cost per block of the bus with the effect absent, enabled and
//!    disabled;
//! 3. a track→bus send stepped 0 → 1 → 0, by `set-track-bus-send` and by a
//!    macro mapped to the `bus-send` target.
//!
//! Ignored: it prints numbers, it asserts nothing about them.
//!
//! ```sh
//! cargo nextest run -p sequencer --run-ignored only --no-capture \
//!   -E 'test(dj_fx_measure)'
//! ```

use super::*;
use sequencer::audio::HeadlessPump;
use std::os::raw::{c_int, c_void};

const SR: f64 = 44_100.0;

// ── Nodes: a sine generator and a recording tap ──────────────────────────

#[repr(C)]
#[derive(Clone, Copy)]
struct GenState {
    n: f64,
}

unsafe extern "C" fn gen_init(state: *mut c_void, _sr: c_int, _max: c_int, _initial: *const c_void) {
    std::ptr::write_unaligned(state.cast::<GenState>(), GenState { n: 0.0 });
}

unsafe extern "C" fn gen_process(
    _inp: *const *mut f32,
    out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let mut st = std::ptr::read_unaligned(state.cast::<GenState>());
    let n = nframes.max(0) as usize;
    let l = std::slice::from_raw_parts_mut(*out.add(0), n);
    let r = std::slice::from_raw_parts_mut(*out.add(1), n);
    for i in 0..n {
        let t = st.n / SR;
        let tau = std::f64::consts::TAU;
        l[i] = (0.3 * (tau * 110.0 * t).sin() + 0.15 * (tau * 330.0 * t + 0.5).sin()) as f32;
        r[i] = (0.3 * (tau * 110.0 * t + 0.3).sin() + 0.15 * (tau * 330.0 * t + 0.9).sin()) as f32;
        st.n += 1.0;
    }
    std::ptr::write_unaligned(state.cast::<GenState>(), st);
}

fn add_gen(lg: sequencer::audiograph::LiveGraphPtr, name: &str) -> i32 {
    use sequencer::audiograph as g;
    let vtable = g::NodeVTable { process: Some(gen_process), init: Some(gen_init), ..g::NodeVTable::default() };
    let name = std::ffi::CString::new(name).unwrap();
    let id = unsafe {
        g::add_node(lg.0, vtable, std::mem::size_of::<GenState>(), name.as_ptr(), 0, 2, std::ptr::null(), 0)
    };
    assert!(id >= 0, "gen node");
    id
}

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
        rec.samples.extend(std::iter::repeat(0.0).take(n));
        return;
    }
    let left = std::slice::from_raw_parts(*inp.add(0), n);
    let right = std::slice::from_raw_parts(*inp.add(1), n);
    for i in 0..n {
        rec.samples.push(0.5 * (left[i] + right[i]));
    }
}

fn add_tap(lg: sequencer::audiograph::LiveGraphPtr, source: i32, rec: &mut Box<Recording>) {
    use sequencer::audiograph as g;
    let initial = TapState { rec: &mut **rec as *mut Recording };
    let vtable = g::NodeVTable { process: Some(tap_process), init: Some(tap_init), ..g::NodeVTable::default() };
    let name = std::ffi::CString::new(format!("dj_fx_tap_{source}")).unwrap();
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

// ── Driver ───────────────────────────────────────────────────────────────

struct Rig {
    h: Harness,
    pump: HeadlessPump,
    frame: u64,
    rendered: u64,
}

impl Rig {
    /// One UI frame (1/60 s): drain + reactive tick, then that frame's audio.
    fn frame(&mut self) {
        self.frame += 1;
        self.h.drain();
        self.h.tick();
        let target = (self.frame as f64 * SR / 60.0) as u64;
        let block = self.pump.block_frames();
        let mut out = vec![0.0f32; block * 2];
        while self.rendered < target {
            self.pump.render(&mut out);
            self.rendered += block as u64;
        }
    }

    fn run(&mut self, seconds: f64) {
        for _ in 0..(seconds * 60.0).round() as usize {
            self.frame();
        }
    }

    /// Render one block outside the frame clock (keeps `rendered` honest).
    fn block(&mut self) {
        let block = self.pump.block_frames();
        let mut out = vec![0.0f32; block * 2];
        self.pump.render(&mut out);
        self.rendered += block as u64;
        self.frame = (self.rendered as f64 * 60.0 / SR).floor() as u64;
    }

    fn lg(&self) -> sequencer::audiograph::LiveGraphPtr {
        self.h.app.graph.lg
    }

    fn applied(&self) -> (u64, u64) {
        unsafe {
            (
                sequencer::audiograph::graph_edit_current_batch_serial(self.lg().0),
                sequencer::audiograph::graph_edit_applied_batch_serial(self.lg().0),
            )
        }
    }

    /// Audio blocks rendered until every queued edit batch is applied.
    fn blocks_until_applied(&mut self) -> usize {
        let (want, _) = self.applied();
        let mut n = 0;
        while self.applied().1 < want && n < 64 {
            self.block();
            n += 1;
        }
        n
    }

    fn slot_of(&self, bus_idx: usize, name: &str) -> Option<usize> {
        let bus = &self.h.app.buses[bus_idx];
        (0..bus.effect_slots.len()).find(|&s| {
            bus.effect_slots[s].node_id != 0
                && (bus.effect_descriptors[s].name == name
                    || bus.custom_effect_names.get(s).cloned().flatten().as_deref() == Some(name))
        })
    }

    fn set_enabled(&mut self, bus_idx: usize, slot: usize, on: bool) {
        let idx = self.h.app.buses[bus_idx].effect_descriptors[slot].enabled_param_idx().expect("enabled param");
        self.h.app.set_bus_effect_param(bus_idx, slot, idx, if on { 1.0 } else { 0.0 }).expect("set enabled");
    }

    fn add_effect(&mut self, bus_idx: usize, name: &str, dgen: bool) {
        let cmd = if dgen { "add-bus-effect" } else { "add-builtin-bus-effect" };
        self.h.command(
            cmd,
            map_value([("bus", Value::Number(bus_idx as f64)), ("name", Value::String(name.to_string()))]),
        );
    }

    fn delete_effect(&mut self, bus_idx: usize, slot: usize) {
        self.h.command(
            "delete-bus-effect",
            map_value([("bus", Value::Number(bus_idx as f64)), ("slot", Value::Number(slot as f64))]),
        );
    }
}

/// Peak |second difference| of `x[a..b]`: a step or kink shows as a spike,
/// the generator's sines alone stay near 4e-4.
fn d2(x: &[f32], a: usize, b: usize) -> f64 {
    let a = a.max(2);
    let b = b.min(x.len());
    (a..b).map(|i| (x[i] - 2.0 * x[i - 1] + x[i - 2]).abs() as f64).fold(0.0, f64::max)
}

fn rms(x: &[f32], a: usize, b: usize) -> f64 {
    let b = b.min(x.len());
    if b <= a {
        return 0.0;
    }
    (x[a..b].iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / (b - a) as f64).sqrt()
}

/// (spike at the edit, steady before, steady after, rms before, rms after).
fn click(x: &[f32], at: usize) -> (f64, f64, f64, f64, f64) {
    let s = SR as usize;
    (
        d2(x, at.saturating_sub(8), at + 4096),
        d2(x, at.saturating_sub(s), at.saturating_sub(64)),
        d2(x, at + s / 2, at + s),
        rms(x, at.saturating_sub(4096), at),
        rms(x, at, at + 4096),
    )
}

fn fmt_click(c: (f64, f64, f64, f64, f64)) -> String {
    let ratio = c.0 / c.1.max(c.2).max(1e-6);
    format!(
        "spike {:.4} (steady pre {:.4} post {:.4}; x{ratio:.1}) rms {:.3}->{:.3}",
        c.0, c.1, c.2, c.3, c.4
    )
}

const BUILTINS: [&str; 9] = [
    "Str8 Delay", "Delay", "Space Echo", "Phaser-Flanger", "Filter", "Reverb", "DJ Mixer", "Slowdown", "Roar",
];

#[test]
#[ignore = "measurement for docs/spores-dj-fx-measurements.md; prints, asserts nothing"]
fn dj_fx_measure_swap_cpu_and_send_gating() {
    let mut h = Harness::new();
    let bus_id = h.add_bus("DJ FX");
    let bus_b_id = h.add_bus("DJ Send");
    h.sync();
    let bus_idx = h.app.buses.iter().position(|b| b.id == bus_id).unwrap();
    let bus_b_idx = h.app.buses.iter().position(|b| b.id == bus_b_id).unwrap();
    let nodes = h.app.graph.bus_node_ids.iter().find(|n| n.id == bus_id).unwrap().clone();
    let nodes_b = h.app.graph.bus_node_ids.iter().find(|n| n.id == bus_b_id).unwrap().clone();
    let lg = h.app.graph.lg;
    let gen = add_gen(lg, "dj_fx_gen");
    unsafe {
        assert!(sequencer::audiograph::graph_connect(lg.0, gen, 0, nodes.left_id, 0));
        assert!(sequencer::audiograph::graph_connect(lg.0, gen, 1, nodes.right_id, 0));
    }
    let mut rec = Box::<Recording>::default();
    add_tap(lg, nodes.pdc_id, &mut rec);
    let pump = HeadlessPump::new(
        h.app.graph.lg,
        h.shared.state.clone(),
        SR as u32,
        h.app.master_recorder.clone(),
        h.app.graph.bus_effect_runtime.clone(),
    );
    eprintln!("block frames {}", pump.block_frames());
    let mut rig = Rig { h, pump, frame: 0, rendered: 0 };
    rig.h.set_playing(true);
    rig.run(0.5);
    let tap = |rec: &Recording| rec.samples.clone();

    // ── 1. Swap on a live bus ───────────────────────────────────────────
    // DJFX_ONLY_SEND=1 skips sections 1 and 2.
    let full = std::env::var_os("DJFX_ONLY_SEND").is_none();
    let mut effects: Vec<(&str, bool)> = BUILTINS.iter().map(|n| (*n, false)).collect();
    effects.push(("Spore Gate", true));
    effects.push(("Spore Gate", true)); // second add: compile cache warm
    for (name, dgen) in effects.iter().filter(|_| full) {
        rig.run(0.6);
        let at = rec.samples.len();
        let t0 = std::time::Instant::now();
        rig.add_effect(bus_idx, name, *dgen);
        rig.h.drain();
        let ui_ms = t0.elapsed().as_secs_f64() * 1e3;
        let blocks = rig.blocks_until_applied();
        let Some(slot) = rig.slot_of(bus_idx, name) else {
            eprintln!("SWAP {name}: not added ({ui_ms:.1} ms)");
            continue;
        };
        rig.run(1.2);
        let add = click(&tap(&rec), at);
        let desc = rig.h.app.buses[bus_idx].effect_descriptors[slot].clone();
        let stored = &rig.h.app.buses[bus_idx].effect_slots[slot].defaults;
        let defaults: Vec<String> = desc
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| format!("{}={}", p.name, stored.get(i).copied().unwrap_or(f32::NAN)))
            .collect();
        eprintln!("SWAP {name} slot {slot}: add host cmd {ui_ms:.2} ms on UI thread, live after {blocks} audio block(s)");
        eprintln!("  params {defaults:?}");
        eprintln!("  add     {}", fmt_click(add));

        let at = rec.samples.len();
        rig.set_enabled(bus_idx, slot, false);
        rig.run(1.2);
        eprintln!("  disable {}", fmt_click(click(&tap(&rec), at)));
        let at = rec.samples.len();
        rig.set_enabled(bus_idx, slot, true);
        rig.run(1.2);
        eprintln!("  enable  {}", fmt_click(click(&tap(&rec), at)));

        let at = rec.samples.len();
        let t0 = std::time::Instant::now();
        rig.delete_effect(bus_idx, slot);
        rig.h.drain();
        let del_ms = t0.elapsed().as_secs_f64() * 1e3;
        let blocks = rig.blocks_until_applied();
        rig.run(1.2);
        eprintln!(
            "  delete  host cmd {del_ms:.2} ms, live after {blocks} block(s); {}",
            fmt_click(click(&tap(&rec), at))
        );
        assert!(rig.slot_of(bus_idx, name).is_none(), "{name} deleted");
    }

    // ── 2. CPU: absent / enabled / disabled ─────────────────────────────
    let time_blocks = |rig: &mut Rig, n: usize| -> f64 {
        for _ in 0..64 {
            rig.block();
        }
        let t0 = std::time::Instant::now();
        for _ in 0..n {
            rig.block();
        }
        t0.elapsed().as_secs_f64() * 1e6 / n as f64
    };
    let n = 1500;
    let budget_us = rig.pump.block_frames() as f64 / SR * 1e6;
    eprintln!("CPU: us per {}-frame block (real-time budget {budget_us:.0} us), min of 3 rounds", rig.pump.block_frames());
    let mut cpu_effects: Vec<(&str, bool)> = BUILTINS.iter().map(|n| (*n, false)).collect();
    cpu_effects.push(("Spore Gate", true));
    for (name, dgen) in cpu_effects.iter().filter(|_| full) {
        let (mut absent, mut on, mut off) = (f64::MAX, f64::MAX, f64::MAX);
        for _ in 0..3 {
            absent = absent.min(time_blocks(&mut rig, n));
            rig.add_effect(bus_idx, name, *dgen);
            rig.h.drain();
            rig.blocks_until_applied();
            let slot = rig.slot_of(bus_idx, name).expect("added");
            on = on.min(time_blocks(&mut rig, n));
            rig.set_enabled(bus_idx, slot, false);
            for _ in 0..200 {
                rig.block();
            }
            off = off.min(time_blocks(&mut rig, n));
            rig.delete_effect(bus_idx, slot);
            rig.h.drain();
            rig.blocks_until_applied();
        }
        eprintln!(
            "CPU {name:>15}: absent {absent:7.2}  enabled {on:7.2} (+{:6.2})  disabled {off:7.2} (+{:5.2})",
            on - absent,
            off - absent
        );
    }

    // ── 3. Send gating ──────────────────────────────────────────────────
    let send = |rig: &mut Rig, amount: f64| {
        rig.h.command(
            "set-track-bus-send",
            map_value([
                ("bus", Value::Number(bus_b_idx as f64)),
                ("amount", Value::Number(amount)),
                ("track", Value::Number(0.0)),
            ]),
        );
        rig.h.drain();
    };
    send(&mut rig, 0.0);
    rig.run(0.1);
    let send_nodes = rig.h.app.graph.track_node_ids[0]
        .bus_send_ids
        .iter()
        .find(|s| s.destination == bus_b_id)
        .expect("send nodes")
        .clone();
    let gen_b = add_gen(lg, "dj_fx_gen_b");
    unsafe {
        assert!(sequencer::audiograph::graph_connect(lg.0, gen_b, 0, send_nodes.left_id, 0));
        assert!(sequencer::audiograph::graph_connect(lg.0, gen_b, 1, send_nodes.right_id, 0));
    }
    let mut rec_b = Box::<Recording>::default();
    add_tap(lg, nodes_b.pdc_id, &mut rec_b);
    rig.run(0.5);
    // Reference: what a full-level send of the generator looks like.
    for (label, amount) in [("send 0->1", 1.0), ("send 1->0", 0.0), ("send 0->0.5", 0.5), ("send 0.5->0", 0.0)] {
        let at = rec_b.samples.len();
        send(&mut rig, amount);
        rig.run(1.2);
        eprintln!("SEND set-track-bus-send {label}: {}", fmt_click(click(&tap(&rec_b), at)));
    }
    // Where inside the edit window the jump sits (sample of the largest d2).
    rig.h.command(
        "macro-ensure",
        map_value([("key", Value::String("dj-fx-measure".into())), ("name", Value::String("DJ measure".into()))]),
    );
    rig.h.drain();
    let mid = rig
        .h
        .app
        .macro_engine
        .macros()
        .iter()
        .find(|m| m.key.as_deref() == Some("dj-fx-measure"))
        .map(|m| m.id)
        .expect("macro");
    rig.h.command(
        "macro-map-param",
        map_value([
            ("id", Value::Number(mid as f64)),
            ("kind", Value::String("bus-send".into())),
            ("track", Value::Number(0.0)),
            ("bus-id", Value::Number(bus_b_id.0 as f64)),
        ]),
    );
    rig.h.drain();
    rig.run(0.5);
    let still = rig.h.app.graph.track_node_ids[0].bus_send_ids.iter().any(|s| s.left_id == send_nodes.left_id);
    eprintln!("macro mapped (send nodes kept: {still})");
    for (label, value) in [("macro 0->1", 1.0), ("macro 1->0", 0.0)] {
        let at = rec_b.samples.len();
        rig.h.command(
            "macro-set-value",
            map_value([("id", Value::Number(mid as f64)), ("value", Value::Number(value))]),
        );
        rig.h.drain();
        rig.run(1.2);
        let x = tap(&rec_b);
        eprintln!("    rms 0-0.1 s after {:.3}, 1.0-1.2 s after {:.3}", rms(&x, at, at + 4410), rms(&x, at + 44100, at + 52920));
        eprintln!("SEND macro bus-send {label}: {}", fmt_click(click(&tap(&rec_b), at)));
    }
    // A 30-frame (0.5 s) ramp of macro values, one per UI frame, as a mouse
    // drag or a scripted fade would send them.
    let at = rec_b.samples.len();
    for k in 1..=30 {
        rig.h.command(
            "macro-set-value",
            map_value([("id", Value::Number(mid as f64)), ("value", Value::Number(k as f64 / 30.0))]),
        );
        rig.frame();
    }
    rig.run(1.0);
    let x = tap(&rec_b);
    eprintln!(
        "SEND macro per-frame ramp 0->1 over 0.5 s: peak d2 in ramp {:.4}, steady after {:.4}",
        d2(&x, at, at + SR as usize / 2 + 1024),
        d2(&x, at + SR as usize, at + (1.4 * SR) as usize)
    );

    // Does the scheduler restamp the base send over the macro? Stopped
    // transport: no step events.
    let macro_probe = |rig: &mut Rig, rec: &Recording, id: u32, value: f64, label: &str| {
        let at = rec.samples.len();
        rig.h.command("macro-set-value", map_value([("id", Value::Number(id as f64)), ("value", Value::Number(value))]));
        rig.h.drain();
        rig.run(1.2);
        let x = rec.samples.clone();
        eprintln!("SEND {label} -> {value}: rms 0-0.1 s {:.3}, 1.0-1.2 s {:.3}; {}", rms(&x, at, at + 4410), rms(&x, at + 44100, at + 52920), fmt_click(click(&x, at)));
    };
    rig.h.set_playing(false);
    rig.run(0.3);
    macro_probe(&mut rig, &rec_b, mid, 1.0, "macro (track 0, transport STOPPED)");
    macro_probe(&mut rig, &rec_b, mid, 0.0, "macro (track 0, transport STOPPED)");
    rig.h.set_playing(true);
    rig.run(0.3);

    // An audio track (what the Spores rig uses), playing.
    let at_track = rig.h.app.add_audio_track().expect("audio track");
    rig.h.sync();
    rig.run(0.1);
    rig.h.command("set-track-bus-send", map_value([
        ("bus", Value::Number(bus_b_idx as f64)), ("amount", Value::Number(0.0)), ("track", Value::Number(at_track as f64)),
    ]));
    rig.h.drain();
    rig.run(0.1);
    let audio_send = rig.h.app.graph.track_node_ids[at_track].bus_send_ids.iter()
        .find(|s| s.destination == bus_b_id).expect("audio send nodes").clone();
    unsafe {
        assert!(sequencer::audiograph::graph_connect(lg.0, gen_b, 0, audio_send.left_id, 0));
        assert!(sequencer::audiograph::graph_connect(lg.0, gen_b, 1, audio_send.right_id, 0));
    }
    rig.h.command("macro-ensure", map_value([("key", Value::String("dj-fx-measure-2".into())), ("name", Value::String("DJ measure 2".into()))]));
    rig.h.drain();
    let mid2 = rig.h.app.macro_engine.macros().iter().find(|m| m.key.as_deref() == Some("dj-fx-measure-2")).map(|m| m.id).expect("macro 2");
    rig.h.command("macro-map-param", map_value([
        ("id", Value::Number(mid2 as f64)), ("kind", Value::String("bus-send".into())),
        ("track", Value::Number(at_track as f64)), ("bus-id", Value::Number(bus_b_id.0 as f64)),
    ]));
    rig.h.drain();
    rig.run(0.3);
    macro_probe(&mut rig, &rec_b, mid2, 1.0, "macro (audio track, playing)");
    macro_probe(&mut rig, &rec_b, mid2, 0.0, "macro (audio track, playing)");

    // Control: the same audio-track send by its base level, playing.
    for amount in [1.0, 0.0] {
        let at = rec_b.samples.len();
        rig.h.command("set-track-bus-send", map_value([
            ("bus", Value::Number(bus_b_idx as f64)), ("amount", Value::Number(amount)), ("track", Value::Number(at_track as f64)),
        ]));
        rig.h.drain();
        rig.run(1.2);
        let x = rec_b.samples.clone();
        let lands = (at..x.len()).find(|&i| if amount > 0.5 { x[i].abs() > 1e-4 } else { x[i..(i + 64).min(x.len())].iter().all(|v| v.abs() < 1e-6) });
        eprintln!("SEND set-track-bus-send (audio track, playing) -> {amount}: lands {:?} ms after the command; rms 1.0-1.2 s {:.3}; spike at landing {:.4}",
            lands.map(|i| (i - at) as f64 / SR * 1e3), rms(&x, at + 44100, at + 52920), lands.map(|i| d2(&x, i.saturating_sub(8), i + 64)).unwrap_or(0.0));
    }
}
