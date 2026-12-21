//! Spores push moves (docs/spores-push-moves-spec.md): once the rig is
//! built, every card carries every move's devices at rest (Strip and Return
//! buses) and one owned macro per move channel. Holding a move's key or
//! latching its button engages it on every stem or the aimed ones; the orb
//! is its pad.

use super::views::distro;
use super::*;
use crate::values::map_value;

fn render(h: &mut Harness) {
    h.drain();
    h.sync();
    h.show_all();
}

fn create_spores(h: &mut Harness) -> u64 {
    h.eval("(import alez.spores.kind)");
    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command("instance-create", map_value([("kind", Value::String("alez/spores:spores".to_string()))]));
    let created = crate::host_commands::instances::instance_ids(&h.app);
    let id = *created.difference(&before).next().expect("a spores instance");
    render(h);
    render(h);
    id
}

fn frames(h: &mut Harness, n: usize) {
    let t0 = std::time::Instant::now();
    for frame in 0..n {
        let now = t0 + std::time::Duration::from_secs_f64(frame as f64 / 60.0);
        h.editor.runtime_mut().run_instance_ticks(now);
        render(h);
    }
}

fn eval_str(h: &mut Harness, code: &str) -> String {
    match h.eval(code) {
        Value::String(s) => s,
        other => format!("{other:?}"),
    }
}

fn ev(h: &mut Harness, id: u64, code: &str) -> String {
    eval_str(h, &format!("{} {code}", prelude(id)))
}

fn prelude(id: u64) -> String {
    format!(
        "(import alez.spores.fx :as fx) (import alez.spores.rig :as rig) (import alez.fx.catalog :as cat) (import alez.fx.moves :as mv)
         (def s (instance-ref {id}))"
    )
}

fn chains(h: &mut Harness, id: u64) -> String {
    ev(
        h,
        id,
        "(str (map |c| (list c (let ((b (rig/rig-bus s c))) (if b (map |d| d.type b.devices) nil))
                               (let ((sb (fx/strip-bus s c))) (if sb (list sb.name (map |d| d.type sb.devices)) nil))
                               (let ((rb (fx/return-bus s c))) (if rb (list rb.name (map |d| d.type rb.devices)) nil))
                               (let ((b (rig/rig-bus s c))) (if (and b b.output) b.output.name nil)))
                   fx/cards))",
    )
}

