//! The Spores kind (`content/packages/alez.spores`, docs/spores-spec.md §8):
//! creating the instance builds its rig (eight owned sampler tracks with a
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

    // Every rig track: sampler + Utility, named and grouped by card.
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
    assert_eq!(owned.len(), 12, "{owned:?}");
    let mappings = |n: &str| owned.iter().find(|(k, _)| k.ends_with(n)).map(|(_, c)| *c);
    assert_eq!(mappings("/fx-1"), Some(3));
    assert_eq!(mappings("/fx-2"), Some(7));
    assert_eq!(mappings("/fx-3"), Some(4));
    assert_eq!(mappings("/fx-4"), Some(2));
    assert_eq!(mappings("/gain-0"), Some(1));

    // Ranges: the filter quadrant sweeps the instrumental LP 20 kHz → 300 Hz.
    let filter = eval_str(
        &mut h,
        &format!(
            "(let ((m (first (filter |m| (= m.script-key \"spores/{id}/fx-2\") (eseq.kinds/macros)))))
               (str (map |mm| (list mm.target.name mm.min mm.max mm.curve) m.mappings)))"
        ),
    );
    assert!(filter.contains("(\"cutoff\" 20000 300 \"log-domain\")"), "{filter}");

    // The project's instance row lists what it owns.
    let owned_tracks = eval_str(
        &mut h,
        &format!("(str (len (get (eseq.kinds/instance-row {id}) :owned-tracks)) \" \" (len (get (eseq.kinds/instance-row {id}) :owned-buses)))"),
    );
    assert_eq!(owned_tracks, "8 3");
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
    assert_laid_out(find_debug(&layout, "spores-orb").expect("the orb"), "orb");
    for card in ["Rhythm", "Vocals", "Synths"] {
        assert_laid_out(find_debug(&layout, &format!("spores-card-{card}")).expect("card"), card);
        assert_laid_out(find_debug(&layout, &format!("spores-fader-{card}")).expect("fader"), "fader");
        assert_laid_out(find_debug(&layout, &format!("spores-chip-{card}-3")).expect("chip"), "chip");
    }
    assert_laid_out(find_debug(&layout, "spores-play").expect("play"), "play");

    // The card menu opens the expanded editor along the bottom.
    h.eval(&format!("(let ((s (instance-ref {id}))) (set! s.expanded :vocals))"));
    render(&mut h);
    render(&mut h);
    let layout = h.editor.widget_layout().expect("layout");
    assert_laid_out(find_debug(&layout, "spores-expanded").expect("expanded card"), "expanded");
    assert_laid_out(find_debug(&layout, "spores-quantize").expect("quantize"), "quantize");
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
    let k = 3.24 / 0.29;
    let expected = ((x * k * y * k) as f32).abs().min(1.0).sqrt();
    assert!((value(&h, 3) - expected).abs() < 1e-3, "fx-3 {} vs {expected}", value(&h, 3));
    assert_eq!(value(&h, 1), 0.0);
    assert_eq!(value(&h, 2), 0.0);
    assert_eq!(value(&h, 4), 0.0);
}
