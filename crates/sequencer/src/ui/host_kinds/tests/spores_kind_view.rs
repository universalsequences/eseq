//! The Spores kind (`content/packages/alez.spores`, docs/spores-spec.md §8):
//! creating the instance builds its rig (eight owned audio tracks with a
//! Utility insert each, grouped Rhythm / Vocals / Instrumental with their bus
//! chains, four quadrant macros and eight gain macros, all mapped), and the
//! singleton tab lays out the orb over three stem cards.

use super::views::distro;
use super::*;
use crate::values::map_value;

fn render(h: &mut Harness) {
    h.drain();
    h.sync();
    h.show_all();
}

fn create_spores(h: &mut Harness) -> (u64, String) {
    h.eval("(import alez.spores.kind)");
    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command("instance-create", map_value([("kind", Value::String("alez/spores:spores".to_string()))]));
    let created = crate::host_commands::instances::instance_ids(&h.app);
    let id = *created.difference(&before).next().expect("a spores instance");
    render(h);
    render(h);
    (id, sequencer::lisp_host::instance_view_buffer_name("spores", "spores 1"))
}

/// Run UI frames (1/60 s apart) until `done` holds, at most `frames`.
fn run_until(h: &mut Harness, frames: usize, mut done: impl FnMut(&mut Harness) -> bool) -> bool {
    let t0 = std::time::Instant::now();
    for frame in 0..frames {
        let now = t0 + std::time::Duration::from_secs_f64(frame as f64 / 60.0);
        h.editor.runtime_mut().run_instance_ticks(now);
        render(h);
        if done(h) {
            return true;
        }
    }
    false
}

fn stage(h: &mut Harness, id: u64) -> f64 {
    match h.eval(&format!("(let ((s (instance-ref {id}))) s.rig-stage)")) {
        Value::Number(n) => n,
        other => panic!("rig-stage: {other:?}"),
    }
}

fn eval_str(h: &mut Harness, code: &str) -> String {
    match h.eval(code) {
        Value::String(s) => s,
        other => format!("{other:?}"),
    }
}

#[test]
fn creating_spores_builds_its_rig_of_grouped_tracks_bus_chains_and_mapped_macros() {
    let mut h = distro();
    let tracks_before = h.app.tracks.len();
    let (id, _buffer) = create_spores(&mut h);
    let built = run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    let report = eval_str(
        &mut h,
        &format!(
            "(import alez.spores.rig :as rig)
             (let ((s (instance-ref {id})))
               (str \"stage \" s.rig-stage \" wait \" s.rig-wait
                    \" tracks \" (map |t| (if t (list t.name (map |d| d.type t.devices) (if t.group t.group.name nil)) nil) (rig/rig-tracks s))
                    \" buses \" (map |c| (let ((b (rig/rig-bus s c))) (if b (map |d| d.type b.devices) nil)) (list :rhythm :vocals :synths))))"
        ),
    );
    assert!(built, "rig never finished: {report}");
    assert_eq!(h.app.tracks.len(), tracks_before + 8, "{report}");

    // Every rig track: an audio track with a Utility insert, named and
    // grouped by card.
    let names = eval_str(
        &mut h,
        &format!(
            "(let ((s (instance-ref {id})))
               (str (map |t| (list t.name t.group.name (map |d| d.type t.devices)) (alez.spores.rig/rig-tracks s))))"
        ),
    );
    for (name, group) in [
        ("Rhythm A · Drums", "Rhythm"),
        ("Rhythm B · Bass", "Rhythm"),
        ("Vocals A", "Vocals"),
        ("Synths B", "Instrumental"),
    ] {
        assert!(names.contains(&format!("(\"{name}\" \"{group}\"")), "{name} in {group}: {names}");
    }
    assert_eq!(names.matches("\"Utility\"").count(), 8, "{names}");

    // The bus chains, in order.
    let chains = eval_str(
        &mut h,
        &format!(
            "(let ((s (instance-ref {id})))
               (str (map |c| (let ((b (alez.spores.rig/rig-bus s c))) (map |d| d.type b.devices)) (list :rhythm :vocals :synths))))"
        ),
    );
    assert!(chains.contains("(\"Spore Roll\" \"Compressor\")"), "{chains}");
    assert!(chains.contains("(\"Filter\" \"Space Echo\" \"Utility\" \"Compressor\")"), "{chains}");
    assert!(chains.contains("(\"Spore Halftime\" \"EQ8\" \"Filter\" \"Spore Gate\" \"Compressor\")"), "{chains}");

    // Macros: four quadrants mapped as spec §7.3, a gain macro per track.
    let owned: Vec<_> = h
        .app
        .macro_engine
        .macros()
        .iter()
        .filter(|m| m.owner_instance_id == Some(id))
        .map(|m| (m.key.clone().unwrap_or_default(), m.mappings.len()))
        .collect();
    // 4 quadrant + 8 gain macros, plus the push moves' 27
    // (docs/spores-push-moves-spec.md: 3 moves × 3 channels × 3 cards).
    assert_eq!(owned.len(), 39, "{owned:?}");
    let mappings = |n: &str| owned.iter().find(|(k, _)| k.ends_with(n)).map(|(_, c)| *c);
    assert_eq!(mappings("/fx-1"), Some(5));
    assert_eq!(mappings("/fx-2"), Some(5));
    assert_eq!(mappings("/fx-3"), Some(4));
    assert_eq!(mappings("/fx-4"), Some(2));
    assert_eq!(mappings("/gain-0"), Some(1));

    // Ranges: the filter quadrant no longer sweeps any filter (each card's
    // Color FX knob does, docs/spores-dj-fx-spec.md §3.1), and Space Echo intensity (percent_ratio) converts 10..60% → stored 0.10..0.60
    // instead of clamping raw 10.0..60.0 to 100% self-oscillation at rest.
    let filter = eval_str(
        &mut h,
        &format!(
            "(let ((m (first (filter |m| (= m.script-key \"spores/{id}/fx-2\") (eseq.kinds/macros)))))
               (str (map |mm| (list mm.target.name mm.min mm.max mm.curve) m.mappings)))"
        ),
    );
    assert!(!filter.contains("cutoff"), "{filter}");
    assert!(filter.contains("(\"flanger\" 0 1 \"linear\")"), "{filter}");
    let throw = eval_str(
        &mut h,
        &format!(
            "(let ((m (first (filter |m| (= m.script-key \"spores/{id}/fx-1\") (eseq.kinds/macros)))))
               (str (map |mm| (list mm.target.name (round mm.min) (round mm.max) mm.curve) m.mappings)))"
        ),
    );
    assert!(throw.contains("(\"intensity\" 10 60 \"linear\")"), "{throw}");
    let fx1 = h
        .app
        .macro_engine
        .macros()
        .iter()
        .find(|m| m.key.as_deref() == Some(format!("spores/{id}/fx-1").as_str()))
        .expect("fx-1 macro");
    let intensity_mapping = fx1
        .mappings
        .iter()
        .find(|mm| matches!(&mm.target, sequencer::process::ParamTarget::EffectParam { param, .. } if param == "intensity"))
        .expect("Space Echo intensity mapping");
    assert!(
        (intensity_mapping.range_min - 0.10).abs() < 1e-4 && (intensity_mapping.range_max - 0.60).abs() < 1e-4,
        "Space Echo intensity stored range should be 0.10..0.60, got {}..{}",
        intensity_mapping.range_min,
        intensity_mapping.range_max
    );
    let intensity_at_rest = sequencer::macro_engine::lerp_curved(
        intensity_mapping.range_min,
        intensity_mapping.range_max,
        fx1.value,
        intensity_mapping.curve,
    );
    assert!(
        (intensity_at_rest - 0.10).abs() < 1e-4,
        "Space Echo intensity should rest at 0.10 (10%), got {intensity_at_rest}"
    );
    // Vocals A and Vocals B Send A are mapped exponentially 0..0.7 on Q1 Throw.
    let send_a_mappings: Vec<_> = fx1
        .mappings
        .iter()
        .filter(|mm| matches!(mm.target, sequencer::process::ParamTarget::BusSend { bus: 1 }))
        .collect();
    assert_eq!(send_a_mappings.len(), 2, "Vocals A and B Send A should both be mapped on fx-1");
    for mm in &send_a_mappings {
        assert!((mm.range_min - 0.0).abs() < 1e-4 && (mm.range_max - 0.7).abs() < 1e-4, "send A range 0..0.7");
        assert_eq!(mm.curve, sequencer::macro_engine::MacroCurve::Exp, "send A curve should be exp");
    }

    // The project's instance row lists what it owns.
    let owned_tracks = eval_str(
        &mut h,
        &format!("(str (len (get (eseq.kinds/instance-row {id}) :owned-tracks)) \" \" (len (get (eseq.kinds/instance-row {id}) :owned-buses)))"),
    );
    // 3 group buses + a Strip and an FX return bus per card (DJ FX).
    assert_eq!(owned_tracks, "8 9");
}

