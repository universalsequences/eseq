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
    let k = 2f64.sqrt() / 0.26;
    let expected = ((x * k * y * k) as f32).abs().min(1.0).sqrt();
    assert!((value(&h, 3) - expected).abs() < 1e-3, "fx-3 {} vs {expected}", value(&h, 3));
    assert_eq!(value(&h, 1), 0.0);
    assert_eq!(value(&h, 2), 0.0);
    assert_eq!(value(&h, 4), 0.0);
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
        &format!("(let ((s (instance-ref {id})) (c (alez.spores.play/card-of s :vocals))) (str (map |o| (list o.song o.stems) c.options) \" bpm \" (map |x| x.bpm (get s.session :songs))))"),
    );
    assert_eq!(options, "((0 (\"aaa-v\")) (1 (\"bbb-v\"))) bpm (120 120)");
    assert_eq!(eval_str(&mut h, "(let ((tr eseq.kinds/transport)) (str tr.bpm))"), "120", "the base song sets the tempo");

    // Adding the songs launched every base slot's stems already (stopped,
    // they wait for Play); no alt is chosen yet.
    let added = calls.borrow().clone();
    let sources: Vec<String> = added.iter().map(|c| launched_source(&h, c)).collect();
    assert!(sources.iter().any(|s| s == "aaa-v"), "{sources:?} from {added:?}");
    assert!(!sources.iter().any(|s| s.starts_with("bbb")), "no alt chosen yet: {sources:?}");
    // Play starts those clips from the top on its own: no relaunch.
    calls.borrow_mut().clear();
    h.eval("(seq-set-playing true)");
    render(&mut h);
    run_until(&mut h, 3, |_| false);
    assert!(calls.borrow().is_empty(), "Play relaunches nothing: {:?}", calls.borrow());
    // Nor does refreshing a card whose launches are unchanged.
    h.eval(&format!("(alez.spores.play/start-all! (instance-ref {id}))"));
    assert!(calls.borrow().is_empty(), "identical launches are skipped: {:?}", calls.borrow());

    // Option 2 on the vocals card: the alt slot (Vocals B) takes Song B's
    // vocals at its loudest section (chorus, 20 s → downbeat 20): the launch
    // quantize (1/16 by default) is finer than a bar, so at once, in phase.
    calls.borrow_mut().clear();
    h.eval(&format!("(alez.spores.play/choose-option! (instance-ref {id}) :vocals 1)"));
    render(&mut h);
    let swap = calls.borrow().clone();
    let alt = swap.iter().find(|c| launched_source(&h, c) == "bbb-v").unwrap_or_else(|| panic!("{swap:?}"));
    assert!(alt.contains(":start, 20000,"), "starts at the chorus downbeat: {alt}");
    assert!(alt.contains(":quantize, :bar, :in-phase, true"), "at once, in the bar's phase: {alt}");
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
    h.eval(&format!("(alez.spores.play/choose-option! {s} :vocals 0)"));
    render(&mut h);
    assert_eq!(warp(&mut h), "2", "the base stem keeps its own 1x");
    h.eval(&format!("(alez.spores.play/choose-option! {s} :vocals 1)"));
    render(&mut h);
    assert_eq!(warp(&mut h), "4", "the alt stem's ÷2 came back with it");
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