fn mappings(h: &mut Harness, id: u64, suffix: &str) -> String {
    ev(
        h,
        id,
        &format!(
            "(let ((m (first (filter |m| (= m.script-key \"spores/{id}/{suffix}\") (eseq.kinds/macros)))))
               (if m (str (map |mm| (list (if mm.target mm.target.name mm.param-label) mm.min mm.max mm.curve mm.suspended) m.mappings)) \"no macro\"))"
        ),
    )
}

fn built(h: &mut Harness, id: u64) {
    frames(h, 420);
    let ready = ev(h, id, "(str (rig/rig-ready? s) \" \" (fx/fx-ready? s))");
    assert_eq!(ready, "true true", "rig + fx never became ready: {}", chains(h, id));
}


/// Macro value ×100, rounded, of a channel: "drip" "in" "rhythm".
fn ch(h: &mut Harness, id: u64, mv: &str, chan: &str, card: &str) -> i64 {
    mappings_value(h, id, &format!("mv-{mv}-{chan}-{card}")).parse().expect("macro value")
}

fn key_event(c: char, kind: crossterm::event::KeyEventKind) {
    let mut e = crossterm::event::KeyEvent::new(crossterm::event::KeyCode::Char(c), crossterm::event::KeyModifiers::NONE);
    e.kind = kind;
    crate::host_commands::held_keys::note_key(&e);
}

fn hold(c: char) {
    key_event(c, crossterm::event::KeyEventKind::Press);
}

fn release(c: char) {
    key_event(c, crossterm::event::KeyEventKind::Release);
}

#[test]
fn every_card_carries_every_move_at_rest_with_mapped_channels() {
    let mut h = distro();
    let id = create_spores(&mut h);
    built(&mut h, id);

    let c = chains(&mut h, id);
    // Strip: Dance (Spore Roll, Spore Gate) then Wash (LP, HP, Reverb).
    // Return: Drip's input gate and its Space Echo.
    for card in ["Rhythm", "Vocals", "Instrumental"] {
        let want = format!("(\"{card} Strip\" (\"Spore Roll\" \"Spore Gate\" \"Filter\" \"Filter\" \"Reverb\")) (\"{card} FX\" (\"Utility\" \"Space Echo\")) \"{card} Strip\"");
        assert!(c.contains(&want), "{card}: {c}");
    }
    let unresolved = ev(&mut h, id, "(str (map |c| (fx/unresolved s c) fx/cards))");
    assert_eq!(unresolved, "(() () ())", "every target and init resolves");

    // 3 moves × 3 channels × 3 cards, and the retired DJ-mixer macros gone.
    let owned = ev(&mut h, id, &format!(
        "(str (len (filter |m| (str-contains? m.script-key \"spores/{id}/mv-\") (eseq.kinds/macros))) \" \"
              (len (filter |m| (str-contains? m.script-key \"beat-\") (eseq.kinds/macros))))"));
    assert_eq!(owned, "27 0");

    let gate = mappings(&mut h, id, "mv-drip-in-vocals");
    assert!(gate.contains("(\"gain\" -70 0 \"linear\" false)"), "{gate}");
    let lp = mappings(&mut h, id, "mv-wash-lp-synths");
    assert!(lp.contains("(\"cutoff\" 20000 220 \"log-domain\" false)") && lp.contains("(\"wet\" 0 100 \"log\" false)"), "{lp}");
    // Dance's slice steps through Spore Roll's grid options 1/32 1/16 1/8.
    let len = mappings(&mut h, id, "mv-dance-len-rhythm");
    assert!(len.contains("(\"grid\" 0 2 \"linear\" false)"), "{len}");
    let time = mappings(&mut h, id, "mv-drip-time-rhythm");
    assert!(!time.contains("no macro") && time.contains("\"sync div\""), "{time}");

    // At rest every channel sits at its :rest (the held ones at 0 here).
    for card in ["rhythm", "vocals", "synths"] {
        assert_eq!(ch(&mut h, id, "drip", "in", card), 0);
        assert_eq!(ch(&mut h, id, "dance", "on", card), 0);
        assert_eq!(ch(&mut h, id, "wash", "verb", card), 0);
    }
}

/// Holding a move's key pushes it on every stem; 1/2/3 with it aims it.
/// The orb is its pad, and the quadrant FX rest.
#[test]
fn holding_a_move_key_pushes_it_and_1_2_3_aim_it() {
    let mut h = distro();
    let id = create_spores(&mut h);
    built(&mut h, id);
    crate::host_commands::held_keys::clear();

    hold('t');
    ev(&mut h, id, "(instance-tick-wake s)");
    frames(&mut h, 4);
    for card in ["rhythm", "vocals", "synths"] {
        assert_eq!(ch(&mut h, id, "drip", "in", card), 100, "{card} drip gate open");
    }
    assert_eq!(ch(&mut h, id, "drip", "time", "rhythm"), 50, "orb at rest is the pad's centre");
    assert_eq!(ev(&mut h, id, "(str s.mode)"), ":push");
    // Drag the orb right and up: longer and more feedback.
    // Held (press 1), the orb stays where it is dragged.
    ev(&mut h, id, "(set! s.press 1) (set! s.orb-x 0.26) (set! s.orb-y 0.13)");
    frames(&mut h, 2);
    assert_eq!(ch(&mut h, id, "drip", "time", "vocals"), 100);
    assert_eq!(ch(&mut h, id, "drip", "feed", "vocals"), 75);
    release('t');
    ev(&mut h, id, "(set! s.press 0)");
    frames(&mut h, 4);
    assert_eq!(ch(&mut h, id, "drip", "in", "vocals"), 0, "released: the gate closes");
    assert_eq!(ch(&mut h, id, "drip", "time", "vocals"), 100, "the time holds so the tail does not glide");

    // g + 1: Dance on the Rhythm card only.
    hold('g');
    hold('1');
    ev(&mut h, id, "(alez.spores.kind/spores-key \"1\" \"1\")");
    frames(&mut h, 3);
    assert_eq!(ch(&mut h, id, "dance", "on", "rhythm"), 100);
    assert_eq!(ch(&mut h, id, "dance", "on", "vocals"), 0);
    assert_eq!(ch(&mut h, id, "dance", "on", "synths"), 0);
    let card = ev(&mut h, id, "(str (fx/push-cards s))");
    assert_eq!(card, "(:rhythm)");
    release('1');
    release('g');
    frames(&mut h, 3);
    assert_eq!(ch(&mut h, id, "dance", "on", "rhythm"), 0);
    // The aim is forgotten with the key: the next push hits every stem.
    hold('g');
    frames(&mut h, 3);
    assert_eq!(ch(&mut h, id, "dance", "on", "synths"), 100);
    release('g');
    crate::host_commands::held_keys::clear();
}

/// Clicking a move's button latches it; clicking cards aims it; clicking
/// the button again lets go, and Wash's reverb glides home.
#[test]
fn clicking_a_move_latches_it_and_clicking_cards_aims_it() {
    let mut h = distro();
    let id = create_spores(&mut h);
    built(&mut h, id);
    crate::host_commands::held_keys::clear();
    let buffer = format!("*spores · spores {id}*");
    let buffer = h
        .editor
        .buffers
        .iter()
        .find(|b| b.name.starts_with("*spores"))
        .map(|b| b.name.clone())
        .unwrap_or(buffer);
    let bid = h.editor.buffers.iter().find(|b| b.name == buffer).expect("spores buffer").id;
    h.editor.set_layout_viewport(180, 60);
    h.editor.set_active_buffer(bid);
    render(&mut h);

    let w = widget(&h, &buffer, "on-click", "spores-move-Wash");
    h.fire_and_show(&w, "on-click", Value::Nil);
    frames(&mut h, 3);
    assert_eq!(ev(&mut h, id, "(str (fx/latched? s :wash))"), "true");
    // Pad centre: y 0.5 → verb 0.3 + 0.35.
    assert_eq!(ch(&mut h, id, "wash", "verb", "rhythm"), 65);
    assert_eq!(ch(&mut h, id, "wash", "verb", "synths"), 65);

    render(&mut h);
    let card = widget(&h, &buffer, "on-click", "spores-card-Vocals");
    h.fire_and_show(&card, "on-click", Value::Nil);
    frames(&mut h, 90);
    assert_eq!(ch(&mut h, id, "wash", "verb", "vocals"), 65);
    assert_eq!(ch(&mut h, id, "wash", "verb", "rhythm"), 0, "un-aimed cards glide home");

    render(&mut h);
    let w = widget(&h, &buffer, "on-click", "spores-move-Wash");
    h.fire_and_show(&w, "on-click", Value::Nil);
    frames(&mut h, 2);
    let mid = ch(&mut h, id, "wash", "verb", "vocals");
    assert!(mid > 0 && mid < 65, "released: the reverb glides out ({mid})");
    frames(&mut h, 120);
    assert_eq!(ch(&mut h, id, "wash", "verb", "vocals"), 0);
    assert_eq!(ev(&mut h, id, "(str (fx/any-engaged? s))"), "false");
}

/// Track sends tap the tracks before the card bus, so a card sends into
/// its return only behind Drip's gate, and the gate closes when the card is
/// muted or another soloed.
#[test]
fn the_return_gate_follows_mute_and_solo() {
    let mut h = distro();
    let id = create_spores(&mut h);
    built(&mut h, id);
    crate::host_commands::held_keys::clear();
    let sends: Vec<String> = (0..h.app.state.active_track_count())
        .flat_map(|t| h.app.state.pattern.track_params[t].sends())
        .filter(|s| s.amount > 0.0)
        .map(|s| h.app.buses.iter().find(|b| b.id == s.destination).map(|b| b.name.clone()).unwrap_or_default())
        .collect();
    assert!(!sends.is_empty() && sends.iter().all(|n| n.ends_with(" FX")), "{sends:?}");

    ev(&mut h, id, "(fx/toggle-latch! s :drip)");
    frames(&mut h, 4);
    assert_eq!(ch(&mut h, id, "drip", "in", "vocals"), 100);
    ev(&mut h, id, "(let ((b (rig/rig-bus s :vocals))) (set! b.muted true))");
    // The bus flag lands on the next sync; the latch keeps the tick awake.
    frames(&mut h, 4);
    assert_eq!(ch(&mut h, id, "drip", "in", "vocals"), 0);
    ev(&mut h, id, "(let ((b (rig/rig-bus s :vocals))) (set! b.muted false)) (let ((b (rig/rig-bus s :rhythm))) (set! b.soloed true))");
    frames(&mut h, 4);
    assert_eq!(ch(&mut h, id, "drip", "in", "vocals"), 0);
    assert_eq!(ch(&mut h, id, "drip", "in", "rhythm"), 100);
}

/// The widget whose `debug-name` is `name` and which carries `handler`.
fn widget(h: &Harness, buffer: &str, handler: &str, name: &str) -> std::collections::HashMap<String, Value> {
    let (tree, _) = h.buffer_tree(buffer);
    let mut found = Vec::new();
    super::views::widgets_with_prop(&tree, handler, &mut found);
    found
        .into_iter()
        .find(|w| matches!(w.get("debug-name"), Some(Value::String(n)) if n == name))
        .unwrap_or_else(|| panic!("no {name} with {handler}"))
}

fn mappings_value(h: &mut Harness, id: u64, suffix: &str) -> String {
    ev(
        h,
        id,
        &format!("(let ((m (first (filter |m| (= m.script-key \"spores/{id}/{suffix}\") (eseq.kinds/macros))))) (str (round (* 100 m.value))))"),
    )
}

// ── Audio: is every move heard? ──────────────────────────────────────────

mod audio {
    use super::*;
    use sequencer::audio::HeadlessPump;
    use std::os::raw::{c_int, c_void};

    const SR: f64 = 44_100.0;
    /// A 30 ms noise burst once a second.
    const PERIOD: usize = 44_100;
    const BURST: usize = 1_323;

    /// Noise all the time instead of bursts (the roll's periodicity check).
    static CONTINUOUS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Normalised autocorrelation of x at `lag`.
    fn autocorr(x: &[f32], lag: usize) -> f64 {
        let n = x.len().saturating_sub(lag);
        let (mut xy, mut xx, mut yy) = (0.0, 0.0, 0.0);
        for i in 0..n {
            let (a, b) = (x[i] as f64, x[i + lag] as f64);
            xy += a * b;
            xx += a * a;
            yy += b * b;
        }
        xy / (xx * yy).sqrt().max(1e-18)
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct GenState {
        n: u64,
    }

    unsafe extern "C" fn gen_init(state: *mut c_void, _sr: c_int, _max: c_int, _i: *const c_void) {
        std::ptr::write_unaligned(state.cast::<GenState>(), GenState { n: 0 });
    }

    unsafe extern "C" fn gen_process(
        _inp: *const *mut f32,
        out: *const *mut f32,
        nframes: c_int,
        state: *mut c_void,
        _b: *mut c_void,
    ) {
        let mut st = std::ptr::read_unaligned(state.cast::<GenState>());
        let n = nframes.max(0) as usize;
        let l = std::slice::from_raw_parts_mut(*out.add(0), n);
        let r = std::slice::from_raw_parts_mut(*out.add(1), n);
        for i in 0..n {
            let k = (st.n as usize) % PERIOD;
            // A burst of white noise (deterministic LCG), broadband so every
            // side of every Color FX has something to colour.
            let v = if k < BURST || CONTINUOUS.load(std::sync::atomic::Ordering::Relaxed) {
                // splitmix64 of the sample index: no correlation at any lag.
                let mut z = st.n.wrapping_add(0x9E37_79B9_7F4A_7C15);
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                let h = ((z ^ (z >> 31)) >> 32) as u32;
                0.4 * ((h as f32 / u32::MAX as f32) * 2.0 - 1.0)
            } else {
                0.0
            };
            l[i] = v;
            r[i] = v;
            st.n += 1;
        }
        std::ptr::write_unaligned(state.cast::<GenState>(), st);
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
        _b: *mut c_void,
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

    struct Rig {
        h: Harness,
        pump: HeadlessPump,
        t0: std::time::Instant,
        frame: u64,
        rendered: u64,
    }

    impl Rig {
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
                self.rendered += block as u64;
            }
        }

        fn run(&mut self, seconds: f64) {
            for _ in 0..(seconds * 60.0).round() as usize {
                self.frame();
            }
        }
    }

    fn energy(x: &[f32]) -> f64 {
        x.iter().map(|v| (*v as f64) * (*v as f64)).sum()
    }

    fn rms(x: &[f32]) -> f64 {
        (x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len().max(1) as f64).sqrt()
    }

    /// Tail energy (80–700 ms after each burst) over the burst's own energy,
    /// in dB, across the bursts after `start`. Energy, not level: a reverb
    /// spreads what an echo concentrates.
    fn tail_db(x: &[f32], start: usize) -> f64 {
        let mut burst = 0.0;
        let mut tail = 0.0;
        let mut k = 0;
        // Find burst onsets by the generator period, aligned on the loudest
        // sample of the first second after `start`.
        let mut on = onset(x, start);
        while on + PERIOD <= x.len() {
            burst += energy(&x[on..on + BURST]);
            tail += energy(&x[on + 3_528..on + 30_870]);
            k += 1;
            on += PERIOD;
        }
        if k == 0 {
            return -120.0;
        }
        10.0 * (tail.max(1e-18) / burst.max(1e-18)).log10()
    }

    /// The first burst onset after `start`: the first sample above a tenth
    /// of the loudest one in the following second.
    fn onset(x: &[f32], start: usize) -> usize {
        let end = (start + PERIOD).min(x.len());
        let max = x[start..end].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        // Step back from the loudest region so a tail from the previous
        // burst (quieter than the burst) is not taken for an onset.
        let peak = start + x[start..end].iter().position(|v| v.abs() >= max * 0.999).unwrap_or(0);
        let from = peak.saturating_sub(BURST);
        from + x[from..end].iter().position(|v| v.abs() > 0.1 * max).unwrap_or(0)
    }

    /// Absolute tail energy per burst (80–700 ms after each), in dB.
    fn tail_abs_db(x: &[f32], start: usize) -> f64 {
        let mut on = onset(x, start);
        let (mut tail, mut k) = (0.0, 0);
        while on + PERIOD <= x.len() {
            tail += energy(&x[on + 3_528..on + 30_870]);
            k += 1;
            on += PERIOD;
        }
        10.0 * (tail / k.max(1) as f64).max(1e-18).log10()
    }

    /// Mean burst RMS across the bursts after `start`.
    fn burst_level(x: &[f32], start: usize) -> f64 {
        let mut on = onset(x, start);
        let (mut sum, mut k) = (0.0, 0);
        while on + BURST <= x.len() {
            sum += rms(&x[on..on + BURST]);
            k += 1;
            on += PERIOD;
        }
        sum / k.max(1) as f64
    }

    /// Tail energy (80–700 ms after each burst) with a move latched at full
    /// pad against the same card at rest: every move must be heard.
    #[test]
    fn every_move_is_audible_through_a_card() {
        let mut h = distro();
        let id = create_spores(&mut h);
        built(&mut h, id);
        let bids: Vec<u64> = ev(
            &mut h,
            id,
            "(str (let ((b (rig/rig-bus s :rhythm)) (sb (fx/strip-bus s :rhythm)) (rb (fx/return-bus s :rhythm))) (list b.bid sb.bid rb.bid)))",
        )
        .trim_matches(|c| c == '(' || c == ')')
        .split_whitespace()
        .map(|n| n.parse().expect("bid"))
        .collect();
        let card = h.app.graph.bus_node_ids.iter().find(|n| n.id.0 == bids[0]).expect("card bus").clone();
        let strip = h.app.graph.bus_node_ids.iter().find(|n| n.id.0 == bids[1]).expect("strip bus").clone();
        // Drip lives on the return, fed by track sends: feed it directly too.
        let ret = h.app.graph.bus_node_ids.iter().find(|n| n.id.0 == bids[2]).expect("return bus").clone();
        let mut rec_ret = Box::<Recording>::default();
        let lg = h.app.graph.lg;
        let mut rec = Box::<Recording>::default();
        unsafe {
            use sequencer::audiograph as g;
            let vt = g::NodeVTable { process: Some(gen_process), init: Some(gen_init), ..g::NodeVTable::default() };
            let name = std::ffi::CString::new("djfx_burst").unwrap();
            let gen = g::add_node(lg.0, vt, std::mem::size_of::<GenState>(), name.as_ptr(), 0, 2, std::ptr::null(), 0);
            assert!(gen >= 0);
            assert!(g::graph_connect(lg.0, gen, 0, card.left_id, 0));
            assert!(g::graph_connect(lg.0, gen, 1, card.right_id, 0));
            assert!(g::graph_connect(lg.0, gen, 0, ret.left_id, 0));
            assert!(g::graph_connect(lg.0, gen, 1, ret.right_id, 0));
            let initial_ret = TapState { rec: &mut *rec_ret as *mut Recording };
            let vt_ret = g::NodeVTable { process: Some(tap_process), init: Some(tap_init), ..g::NodeVTable::default() };
            let name_ret = std::ffi::CString::new("djfx_return_tap").unwrap();
            let tap_ret = g::add_node(
                lg.0,
                vt_ret,
                std::mem::size_of::<TapState>(),
                name_ret.as_ptr(),
                2,
                0,
                (&initial_ret as *const TapState).cast(),
                std::mem::size_of::<TapState>(),
            );
            assert!(tap_ret >= 0);
            g::add_node_to_watchlist(lg.0, tap_ret);
            assert!(g::graph_connect(lg.0, ret.pdc_id, 0, tap_ret, 0) && g::graph_connect(lg.0, ret.pdc_id, 1, tap_ret, 1));
            let initial = TapState { rec: &mut *rec as *mut Recording };
            let vt = g::NodeVTable { process: Some(tap_process), init: Some(tap_init), ..g::NodeVTable::default() };
            let name = std::ffi::CString::new("djfx_strip_tap").unwrap();
            let tap = g::add_node(
                lg.0,
                vt,
                std::mem::size_of::<TapState>(),
                name.as_ptr(),
                2,
                0,
                (&initial as *const TapState).cast(),
                std::mem::size_of::<TapState>(),
            );
            assert!(tap >= 0);
            g::add_node_to_watchlist(lg.0, tap);
            assert!(g::graph_connect(lg.0, strip.pdc_id, 0, tap, 0) && g::graph_connect(lg.0, strip.pdc_id, 1, tap, 1));
        }
        let pump = HeadlessPump::new(
            h.app.graph.lg,
            h.shared.state.clone(),
            SR as u32,
            h.app.master_recorder.clone(),
            h.app.graph.bus_effect_runtime.clone(),
        );
        h.set_playing(true);
        let mut rig = Rig { h, pump, t0: std::time::Instant::now(), frame: 0, rendered: 0 };
        rig.run(1.0);

        let mut report = Vec::new();
        let mut silent = Vec::new();
        // (move, orb x, orb y, which tap): full pad toward each move's wet end.
        for (mv, x, y, on_return) in [("drip", 0.0, 0.26, true), ("dance", 0.0, 0.26, false), ("wash", 0.0, 0.26, false)] {
            let rec_of = |on_return: bool| if on_return { &rec_ret } else { &rec };
            ev(&mut rig.h, id, "(fx/unlatch-all! s) (set! s.orb-x 0) (set! s.orb-y 0)");
            rig.run(3.0);
            let at = rec_of(on_return).samples.len();
            rig.run(4.0);
            // The return's gate leaves a −70 dB trickle at rest, so Drip is
            // judged on absolute tail energy; the strip moves on the tail
            // relative to their burst.
            let tail = |x: &[f32], at: usize| if on_return { tail_abs_db(x, at) } else { tail_db(x, at) };
            let dry = tail(&rec_of(on_return).samples, at);
            ev(&mut rig.h, id, &format!("(fx/toggle-latch! s :{mv}) (set! s.orb-x {x}) (set! s.orb-y {y})"));
            rig.run(1.0);
            let at = rec_of(on_return).samples.len();
            rig.run(4.0);
            let wet = tail(&rec_of(on_return).samples, at);
            report.push(format!("{mv}: rest tail {dry:.1} dB, pushed tail {wet:.1} dB"));
            if wet < dry + 20.0 || (!on_return && wet < -25.0) {
                silent.push(format!("{mv}: pushed tail {wet:.1} dB vs rest {dry:.1} dB"));
            }
        }
        ev(&mut rig.h, id, "(fx/unlatch-all! s) (set! s.orb-x 0) (set! s.orb-y 0)");
        rig.run(4.0);
        let at = rec.samples.len();
        rig.run(4.0);
        let back = tail_db(&rec.samples, at);
        report.push(format!("all at rest again: strip tail {back:.1} dB"));
        eprintln!("{}", report.join("\n"));
        assert!(silent.is_empty(), "{}\n{}", silent.join("\n"), report.join("\n"));
        assert!(back < -60.0, "at rest the strip is dry: {}", report.join("\n"));
        // Dance repeats a grid slice: with noise in (never periodic), the
        // pushed output repeats every 1/16 note (Spore Roll's middle grid,
        // the pad's centre). Each quarter note records a new slice on the
        // beat and repeats it 3 times, so 3 of 4 neighbouring 1/16s match:
        // ~0.75 when locked to the grid, ~0 at rest.
        CONTINUOUS.store(true, std::sync::atomic::Ordering::Relaxed);
        let bpm: f64 = ev(&mut rig.h, id, "(str transport.bpm)").parse().expect("bpm");
        let lag = (2.0 * 60.0 * SR / (bpm * 8.0)).floor() as usize;
        rig.run(1.0);
        let at = rec.samples.len();
        rig.run(2.0);
        let rest_corr = autocorr(&rec.samples[at..], lag);
        ev(&mut rig.h, id, "(fx/toggle-latch! s :dance)");
        rig.run(1.0);
        let at = rec.samples.len();
        rig.run(3.0);
        let roll_corr = autocorr(&rec.samples[at..], lag);
        ev(&mut rig.h, id, "(fx/unlatch-all! s)");
        CONTINUOUS.store(false, std::sync::atomic::Ordering::Relaxed);
        rig.run(1.0);
        eprintln!("dance roll: autocorr at a 1/16 ({lag} samples, {bpm} bpm): rest {rest_corr:.2}, pushed {roll_corr:.2}");
        assert!(rest_corr.abs() < 0.1 && roll_corr > 0.65, "rest {rest_corr:.2} pushed {roll_corr:.2}");

        // And the return is silent at rest: Drip's echo is clean (no tape
        // hiss) once its gate closes and the tail dies.
        let at = rec_ret.samples.len();
        rig.run(2.0);
        let hiss = rms(&rec_ret.samples[at..]);
        assert!(hiss < 1e-5, "return at rest: rms {hiss:e}");
    }
}