#[test]
fn the_spores_tab_lays_out_the_orb_over_three_stem_cards_and_the_library_sidebar() {
    let mut h = distro();
    let (id, buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    h.eval(&format!("(set-layout (list :buf \"{buffer}\" :hide-status true))"));
    h.editor.set_layout_viewport(180, 56);
    let bid = h.editor.buffers.iter().find(|b| b.name == buffer).expect("spores buffer").id;
    h.editor.set_active_buffer(bid);
    render(&mut h);
    let layout = h.editor.widget_layout().expect("layout");
    let orb = find_debug(&layout, "spores-orb").expect("the orb");
    assert_laid_out(orb, "orb");
    assert!(
        orb.rect.height >= 15.0,
        "spores-orb should be ~2x bigger than the old 8-row cap, got height {}",
        orb.rect.height
    );
    for card in ["Rhythm", "Vocals", "Synths"] {
        assert_laid_out(find_debug(&layout, &format!("spores-card-{card}")).expect("card"), card);
        let fader = find_debug(&layout, &format!("spores-fader-{card}")).expect("fader");
        assert_laid_out(fader, "fader");
        let has_meter = {
            fn find_meter(node: &eseqlisp::layout::LayoutNode) -> bool {
                node.widget_type == "mixer-meter" || node.children.iter().any(find_meter)
            }
            find_meter(fader)
        };
        assert!(has_meter, "card {card} fader should render mixer-meter");
        assert_laid_out(find_debug(&layout, &format!("spores-orig-{card}")).expect("orig toggle"), "orig toggle");
        assert_laid_out(find_debug(&layout, &format!("spores-mute-{card}")).expect("mute button"), "mute button");
        assert_laid_out(find_debug(&layout, &format!("spores-solo-{card}")).expect("solo button"), "solo button");
        assert_laid_out(find_debug(&layout, &format!("spores-hit-{card}")).expect("hit pill"), "hit pill");
        // The Hit pill sits in the title row and pushes nothing off the card.
        let card_rect = find_debug(&layout, &format!("spores-card-{card}")).unwrap().rect;
        for name in ["spores-hit", "spores-sec", "spores-transpose", "spores-card-menu"] {
            let r = find_debug(&layout, &format!("{name}-{card}")).unwrap().rect;
            assert!(r.col >= card_rect.col && r.col + r.width <= card_rect.col + card_rect.width - 0.6, "{name}-{card} stays inside its card: {r:?} in {card_rect:?}");
        }
        assert_laid_out(find_debug(&layout, &format!("spores-sec-{card}")).expect("section text"), "section text");
        assert_laid_out(find_debug(&layout, &format!("spores-card-menu-{card}")).expect("expand gear"), "expand gear");
        let tr_pick = find_debug(&layout, &format!("spores-transpose-{card}")).expect("transpose picker");
        assert_laid_out(tr_pick, "transpose picker");
        assert!(tr_pick.rect.width >= 5.5, "transpose picker must fit semitone readout cleanly, got {}", tr_pick.rect.width);
        assert_eq!(tr_pick.props.get("drag-snap"), Some(&Value::Number(12.0)), "transpose picker snaps to octaves");
        assert!(find_debug(&layout, &format!("spores-octave-down-{card}")).is_none(), "no separate -12 button");
        assert!(find_debug(&layout, &format!("spores-octave-up-{card}")).is_none(), "no separate +12 button");
        assert_laid_out(find_debug(&layout, &format!("spores-chip-{card}-3")).expect("chip"), "chip");
    }
    assert!(find_debug(&layout, "spores-thumb-wave").is_none(), "option slots must not render thumbnail waveforms");
    assert_laid_out(find_debug(&layout, "spores-bpm-slider").expect("bpm slider"), "bpm slider");
    assert_laid_out(find_debug(&layout, "spores-bpm").expect("bpm picker"), "bpm picker");
    assert_laid_out(find_debug(&layout, "spores-play").expect("play"), "play");

    // The card menu opens the expanded editor along the bottom.
    h.eval(&format!("(let ((s (instance-ref {id}))) (set! s.expanded :vocals))"));
    render(&mut h);
    render(&mut h);
    let layout = h.editor.widget_layout().expect("layout");
    assert_laid_out(find_debug(&layout, "spores-orb").expect("orb while expanded"), "orb expanded");
    assert_laid_out(find_debug(&layout, "spores-expanded").expect("expanded card"), "expanded");
    assert_laid_out(
        find_debug(&layout, "spores-warp-mode-complex-Vocals").expect("complex warp pill"),
        "complex warp pill",
    );
    assert_laid_out(
        find_debug(&layout, "spores-warp-mode-complex-pro-Vocals").expect("complex pro warp pill"),
        "complex pro warp pill",
    );
    assert_laid_out(
        find_debug(&layout, "spores-warp-mode-beats-Vocals").expect("beats transient warp pill"),
        "beats transient warp pill",
    );
    assert_laid_out(find_debug(&layout, "spores-exp-orig-Vocals").expect("expanded orig toggle"), "expanded orig toggle");
    assert_laid_out(find_debug(&layout, "spores-quantize").expect("quantize"), "quantize");
    assert_laid_out(find_debug(&layout, "spores-hit-exp-Vocals").expect("expanded hit pill"), "expanded hit pill");
    // The expanded waveform box must never collapse to zero height.
    let exp_wave_off = find_debug(&layout, "spores-expanded").unwrap().rect;
    assert!(exp_wave_off.height >= 11.0, "expanded card reserves room for waveform: {exp_wave_off:?}");

    // In Hit mode the zoomed waveform, brick sequence, and compact control
    // strip all sit inside the expanded editor with finite, nonzero rects.
    h.eval(&format!("(alez.spores.play/toggle-hit! (instance-ref {id}) :vocals)"));
    render(&mut h);
    render(&mut h);
    let layout = h.editor.widget_layout().expect("layout");
    let editor = find_debug(&layout, "spores-expanded").unwrap().rect;
    let bricks = find_debug(&layout, "spores-hit-bricks-Vocals").expect("hit bricks row");
    assert_laid_out(bricks, "hit bricks row");
    assert!(
        bricks.rect.row >= editor.row && bricks.rect.row + bricks.rect.height <= editor.row + editor.height + 0.01,
        "bricks row inside editor: {:?} in {editor:?}", bricks.rect
    );
    for i in 0..8 {
        let b = find_debug(&layout, &format!("spores-hit-brick-Vocals-{i}")).unwrap_or_else(|| panic!("brick {i}"));
        assert_laid_out(b, &format!("brick {i}"));
    }
    let quantize = find_debug(&layout, "spores-quantize").unwrap().rect;
    assert!(quantize.row + quantize.height <= editor.row + editor.height + 0.01, "quantize row inside the editor: {quantize:?} in {editor:?}");
    let mut right = {
        let r = find_debug(&layout, "spores-hit-exp-Vocals").expect("hit pill, on").rect;
        r.col + r.width
    };
    for control in ["orb", "punch", "rate", "len", "chops", "swing", "rest", "tie", "rev", "stutter", "deal", "clear"] {
        let node = find_debug(&layout, &format!("spores-hit-{control}-Vocals")).unwrap_or_else(|| panic!("{control} control"));
        assert_laid_out(node, control);
        if matches!(control, "rate" | "len" | "chops") {
            assert_eq!(node.widget_type, "dropdown", "{control} should be a dropdown widget");
        }
        let r = node.rect;
        assert!(r.col >= right - 0.01, "{control} starts after its neighbour: {r:?} vs {right}");
        assert!(
            r.col + r.width <= editor.col + editor.width + 0.01 && r.row >= editor.row && r.row + r.height <= editor.row + editor.height + 0.01,
            "{control} sits inside the editor: {r:?} in {editor:?}"
        );
        right = r.col + r.width;
    }
    h.eval(&format!("(alez.spores.play/toggle-hit! (instance-ref {id}) :vocals)"));
    render(&mut h);

    // The library sidebar uses native theme tokens, a native search input,
    // and a native tree widget with finite, nonzero measured geometry.
    let _calls = stub_library(&mut h);
    h.eval(&format!("(let ((s (instance-ref {id}))) (set! s.lib nil))"));
    let sidebar = eval_str(&mut h, &format!("(str (eseq.views/instance-sidebar {id}))"));
    h.eval(&format!("(set-layout (list :buf \"{sidebar}\" :hide-status true))"));
    h.editor.set_layout_viewport(42, 48);
    let sbid = h.editor.buffers.iter().find(|b| b.name == sidebar).expect("spores sidebar buffer").id;
    h.editor.set_active_buffer(sbid);
    render(&mut h);
    render(&mut h);
    let sb_layout = h.editor.widget_layout().expect("sidebar layout");
    let sb_root = find_debug(&sb_layout, "spores-sidebar").expect("sidebar root");
    assert_laid_out(sb_root, "spores-sidebar");
    assert_eq!(
        sb_root.props.get("background-color"),
        Some(&Value::Keyword("buffer-bg".into())),
        "sidebar should follow the active theme's :buffer-bg"
    );
    let search = find_debug(&sb_layout, "spores-search").expect("sidebar search");
    assert_laid_out(search, "spores-search");
    assert!(search.rect.width > 10.0, "search input should flex across sidebar, got width {}", search.rect.width);
    let tree = find_debug(&sb_layout, "spores-lib-tree").expect("sidebar native tree");
    assert_laid_out(tree, "spores-lib-tree");
    assert_eq!(tree.widget_type, "tree", "sidebar should render a native tree widget");
}

#[test]
fn the_keymap_presses_cards_and_the_orb_drives_the_quadrant_macros_with_their_curves() {
    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);

    // q presses the rhythm card; q again lets it go.
    assert_eq!(h.eval("(alez.spores.kind/spores-key \"q\" \"q\")"), Value::Bool(true));
    assert_eq!(eval_str(&mut h, &format!("(let ((s (instance-ref {id}))) (str s.pressed-card))")), ":rhythm");
    render(&mut h);
    h.eval("(alez.spores.kind/spores-key \"q\" \"q\")");
    render(&mut h);
    assert_eq!(h.eval("(alez.spores.kind/spores-key \"k\" \"k\")"), Value::Bool(false));

    // Drag the orb down-left (halftime, Q3) and tick: fx-3 = a^0.5.
    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {id}) (dict :phase :down :x 0 :y 0))"
    ));
    render(&mut h);
    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {id}) (dict :phase :drag :x -0.2 :y 0.2))"
    ));
    render(&mut h);
    run_until(&mut h, 3, |_| false);
    let value = |h: &Harness, n: usize| {
        let key = format!("spores/{id}/fx-{n}");
        h.app.macro_engine.macros().iter().find(|m| m.key.as_deref() == Some(key.as_str())).unwrap().value
    };
    let (x, y) = (-0.2 * 0.4706, -0.2 * 0.4706);
    let k = 2f64.sqrt() / 0.26;
    let expected = ((x * k * y * k) as f32).abs().min(1.0).sqrt();
    assert!((value(&h, 3) - expected).abs() < 1e-3, "fx-3 {} vs {expected}", value(&h, 3));
    assert_eq!(value(&h, 1), 0.0);
    assert_eq!(value(&h, 2), 0.0);
    assert_eq!(value(&h, 4), 0.0);

    // Drag modestly (~25% diagonal reach) into bottom-right (Q2 Reverse):
    // fx-2 follows radial reach linearly (0.25) and vocals stay audible.
    let q2_r = 0.25 * 0.26 / 2f64.sqrt();
    let q2_p = q2_r / 0.4706;
    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {id}) (dict :phase :drag :x {q2_p} :y {q2_p}))"
    ));
    render(&mut h);
    run_until(&mut h, 3, |_| false);
    assert!((value(&h, 2) - 0.25).abs() < 1e-2, "fx-2 at 25% drag should be ~0.25, got {}", value(&h, 2));
    let fx2 = h
        .app
        .macro_engine
        .macros()
        .iter()
        .find(|m| m.key.as_deref() == Some(format!("spores/{id}/fx-2").as_str()))
        .expect("fx-2 macro");
    // Q2 no longer reaches any filter: Color FX owns filtering
    // (docs/spores-dj-fx-spec.md §3.1).
    assert!(
        !fx2.mappings.iter().any(|mm| matches!(&mm.target, sequencer::process::ParamTarget::EffectParam { effect, param, .. } if effect == "Filter" && param == "cutoff")),
        "fx-2 should map no Filter cutoff"
    );
    let vocal_gain_mapping = fx2
        .mappings
        .iter()
        .find(|mm| matches!(&mm.target, sequencer::process::ParamTarget::EffectParam { effect, param, .. } if effect == "Utility" && param == "gain"))
        .expect("Vocals Utility gain mapping");
    let vocal_gain_db = sequencer::macro_engine::lerp_curved(
        vocal_gain_mapping.range_min,
        vocal_gain_mapping.range_max,
        fx2.value,
        vocal_gain_mapping.curve,
    );
    assert!(
        vocal_gain_db > -6.0,
        "25% Q2 drag should not mute vocals prematurely, got {vocal_gain_db} dB"
    );

    // Drag into Q1 (Throw) at 50% vs 100%: Vocals Send A starts very soft
    // (exponential: 0.7 * (0.5^2)^2 ≈ 0.044) and reaches 0.70 (70%) at full corner,
    // driving both the macro engine and the live mixer send readout.
    let q1_half_r = 0.5 * 0.26 / 2f64.sqrt();
    let q1_half_p = q1_half_r / 0.4706;
    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {id}) (dict :phase :drag :x {q1_half_p} :y {}))",
        -q1_half_p
    ));
    render(&mut h);
    run_until(&mut h, 3, |_| false);
    let vocals_a_send_display = |h: &mut Harness| -> f64 {
        eval_str(
            h,
            &format!(
                "(let ((t (alez.spores.rig/rig-track (instance-ref {id}) 4))
                       (s (first (filter |s| (= s.bus.bid 1) t.sends))))
                   (str s.display))"
            ),
        )
        .parse()
        .unwrap()
    };
    let send_at_half = vocals_a_send_display(&mut h);
    assert!(
        send_at_half > 0.01 && send_at_half < 0.08,
        "Vocals Send A at 50% Throw should start soft (~0.044), got {send_at_half}"
    );
    let q1_full_r = 0.26 / 2f64.sqrt();
    let q1_full_p = q1_full_r / 0.4706;
    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {id}) (dict :phase :drag :x {q1_full_p} :y {}))",
        -q1_full_p
    ));
    render(&mut h);
    run_until(&mut h, 3, |_| false);
    let send_at_full = vocals_a_send_display(&mut h);
    assert!(
        (send_at_full - 0.70).abs() < 0.02,
        "Vocals Send A at 100% Throw should reach ~0.70, got {send_at_full}"
    );
}

#[test]
fn ending_segment_auto_advances_to_next_segment_unless_loop_is_on() {
    use sequencer::sequencer::ClipFollowAction;

    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    let calls = stub_library(&mut h);
    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"aaa\" \"Song A\")"));
    render(&mut h);

    // Every segment clip on Vocals A is created unlooped (:looping false) with
    // engine-level follow actions chained 0 -> 1 -> 2 -> 3 -> 0.
    let vocals_a_ti: usize = eval_str(&mut h, &format!("(let ((t (alez.spores.rig/rig-track (instance-ref {id}) 4))) (str t.index))"))
        .parse()
        .unwrap();
    let vocals_a_id = h.app.audio_clip_track_id(vocals_a_ti).unwrap();
    let clips = h.app.audio_clip_store().clips(vocals_a_id).to_vec();
    assert_eq!(clips.len(), 4);
    for i in 0..4 {
        assert!(!clips[i].looping, "segment {i} should default to unlooped so follow actions advance");
        assert_eq!(
            clips[i].follow,
            ClipFollowAction::Clip(clips[(i + 1) % 4].id),
            "segment {i} follows into segment {}",
            (i + 1) % 4
        );
    }

    // Toggling Loop ON enables :looping true (suppressing engine follow);
    // toggling Loop OFF restores :looping false and full segment bounds.
    h.eval(&format!("(alez.spores.play/toggle-loop! (instance-ref {id}) :vocals)"));
    render(&mut h);
    let c0_looped = h.app.audio_clip_store().get(vocals_a_id, clips[0].id).unwrap();
    assert!(c0_looped.looping, "Loop ON sets :looping true");
    assert_eq!((c0_looped.loop_start, c0_looped.loop_end), (0, 8_000));

    // Navigating away from a looped segment via set-section! restores the old
    // clip's full bounds and :looping false so it never leaks a narrowed sub-loop.
    h.eval(&format!("(alez.spores.play/set-section! (instance-ref {id}) :vocals 2)"));
    render(&mut h);
    let c0_after_leave = h.app.audio_clip_store().get(vocals_a_id, clips[0].id).unwrap();
    assert!(!c0_after_leave.looping, "leaving looped segment restores :looping false");
    assert_eq!(
        (c0_after_leave.start_frame, c0_after_leave.loop_start, c0_after_leave.loop_end),
        (0, 0, 10_000),
        "leaving looped segment restores full segment bounds"
    );

    // When the audio engine follows from clip 2 -> clip 3 on the audio thread,
    // tick-sections! mirrors the new section index into the card without issuing
    // any Lisp audio-clip-launch.
    let clip3_id = clips[3].id.0;
    h.editor.runtime_mut().register_native("audio-clip-status", move |args, _ctx| {
        let track = match args.first() {
            Some(Value::Number(n)) => *n as usize,
            _ => 999,
        };
        if track == vocals_a_ti {
            Ok(map_value([
                ("clip", Value::Number(clip3_id as f64)),
                ("position", Value::Number(31_000.0)),
                ("sample-rate", Value::Number(1000.0)),
                ("pending", Value::Bool(false)),
                ("requested", Value::Number(1.0)),
            ]))
        } else {
            Ok(map_value([
                ("clip", Value::Nil),
                ("position", Value::Number(0.0)),
                ("sample-rate", Value::Number(1000.0)),
                ("pending", Value::Bool(false)),
                ("requested", Value::Number(0.0)),
            ]))
        }
    });
    calls.borrow_mut().clear();
    h.eval(&format!("(alez.spores.play/tick-sections! (instance-ref {id}))"));
    render(&mut h);
    assert!(calls.borrow().is_empty(), "engine follow drives playback; tick-sections! launches nothing: {:?}", calls.borrow());
    assert_eq!(
        eval_str(&mut h, &format!("(str (get (alez.spores.play/card-of (instance-ref {id}) :vocals) :base-sec))")),
        "3",
        "card section index mirrors engine-followed clip"
    );
}

#[test]
fn spores_tick_stays_sub_millisecond_on_long_songs_during_playback() {
    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    // Simulate a long DJ-Kicks-style track: 800 beats, 200 downbeats, 20 segments.
    let doc = h.eval(
        "(dict :bpm 120 :key (dict :value \"Am\") :sample-rate 1000 :duration-frames 400000
               :beats (map |i| (* i 0.5) (range 801))
               :downbeats (map |i| (* i 2.0) (range 201))
               :segments (map |i| (dict :start (* i 20) :end (* (+ i 1) 20) :label (str \"s\" i)) (range 20))
               :loudness (dict :vocals (map |_| -12 (range 20)) :drums (map |_| -10 (range 20))
                               :bass (map |_| -12 (range 20)) :other (map |_| -14 (range 20))))",
    );
    let stems = h.eval("(list (list \"vocals\" \"long-v\") (list \"drums\" \"long-d\") (list \"bass\" \"long-b\") (list \"other\" \"long-o\"))");
    let state = h.shared.state.clone();
    let runtime = h.editor.runtime_mut();
    runtime.register_native("song-analysis", move |args, _ctx| {
        Ok(match args.first() {
            Some(Value::String(s)) if s == "long" => doc.clone(),
            _ => Value::Nil,
        })
    });
    runtime.register_native("song-stems", move |args, _ctx| {
        Ok(match args.first() {
            Some(Value::String(s)) if s == "long" => stems.clone(),
            _ => Value::List(vec![]),
        })
    });
    runtime.register_native("seq-sample-waveform", |_args, _ctx| Ok(Value::Bool(false)));
    runtime.register_native("audio-clip-launch", move |args, _ctx| {
        let board = &state.audio_player_slots().board;
        let token = board.next_token();
        if let Some(Value::Number(track)) = args.first() {
            board.note_requested(*track as usize, token);
        }
        Ok(Value::Number(token as f64))
    });

    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"long\" \"Long Mix\")"));
    render(&mut h);
    h.eval("(seq-set-playing true)");
    render(&mut h);

    // Warm 2 ticks, then measure 60 consecutive ticks (1 full second at 60 fps).
    run_until(&mut h, 2, |_| false);
    let t0 = std::time::Instant::now();
    for frame in 0..60 {
        let now = t0 + std::time::Duration::from_secs_f64(frame as f64 / 60.0);
        h.editor.runtime_mut().run_instance_ticks(now);
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert!(
        elapsed_ms < 250.0,
        "60 Spores ticks on an 800-beat/20-segment song should stay fast (<4ms/frame in debug), took {elapsed_ms:.1} ms"
    );
}

#[test]
fn all_downbeat_segments_stay_clickable_without_subsampling_or_silent_holes() {
    let mut h = distro();
    // 12 segments (more than the old 10 cap), including a quiet breakdown (-55 LUFS).
    let res = eval_str(
        &mut h,
        "(import alez.spores.session :as ss)
         (let ((doc (dict :bpm 120 :sample-rate 1000 :duration-frames 120000
                          :downbeats (map |i| (* i 2) (range 61))
                          :segments (map |i| (dict :start (* i 10) :end (* (+ i 1) 10) :label (str \"s\" i)) (range 12))
                          :loudness (dict :drums (list -10 -12 -55 -10 -14 -8 -15 -50 -11 -13 -12 -16))))
               (secs (ss/sections doc (list \"drums\")))
               (def-sec (ss/default-section secs))
               (hit-quiet (ss/section-at secs 25))
               (hit-last (ss/section-at secs 115)))
           (str (len secs) \" \" def-sec.n \" \" hit-quiet.n \" \" hit-last.n))",
    );
    assert_eq!(res, "12 5 2 11", "all 12 segments kept, default picks loudest (#5), quiet (#2) and #11 clickable");
}

/// Two analysed songs stand in for the library: "aaa" (120 BPM, C major)
/// and "bbb" (60 BPM, D major: folds to 120, two semitones down to match).
/// Every clip launch is recorded instead of reaching the audio thread.
fn stub_library(h: &mut Harness) -> std::rc::Rc<std::cell::RefCell<Vec<String>>> {
    let doc = |key: &str| {
        format!(
            "(dict :bpm {{bpm}} :key (dict :value \"{key}\") :sample-rate 1000 :duration-frames 40000
                   :downbeats (list 0 2 4 6 8 10 12 14 16 18 20 22 24 26 28 30 32 34 36 38)
                   :segments (list (dict :start 0 :end 10 :label \"intro\") (dict :start 10 :end 20 :label \"verse\")
                                   (dict :start 20 :end 30 :label \"chorus\") (dict :start 30 :end 40 :label \"outro\"))
                   :loudness (dict :vocals (list -30 -20 -8 -25) :drums (list -12 -10 -9 -11)
                                   :bass (list -14 -12 -10 -13) :other (list -16 -15 -12 -18)))"
        )
    };
    let a = h.eval(&doc("C major").replace("{bpm}", "120"));
    let b = h.eval(&doc("D major").replace("{bpm}", "60"));
    let stems = |song: &str| {
        format!("(list (list \"vocals\" \"{song}-v\") (list \"drums\" \"{song}-d\") (list \"bass\" \"{song}-b\") (list \"other\" \"{song}-o\"))")
    };
    let stems_a = h.eval(&stems("aaa"));
    let stems_b = h.eval(&stems("bbb"));
    let state = h.shared.state.clone();
    let runtime = h.editor.runtime_mut();
    runtime.register_native("song-analysis", move |args, _ctx| {
        Ok(match args.first() {
            Some(Value::String(s)) if s == "aaa" => a.clone(),
            Some(Value::String(s)) if s == "bbb" => b.clone(),
            _ => Value::Nil,
        })
    });
    runtime.register_native("song-stems", move |args, _ctx| {
        Ok(match args.first() {
            Some(Value::String(s)) if s == "aaa" => stems_a.clone(),
            Some(Value::String(s)) if s == "bbb" => stems_b.clone(),
            _ => Value::List(vec![]),
        })
    });
    runtime.register_native("seq-sample-waveform", |_args, _ctx| Ok(Value::Bool(false)));
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = calls.clone();
    // A recorded launch is still requested on the board, as the real one is
    // (Spores keeps a launch while it is the track's latest request).
    runtime.register_native("audio-clip-launch", move |args, _ctx| {
        log.borrow_mut().push(format!("{args:?}"));
        let board = &state.audio_player_slots().board;
        let token = board.next_token();
        if let Some(Value::Number(track)) = args.first() {
            board.note_requested(*track as usize, token);
        }
        Ok(Value::Number(token as f64))
    });
    calls
}

/// The clip source of the clip a recorded launch names (its second arg).
fn launched_source(h: &Harness, call: &str) -> String {
    let id: u64 = call
        .split(", ")
        .nth(1)
        .and_then(|n| n.parse::<f64>().ok())
        .unwrap_or_else(|| panic!("a clip id in {call}")) as u64;
    let board = &h.app.state.audio_player_slots().board;
    (0..h.app.tracks.len())
        .flat_map(|t| board.clips(t))
        .find(|entry| entry.id == id)
        .map(|entry| entry.source)
        .unwrap_or_default()
}

/// Track `k` of the rig's live pitch offset, semitones.
fn rig_pitch(h: &mut Harness, id: u64, k: usize) -> f32 {
    let index = eval_str(h, &format!("(let ((t (alez.spores.rig/rig-track (instance-ref {id}) {k}))) (str t.index))"));
    h.app.state.audio_player_slots().board.pitch(index.parse().unwrap())
}

fn gain_db(h: &Harness, id: u64, k: usize) -> f32 {
    let key = format!("spores/{id}/gain-{k}");
    let m = h.app.macro_engine.macros().iter().find(|m| m.key.as_deref() == Some(key.as_str())).unwrap();
    m.value * 70.0 - 70.0
}

#[test]
fn songs_give_cards_options_and_a_swap_crossfades_to_the_matched_alt_stem() {
    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    let calls = stub_library(&mut h);

    h.eval(&format!(
        "(let ((s (instance-ref {id}))) (do (alez.spores.play/add-song! s \"aaa\" \"Song A\") (alez.spores.play/add-song! s \"bbb\" \"Song B\")))"
    ));
    render(&mut h);
    let options = eval_str(
        &mut h,
        &format!("(let ((s (instance-ref {id})) (c (alez.spores.play/card-of s :vocals))) (str (map |o| (if o (list o.song o.stems) nil) c.options) \" bpm \" (map |x| x.bpm (get s.session :songs))))"),
    );
    assert_eq!(options, "((0 (\"aaa-v\")) (1 (\"bbb-v\")) nil nil) bpm (120 120)");
    assert_eq!(eval_str(&mut h, "(let ((tr eseq.kinds/transport)) (str tr.bpm))"), "120", "the base song sets the tempo");

    // Adding the songs eagerly populated all 4 playable segments of Song A
    // into consecutive clip slots (0..3) on each base rig track — no loose
    // clips — with bar-aligned loop bounds and per-downbeat warp markers on
    // each clip, and launched section 0 (stopped, waiting for Play).
    for k in [0usize, 1, 4, 6] {
        let ti: usize = eval_str(&mut h, &format!("(let ((t (alez.spores.rig/rig-track (instance-ref {id}) {k}))) (str t.index))"))
            .parse()
            .unwrap();
        let stable = h.app.audio_clip_track_id(ti).unwrap();
        let clips = h.app.audio_clip_store().clips(stable);
        assert_eq!(clips.len(), 4, "track {k} gets one clip per segment");
        let slots: Vec<Option<usize>> = clips.iter().map(|c| c.slot).collect();
        assert_eq!(slots, vec![Some(0), Some(1), Some(2), Some(3)], "every segment sits in a slot");
        assert!(clips.iter().all(|c| !c.looping), "every segment clip defaults to unlooped so follow actions advance");
        for i in 0..4 {
            assert_eq!(
                clips[i].follow,
                sequencer::sequencer::ClipFollowAction::Clip(clips[(i + 1) % 4].id),
                "segment {i} chains to next segment"
            );
        }
        assert!(
            clips.iter().all(|c| c.warp.enabled && c.warp.mode == sequencer::sequencer::WarpMode::Complex),
            "every segment clip uses Complex warp"
        );
        assert_eq!((clips[0].start_frame, clips[0].loop_start, clips[0].loop_end), (0, 0, 10_000));
        assert_eq!(clips[0].warp.anchor_frame, 0);
        assert_eq!(clips[0].warp.markers.len(), 6, "downbeat warp markers every bar across 5 bars");
        assert_eq!((clips[0].warp.markers[0].frame, clips[0].warp.markers[0].beat), (0.0, 0.0));
        assert_eq!((clips[0].warp.markers[5].frame, clips[0].warp.markers[5].beat), (10_000.0, 20.0));
    }
    let added = calls.borrow().clone();
    let sources: Vec<String> = added.iter().map(|c| launched_source(&h, c)).collect();
    assert!(sources.iter().any(|s| s == "aaa-v"), "{sources:?} from {added:?}");
    assert!(!sources.iter().any(|s| s.starts_with("bbb")), "no alt chosen yet: {sources:?}");
    assert!(added.iter().all(|c| !c.contains(":start") && !c.contains(":loop") && !c.contains(":anchor")),
        "clip timing lives on the clip, not as launch overrides: {added:?}");
    // Play starts those clips from the top on its own: no relaunch.
    calls.borrow_mut().clear();
    h.eval("(seq-set-playing true)");
    render(&mut h);
    run_until(&mut h, 3, |_| false);
    assert!(calls.borrow().is_empty(), "Play relaunches nothing: {:?}", calls.borrow());
    // Nor does refreshing a card whose launches are unchanged.
    h.eval(&format!("(alez.spores.play/start-all! (instance-ref {id}))"));
    assert!(calls.borrow().is_empty(), "identical launches are skipped: {:?}", calls.borrow());

    // Option 2 on the vocals card: Vocals B populates all 4 segments of Song B
    // into slots 0..3 and launches its loudest section (chorus, slot 2,
    // 20..30 s). Under the default "1 bar" launch quantize it waits for the
    // next bar (:in-phase false) with no timing overrides on the launch.
    calls.borrow_mut().clear();
    h.eval(&format!("(alez.spores.play/choose-option! (instance-ref {id}) :vocals 1)"));
    render(&mut h);
    let swap = calls.borrow().clone();
    let alt = swap.iter().find(|c| launched_source(&h, c) == "bbb-v").unwrap_or_else(|| panic!("{swap:?}"));
    assert!(alt.contains(":quantize, :bar, :in-phase, false"), "waits for the bar under 1-bar quantize: {alt}");
    assert!(!alt.contains(":start") && !alt.contains(":loop") && !alt.contains(":anchor"),
        "alt launch uses clip's own bounds and warp markers: {alt}");
    // With launch quantize finer than 1 bar, switching section fires at once in phase.
    h.command("set-scene-launch-quantize", Value::String("1/16".into()));
    render(&mut h);
    calls.borrow_mut().clear();
    h.eval(&format!("(alez.spores.play/set-section! (instance-ref {id}) :vocals 1)"));
    render(&mut h);
    let jump = calls.borrow().clone();
    let jumped = jump.iter().find(|c| launched_source(&h, c) == "bbb-v").unwrap_or_else(|| panic!("{jump:?}"));
    assert!(jumped.contains(":quantize, :bar, :in-phase, true"), "at once, in the bar's phase under 1/16 quantize: {jumped}");
    // Return to chorus (section 2) for the assertions below.
    h.eval(&format!("(alez.spores.play/set-section! (instance-ref {id}) :vocals 2)"));
    render(&mut h);
    let vocals_b_ti: usize = eval_str(&mut h, &format!("(let ((t (alez.spores.rig/rig-track (instance-ref {id}) 5))) (str t.index))"))
        .parse()
        .unwrap();
    let vocals_b_id = h.app.audio_clip_track_id(vocals_b_ti).unwrap();
    let vocals_b_clips = h.app.audio_clip_store().clips(vocals_b_id);
    assert_eq!(vocals_b_clips.len(), 4, "all 4 Song B segments populated on Vocals B");
    assert_eq!(
        vocals_b_clips.iter().map(|c| c.slot).collect::<Vec<_>>(),
        vec![Some(0), Some(1), Some(2), Some(3)]
    );
    let chorus = &vocals_b_clips[2];
    assert_eq!(chorus.name, "Song B · 3 chorus");
    assert_eq!((chorus.start_frame, chorus.loop_start, chorus.loop_end, chorus.looping), (20_000, 20_000, 30_000, false));
    assert_eq!(chorus.follow, sequencer::sequencer::ClipFollowAction::Clip(vocals_b_clips[3].id));
    assert_eq!(chorus.warp.anchor_frame, 20_000);
    assert_eq!(chorus.warp.sample_bpm, Some(120.0));
    assert_eq!(
        chorus.warp.markers.iter().map(|m| (m.frame, m.beat)).collect::<Vec<_>>(),
        vec![(20_000.0, 0.0), (22_000.0, 4.0), (24_000.0, 8.0), (26_000.0, 12.0), (28_000.0, 16.0), (30_000.0, 20.0)]
    );
    // Vocals A (track 4) silent, Vocals B (5) at 1.02 × the LUFS trim
    // (base -8 vs chorus -8: unity, ×0.9 for vocals).
    assert!(gain_db(&h, id, 4) <= -69.9, "{}", gain_db(&h, id, 4));
    let expected = 20.0 * (1.02f32 * 0.9).log10();
    assert!((gain_db(&h, id, 5) - expected).abs() < 0.05, "{} vs {expected}", gain_db(&h, id, 5));

    // Song B is two semitones above C: its stems play two semitones down.
    assert_eq!(rig_pitch(&mut h, id, 5), -2.0);

    // A song dropped on the synths card cuts that card to it.
    h.eval(&format!(
        "(alez.spores.kind/drop-song! (instance-ref {id}) :synths (dict :payload (dict :hash \"bbb\" :title \"Song B\")))"
    ));
    render(&mut h);
    let synths = eval_str(
        &mut h,
        &format!("(let ((c (alez.spores.play/card-of (instance-ref {id}) :synths))) (str c.alt \" \" c.active))"),
    );
    assert_eq!(synths, "1 :alt");

    // ÷2 on the vocals card's alt stem is that stem's clip's tempo: stored on
    // the clip (2× the folded song tempo), kept when the card goes to
    // another option and comes back, while the base stem stays 1x.
    let s = format!("(instance-ref {id})");
    let warp = |h: &mut Harness| eval_str(h, &format!("(let ((c (alez.spores.play/card-of {s} :vocals))) (str (alez.spores.play/slot-warp {s} c c.active)))"));
    let clip_bpm = |h: &mut Harness| eval_str(h, &format!(
        "(let ((c (alez.spores.play/card-of {s} :vocals)) (p (first (alez.spores.play/slot-clips {s} c c.active)))) \
           (str (get (first (filter |x| (= x.id (nth p 1)) (audio-clips (nth p 0)))) :sample-bpm)))"));
    assert_eq!(warp(&mut h), "2");
    h.eval(&format!("(alez.spores.play/set-warp! {s} :vocals 4)"));
    render(&mut h);
    let song_bpm = eval_str(&mut h, &format!("(let ((c (alez.spores.play/card-of {s} :vocals))) (str (get (alez.spores.play/slot-song {s} c c.active) :bpm)))"));
    assert_eq!(warp(&mut h), "4");
    assert_eq!(clip_bpm(&mut h).parse::<f64>().unwrap(), 2.0 * song_bpm.parse::<f64>().unwrap(), "the clip holds the stem's tempo");
    // Rescaling ÷2 also rescales every downbeat warp marker's beat by 2× so
    // playback between markers actually slows to half speed while staying locked.
    let chorus_after = &h.app.audio_clip_store().clips(vocals_b_id)[2];
    assert_eq!(
        chorus_after.warp.markers.iter().map(|m| (m.frame, m.beat)).collect::<Vec<_>>(),
        vec![(20_000.0, 0.0), (22_000.0, 8.0), (24_000.0, 16.0), (26_000.0, 24.0), (28_000.0, 32.0), (30_000.0, 40.0)]
    );
    h.eval(&format!("(alez.spores.play/choose-option! {s} :vocals 0)"));
    render(&mut h);
    assert_eq!(warp(&mut h), "2", "the base stem keeps its own 1x");
    h.eval(&format!("(alez.spores.play/choose-option! {s} :vocals 1)"));
    render(&mut h);
    assert_eq!(warp(&mut h), "4", "the alt stem's ÷2 came back with it");

    // Toggling Loop narrows the active segment clip to a bar-aligned 4-bar
    // loop directly on the clip; toggling off restores the full unlooped segment.
    h.eval(&format!("(alez.spores.play/toggle-loop! {s} :vocals)"));
    render(&mut h);
    let chorus_loop = &h.app.audio_clip_store().clips(vocals_b_id)[2];
    assert!(chorus_loop.looping, "Loop ON enables clip looping");
    assert_eq!((chorus_loop.loop_start, chorus_loop.loop_end), (20_000, 24_000), "4-bar loop at ÷2 (16 beats = 2 source bars)");
    h.eval(&format!("(alez.spores.play/toggle-loop! {s} :vocals)"));
    render(&mut h);
    let chorus_restored = &h.app.audio_clip_store().clips(vocals_b_id)[2];
    assert!(!chorus_restored.looping, "Loop OFF restores unlooped follow playback");
    assert_eq!((chorus_restored.loop_start, chorus_restored.loop_end), (20_000, 30_000), "full segment restored");

    // The card's loop button loops around the PLAYHEAD, not the segment
    // start: with the stem 25.5 s in (beat 22 of the ÷2 chorus, 250 frames
    // a beat) the default 4-bar loop is beats 16..32 of the segment's grid.
    let status = h.eval("(dict :clip 1 :position 25500 :sample-rate 1000 :pending false)");
    h.editor.runtime_mut().register_native("audio-clip-status", move |_args, _ctx| Ok(status.clone()));
    h.eval(&format!("(alez.spores.play/toggle-playhead-loop! {s} :vocals)"));
    render(&mut h);
    let chorus_loop = &h.app.audio_clip_store().clips(vocals_b_id)[2];
    assert_eq!((chorus_loop.start_frame, chorus_loop.loop_start, chorus_loop.loop_end), (24_000, 24_000, 28_000));
    // A shorter length while looping re-places it around the playhead: 1 bar
    // is beats 20..24.
    h.eval(&format!("(alez.spores.play/set-card-loop-length! {s} :vocals 2)"));
    render(&mut h);
    let chorus_loop = &h.app.audio_clip_store().clips(vocals_b_id)[2];
    assert_eq!((chorus_loop.loop_start, chorus_loop.loop_end), (25_000, 26_000));
    assert_eq!(eval_str(&mut h, &format!("(alez.spores.play/card-loop-label (alez.spores.play/card-of {s} :vocals))")), "1bar");
    // The button again: back to the full segment.
    h.eval(&format!("(alez.spores.play/toggle-playhead-loop! {s} :vocals)"));
    render(&mut h);
    let chorus_restored = &h.app.audio_clip_store().clips(vocals_b_id)[2];
    assert_eq!((chorus_restored.loop_start, chorus_restored.loop_end), (20_000, 30_000));

    // Stars: the playhead loop starred on the vocals card lands in the store
    // (a scratch file here) with its section and loop, and recalling it from
    // another section brings both back.
    let dir = tempfile::tempdir().unwrap();
    crate::sample_import_ui::stems::set_stars_path_for_tests(Some(dir.path().join("stars.json")));
    h.eval(&format!("(alez.spores.play/refresh-stars!)"));
    h.eval(&format!("(alez.spores.play/toggle-playhead-loop! {s} :vocals)"));
    render(&mut h);
    assert_eq!(eval_str(&mut h, &format!("(str (alez.spores.play/toggle-star! {s} :vocals))")), "true");
    let stars = crate::sample_import_ui::stems::read_stars();
    assert_eq!(stars.len(), 1);
    let star = &stars[0];
    assert_eq!((star.song.as_str(), star.card.as_str(), star.label.as_str()), ("bbb", "vocals", "chorus"));
    assert_eq!((star.start, star.loop_start, star.loop_len), (20.0, Some(25.0), Some(1.0)));
    // Un-star, star again: one star, not two.
    assert_eq!(eval_str(&mut h, &format!("(str (alez.spores.play/toggle-star! {s} :vocals))")), "false");
    assert!(crate::sample_import_ui::stems::read_stars().is_empty());
    h.eval(&format!("(alez.spores.play/toggle-star! {s} :vocals)"));
    // Somewhere else: another section, no loop.
    h.eval(&format!("(alez.spores.play/set-section! {s} :vocals 0)"));
    render(&mut h);
    assert_eq!(eval_str(&mut h, &format!("(let ((c (alez.spores.play/card-of {s} :vocals))) (str (get c (if (= c.active :base) :base-loop :alt-loop))))")), "nil");
    // Recall.
    assert_eq!(eval_str(&mut h, &format!("(str (alez.spores.play/recall-star! {s} (first (alez.spores.play/stars))))")), "true");
    render(&mut h);
    let recalled = &h.app.audio_clip_store().clips(vocals_b_id)[2];
    assert_eq!((recalled.loop_start, recalled.loop_end), (25_000, 26_000), "the starred loop is back");
    assert_eq!(
        eval_str(&mut h, &format!("(str (alez.spores.play/starred? (let ((c (alez.spores.play/card-of {s} :vocals))) (alez.spores.play/star-record (alez.spores.play/slot-song {s} c c.active) :vocals (alez.spores.play/playing-section {s} c c.active) (get c (if (= c.active :base) :base-loop :alt-loop))))))")),
        "true"
    );
    crate::sample_import_ui::stems::set_stars_path_for_tests(None);
}

/// Drifting live-played songs with rounded analysis BPM, boundary jitter, and
/// a 2-beat turnaround bar get exact unrounded tempo, bar-snapped segment
/// boundaries, per-downbeat warp markers, and whole-4/4-bar loop wraps.
#[test]
fn drifting_songs_pin_every_downbeat_with_warp_markers_and_snap_loops_to_whole_bars() {
    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);

    // Song with rounded doc BPM 94, real beats drifting slightly around ~95 BPM,
    // 20ms segment boundary jitter (seg 1 starts at 10.22 while downbeat is 10.20),
    // and a 2-beat turnaround bar at the end of seg 1 (15.20 -> 16.45).
    let doc = h.eval(
        "(dict :bpm 94 :key (dict :value \"Am\") :sample-rate 1000 :duration-frames 20000
               :beats (list 0.10 0.73 1.36 1.99
                            2.62 3.25 3.88 4.51
                            5.14 5.77 6.40 7.03
                            7.66 8.29 8.92 9.55
                            10.20 10.82 11.45 12.08
                            12.70 13.33 13.95 14.58
                            15.20 15.82 16.45)
               :downbeats (list 0.10 2.62 5.14 7.66 10.20 12.70 15.20 16.45)
               :segments (list (dict :start 0.0 :end 10.22 :label \"verse\")
                               (dict :start 10.22 :end 16.47 :label \"chorus\"))
               :loudness (dict :vocals (list -12 -10) :drums (list -12 -10)
                               :bass (list -12 -10) :other (list -12 -10)))",
    );
    let stems = h.eval("(list (list \"vocals\" \"drift-v\") (list \"drums\" \"drift-d\") (list \"bass\" \"drift-b\") (list \"other\" \"drift-o\"))");
    let state = h.shared.state.clone();
    let runtime = h.editor.runtime_mut();
    runtime.register_native("song-analysis", move |args, _ctx| {
        Ok(match args.first() {
            Some(Value::String(s)) if s == "drift" => doc.clone(),
            _ => Value::Nil,
        })
    });
    runtime.register_native("song-stems", move |args, _ctx| {
        Ok(match args.first() {
            Some(Value::String(s)) if s == "drift" => stems.clone(),
            _ => Value::List(vec![]),
        })
    });
    runtime.register_native("seq-sample-waveform", |_args, _ctx| Ok(Value::Bool(false)));
    runtime.register_native("audio-clip-launch", move |args, _ctx| {
        let board = &state.audio_player_slots().board;
        let token = board.next_token();
        if let Some(Value::Number(track)) = args.first() {
            board.note_requested(*track as usize, token);
        }
        Ok(Value::Number(token as f64))
    });

    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"drift\" \"Live Track\")"));
    render(&mut h);

    // effective-bpm recovers ~95.24 BPM (mean beat dt ≈ 0.63s), not rounded 94.
    let bpm: f64 = eval_str(&mut h, &format!("(let ((s (instance-ref {id}))) (str (get (first (get s.session :songs)) :native-bpm)))"))
        .parse()
        .unwrap();
    assert!((bpm - 95.24).abs() < 0.3, "recovered unrounded beat tempo: {bpm}");

    let vocals_a_ti: usize = eval_str(&mut h, &format!("(let ((t (alez.spores.rig/rig-track (instance-ref {id}) 4))) (str t.index))"))
        .parse()
        .unwrap();
    let vocals_a_id = h.app.audio_clip_track_id(vocals_a_ti).unwrap();
    let clips = h.app.audio_clip_store().clips(vocals_a_id);
    assert_eq!(clips.len(), 2);
    assert_eq!((clips[0].slot, clips[1].slot), (Some(0), Some(1)));

    // Verse: snapped to exact downbeats 0.10 -> 10.20 (4 full bars = 16 beats).
    assert_eq!((clips[0].start_frame, clips[0].loop_start, clips[0].loop_end), (100, 100, 10_200));
    assert_eq!(
        clips[0].warp.markers.iter().map(|m| (m.frame, m.beat)).collect::<Vec<_>>(),
        vec![(100.0, 0.0), (2_620.0, 4.0), (5_140.0, 8.0), (7_660.0, 12.0), (10_200.0, 16.0)]
    );

    // Chorus: 20ms jitter on start (10.22 -> 10.20) did NOT skip the downbeat!
    // Markers record 4 + 4 + 2 = 10 beats (the 2-beat turnaround bar is 2 beats,
    // not stretched to 4), and loop_end spans the FULL segment (16_450) without
    // truncating after the 2-beat bar, chaining via engine follow actions.
    assert_eq!((clips[1].start_frame, clips[1].loop_start, clips[1].loop_end), (10_200, 10_200, 16_450));
    assert!(!clips[1].looping);
    assert_eq!(clips[0].follow, sequencer::sequencer::ClipFollowAction::Clip(clips[1].id));
    assert_eq!(clips[1].follow, sequencer::sequencer::ClipFollowAction::Clip(clips[0].id));
    assert_eq!(
        clips[1].warp.markers.iter().map(|m| (m.frame, m.beat)).collect::<Vec<_>>(),
        vec![(10_200.0, 0.0), (12_700.0, 4.0), (15_200.0, 8.0), (16_450.0, 10.0)]
    );
}

#[test]
fn tape_speed_moves_the_tempo_without_an_undo_entry_per_slider_step() {
    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    stub_library(&mut h);
    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"aaa\" \"Song A\")"));
    render(&mut h);
    let undo = h.app.history.undo_len();
    // A tape stop: the slider is dragged 0 → 1 over many frames.
    h.gesture.pointer_down = true;
    for step in 1..=20 {
        h.eval(&format!("(alez.spores.play/set-tape-speed! (instance-ref {id}) {})", step as f64 / 20.0));
        render(&mut h);
    }
    h.gesture.pointer_down = false;
    // 120 BPM winds down to a third.
    assert_eq!(eval_str(&mut h, "(let ((tr eseq.kinds/transport)) (str tr.bpm))"), "40");
    // The tempo and the stems' detune are performance values.
    assert_eq!(h.app.history.undo_len(), undo, "a tape stop is no edit");
    assert_eq!(rig_pitch(&mut h, id, 0), -20.0, "-2000 cents");
    h.eval(&format!("(alez.spores.play/set-tape-speed! (instance-ref {id}) 0)"));
    render(&mut h);
    assert_eq!(eval_str(&mut h, "(let ((tr eseq.kinds/transport)) (str tr.bpm))"), "120");
}

/// With the views rail on (as ~/.eseq.d/init.lisp has it), the Spores tab's
/// rail column is its song library, not the browser.
#[test]
fn the_spores_tab_rail_shows_its_song_library_sidebar() {
    let mut h = distro();
    h.eval("(setopt eseq.seq-layout/views-rail true)");
    render(&mut h);
    let (id, _buffer) = create_spores(&mut h);
    h.eval("(setopt eseq.seq-layout/views-rail true)");
    for _ in 0..10 {
        render(&mut h);
    }
    // Creating it opens a tab (a view of its buffer, which stays in the
    // rail), and that tab's rail column is the library.
    let tab = eval_str(&mut h, "(str eseq.views/current-view-name)");
    let sidebar = format!("*spores · spores 1 sidebar*");
    let rail_of = |h: &mut Harness, view: &str| eval_str(h, &format!("(str (eseq.views/view-sidebar \"{view}\"))"));
    assert_eq!(rail_of(&mut h, &tab), sidebar, "the opened tab carries its sidebar");
    // Main and back: the tab is still there, still with the library.
    h.eval("(eseq.views/show-view \"main\")");
    render(&mut h);
    assert!(eval_str(&mut h, "(str (map (lambda (v) v.name) eseq.views/views))").contains(&tab), "the tab stays in the rail");
    h.eval(&format!("(eseq.views/show-view \"{tab}\")"));
    render(&mut h);
    assert_eq!(rail_of(&mut h, &tab), sidebar);
    assert!(
        eval_str(&mut h, &format!("(str (eseq.views/built-rail \"{tab}\") (eseq.views/view-tree (list :buf \"x\")))")).contains(&sidebar),
        "the shown tree's rail column is the library"
    );
    // The module dragged into a new tab: that view carries it too.
    let buffer = eval_str(&mut h, &format!("(str (eseq.views/instance-buffer {id}))"));
    h.eval(&format!("(eseq.views/new-view-with \"{buffer}\")"));
    render(&mut h);
    let dragged = eval_str(&mut h, "(str eseq.views/current-view-name)");
    assert_ne!(dragged, tab);
    assert_eq!(rail_of(&mut h, &dragged), sidebar, "a dragged-out tab carries the sidebar");
}

#[test]
fn toggling_original_track_is_per_song_per_card_and_mutes_extra_rhythm_stem() {
    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    let calls = stub_library(&mut h);

    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"aaa\" \"Song A\")"));
    render(&mut h);
    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"bbb\" \"Song B\")"));
    render(&mut h);

    let gain_macro = |h: &Harness, k: usize| -> f32 {
        let key = format!("spores/{id}/gain-{k}");
        h.app
            .macro_engine
            .macros()
            .iter()
            .find(|m| m.key.as_deref() == Some(key.as_str()))
            .expect("gain macro")
            .value
    };

    // Initially Rhythm A (song "aaa") plays drums + bass stems; both gains unity.
    assert!((gain_macro(&h, 0) - 1.0).abs() < 1e-3, "Rhythm A Drums gain starts unity");
    assert!((gain_macro(&h, 1) - 1.0).abs() < 1e-3, "Rhythm A Bass gain starts unity");

    // Set ÷2 warp before toggling original to verify warp is preserved across the switch.
    h.eval(&format!("(alez.spores.play/set-warp! (instance-ref {id}) :rhythm 4)"));
    render(&mut h);

    // Toggle full/original ON for song "aaa" on Rhythm.
    calls.borrow_mut().clear();
    assert_eq!(
        h.eval(&format!("(alez.spores.play/toggle-original! (instance-ref {id}) :rhythm)")),
        Value::Bool(true)
    );
    render(&mut h);

    // Rhythm A · Drums (k=0) launches original song "aaa" at ÷2; Rhythm A · Bass (k=1) is muted.
    let launched: Vec<String> = calls.borrow().iter().map(|c| launched_source(&h, c)).collect();
    assert!(launched.contains(&"aaa".to_string()), "expected original track 'aaa' launch: {launched:?}");
    assert!(!launched.contains(&"aaa-b".to_string()), "bass stem must not relaunch in orig mode: {launched:?}");
    assert!((gain_macro(&h, 0) - 1.0).abs() < 1e-3, "Rhythm A Drums stays unity in orig mode");
    assert!(gain_macro(&h, 1) < 1e-3, "Rhythm A Bass is silenced in orig mode, got {}", gain_macro(&h, 1));
    assert_eq!(
        eval_str(&mut h, &format!("(str (alez.spores.play/slot-warp (instance-ref {id}) (alez.spores.play/card-of (instance-ref {id}) :rhythm) :base))")),
        "4",
        "warp ÷2 preserved on original clips"
    );

    // Vocals card for the exact same song "aaa" is unaffected (still plays vocals stem).
    assert_eq!(
        h.eval(&format!(
            "(let ((s (instance-ref {id}))) (alez.spores.play/slot-original? s (alez.spores.play/card-of s :vocals) :base))"
        )),
        Value::Bool(false)
    );

    // Switching Rhythm to Song B (option 1) is NOT card-wide: Song B plays its stems.
    calls.borrow_mut().clear();
    h.eval(&format!("(alez.spores.play/choose-option! (instance-ref {id}) :rhythm 1)"));
    render(&mut h);
    assert_eq!(
        h.eval(&format!(
            "(let ((s (instance-ref {id}))) (alez.spores.play/slot-original? s (alez.spores.play/card-of s :rhythm) :alt))"
        )),
        Value::Bool(false),
        "Song B on Rhythm must stay in stem mode"
    );
    let b_launched: Vec<String> = calls.borrow().iter().map(|c| launched_source(&h, c)).collect();
    assert!(b_launched.contains(&"bbb-d".to_string()) && b_launched.contains(&"bbb-b".to_string()), "Song B plays stems: {b_launched:?}");

    // Switching Rhythm back to Song A (option 0) remembers Song A's original state.
    h.eval(&format!("(alez.spores.play/choose-option! (instance-ref {id}) :rhythm 0)"));
    render(&mut h);
    assert_eq!(
        h.eval(&format!(
            "(let ((s (instance-ref {id}))) (alez.spores.play/slot-original? s (alez.spores.play/card-of s :rhythm) :base))"
        )),
        Value::Bool(true),
        "Song A on Rhythm remembers full-original mode"
    );

    // Toggling OFF restores drums + bass stems and unity bass gain.
    calls.borrow_mut().clear();
    assert_eq!(
        h.eval(&format!("(alez.spores.play/toggle-original! (instance-ref {id}) :rhythm)")),
        Value::Bool(false)
    );
    render(&mut h);
    let restored: Vec<String> = calls.borrow().iter().map(|c| launched_source(&h, c)).collect();
    assert!(restored.contains(&"aaa-d".to_string()) && restored.contains(&"aaa-b".to_string()), "restores drums+bass: {restored:?}");
    assert!((gain_macro(&h, 1) - 1.0).abs() < 1e-3, "Rhythm A Bass gain restored to unity");
}

#[test]
fn saved_spores_session_round_trips_through_printed_views_and_recovers_legacy_dict_format() {
    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    stub_library(&mut h);

    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"aaa\" \"Song A\")"));
    render(&mut h);
    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"bbb\" \"Song B\")"));
    render(&mut h);
    h.eval(&format!("(alez.spores.play/choose-option! (instance-ref {id}) :rhythm 1)"));
    h.eval(&format!("(alez.spores.play/set-xfade! (instance-ref {id}) :rhythm 0.35)"));
    h.eval(&format!("(alez.spores.play/toggle-original! (instance-ref {id}) :rhythm)"));
    h.eval(&format!("(alez.spores.play/set-transpose! (instance-ref {id}) :vocals 3)"));
    h.eval(&format!("(alez.spores.play/toggle-loop! (instance-ref {id}) :synths)"));
    h.eval(&format!(
        "(let ((s (instance-ref {id})))
           (do (alez.spores.play/toggle-hit! s :vocals)
               (alez.spores.play/set-hit! s :vocals :every 2)
               (alez.spores.play/set-hit! s :vocals :chance 0.5)
               (alez.spores.play/set-hit! s :vocals :pick \"random\")))"
    ));
    render(&mut h);
    let hit_of = |h: &mut Harness, card: &str| {
        eval_str(
            h,
            &format!(
                "(let ((x (alez.spores.play/hit-of (alez.spores.play/card-of (instance-ref {id}) :{card}))))
                   (str (list x.on x.every x.len x.chance x.pick x.held)))"
            ),
        )
    };

    // 1. Print views state exactly as project save does, wipe live session, and restore quoted.
    let printed = eseqlisp::vm::format_lisp_value(&h.eval("(eseq.views/saved-state)"));
    assert!(
        !printed.contains('{') && !printed.contains('}'),
        "encoded spores views state must not emit unparseable map braces: {printed}"
    );
    h.eval("(eseq.views/restore-state nil)");
    h.eval(&format!("(let ((s (instance-ref {id}))) (set! s.session nil))"));
    render(&mut h);
    h.eval(&format!("(eseq.views/restore-state '{printed})"));
    render(&mut h);

    let summary = eval_str(
        &mut h,
        &format!(
            "(let ((s (instance-ref {id}))
                   (r (alez.spores.play/card-of s :rhythm))
                   (v (alez.spores.play/card-of s :vocals))
                   (y (alez.spores.play/card-of s :synths)))
               (str (len (get s.session :songs)) \" \"
                    (map |x| x.hash (get s.session :songs)) \" \"
                    r.alt \" \" r.xfade \" \" (alez.spores.play/card-song-original? r \"aaa\") \" \"
                    v.transpose \" \" (not (= y.base-loop nil)) \" \"
                    (> (len (get s.session :clips)) 0)))"
        ),
    );
    assert_eq!(summary, "2 (\"aaa\" \"bbb\") 1 0.35 true 3 true true", "v1 round-trip: {summary}");
    // A card's Hit mode saves with it.
    assert_eq!(hit_of(&mut h, "vocals"), "(true 2 2 0.5 \"random\" 0)");
    assert_eq!(hit_of(&mut h, "rhythm"), "(false 4 2 1 \"follow\" 0)");

    // 2. Legacy raw-dict `{:base ...}` recovery (projects saved before v1 encoding).
    let legacy = format!(
        r#"(1 () () () () () 1 () (("alez.spores" (({id} {{:base 0 :cards ({{:active :alt :alt 1 :alt-loop nil :alt-sec 2 :base-loop nil :base-sec 1 :card :rhythm :gain 1 :mute false :options ({{:__source-end-byte 19098 :__source-revision "1" :__source-start-byte 18875 :borrowed false :roles ("drums" "bass") :song 0 :stems ("aaa-d" "aaa-b") :type "Rhythm"}} {{:__source-end-byte 19098 :__source-revision "1" :__source-start-byte 18875 :borrowed false :roles ("drums" "bass") :song 1 :stems ("bbb-d" "bbb-b") :type "Rhythm"}}) :orig-songs ("aaa") :quantize true :transpose 0 :xfade 1}} {{:active :base :alt -1 :alt-loop nil :alt-sec -1 :base-loop nil :base-sec 0 :card :vocals :gain 1 :mute false :options ({{:borrowed false :roles ("vocals") :song 0 :stems ("aaa-v") :type "Vocals"}}) :quantize true :transpose -2 :xfade 0}} {{:active :base :alt -1 :alt-loop nil :alt-sec -1 :base-loop nil :base-sec 0 :card :synths :gain 1 :mute true :options ({{:borrowed false :roles ("other") :song 0 :stems ("aaa-o") :type "Synths"}}) :quantize false :transpose 0 :xfade 0}}) :clips (("0:aaa-d:0" 7)) :songs ({{:bpm 120 :hash "aaa" :key "C major" :native-bpm 120 :stems (("drums" "aaa-d") ("bass" "aaa-b") ("vocals" "aaa-v") ("other" "aaa-o")) :title "Song A"}} {{:bpm 120 :hash "bbb" :key "D major" :native-bpm 60 :stems (("drums" "bbb-d") ("bass" "bbb-b") ("vocals" "bbb-v") ("other" "bbb-o")) :title "Song B"}})}})))) ())"#
    );
    h.eval("(eseq.views/restore-state nil)");
    h.eval(&format!("(let ((s (instance-ref {id}))) (set! s.session nil))"));
    render(&mut h);
    h.eval(&format!("(eseq.views/restore-state '{legacy})"));
    render(&mut h);

    let legacy_summary = eval_str(
        &mut h,
        &format!(
            "(let ((s (instance-ref {id}))
                   (r (alez.spores.play/card-of s :rhythm))
                   (v (alez.spores.play/card-of s :vocals))
                   (y (alez.spores.play/card-of s :synths)))
               (str (len (get s.session :songs)) \" \"
                    (map |x| x.title (get s.session :songs)) \" \"
                    r.active \" \" r.alt \" \" r.alt-sec \" \" r.xfade \" \"
                    (len (alez.spores.play/occupied-slots r)) \" \" (alez.spores.play/card-song-original? r \"aaa\") \" \"
                    v.transpose \" \" y.mute \" \" y.quantize \" \"
                    (>= (len (get s.session :clips)) 1)))"
        ),
    );
    assert_eq!(
        legacy_summary,
        "2 (\"Song A\" \"Song B\") :alt 1 2 1 2 true -2 true false true",
        "legacy raw-dict recovery: {legacy_summary}"
    );
    assert_eq!(hit_of(&mut h, "vocals"), "(false 4 2 1 \"follow\" 0)", "an older session has no card in Hit mode");
}

#[test]
fn new_project_clears_old_spores_rig_and_adding_spores_again_builds_fresh_rig_and_opens_tab() {
    let mut h = distro();
    h.eval("(setopt eseq.seq-layout/views-rail true)");
    render(&mut h);

    let (first_id, _) = create_spores(&mut h);
    assert!(run_until(&mut h, 240, |h| stage(h, first_id) == 5.0), "first rig ready");
    assert_eq!(h.app.macro_engine.macros().len(), 39);

    // Hit New Project: instances, macros, and old Spores buffers all clear.
    h.command("new-project", Value::Nil);
    render(&mut h);
    render(&mut h);
    assert!(h.app.instances.list.is_empty(), "new project has no instances");
    assert!(
        h.app.macro_engine.macros().is_empty(),
        "new project must clear old spores macros, left {}",
        h.app.macro_engine.macros().len()
    );
    assert!(
        !h.editor.buffers.iter().any(|b| b.name.starts_with("*spores")),
        "old spores buffers removed on new project"
    );

    // Add Spores module again via packages-new-instance (the Add Module / Packages path).
    let tracks_before = h.app.tracks.len();
    h.command(
        "packages-new-instance",
        map_value([
            ("module", Value::String("alez.spores.kind".to_string())),
            ("kind", Value::String("alez/spores:spores".to_string())),
            ("kind-name", Value::String("spores".to_string())),
        ]),
    );
    render(&mut h);
    render(&mut h);

    assert_eq!(h.app.instances.list.len(), 1, "fresh spores instance created");
    let second_id = h.app.instances.list[0].id;
    let view_name = eval_str(&mut h, "(str eseq.views/current-view-name)");
    assert_ne!(view_name, "main", "adding spores after new-project opens its tab");

    assert!(
        run_until(&mut h, 240, |h| stage(h, second_id) == 5.0),
        "second rig builds cleanly to stage 5"
    );
    assert_eq!(h.app.tracks.len(), tracks_before + 8);
    let owned: Vec<_> = h
        .app
        .macro_engine
        .macros()
        .iter()
        .filter(|m| m.owner_instance_id == Some(second_id))
        .map(|m| (m.key.clone().unwrap_or_default(), m.mappings.len()))
        .collect();
    assert_eq!(owned.len(), 39, "exactly 39 fresh macros (12 rig + 27 push move channels): {owned:?}");
    let mappings = |n: &str| owned.iter().find(|(k, _)| k.ends_with(n)).map(|(_, c)| *c);
    assert_eq!(mappings("/fx-1"), Some(5));
    assert_eq!(mappings("/fx-2"), Some(5));
    assert_eq!(mappings("/fx-3"), Some(4));
    assert_eq!(mappings("/fx-4"), Some(2));
    for k in 0..8 {
        assert_eq!(mappings(&format!("/gain-{k}")), Some(1), "gain-{k} mapped once");
    }
}

#[test]
fn expanded_stem_warp_mode_switches_between_complex_and_beats_transients_per_stem_and_persists() {
    use sequencer::instruments::warp_grid::PRESERVE_TRANSIENTS;
    use sequencer::sequencer::WarpMode;

    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    stub_library(&mut h);

    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"aaa\" \"Song A\")"));
    render(&mut h);

    let rig_track_id = |h: &mut Harness, role: usize| -> sequencer::sequencer::TrackId {
        let ti = num(h.eval(&format!("(alez.spores.rig/rig-track-index (instance-ref {id}) {role})"))) as usize;
        h.app.audio_clip_track_id(ti).unwrap()
    };
    let rhythm_a_drums = rig_track_id(&mut h, 0);
    let rhythm_a_bass = rig_track_id(&mut h, 1);
    let vocals_a = rig_track_id(&mut h, 4);
    let synths_a = rig_track_id(&mut h, 6);

    // Every stem defaults to Complex warp.
    for tid in [rhythm_a_drums, rhythm_a_bass, vocals_a, synths_a] {
        let clips = h.app.audio_clip_store().clips(tid);
        assert!(!clips.is_empty(), "expected clips on track {tid:?}");
        assert!(
            clips.iter().all(|c| c.warp.enabled && c.warp.mode == WarpMode::Complex),
            "default warp mode should be Complex on {tid:?}"
        );
    }

    // Switch Rhythm to Beats Transient: both Rhythm rig tracks update immediately,
    // while Vocals and Synths remain Complex.
    h.eval(&format!("(alez.spores.play/set-warp-mode! (instance-ref {id}) :rhythm :beats)"));
    render(&mut h);
    for tid in [rhythm_a_drums, rhythm_a_bass] {
        let clips = h.app.audio_clip_store().clips(tid);
        assert!(
            clips.iter().all(|c| c.warp.enabled
                && c.warp.mode == WarpMode::Beats
                && c.warp.preserve == PRESERVE_TRANSIENTS),
            "rhythm clips on {tid:?} must switch to Beats Transient (preserve={PRESERVE_TRANSIENTS})"
        );
    }
    for tid in [vocals_a, synths_a] {
        let clips = h.app.audio_clip_store().clips(tid);
        assert!(
            clips.iter().all(|c| c.warp.enabled && c.warp.mode == WarpMode::Complex),
            "other stems ({tid:?}) must stay Complex"
        );
    }

    // Adding a second song and choosing it on Rhythm alt creates its clips directly
    // in Beats Transient while Vocals/Synths stay Complex.
    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"bbb\" \"Song B\")"));
    render(&mut h);
    h.eval(&format!("(alez.spores.play/choose-option! (instance-ref {id}) :rhythm 1)"));
    render(&mut h);
    let rhythm_b_drums = rig_track_id(&mut h, 2);
    let rhythm_b_bass = rig_track_id(&mut h, 3);
    for tid in [rhythm_b_drums, rhythm_b_bass] {
        let clips = h.app.audio_clip_store().clips(tid);
        assert!(!clips.is_empty(), "rhythm alt track {tid:?} should have clips");
        assert!(
            clips.iter().all(|c| c.warp.enabled
                && c.warp.mode == WarpMode::Beats
                && c.warp.preserve == PRESERVE_TRANSIENTS),
            "new rhythm clips on {tid:?} must inherit Beats Transient"
        );
    }

    // Switching Rhythm back to Complex, Vocals to Beats Transient, and Synths
    // to Complex Pro updates each stem's clips independently.
    h.eval(&format!("(alez.spores.play/set-warp-mode! (instance-ref {id}) :rhythm :complex)"));
    h.eval(&format!("(alez.spores.play/set-warp-mode! (instance-ref {id}) :vocals :beats)"));
    h.eval(&format!("(alez.spores.play/set-warp-mode! (instance-ref {id}) :synths :complex-pro)"));
    render(&mut h);
    for tid in [rhythm_a_drums, rhythm_a_bass, rhythm_b_drums, rhythm_b_bass] {
        let clips = h.app.audio_clip_store().clips(tid);
        assert!(
            clips.iter().all(|c| c.warp.enabled && c.warp.mode == WarpMode::Complex),
            "rhythm clips on {tid:?} must switch back to Complex"
        );
    }
    assert!(
        h.app
            .audio_clip_store()
            .clips(vocals_a)
            .iter()
            .all(|c| c.warp.enabled && c.warp.mode == WarpMode::Beats && c.warp.preserve == PRESERVE_TRANSIENTS),
        "vocals clips must switch to Beats Transient"
    );
    assert!(
        h.app
            .audio_clip_store()
            .clips(synths_a)
            .iter()
            .all(|c| c.warp.enabled && c.warp.mode == WarpMode::ComplexPro),
        "synths clips must switch to ComplexPro"
    );

    // Session save/restore preserves per-stem warp modes cleanly.
    let printed = eseqlisp::vm::format_lisp_value(&h.eval("(eseq.views/saved-state)"));
    h.eval("(eseq.views/restore-state nil)");
    h.eval(&format!("(let ((s (instance-ref {id}))) (set! s.session nil))"));
    render(&mut h);
    h.eval(&format!("(eseq.views/restore-state '{printed})"));
    render(&mut h);
    let modes = eval_str(
        &mut h,
        &format!(
            "(let ((s (instance-ref {id})))
               (str (alez.spores.play/card-warp-mode (alez.spores.play/card-of s :rhythm)) \" \"
                    (alez.spores.play/card-warp-mode (alez.spores.play/card-of s :vocals)) \" \"
                    (alez.spores.play/card-warp-mode (alez.spores.play/card-of s :synths))))"
        ),
    );
    assert_eq!(modes, ":complex :beats :complex-pro", "restored per-stem warp modes");
}

#[test]
fn holding_x_and_dragging_orb_in_pick_mode_avoids_per_pixel_and_full_buffer_rebuilds() {
    let mut h = distro();
    let (id, buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    let _calls = stub_library(&mut h);

    // Give both songs distinct non-empty cover art paths and waveform maps so
    // pick-quadrant-card and card-wave exercise their real code paths.
    let wf_a = h.eval("(dict :id \"aaa-v\" :registry-key \"aaa-v\" :path \"samples/aaa-v.wav\" :sample-rate 1000 :channels 2 :frames 40000 :duration 40)");
    let wf_b = h.eval("(dict :id \"bbb-v\" :registry-key \"bbb-v\" :path \"samples/bbb-v.wav\" :sample-rate 1000 :channels 2 :frames 40000 :duration 40)");
    let wf_other = h.eval("(dict :id \"other\" :registry-key \"other\" :path \"samples/other.wav\" :sample-rate 1000 :channels 2 :frames 40000 :duration 40)");
    h.editor.runtime_mut().register_native("seq-sample-waveform", move |args, _ctx| {
        let p = match args.first() {
            Some(Value::String(s)) => s.as_str(),
            _ => "",
        };
        if p.contains("aaa-v") {
            Ok(wf_a.clone())
        } else if p.contains("bbb-v") {
            Ok(wf_b.clone())
        } else {
            Ok(wf_other.clone())
        }
    });

    h.eval(&format!(
        "(let ((s (instance-ref {id})))
           (do (alez.spores.play/add-song! s \"aaa\" \"Song A\")
               (alez.spores.play/add-song! s \"bbb\" \"Song B\")))"
    ));

    // Mount both the Spores main buffer and its library sidebar side-by-side
    // (matching the live Spores tab layout).
    let sidebar = eval_str(&mut h, &format!("(str (eseq.views/instance-sidebar {id}))"));
    h.eval(&format!(
        "(set-layout (list :hsplit (list :buf \"{sidebar}\" :width 36 :hide-status true)
                                   (list :buf \"{buffer}\" :hide-status true)))"
    ));
    h.editor.set_layout_viewport(180, 48);
    let bid = h.editor.buffers.iter().find(|b| b.name == buffer).expect("spores buffer").id;
    h.editor.set_active_buffer(bid);
    render(&mut h);
    render(&mut h);

    // Hold "x" (Vocals pick mode) and press the orb in NW (option 0).
    let mut press_x = crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('x'),
        crossterm::event::KeyModifiers::NONE,
    );
    press_x.kind = crossterm::event::KeyEventKind::Press;
    crate::host_commands::held_keys::note_key(&press_x);

    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {id}) (dict :phase :down :x 0 :y 0))"
    ));
    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {id}) (dict :phase :drag :x -0.25 :y -0.25))"
    ));
    run_until(&mut h, 3, |_| false);

    // Verify we are in :pick mode for :vocals and that every card's waveform
    // actually rendered with a real waveform widget and finite nonzero rect.
    assert_eq!(
        eval_str(&mut h, &format!("(let ((s (instance-ref {id}))) (str s.mode \" \" s.mode-card))")),
        ":pick :vocals"
    );
    let layout_before = h.editor.widget_layout().expect("spores layout with waveforms");
    for dbg in ["spores-wave-Rhythm", "spores-wave-Vocals", "spores-wave-Synths"] {
        let wf = find_debug(&layout_before, dbg).unwrap_or_else(|| panic!("{dbg} must render"));
        assert_eq!(wf.widget_type, "waveform", "{dbg} must be a waveform widget");
        assert_laid_out(wf, dbg);
    }
    let vocals_wf_a = find_debug(&layout_before, "spores-wave-Vocals").unwrap();
    assert!(
        format!("{:?}", vocals_wf_a.props.get("buffer")).contains("aaa-v"),
        "Vocals waveform should initially show Song A (aaa-v), got {:?}",
        vocals_wf_a.props.get("buffer")
    );

    // 1) Drag 10 pixels INSIDE the same quadrant (NW = option 0):
    //    must trigger ZERO full-buffer reruns and ZERO subtree reruns.
    let before_same = h.editor.runtime().ui_work_counters();
    let t0 = std::time::Instant::now();
    for step in 0..10 {
        let px = -0.25 - (step as f64) * 0.015;
        let py = -0.25 - (step as f64) * 0.010;
        h.eval(&format!(
            "(alez.spore.kind/spore-pointer (instance-ref {id}) (dict :phase :drag :x {px} :y {py}))"
        ));
        let now = t0 + std::time::Duration::from_secs_f64((step + 1) as f64 / 60.0);
        h.editor.runtime_mut().run_instance_ticks(now);
        render(&mut h);
    }
    let same = h.editor.runtime().ui_work_counters().since(&before_same);

    // 2) Cross quadrant boundary NW (option 0) -> NE (option 1) -> NW (option 0):
    //    must trigger ZERO full-buffer reruns (only Vocals card + pick cards update,
    //    never spores-view root, orb-stage, spores-sidebar, Rhythm, or Synths).
    let before_cross = h.editor.runtime().ui_work_counters();
    for (i, (px, py)) in [(0.30, -0.30), (-0.30, -0.30), (0.30, -0.30)].into_iter().enumerate() {
        h.eval(&format!(
            "(alez.spore.kind/spore-pointer (instance-ref {id}) (dict :phase :drag :x {px} :y {py}))"
        ));
        let now = t0 + std::time::Duration::from_secs_f64((12 + i) as f64 / 60.0);
        h.editor.runtime_mut().run_instance_ticks(now);
        render(&mut h);
    }
    let cross = h.editor.runtime().ui_work_counters().since(&before_cross);

    // Release "x" so thread-local held keys stay clean for other tests.
    crate::host_commands::held_keys::clear();

    let layout_after = h.editor.widget_layout().expect("spores layout after quadrant swap");
    let vocals_wf_b = find_debug(&layout_after, "spores-wave-Vocals").expect("spores-wave-Vocals after swap");
    assert_eq!(vocals_wf_b.widget_type, "waveform");
    assert_laid_out(vocals_wf_b, "spores-wave-Vocals after swap");
    assert!(
        format!("{:?}", vocals_wf_b.props.get("buffer")).contains("bbb-v"),
        "Vocals waveform should switch to Song B (bbb-v) after crossing to NE, got {:?}",
        vocals_wf_b.props.get("buffer")
    );

    eprintln!(
        "PICK DRAG METRICS: same_quadrant(full={}, subtree={}, relayout_full={}, relayout_sub={}) | cross_quadrant(full={}, subtree={}, relayout_full={}, relayout_sub={})",
        same.full_buffer_reruns, same.subtree_reruns, same.relayout_full, same.relayout_subtree,
        cross.full_buffer_reruns, cross.subtree_reruns, cross.relayout_full, cross.relayout_subtree
    );

    assert_eq!(
        same.full_buffer_reruns, 0,
        "dragging inside a pick quadrant must not rerun any full buffer (got {same:?})"
    );
    assert_eq!(
        same.subtree_reruns, 0,
        "dragging inside a pick quadrant must not rerun any subtrees (got {same:?})"
    );
    assert_eq!(
        cross.full_buffer_reruns, 0,
        "crossing pick quadrants must not rerun spores-view or spores-sidebar from root (got {cross:?})"
    );
    // 3 crossings: at most 1 Vocals card + 1 Vocals waveform + 4 pick cards + 1 hint = <= 7 per crossing (21 total),
    // never touching Rhythm, Synths, header, or sidebar.
    assert!(
        cross.subtree_reruns <= 21,
        "crossing 3 pick quadrants should rerun only affected subtrees, got {}",
        cross.subtree_reruns
    );
}

fn stub_five_songs(h: &mut Harness) {
    // 5 songs with distinct keys so auto key-match transposes are non-zero:
    //   aaa: C major (base)
    //   bbb: E major (transpose-diff C -> E = -4 st)
    //   ccc: G major (transpose-diff C -> G = +5 st)
    //   ddd: A major (transpose-diff C -> A = +3 st)
    //   eee: F major (transpose-diff C -> F = -5 st)
    h.eval(
        r#"(do
             (def __spores-5-docs (dict
               "aaa" (dict :bpm 120 :key (dict :value "C major") :sample-rate 1000
                           :downbeats (list 0 2 4)
                           :segments (list (dict :start 0 :end 4 :label "verse"))
                           :loudness (dict :drums (list -8) :bass (list -9) :vocals (list -8) :other (list -9)))
               "bbb" (dict :bpm 120 :key (dict :value "E major") :sample-rate 1000
                           :downbeats (list 0 2 4)
                           :segments (list (dict :start 0 :end 4 :label "chorus"))
                           :loudness (dict :drums (list -8) :bass (list -9) :vocals (list -8) :other (list -9)))
               "ccc" (dict :bpm 120 :key (dict :value "G major") :sample-rate 1000
                           :downbeats (list 0 2 4)
                           :segments (list (dict :start 0 :end 4 :label "bridge"))
                           :loudness (dict :drums (list -8) :bass (list -9) :vocals (list -8) :other (list -9)))
               "ddd" (dict :bpm 120 :key (dict :value "A major") :sample-rate 1000
                           :downbeats (list 0 2 4)
                           :segments (list (dict :start 0 :end 4 :label "verse"))
                           :loudness (dict :drums (list -8) :bass (list -9) :vocals (list -8) :other (list -9)))
               "eee" (dict :bpm 120 :key (dict :value "F major") :sample-rate 1000
                           :downbeats (list 0 2 4)
                           :segments (list (dict :start 0 :end 4 :label "outro"))
                           :loudness (dict :drums (list -8) :bass (list -9) :vocals (list -8) :other (list -9)))))
             (def song-analysis (h) (get __spores-5-docs h))
             (def song-stems (h)
               (if (get __spores-5-docs h)
                 (list (list "drums" (str h "-d"))
                       (list "bass" (str h "-b"))
                       (list "vocals" (str h "-v"))
                       (list "other" (str h "-o")))
                 (list))))"#,
    );
}

#[test]
fn transpose_picker_uses_auto_key_match_as_drag_snap_origin() {
    let mut h = distro();
    stub_five_songs(&mut h);
    let (id, buffer) = create_spores(&mut h);
    assert!(run_until(&mut h, 240, |h| stage(h, id) == 5.0));

    // Song A (C major, base) + Song B (E major -> auto transpose -4 st).
    h.eval(&format!(
        "(let ((s (instance-ref {id})))
           (do (alez.spores.play/add-song! s \"aaa\" \"Song A\")
               (alez.spores.play/add-song! s \"bbb\" \"Song B\")
               (alez.spores.play/choose-option! s :vocals 1)))"
    ));

    h.eval(&format!("(set-layout (list :buf \"{buffer}\" :hide-status true))"));
    h.editor.set_layout_viewport(180, 56);
    let bid = h.editor.buffers.iter().find(|b| b.name == buffer).expect("spores buffer").id;
    h.editor.set_active_buffer(bid);
    render(&mut h);
    render(&mut h);

    let layout = h.editor.widget_layout().expect("layout");
    let tr_vocals = find_debug(&layout, "spores-transpose-Vocals").expect("Vocals transpose picker");
    assert_laid_out(tr_vocals, "Vocals transpose picker");
    assert_eq!(tr_vocals.props.get("value"), Some(&Value::Number(-4.0)));
    assert_eq!(tr_vocals.props.get("drag-snap"), Some(&Value::Number(12.0)));
    assert_eq!(
        tr_vocals.props.get("drag-snap-origin"),
        Some(&Value::Number(-4.0)),
        "Vocals transpose picker must snap octaves relative to its -4 st key-match offset"
    );

    // Base song on Rhythm has auto=0 -> origin=0.
    let tr_rhythm = find_debug(&layout, "spores-transpose-Rhythm").expect("Rhythm transpose picker");
    assert_eq!(tr_rhythm.props.get("value"), Some(&Value::Number(0.0)));
    assert_eq!(tr_rhythm.props.get("drag-snap-origin"), Some(&Value::Number(0.0)));
}

#[test]
fn granular_drops_target_orb_card_or_individual_slot_independently() {
    let mut h = distro();
    stub_five_songs(&mut h);
    let (id, _buffer) = create_spores(&mut h);
    assert!(run_until(&mut h, 240, |h| stage(h, id) == 5.0));

    let slots = |h: &mut Harness, card: &str| {
        eval_str(
            h,
            &format!(
                "(let ((c (alez.spores.play/card-of (instance-ref {id}) {card})))
                   (str (map |o| (if o (get o :song-hash) nil) c.options)))"
            ),
        )
    };

    // 1. Drop Song A onto the Spore orb -> adds to ALL 3 cards in slot 0.
    h.eval(&format!(
        "(alez.spores.kind/drop-song-on-orb! (instance-ref {id}) (dict :payload (dict :hash \"aaa\" :title \"Song A\")))"
    ));
    render(&mut h);
    assert_eq!(slots(&mut h, ":rhythm"), "(\"aaa\" nil nil nil)");
    assert_eq!(slots(&mut h, ":vocals"), "(\"aaa\" nil nil nil)");
    assert_eq!(slots(&mut h, ":synths"), "(\"aaa\" nil nil nil)");

    // 2. Drop Song B directly onto Vocals slot 2 -> ONLY Vocals slot 2 changes
    //    (Rhythm and Synths stay untouched, Vocals keeps playing slot 0).
    h.eval(&format!(
        "(alez.spores.kind/drop-on-card! (instance-ref {id}) :vocals 2 (dict :drag-type \"sample\" :payload (dict :hash \"bbb\" :title \"Song B\")))"
    ));
    render(&mut h);
    assert_eq!(slots(&mut h, ":rhythm"), "(\"aaa\" nil nil nil)");
    assert_eq!(slots(&mut h, ":vocals"), "(\"aaa\" nil \"bbb\" nil)");
    assert_eq!(slots(&mut h, ":synths"), "(\"aaa\" nil nil nil)");
    assert_eq!(
        eval_str(&mut h, &format!("(let ((c (alez.spores.play/card-of (instance-ref {id}) :vocals))) (str c.active \" \" (alez.spores.play/card-base-slot c)))")),
        ":base 0",
        "dropping onto an empty slot should not interrupt what is playing"
    );

    // 3. Drop Song C onto Vocals card body -> fills next empty slot (slot 1) ONLY on Vocals.
    h.eval(&format!(
        "(alez.spores.kind/drop-on-card! (instance-ref {id}) :vocals nil (dict :drag-type \"sample\" :payload (dict :hash \"ccc\" :title \"Song C\")))"
    ));
    render(&mut h);
    assert_eq!(slots(&mut h, ":vocals"), "(\"aaa\" \"ccc\" \"bbb\" nil)");
    assert_eq!(slots(&mut h, ":rhythm"), "(\"aaa\" nil nil nil)");
    assert_eq!(slots(&mut h, ":synths"), "(\"aaa\" nil nil nil)");

    // 4. Drop Song D onto Vocals card body -> fills slot 3 (now full).
    h.eval(&format!(
        "(alez.spores.kind/drop-on-card! (instance-ref {id}) :vocals nil (dict :drag-type \"sample\" :payload (dict :hash \"ddd\" :title \"Song D\")))"
    ));
    render(&mut h);
    assert_eq!(slots(&mut h, ":vocals"), "(\"aaa\" \"ccc\" \"bbb\" \"ddd\")");

    // 5. Drop Song E onto the full Vocals card body -> replaces the LAST slot (slot 3) ONLY on Vocals!
    //    (Even though that is a 5th song across the session.)
    h.eval(&format!(
        "(alez.spores.kind/drop-on-card! (instance-ref {id}) :vocals nil (dict :drag-type \"sample\" :payload (dict :hash \"eee\" :title \"Song E\")))"
    ));
    render(&mut h);
    assert_eq!(slots(&mut h, ":vocals"), "(\"aaa\" \"ccc\" \"bbb\" \"eee\")");
    assert_eq!(slots(&mut h, ":rhythm"), "(\"aaa\" nil nil nil)");
    assert_eq!(slots(&mut h, ":synths"), "(\"aaa\" nil nil nil)");
}

#[test]
fn cross_card_clip_drag_shows_stem_badge_and_intra_card_reorder_keeps_playback_intact() {
    let mut h = distro();
    stub_five_songs(&mut h);
    let (id, buffer) = create_spores(&mut h);
    assert!(run_until(&mut h, 240, |h| stage(h, id) == 5.0));

    h.eval(&format!(
        "(let ((s (instance-ref {id})))
           (do (alez.spores.play/add-song! s \"aaa\" \"Song A\")
               (alez.spores.play/add-song! s \"bbb\" \"Song B\")
               (alez.spores.play/choose-option! s :rhythm 1)))"
    ));
    render(&mut h);

    // Intra-card drag reorder: swap Rhythm slot 1 (currently playing Song B on :alt)
    // into slot 3 (empty). Active clip & playing state must follow Song B with zero stop/relaunch.
    let track_requested = |h: &mut Harness, role: usize| -> String {
        eval_str(
            h,
            &format!(
                "(let ((ti (alez.spores.rig/rig-track-index (instance-ref {id}) {role})))
                   (str (get (audio-clip-status ti) :requested)))"
            ),
        )
    };
    let requested_before = track_requested(&mut h, 2);
    h.eval(&format!(
        "(alez.spores.kind/drop-on-card! (instance-ref {id}) :rhythm 3
           (dict :drag-type \"spores-slot\" :payload (dict :card :rhythm :slot 1)))"
    ));
    render(&mut h);
    let requested_after = track_requested(&mut h, 2);
    assert_eq!(requested_before, requested_after, "reordering slots within a card must not relaunch playing clips");
    let rhythm_state = eval_str(
        &mut h,
        &format!(
            "(let ((c (alez.spores.play/card-of (instance-ref {id}) :rhythm)))
               (str (map |o| (if o (get o :song-hash) nil) c.options) \" \" c.active \" \" c.alt \" \"
                    (alez.spores.play/slot-active? c 3)))"
        ),
    );
    assert_eq!(rhythm_state, "(\"aaa\" nil nil \"bbb\") :alt 3 true");

    // Cross-card drag: drag Vocals slot 1 (Song B's vocals) into Synths slot 2.
    h.eval(&format!(
        "(alez.spores.kind/drop-on-card! (instance-ref {id}) :synths 2
           (dict :drag-type \"spores-slot\" :payload (dict :card :vocals :slot 1)))"
    ));
    render(&mut h);

    // Synths slot 2 now holds Song B's vocals stem ("bbb-v") with type "Vocals",
    // while Vocals slot 1 was cleared without disturbing Vocals slot 0 (still playing).
    let cross_state = eval_str(
        &mut h,
        &format!(
            "(let ((s (instance-ref {id}))
                   (v (alez.spores.play/card-of s :vocals))
                   (y (alez.spores.play/card-of s :synths))
                   (o (alez.spores.play/card-slot y 2)))
               (str (map |x| (if x (get x :song-hash) nil) v.options) \" \"
                    (get o :song-hash) \" \" o.type \" \" o.stems))"
        ),
    );
    assert_eq!(cross_state, "(\"aaa\" nil nil nil) bbb Vocals (\"bbb-v\")");

    // Layout check: Synths slot 2 renders a stem-type badge with finite nonzero rect,
    // while Synths slot 0 (native Synths stem) renders no badge.
    h.eval(&format!("(set-layout (list :buf \"{buffer}\" :hide-status true))"));
    h.editor.set_layout_viewport(180, 56);
    let bid = h.editor.buffers.iter().find(|b| b.name == buffer).expect("spores buffer").id;
    h.editor.set_active_buffer(bid);
    render(&mut h);
    render(&mut h);
    let layout = h.editor.widget_layout().expect("layout");
    let badge = find_debug(&layout, "spores-badge-Synths-2").expect("cross-card Vocals badge in Synths");
    assert_laid_out(badge, "spores-badge-Synths-2");
    assert!(
        find_debug(&layout, "spores-badge-Synths-0").is_none(),
        "native Synths stem in Synths card must not show a stem-type badge"
    );

    // Save/restore round-trip preserves sparse slots, base-slot, and cross-card stems.
    let saved = h.eval("(eseq.views/saved-state)");
    let printed = eseqlisp::vm::format_lisp_value(&saved);
    h.eval("(eseq.views/restore-state nil)");
    h.eval(&format!("(let ((s (instance-ref {id}))) (set! s.session nil))"));
    render(&mut h);
    h.eval(&format!("(eseq.views/restore-state '{printed})"));
    render(&mut h);
    let restored = eval_str(
        &mut h,
        &format!(
            "(let ((s (instance-ref {id}))
                   (r (alez.spores.play/card-of s :rhythm))
                   (y (alez.spores.play/card-of s :synths))
                   (o (alez.spores.play/card-slot y 2)))
               (str (map |x| (if x (get x :song-hash) nil) r.options) \" \" r.alt \" \"
                    (get o :song-hash) \" \" o.type \" \" o.stems))"
        ),
    );
    assert_eq!(restored, "(\"aaa\" nil nil \"bbb\") 3 bbb Vocals (\"bbb-v\")");
}

#[test]
fn removing_non_playing_song_or_slot_preserves_currently_playing_stems() {
    let mut h = distro();
    stub_five_songs(&mut h);
    let (id, _buffer) = create_spores(&mut h);
    assert!(run_until(&mut h, 240, |h| stage(h, id) == 5.0));

    // Add 3 songs; play Song B on Rhythm (slot 1), Song A on Vocals (slot 0), Song C on Synths (slot 2).
    h.eval(&format!(
        "(let ((s (instance-ref {id})))
           (do (alez.spores.play/add-song! s \"aaa\" \"Song A\")
               (alez.spores.play/add-song! s \"bbb\" \"Song B\")
               (alez.spores.play/add-song! s \"ccc\" \"Song C\")
               (alez.spores.play/choose-option! s :rhythm 1)
               (alez.spores.play/choose-option! s :synths 2)))"
    ));
    render(&mut h);

    let playing_summary = |h: &mut Harness| {
        eval_str(
            h,
            &format!(
                "(let ((s (instance-ref {id})))
                   (str (map |card|
                          (let ((c (alez.spores.play/card-of s card))
                                (song (alez.spores.play/slot-song s c c.active)))
                            (if song song.hash nil))
                          (list :rhythm :vocals :synths))))"
            ),
        )
    };
    assert_eq!(playing_summary(&mut h), "(\"bbb\" \"aaa\" \"ccc\")");

    let track_requested = |h: &mut Harness, role: usize| -> String {
        eval_str(
            h,
            &format!(
                "(let ((ti (alez.spores.rig/rig-track-index (instance-ref {id}) {role})))
                   (str (get (audio-clip-status ti) :requested)))"
            ),
        )
    };

    // 1. Right-click delete a NON-playing slot (Vocals slot 2 = Song C):
    //    must not change what plays on any card or relaunch Vocals A.
    let vocals_req_before = track_requested(&mut h, 4);
    h.eval(&format!("(alez.spores.play/remove-card-slot! (instance-ref {id}) :vocals 2)"));
    render(&mut h);
    assert_eq!(playing_summary(&mut h), "(\"bbb\" \"aaa\" \"ccc\")");
    assert_eq!(
        track_requested(&mut h, 4),
        vocals_req_before,
        "deleting a non-playing slot must not interrupt Vocals playback"
    );

    // 2. Remove Song C (index 2) from the session:
    //    - Rhythm (playing Song B) and Vocals (playing Song A) MUST keep playing untouched!
    //    - Synths (WAS literally playing Song C) falls back to Song A.
    let rhythm_req_before = track_requested(&mut h, 2);
    h.eval(&format!("(alez.spores.play/remove-song! (instance-ref {id}) 2)"));
    render(&mut h);
    assert_eq!(playing_summary(&mut h), "(\"bbb\" \"aaa\" \"aaa\")");
    assert_eq!(
        track_requested(&mut h, 2),
        rhythm_req_before,
        "removing Song C must not interrupt Rhythm playing Song B"
    );
    assert_eq!(
        track_requested(&mut h, 4),
        vocals_req_before,
        "removing Song C must not interrupt Vocals playing Song A"
    );

    // 3. Remove Song A (index 0, the base song!):
    //    - Rhythm (playing Song B on :alt) MUST STILL keep playing Song B untouched!
    //    - Vocals & Synths (which WERE playing Song A) fall back to Song B.
    h.eval(&format!("(alez.spores.play/remove-song! (instance-ref {id}) 0)"));
    render(&mut h);
    assert_eq!(playing_summary(&mut h), "(\"bbb\" \"bbb\" \"bbb\")");
    assert_eq!(
        track_requested(&mut h, 2),
        rhythm_req_before,
        "removing the base song must not interrupt Rhythm which was playing Song B"
    );
}

/// The library browsed by album: a cover per record (and one for the songs
/// from none), and a cover opens that record's songs under a header whose
/// arrow returns to the grid.
#[test]
fn the_sidebar_browses_the_library_by_album_covers() {
    let mut h = distro();
    let (id, _) = create_spores(&mut h);
    let songs = h.eval(
        "(list (dict :hash \"s1\" :path \"samples/s1.wav\" :title \"Triste Bahia\" :bpm 100 :album-uid \"u1\" :album \"Caetano Veloso — Transa\")
               (dict :hash \"s2\" :path \"samples/s2.wav\" :title \"Nine Out Of Ten\" :bpm 96 :album-uid \"u1\" :album \"Caetano Veloso — Transa\")
               (dict :hash \"s3\" :path \"samples/s3.wav\" :title \"Loose Song\" :bpm 90))",
    );
    let albums = h.eval(
        "(list (dict :uid \"u1\" :kind \"record\" :line \"Caetano Veloso — Transa\" :title \"Transa\" :meta \"1972\" :count 2)
               (dict :uid \"\" :kind \"none\" :line \"No album\" :meta \"\" :count 1))",
    );
    let runtime = h.editor.runtime_mut();
    runtime.register_native("songs-query", move |_args, _ctx| Ok(songs.clone()));
    runtime.register_native("song-albums", move |_args, _ctx| Ok(albums.clone()));

    let sidebar = eval_str(&mut h, &format!("(str (eseq.views/instance-sidebar {id}))"));
    h.eval(&format!("(set-layout (list :buf \"{sidebar}\" :hide-status true))"));
    h.editor.set_layout_viewport(42, 60);
    let sbid = h.editor.buffers.iter().find(|b| b.name == sidebar).expect("spores sidebar buffer").id;
    h.editor.set_active_buffer(sbid);

    fn count_debug(node: &eseqlisp::layout::LayoutNode, name: &str) -> usize {
        let here = matches!(node.props.get("debug-name"), Some(Value::String(value)) if value == name) as usize;
        here + node.children.iter().map(|child| count_debug(child, name)).sum::<usize>()
    }
    // The song titles the library tree lists.
    fn tree_songs(layout: &eseqlisp::layout::LayoutNode) -> Vec<String> {
        let tree = find_debug(layout, "spores-lib-tree").expect("library tree");
        let Some(Value::List(items)) = tree.props.get("items") else { return Vec::new() };
        items
            .iter()
            .filter_map(|item| {
                let item = item.borrow();
                let Value::Map(map) = &*item else { return None };
                let kind = map.get("kind").map(|kind| kind.borrow().clone());
                if kind != Some(Value::String("song".into())) {
                    return None;
                }
                match map.get("title").map(|title| title.borrow().clone()) {
                    Some(Value::String(title)) => Some(title),
                    _ => None,
                }
            })
            .collect()
    }
    let mut show = |h: &mut Harness, code: &str| {
        h.eval(&format!("(let ((s (instance-ref {id}))) {code})"));
        render(h);
        render(h);
        h.editor.widget_layout().expect("sidebar layout")
    };

    let layout = show(&mut h, "(do (set! s.lib nil) (set! s.albums nil))");
    assert_eq!(count_debug(&layout, "spores-album-tile"), 0, "the list view by default");
    assert_eq!(tree_songs(&layout).len(), 3);

    let layout = show(&mut h, "(set! s.lib-view \"albums\")");
    assert_eq!(count_debug(&layout, "spores-album-tile"), 2, "a cover per record and one for no record");
    let tile = find_debug(&layout, "spores-album-tile").expect("a tile");
    assert_laid_out(tile, "album tile");
    assert!(tree_songs(&layout).is_empty(), "the covers stand in for the song list");

    let layout = show(&mut h, "(set! s.album \"u1\")");
    assert_laid_out(find_debug(&layout, "spores-album-header").expect("opened album header"), "album header");
    assert_eq!(count_debug(&layout, "spores-album-tile"), 0);
    assert_eq!(tree_songs(&layout), vec!["Triste Bahia".to_string(), "Nine Out Of Ten".to_string()]);

    let layout = show(&mut h, "(set! s.album \"\")");
    assert_eq!(tree_songs(&layout), vec!["Loose Song".to_string()], "the songs from no record");

    let layout = show(&mut h, "(set! s.album nil)");
    assert_eq!(count_debug(&layout, "spores-album-tile"), 2, "back to the covers");
    assert!(find_debug(&layout, "spores-album-header").is_none());

    let layout = show(&mut h, "(do (set! s.album \"u1\") (set! s.lib-view \"list\") (set! s.album nil))");
    assert_eq!(tree_songs(&layout).len(), 3, "the list view lists every song again");
}

/// Hit mode (docs/audio-slice-events-spec.md §6): a card in Hit mode stops
/// looping its section and its instance's generator fires short slices of
/// that section's clips on the card's tracks instead. Turning it off
/// relaunches the loop.
#[test]
fn a_card_in_hit_mode_stops_its_loop_and_the_generator_fires_slices_of_its_section() {
    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    let calls = stub_library(&mut h);
    h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"aaa\" \"Song A\")"));
    render(&mut h);
    run_until(&mut h, 3, |_| false);
    let toggle = |h: &mut Harness| {
        h.eval(&format!("(alez.spores.play/toggle-hit! (instance-ref {id}) :vocals)"));
        render(h);
        run_until(h, 3, |_| false);
    };
    let hits = |h: &mut Harness| eval_str(h, &format!("(let ((s (instance-ref {id}))) (str s.hits))"));
    assert_eq!(hits(&mut h), "()", "no card hits until asked");

    // The vocals card's track and its first section's clip (10 s of a
    // 1 kHz-rate stub: frames 0..10 000, five bars).
    let ti: usize = eval_str(&mut h, &format!("(let ((t (alez.spores.rig/rig-track (instance-ref {id}) 4))) (str t.index))"))
        .parse()
        .unwrap();
    let stable = h.app.audio_clip_track_id(ti).unwrap();
    let clip = h.app.audio_clip_store().clips(stable)[0].id.0;

    calls.borrow_mut().clear();
    toggle(&mut h);
    let entry = eval_str(
        &mut h,
        &format!(
            "(let ((s (instance-ref {id})) (e (first s.hits)))
               (str (list e.on e.rate e.len e.swing (len e.steps) (len e.banks) (len (get (first e.banks) :pads)))))"
        ),
    );
    assert_eq!(entry, "(true 2 8 57 8 1 8)");
    assert!(calls.borrow().is_empty(), "a card in Hit mode launches no loop: {:?}", calls.borrow());

    // Straight 1/8 pattern: 4 bricks: A (pad 0), D tied across slot 2 (pad 3, dur 1.0),
    // rest on slot 3, F reversed (pad 5, rate -1) — and verify offsets, durations, rest & reverse.
    h.eval(&format!(
        "(let ((s (instance-ref {id})))
           (do (alez.spores.play/set-hit-swing! s :vocals 50)
               (alez.spores.play/set-hit! s :vocals :len 4)
               (alez.spores.play/stamp-hit-pad! s :vocals 0 0)
               (alez.spores.play/stamp-hit-pad! s :vocals 1 3)
               (alez.spores.play/toggle-hit-step-type! s :vocals 2 \"tie\")
               (alez.spores.play/stamp-hit-pad! s :vocals 3 5)
               (alez.spores.play/toggle-hit-step-flag! s :vocals 3 :rev)))"
    ));
    let run = sequencer::agent::simulate::simulate_instance(&h.app.state, "alez/spores:spores", id, None, 1).unwrap();
    assert_eq!(run.failure, None);
    assert!(run.hits.is_empty(), "slices, not notes: {:?}", run.hits);
    // 1 bar = 4 beats = 8 eighths = 2 cycles of the 4-brick strand (3 hits per cycle = 6 slices).
    // 10 000 frames / 8 chops = 1 250 frames per chop.
    let fired: Vec<(f64, usize, u64, f64, Option<f32>, f32)> =
        run.slices.iter().map(|s| (s.beat, s.track, s.clip, s.offset, s.duration, s.rate)).collect();
    assert_eq!(
        fired,
        vec![
            (0.0, ti, clip, 0.0, Some(0.5), 1.0),
            (0.5, ti, clip, 3_750.0, Some(1.0), 1.0),
            (1.5, ti, clip, 6_250.0, Some(0.5), -1.0),
            (2.0, ti, clip, 0.0, Some(0.5), 1.0),
            (2.5, ti, clip, 3_750.0, Some(1.0), 1.0),
            (3.5, ti, clip, 6_250.0, Some(0.5), -1.0),
        ]
    );

    // An edit made while stopped (the tick asleep) reaches the generator
    // before Play: the session wakes the tick, which re-projects.
    h.eval(&format!("(alez.spores.play/set-transpose! (instance-ref {id}) :vocals 3)"));
    run_until(&mut h, 3, |_| false);
    assert_eq!(eval_str(&mut h, &format!("(let ((s (instance-ref {id}))) (str (get (first s.hits) :pitch)))")), "3");
    h.eval(&format!("(alez.spores.play/set-transpose! (instance-ref {id}) :vocals 0)"));
    run_until(&mut h, 3, |_| false);
    assert_eq!(eval_str(&mut h, &format!("(let ((s (instance-ref {id}))) (str (get (first s.hits) :pitch)))")), "0");

    // Live Spore orb scrub overrides the fired chop on every quantized beat
    // without touching the recorded brick sequence; releasing resumes it.
    h.eval(&format!("(alez.spores.play/set-hit-scrub! (instance-ref {id}) :vocals 6)"));
    let run = sequencer::agent::simulate::simulate_instance(&h.app.state, "alez/spores:spores", id, None, 1).unwrap();
    assert_eq!(run.slices.len(), 8);
    assert!(run.slices.iter().all(|s| s.offset == 7_500.0 && s.rate == 1.0), "orb scrub held on chop G: {:?}", run.slices);
    h.eval(&format!("(alez.spores.play/set-hit-scrub! (instance-ref {id}) :vocals nil)"));
    let run = sequencer::agent::simulate::simulate_instance(&h.app.state, "alez/spores:spores", id, None, 1).unwrap();
    assert_eq!(run.slices.len(), 6, "releasing orb resumes recorded brick sequence");

    // Persistence: encode/decode round-trips Hit settings and brick sequence.
    let roundtrip = eval_str(
        &mut h,
        &format!(
            "(let ((s (instance-ref {id}))
                   (enc (alez.spores.play/encode-session s.session))
                   (dec (nth (alez.spores.play/decode-saved-row (list {id} enc)) 1))
                   (vc (first (filter |c| (= c.card :vocals) dec.cards)))
                   (h (alez.spores.play/hit-of vc)))
               (str (list h.on h.rate h.len h.swing (get (nth h.steps 1) :pad) (get (nth h.steps 2) :type) (get (nth h.steps 3) :rev))))"
        ),
    );
    assert_eq!(roundtrip, "(true 2 4 50 3 \"tie\" true)");

    // Off again: nothing to fire, and the loop relaunches.
    calls.borrow_mut().clear();
    toggle(&mut h);
    assert_eq!(hits(&mut h), "()");
    assert!(calls.borrow().iter().any(|c| launched_source(&h, c) == "aaa-v"), "the loop is back: {:?}", calls.borrow());
}

/// Dragging song after song onto the orb swaps stems out of full cards.
/// The clips of a swapped-out stem are deleted with it, so the rig holds
/// the clips (and the host their decoded audio) of what the cards hold and
/// no more. Before, every stem ever dragged in kept its clips, and each
/// clip kept its source decoded.
#[test]
fn swapping_songs_through_full_cards_keeps_the_rigs_clips_flat() {
    let mut h = distro();
    let (id, _buffer) = create_spores(&mut h);
    run_until(&mut h, 240, |h| stage(h, id) == 5.0);
    // Any hash is a one-section song with four stems named after it.
    h.eval(
        r#"(do
             (def song-analysis (h)
               (dict :bpm 120 :key (dict :value "C major") :sample-rate 1000
                     :downbeats (list 0 2 4)
                     :segments (list (dict :start 0 :end 4 :label "verse"))
                     :loudness (dict :drums (list -8) :bass (list -9) :vocals (list -8) :other (list -9))))
             (def song-stems (h)
               (list (list "drums" (str h "-d")) (list "bass" (str h "-b"))
                     (list "vocals" (str h "-v")) (list "other" (str h "-o")))))"#,
    );
    let state = h.shared.state.clone();
    let runtime = h.editor.runtime_mut();
    runtime.register_native("seq-sample-waveform", |_args, _ctx| Ok(Value::Bool(false)));
    runtime.register_native("audio-clip-launch", move |args, _ctx| {
        let board = &state.audio_player_slots().board;
        let token = board.next_token();
        if let Some(Value::Number(track)) = args.first() {
            board.note_requested(*track as usize, token);
        }
        Ok(Value::Number(token as f64))
    });

    // The rig's clips, their distinct sources, and the ids Spores remembers.
    let census = |h: &mut Harness| -> (usize, Vec<String>, usize) {
        let tracks = eval_str(
            h,
            &format!("(str (map |t| t.index (alez.spores.rig/rig-tracks (instance-ref {id}))))"),
        );
        let mut sources = Vec::new();
        let mut clips = 0;
        for track in tracks.trim_matches(|c| c == '(' || c == ')').split_whitespace() {
            let track: usize = track.parse().unwrap();
            let stable = h.app.audio_clip_track_id(track).unwrap();
            for clip in h.app.audio_clip_store().clips(stable) {
                clips += 1;
                sources.push(clip.source.clone());
            }
        }
        sources.sort();
        sources.dedup();
        let remembered =
            eval_str(h, &format!("(let ((s (instance-ref {id}))) (str (len (get s.session :clips))))")).parse().unwrap();
        (clips, sources, remembered)
    };

    let mut counts = Vec::new();
    for song in 0..12 {
        h.eval(&format!("(alez.spores.play/add-song! (instance-ref {id}) \"s{song}\" \"Song {song}\")"));
        render(&mut h);
        // Play the newcomer on every card: a stem gets its clips when it
        // is first cued.
        let slot = song.min(3);
        for card in [":rhythm", ":vocals", ":synths"] {
            h.eval(&format!("(alez.spores.play/choose-option! (instance-ref {id}) {card} {slot})"));
        }
        render(&mut h);
        h.app.sync_audio_clips();
        let (clips, sources, remembered) = census(&mut h);
        // Whatever has clips is a stem some card slot still holds.
        let held = eval_str(&mut h, &format!("(str (alez.spores.play/live-clip-sources (instance-ref {id})))"));
        for source in &sources {
            assert!(held.contains(&format!("\"{source}\"")), "song {song}: {source} has clips but no card: {held}");
        }
        assert_eq!(remembered, clips, "song {song}: an id remembered per clip");
        counts.push((clips, sources.len()));
    }
    // Four slots a card: from the fourth song on every drop replaces one.
    let full = counts[3];
    assert!(full.0 > 0, "the songs made clips: {counts:?}");
    assert!(counts[4..].iter().all(|count| *count <= full), "clips grow with every song: {counts:?}");

    // Removing every stem empties the rig.
    for card in [":rhythm", ":vocals", ":synths"] {
        for slot in 0..4 {
            h.eval(&format!("(alez.spores.play/remove-card-slot! (instance-ref {id}) {card} {slot})"));
        }
    }
    render(&mut h);
    assert_eq!(census(&mut h), (0, Vec::new(), 0));
}
