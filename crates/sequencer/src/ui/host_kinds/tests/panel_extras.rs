//! Stage 7b-4: what the device panels still read from the legacy panel
//! dicts (sampler media, modulators, sound binding, param UI metadata,
//! effect tables, the meter selector), scene macro config and
//! `step.variant`.

use super::*;

const REFER_EXTRAS: &str = "(import eseq.kinds :refer (track tracks macros scenes \
                            device-param stamp-variant! selection))";

impl Harness {
    fn eval_x(&mut self, code: &str) -> Value {
        let source = format!("{REFER_EXTRAS}\n{code}");
        self.editor
            .runtime_mut()
            .eval_str(&source)
            .unwrap_or_else(|error| panic!("{code}: {error:?}"))
            .unwrap_or(Value::Nil)
    }
}

// ── scene macro config ─────────────────────────────────────────────────

/// The first macro's scene config and its diff count, from the model.
fn scene_config(h: &Harness) -> (sequencer::macro_engine::SceneMacroConfig, Value) {
    let id = h.app.macro_engine.macros()[0].id;
    let config = h.app.macro_engine.scene_config(id).unwrap().clone();
    let diffs = h.app.scene_macro_diff_count(&config) as f64;
    (config, Value::Number(diffs))
}

#[test]
fn scene_macro_config_reads_like_the_model_and_sets_through_history() {
    let (mut h, slot) = Harness::with_devices();
    // A second scene whose Filter cutoff differs from the first's.
    h.command("clone-pattern", Value::Nil);
    h.eval("(host-command \"switch-pattern\" (dict :idx 0 :quantize \"off\"))");
    h.drain();
    h.shared.state.pattern.effect_chains[0][slot]
        .defaults
        .set(2, 300.0);
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    let command = app::AppCommand::MacroCreateScene {
        name: "Push".to_string(),
        target_scene: 1,
    };
    app::apply_command(&mut h.app, command);
    app::apply_command(
        &mut h.app,
        app::AppCommand::MacroCreate {
            name: "Plain".to_string(),
        },
    );
    h.sync();
    h.eval_x("(def m (first (macros))) (def plain (nth (macros) 1))");
    // diff-count is computed while observed.
    h.eval_x(r#"(effect-buffer "*diffs*" (label (str m.diff-count plain.diff-count)))"#);
    h.show_all();
    h.sync();
    // As the model holds the config.
    let (config, diffs) = scene_config(&h);
    assert_eq!(h.eval_x("m.type"), s("scene"));
    assert_eq!(
        h.eval_x("m.target-scene"),
        h.eval_x("(nth (scenes) 1)"),
        "the scene instance"
    );
    assert_eq!(config.target_scene, 1);
    assert_eq!(h.eval_x("m.morph-params"), Value::Bool(config.morph_params));
    assert_eq!(
        h.eval_x("m.steal-patterns"),
        Value::Bool(config.steal_patterns)
    );
    assert_eq!(h.eval_x("m.quantize"), s(config.quantize.label()));
    assert_eq!(h.eval_x("m.diff-count"), diffs);
    assert!(
        matches!(h.eval_x("m.diff-count"), Value::Number(n) if n >= 1.0),
        "the cutoff differs"
    );
    assert_eq!(config.track_mask, None);
    assert_eq!(h.eval_x("m.tracks"), h.eval_x("(tracks)"), "every track");
    // A mapped macro reads empty and takes no config.
    assert_eq!(
        h.eval_x("(list plain.target-scene plain.morph-params plain.quantize plain.tracks plain.diff-count)"),
        h.eval_x(r#"(list nil false "" (list) 0)"#)
    );
    h.rejects_in(
        REFER_EXTRAS,
        "(set! plain.morph-params true)",
        "a mapped macro has no morph-params",
        true,
    );
    // Each set! is one undo entry; the current value is a no-op.
    let before = h.app.history.undo_len();
    h.eval_x(r#"(set! m.quantize "sixteenth") (set! m.steal-patterns true)"#);
    h.drain_and_sync();
    assert_eq!(h.app.history.undo_len(), before + 2);
    assert_eq!(
        h.eval_x("(list m.quantize m.steal-patterns)"),
        h.eval_x(r#"(list "sixteenth" true)"#)
    );
    h.eval_x("(set! m.quantize m.quantize) (set! m.tracks m.tracks) (set! m.target-scene m.target-scene)");
    h.drain_and_sync();
    assert_eq!(h.app.history.undo_len(), before + 2, "no-ops");
    // Tracks: by stable id; one track masks the others.
    h.eval_x("(set! m.tracks (list (track 1)))");
    h.drain_and_sync();
    assert_eq!(h.eval_x("m.tracks"), h.eval_x("(list (track 1))"));
    let (config, diffs) = scene_config(&h);
    assert_eq!(config.track_mask, Some(vec![false, true, false]));
    assert_eq!(h.eval_x("m.diff-count"), diffs);
    assert_eq!(
        h.eval_x("m.diff-count"),
        Value::Number(0.0),
        "track 0's cutoff is masked out"
    );
    // The scene: by position.
    h.eval_x("(set! m.target-scene (first (scenes))) (set! m.morph-params false)");
    h.drain_and_sync();
    assert_eq!(h.eval_x("m.target-scene"), h.eval_x("(first (scenes))"));
    assert_eq!(h.eval_x("m.morph-params"), Value::Bool(false));
    assert_eq!(h.app.history.undo_len(), before + 5);
    for _ in 0..5 {
        h.undo();
    }
    h.sync();
    assert_eq!(
        h.eval_x("(list m.quantize m.steal-patterns m.morph-params m.target-scene m.tracks)"),
        h.eval_x(r#"(list "bar" false true (nth (scenes) 1) (tracks))"#)
    );
    // The value rule.
    h.rejects_in(REFER_EXTRAS, r#"(set! m.quantize "1/3")"#, "one of", true);
    h.rejects_in(
        REFER_EXTRAS,
        r#"(host-command "set-macro" (dict :macro-id m.mid :field "morph-params" :value 1))"#,
        "true or false",
        true,
    );
    h.rejects_in(
        REFER_EXTRAS,
        r#"(host-command "set-macro" (dict :macro-id m.mid :field "target-scene" :value 5))"#,
        "an integer from 0 to 1",
        true,
    );
    h.rejects_in(
        REFER_EXTRAS,
        r#"(host-command "set-macro" (dict :macro-id m.mid :field "tracks" :value (list 999)))"#,
        "the track is gone",
        true,
    );
    // diff-count is not recomputed while nothing moved.
    let diffs = h.frame.host_kinds.macros.diff_syncs;
    h.sync();
    h.sync();
    assert_eq!(h.frame.host_kinds.macros.diff_syncs, diffs);
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    assert_eq!(h.frame.host_kinds.macros.diff_syncs, diffs + 1);
}

#[test]
fn an_unobserved_diff_count_costs_no_walk_until_observed() {
    let (mut h, slot) = Harness::with_devices();
    h.command("clone-pattern", Value::Nil);
    h.eval("(host-command \"switch-pattern\" (dict :idx 0 :quantize \"off\"))");
    h.drain();
    h.shared.state.pattern.effect_chains[0][slot]
        .defaults
        .set(2, 300.0);
    let command = app::AppCommand::MacroCreateScene {
        name: "Push".to_string(),
        target_scene: 1,
    };
    app::apply_command(&mut h.app, command);
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    h.eval_x("(def m (first (macros)))");
    // Unobserved: no walk, whatever moves.
    for _ in 0..2 {
        h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
        h.sync();
    }
    assert_eq!(h.frame.host_kinds.macros.diff_syncs, 0);
    // A new observer gets the count at once, though nothing moved.
    h.eval_x(r#"(effect-buffer "*diff*" (label (str m.diff-count)))"#);
    h.show_all();
    h.sync();
    assert_eq!(h.frame.host_kinds.macros.diff_syncs, 1);
    assert_eq!(h.eval_x("m.diff-count"), scene_config(&h).1);
    assert!(matches!(h.eval_x("m.diff-count"), Value::Number(n) if n >= 1.0));
    h.sync();
    assert_eq!(h.frame.host_kinds.macros.diff_syncs, 1, "nothing moved");
}

// ── step.variant ───────────────────────────────────────────────────────

#[test]
fn step_variant_names_the_variant_instance_the_step_plays() {
    let (mut h, slot) = Harness::with_devices();
    // Steps 2 and 4 share one lock set (A), step 6 another (B).
    for (step, value) in [(2, 500.0), (4, 500.0), (6, 800.0)] {
        h.lock_effect(slot, step, 2, value);
    }
    app::edit::finish_active_gesture(&mut h.app);
    h.sync();
    h.eval_x(
        "(def t0 (track 0)) (def s2 (nth t0.steps 2)) (def s3 (nth t0.steps 3)) \
         (def s6 (nth t0.steps 6))",
    );
    // A cold read registers the track's variants.
    assert_eq!(h.eval_x("s2.variant"), h.eval_x("(first t0.variants)"));
    assert_eq!(h.eval_x("s6.variant"), h.eval_x("(nth t0.variants 1)"));
    assert_eq!(h.eval_x("s3.variant"), Value::Nil);
    // Legacy parity: the registry's assignment of each step.
    let assignments = h.shared.state.reconcile_plock_variant_registry_for_track(0);
    for step in 0..8 {
        let label = assignments
            .get(step)
            .cloned()
            .flatten()
            .map_or(Value::Nil, |assignment| s(&assignment.label));
        let code =
            format!("(let ((st (nth t0.steps {step}))) (if st.variant st.variant.label nil))");
        assert_eq!(h.eval_x(&code), label, "step {step}");
    }
    // Observed: pushed by the step diff when the track's p-locks moved.
    h.eval_x(
        r#"(def a (first t0.variants)) (def b (nth t0.variants 1))
           (effect-buffer "*step-variant*" (label (str s2.variant s6.variant)))"#,
    );
    h.show_all();
    h.sync();
    let computed = h.computed(f::STEP_VARIANT);
    h.sync();
    h.sync();
    assert_eq!(h.computed(f::STEP_VARIANT), computed, "nothing moved");
    h.eval_x("(stamp-variant! t0 (list s2) b)");
    h.drain_and_sync();
    assert_eq!(h.eval_x("s2.variant"), h.eval_x("b"));
    // B's last step cleared: B goes, its steps play none.
    h.eval_x("(stamp-variant! t0 (list s2 s6) nil)");
    h.drain_and_sync();
    assert_eq!(
        h.eval_x("(list s2.variant s6.variant)"),
        h.eval_x("(list nil nil)")
    );
    assert_eq!(h.eval_x("b.label"), s(""), "B's handle is stale");
    assert_eq!(
        h.eval_x("(let ((s4 (nth t0.steps 4))) s4.variant)"),
        h.eval_x("a")
    );
}

// ── the panel header: display name, sound binding, meter, modulators ──

/// `flt` (track 0's Filter; the track has no instrument) and `inst`, the
/// sampler on track 2.
const DEVICES_X: &str = "(def t0 (track 0)) (def flt (first t0.devices)) \
                         (def t2 (track 2)) (def inst (first t2.devices))";

#[test]
fn the_panel_header_reads_its_name_binding_meter_and_modulators() {
    let (mut h, slot) = Harness::with_devices();
    h.eval_x(DEVICES_X);
    // The sound binding is computed while observed ("" until then).
    assert_eq!(h.eval_x("inst.sound-binding"), s(""));
    h.eval_x(r#"(effect-buffer "*binding*" (label inst.sound-binding))"#);
    h.show_all();
    h.sync();
    let expected = instrument_panel_display_name(&h.app, 2);
    assert_eq!(h.eval_x("inst.display-name"), s(&expected));
    let binding = h.app.sound_binding_label(2).unwrap_or_default();
    assert_eq!(h.eval_x("inst.sound-binding"), s(&binding));
    let meter = device_meter_value("track", &[("index", 2.0)]);
    assert_eq!(h.eval_x("inst.meter"), meter);
    // The full name a custom UI dispatches on (a sampler's is the panel's).
    let name = instrument_panel_name(&h.app, 2);
    assert_eq!(h.eval_x("inst.instrument-name"), s(&name));
    assert_eq!(h.eval_x("flt.instrument-name"), s(""));
    let meter = device_meter_value("track-effect", &[("index", 0.0), ("slot", slot as f64)]);
    assert_eq!(h.eval_x("flt.meter"), meter);
    let filter = h.app.graph.effect_descriptors[0][slot].name.clone();
    assert_eq!(h.eval_x("flt.display-name"), s(&filter));
    assert_eq!(h.eval_x("flt.sound-binding"), s(""));
    // The fixed modulators: the descriptor's, as the panels list them.
    let desc = h.app.graph.effect_descriptors[0][slot].clone();
    assert!(
        !desc.instrument_modulators.is_empty(),
        "the Filter has some"
    );
    let read = items(
        &h.eval_x("(map (lambda (m) (list m.device m.index m.slot m.label)) flt.modulators)"),
    );
    assert_eq!(read.len(), desc.instrument_modulators.len());
    for (at, (row, modulator)) in read.iter().zip(&desc.instrument_modulators).enumerate() {
        let row = items(row);
        assert_eq!(row[0], h.eval_x("flt"));
        assert_eq!(row[1], Value::Number(at as f64));
        assert_eq!(row[2], Value::Number(modulator.slot as f64));
        assert_eq!(row[3], s(&modulator.label));
    }
    // A relabelled modulator is a descriptor change: fresh instances.
    h.eval_x("(def m0 (first flt.modulators))");
    h.app.graph.effect_descriptors[0][slot].instrument_modulators[0].label = "LFO".to_string();
    h.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    assert_eq!(h.eval_x("m0.label"), s(""), "the old handle is stale");
    assert_eq!(
        h.eval_x("(let ((m (first flt.modulators))) m.label)"),
        s("LFO")
    );
    let modulators = h.app.graph.instrument_descriptors[2].instrument_modulators.clone();
    assert_eq!(
        h.eval_x("(len inst.modulators)"),
        Value::Number(modulators.len() as f64)
    );
    for (at, modulator) in modulators.iter().enumerate() {
        let code = format!("(let ((m (nth inst.modulators {at}))) (list m.slot m.label))");
        let row = items(&h.eval_x(&code));
        assert_eq!(row[0], Value::Number(modulator.slot as f64));
        assert_eq!(row[1], s(&modulator.label));
    }
    // A drum rack slot: its own meter and display name.
    let mut h = Harness::new();
    h.rack_track();
    h.sync();
    h.eval_x("(def t2 (track 2)) (def rk (first t2.devices)) (def rs (first rk.devices))");
    let meter = device_meter_value("rack-slot", &[("index", 2.0), ("rack-slot", 0.0)]);
    assert_eq!(h.eval_x("rs.meter"), meter);
    let raw = h.eval_x("rs.name");
    assert_eq!(h.eval_x("rs.instrument-name"), raw);
    let Value::String(raw) = raw else { panic!("a slot name") };
    assert_eq!(h.eval_x("rs.display-name"), s(&instrument_display_name(&raw)));
    let rack = instrument_panel_display_name(&h.app, 2);
    assert_eq!(h.eval_x("rk.display-name"), s(&rack));
}

#[test]
fn a_modulators_envelope_reads_the_meter_cache_while_observed() {
    let (mut h, _) = Harness::with_devices();
    h.eval_x(DEVICES_X);
    h.meters.cached_modulator_phases = vec![0.0, 0.0, 0.25];
    h.meters.cached_modulator_levels = vec![0.0, 0.0, 0.5];
    h.sync();
    // Cold reads.
    assert_eq!(
        h.eval_x("(list inst.modulator-phase inst.modulator-level flt.modulator-phase)"),
        h.eval_x("(list 0.25 0.5 0)")
    );
    assert!(!h.frame.host_kinds.wants_modulator_meters());
    // Observed: computed per tick; only a modulator track's instrument
    // keeps the cache polled.
    h.eval_x("(def phase #'inst.modulator-phase)");
    h.sync();
    assert!(
        !h.frame.host_kinds.wants_modulator_meters(),
        "a sampler has no envelope to poll"
    );
    h.meters.cached_modulator_phases = vec![0.0, 0.0, 0.75];
    h.sync();
    assert_eq!(h.slot("phase"), 0.75);
    h.app
        .graph_controller()
        .add_modulator_track()
        .expect("modulator track");
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    h.eval_x(
        "(def t3 (track 3)) (def lfo (first t3.devices)) (def lfo-phase #'lfo.modulator-phase)",
    );
    h.meters.cached_modulator_phases = vec![0.0, 0.0, 0.75, 0.5];
    h.sync();
    assert!(h.frame.host_kinds.wants_modulator_meters());
    assert_eq!(h.slot("lfo-phase"), 0.5);
    let computed = h.computed(f::DEVICE_MODULATOR_LEVEL);
    h.sync();
    assert_eq!(
        h.computed(f::DEVICE_MODULATOR_LEVEL),
        computed,
        "level unobserved"
    );
}

// ── param UI metadata ──────────────────────────────────────────────────

#[test]
fn param_ui_metadata_reads_the_descriptors() {
    use sequencer::effects::{ParamAssetOptions, ParamUiMetadata};
    let (mut h, slot) = Harness::with_devices();
    h.eval_x(DEVICES_X);
    h.eval_x(r#"(def old (device-param flt "cutoff"))"#);
    assert_eq!(
        h.eval_x("(list old.group old.env old.role old.display-name old.asset-options)"),
        h.eval_x(r#"(list "" "" "" "" nil)"#)
    );
    let cutoff = 2;
    let metadata = ParamUiMetadata {
        group: Some("tone".to_string()),
        env: Some("amp".to_string()),
        role: Some("attack".to_string()),
        tags: Vec::new(),
        asset_options: Some(ParamAssetOptions {
            tensor: "modes".to_string(),
            file: "modes.lisp".to_string(),
            key: "names".to_string(),
            asset_base: None,
        }),
        display_name: Some("Cut".to_string()),
    };
    h.app.graph.effect_descriptors[0][slot].params[cutoff].ui_metadata = Some(metadata.clone());
    h.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    // A metadata change is a descriptor change: fresh params.
    assert_eq!(h.eval_x("old.name"), s(""), "the old handle is stale");
    h.eval_x(r#"(def p (device-param flt "cutoff"))"#);
    assert_eq!(
        h.eval_x("(list p.group p.env p.role p.display-name)"),
        h.eval_x(r#"(list "tone" "amp" "attack" "Cut")"#)
    );
    let options = metadata.asset_options.as_ref().unwrap();
    assert_eq!(
        h.eval_x("p.asset-options"),
        param_asset_options_value(options)
    );
}

// ── effect tables ──────────────────────────────────────────────────────

#[test]
fn effect_tables_read_the_node_registries_while_observed() {
    use sequencer::effects::filter_table;
    let (mut h, slot) = Harness::with_devices();
    let reverb = h.add_effect(0, "Reverb");
    // Stand-ins for a Filter Table and a Convolution Reverb: what the
    // fields read is the descriptor's name and the node's registries.
    h.app.graph.effect_descriptors[0][slot].name = filter_table::NAME.to_string();
    h.app.graph.effect_descriptors[0][reverb].name =
        sequencer::effects::conv_reverb::NAME.to_string();
    h.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    h.eval_x("(def t0 (track 0)) (def tbl (first t0.devices)) (def ir (nth t0.devices 1))");
    let node = h.filter_slot(slot).node_id.load(Ordering::Relaxed) as i32;
    assert!(node > 0, "the effect has a node");
    let reference =
        filter_table::encode_table_ref("tables/pad.wav", filter_table::recommend_mode(64));
    let table = Arc::new(filter_table::default_table());
    filter_table::record_prepared_table(node, &reference, "Pad", table);
    let fields = "(list tbl.table-name tbl.table-mode tbl.table-engine tbl.table-data-key \
                  tbl.table-options tbl.ir-name)";
    let read = items(&h.eval_x(fields));
    let table = EffectTableFields::of(filter_table::NAME, node);
    let text = |field: Option<String>| s(&field.unwrap_or_default());
    assert_eq!(read[0], s("Pad"));
    assert_eq!(read[0], text(table.name));
    assert_eq!(read[1], text(table.mode));
    assert_eq!(read[2], text(table.engine));
    assert_eq!(read[3], text(table.data_key));
    // The table assets the Filter Table can load, as listed.
    let stems = sequencer::effects::filter_table_asset::list_asset_stems();
    let options: Vec<Value> = stems.iter().map(|stem| s(stem)).collect();
    assert_eq!(items(&read[4]), options);
    assert_eq!(read[5], s(""), "a Filter Table has no IR");
    assert_eq!(h.eval_x("ir.ir-name"), s("No IR"));
    assert_eq!(
        h.eval_x("(list ir.table-name ir.table-options)"),
        h.eval_x(r#"(list "" (list))"#)
    );
    // Observed: per tick, the asset listing once per epoch.
    h.eval_x(r#"(effect-buffer "*tables*" (label (str tbl.table-name tbl.table-options)))"#);
    h.show_all();
    h.sync();
    let listings = h.frame.host_kinds.shared.borrow().table_listings;
    let pushes = h.frame.host_kinds.shared.borrow().table_option_pushes;
    let computed = h.computed(f::DEVICE_TABLE_NAME);
    h.sync();
    h.sync();
    assert_eq!(h.computed(f::DEVICE_TABLE_NAME), computed + 2);
    assert_eq!(h.frame.host_kinds.shared.borrow().table_listings, listings);
    assert_eq!(
        h.frame.host_kinds.shared.borrow().table_option_pushes,
        pushes,
        "idle ticks push no table-options"
    );
    assert_eq!(items(&h.eval_x("tbl.table-options")), options);
    // A moved epoch lists them again and pushes them once.
    h.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    h.sync();
    let shared = h.frame.host_kinds.shared.borrow();
    assert_eq!(shared.table_listings, listings + 1);
    assert_eq!(shared.table_option_pushes, pushes + 1);
    drop(shared);
    filter_table::record_prepared_table(
        node,
        &reference,
        "Pad 2",
        Arc::new(filter_table::default_table()),
    );
    h.sync();
    assert_eq!(h.eval_x("tbl.table-name"), s("Pad 2"));
}

// ── sampler media ──────────────────────────────────────────────────────

/// A mono 16-bit WAV of `frames` frames at 44.1 kHz in the temp folder.
pub(super) fn wav_fixture(name: &str, frames: usize) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!("{name}-{}-{unique}.wav", std::process::id()));
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 44_100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&path, spec).expect("create the fixture");
    for frame in 0..frames {
        writer
            .write_sample(((frame % 100) as i16 - 50) * 100)
            .expect("write a frame");
    }
    writer.finalize().expect("finalize the fixture");
    path
}

/// The media pass's (sample, analysis, slice) computations.
fn media_reads(h: &Harness) -> [u64; 3] {
    let media = &h.frame.host_kinds.media;
    [media.sample_reads, media.analysis_reads, media.slice_reads]
}

#[test]
fn sampler_media_read_like_the_sampler_panel_while_observed() {
    use sequencer::instruments::sampler::{SLOT_PARAM_SLICE_MODE, SLOT_PARAM_SLICE_SENSITIVITY};
    let (mut h, _) = Harness::with_devices();
    h.eval_x(DEVICES_X);
    // Unobserved, a device reads the no-media defaults from its
    // registration.
    assert_eq!(
        h.eval_x("(list inst.sample-buffer inst.sample-duration inst.slices inst.analysis-status inst.downbeat-time flt.onsets)"),
        h.eval_x(r#"(list nil 1 (list) "none" -1 (list))"#)
    );
    let fields = "(list inst.sample-buffer inst.sample-duration inst.start-time inst.end-time \
                  inst.slices inst.slice-active inst.onsets inst.analysis-status \
                  inst.analysis-message inst.analysis-bpm inst.analysis-confidence \
                  inst.downbeat-time)";
    h.eval_x(&format!(
        r#"(effect-buffer "*media*" (label (str {fields})))"#
    ));
    h.show_all();
    h.sync();
    // No sample yet: empty media, the selection over a 1 s default.
    let read = items(&h.eval_x(fields));
    assert_eq!(read[0], Value::Nil);
    assert_eq!(read[1], Value::Number(1.0));
    assert_eq!(read[7], s("none"));
    assert_eq!(read[11], Value::Number(-1.0));
    // A loaded, analysed sample in slice mode.
    let path = wav_fixture("kinds-media", 44_100);
    let buffer = h.app.graph.track_buffer_ids[2];
    h.app
        .register_loaded_sample_path("kinds-media", buffer, path.clone());
    let result = sequencer::analysis::AnalysisResult {
        buffer_id: buffer,
        bpm: 120.0,
        bpm_confidence: 0.75,
        onsets_frames: vec![0, 11_025, 22_050, 33_075],
        onset_strengths: Vec::new(),
        downbeat_frame: Some(11_025),
    };
    h.app
        .sample_analysis
        .cache()
        .insert_ready(result, 44_100, 44_100);
    let state = h.shared.state.clone();
    let instrument = &state.pattern.instrument_slots[2];
    instrument.defaults.set(SLOT_PARAM_SLICE_MODE, 1.0);
    instrument.defaults.set(2, 0.25);
    let reads = media_reads(&h);
    h.sync();
    assert_eq!(media_reads(&h), [reads[0] + 1, reads[1] + 1, reads[2] + 1]);
    let read = items(&h.eval_x(fields));
    assert_ne!(read[0], Value::Nil, "the sample's buffer");
    assert!((num(read[2].clone()) - 0.25).abs() < 1e-6, "the start, in seconds");
    let end = f64::from(instrument.defaults.get(3));
    assert!((num(read[3].clone()) - end).abs() < 1e-6, "the end, in seconds");
    assert_eq!(items(&read[5]).len(), items(&read[4]).len());
    assert_eq!(read[6], h.eval_x("(list 0 0.25 0.5 0.75)"));
    assert_eq!(read[7], s("ready"));
    assert_eq!(read[8], s("120.0 BPM"));
    assert_eq!(read[9], Value::Number(120.0));
    assert!((num(read[10].clone()) - 0.75).abs() < 1e-6);
    assert_eq!(read[11], Value::Number(0.25));
    assert!(!items(&read[4]).is_empty(), "slices in slice mode");
    assert!(
        (num(read[1].clone()) - 1.0).abs() < 1e-6,
        "a one second sample"
    );
    // The slice sensitivity moves the slices only: no sample load, no
    // analysis read.
    let reads = media_reads(&h);
    instrument.defaults.set(SLOT_PARAM_SLICE_SENSITIVITY, 0.9);
    h.sync();
    assert_eq!(media_reads(&h), [reads[0], reads[1], reads[2] + 1]);
    // The sample rate moves the analysis' seconds (and the slices).
    assert_eq!(items(&h.eval_x("inst.onsets"))[1], Value::Number(0.25));
    h.app.graph.sample_rate = 22_050;
    h.sync();
    assert_eq!(media_reads(&h), [reads[0], reads[1] + 1, reads[2] + 2]);
    assert_eq!(items(&h.eval_x("inst.onsets"))[1], Value::Number(0.5));
    assert_eq!(h.eval_x("inst.downbeat-time"), Value::Number(0.5));
    h.app.graph.sample_rate = 44_100;
    h.sync();
    assert_eq!(items(&h.eval_x("inst.onsets"))[1], Value::Number(0.25));
    // A start drag moves no media key: the selection only.
    let reads = media_reads(&h);
    instrument.defaults.set(2, 0.5);
    h.sync();
    h.sync();
    assert_eq!(media_reads(&h), reads);
    assert_eq!(h.eval_x("inst.start-time"), Value::Number(0.5));
    // The analysis failing moves it (and the slices it derives), not the
    // sample.
    h.app
        .sample_analysis
        .cache()
        .insert_failed(buffer, "no onsets");
    h.sync();
    assert_eq!(media_reads(&h), [reads[0], reads[1] + 1, reads[2] + 1]);
    assert_eq!(
        h.eval_x("(list inst.analysis-status inst.analysis-message inst.analysis-bpm inst.onsets)"),
        h.eval_x(r#"(list "failed" "no onsets" 0 (list))"#)
    );
    // An effect reads empty media.
    h.eval_x(r#"(effect-buffer "*flt-media*" (label (str flt.sample-buffer flt.slices flt.analysis-status flt.sample-duration)))"#);
    h.show_all();
    h.sync();
    assert_eq!(
        h.eval_x("(list flt.sample-buffer flt.slices flt.analysis-status flt.sample-duration)"),
        h.eval_x(r#"(list nil (list) "none" 1)"#)
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_rack_slot_samplers_selection_reads_like_the_rack_panel() {
    let mut h = Harness::new();
    h.rack_track();
    h.sync();
    assert!(h
        .app
        .state
        .update_rack_slot_in_all_pattern_snapshots(2, 0, |slot| {
            slot.instrument_slot.defaults[2] = 0.25;
            slot.instrument_slot.defaults[3] = 0.75;
        }));
    h.eval_x("(def t2 (track 2)) (def rk (first t2.devices)) (def rs (first rk.devices))");
    h.eval_x(
        r#"(effect-buffer "*rack-media*"
             (label (str rs.start-time rs.end-time rs.sample-duration rs.slices)))"#,
    );
    h.show_all();
    h.sync();
    // A one second sample: the selection in seconds.
    assert_eq!(h.eval_x("rs.sample-duration"), Value::Number(1.0));
    assert_eq!(h.eval_x("rs.start-time"), Value::Number(0.25));
    assert_eq!(h.eval_x("rs.end-time"), Value::Number(0.75));
    assert_eq!(
        h.eval_x("(len rs.slice-active)"),
        h.eval_x("(len rs.slices)")
    );
    // The rack edit moves the selection.
    assert!(h
        .app
        .state
        .update_rack_slot_in_all_pattern_snapshots(2, 0, |slot| {
            slot.instrument_slot.defaults[2] = 0.5;
        }));
    h.sync();
    assert_eq!(h.eval_x("rs.start-time"), Value::Number(0.5));
}

// ── the p-lock strip with steps selected ───────────────────────────────

#[test]
fn plock_chips_light_every_variant_the_selection_plays_and_clear_unlocks_it() {
    let mut h = Harness::with_root(UiRoot::Distro);
    let slot = h.add_effect(0, "Filter");
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    // Steps 2 and 4 play A, step 6 B; step 3 none.
    for (step, value) in [(2, 500.0), (4, 500.0), (6, 800.0)] {
        h.lock_effect(slot, step, 2, value);
    }
    app::edit::finish_active_gesture(&mut h.app);
    h.sync();
    h.eval_x("(def t0 (track 0)) (def a (first t0.variants)) (def b (nth t0.variants 1))");
    let lit = |h: &mut Harness| {
        h.eval_x(
            "(list (eseq.effects.track-panels/plock-chip-current? \"def\") \
                   (eseq.effects.track-panels/plock-chip-current? a.label) \
                   (eseq.effects.track-panels/plock-chip-current? b.label))",
        )
    };
    // A mixed selection lights each chip it plays, not just its first step's.
    h.shared.selected_steps.lock().unwrap().extend([3, 6]);
    h.sync();
    assert_eq!(lit(&mut h), h.eval_x("(list true false true)"));
    h.shared.selected_steps.lock().unwrap().insert(2);
    h.sync();
    assert_eq!(lit(&mut h), h.eval_x("(list true true true)"));
    // Clear removes the selection's variant locks as one undo entry.
    let undo = h.app.history.undo_len();
    h.eval_x("(eseq.effects.track-panels/plock-clear-selection)");
    h.drain_and_sync();
    assert_eq!(h.app.history.undo_len(), undo + 1);
    assert_eq!(
        h.eval_x("(let ((s2 (nth t0.steps 2)) (s3 (nth t0.steps 3)) (s6 (nth t0.steps 6))) \
                 (list s2.variant s3.variant s6.variant))"),
        h.eval_x("(list nil nil nil)")
    );
    assert_eq!(lit(&mut h), h.eval_x("(list true false false)"));
    // Step 4, unselected, still plays A.
    assert_eq!(
        h.eval_x("(let ((s4 (nth t0.steps 4))) (if s4.variant s4.variant.label nil))"),
        h.eval_x("a.label")
    );
}

/// The chips the laid-out panel lights, by label (what the renderer draws).
fn laid_out_lit_plock_chips(h: &mut Harness, buffer: &str) -> Vec<String> {
    let id = (h.editor.buffers.iter()).find(|b| b.name == buffer).expect("buffer").id;
    h.editor.set_active_buffer(id);
    h.editor.set_layout_viewport(24, 60);
    h.editor.refresh_visible_layouts_for_buffer_named(buffer);
    let layout = h.editor.widget_layout().expect("layout");
    fn walk(node: &eseqlisp::layout::LayoutNode, out: &mut Vec<String>) {
        if let (Some(Value::String(name)), Some(Value::Number(width))) =
            (node.props.get("debug-name"), node.props.get("border-width"))
        {
            if name.starts_with("track-plock-chip-") && *width > 0.5 {
                out.extend(name.rsplit('-').next().map(str::to_string));
            }
        }
        for child in &node.children {
            walk(child, out);
        }
    }
    let mut lit = Vec::new();
    walk(&layout, &mut lit);
    lit.sort();
    lit
}

/// The rendered chips follow the selection: selecting steps lights the
/// chips they play, and deselecting them lights the shown (def) chip
/// again rather than keeping the last selection's chips lit.
#[test]
fn rendered_plock_chips_unlight_when_the_selection_clears() {
    let mut h = Harness::with_root(UiRoot::Distro);
    let slot = h.add_effect(0, "Filter");
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    for (step, value) in [(2, 500.0), (6, 800.0)] {
        h.lock_effect(slot, step, 2, value);
    }
    app::edit::finish_active_gesture(&mut h.app);
    h.sync();
    h.eval_x(
        "(effect-buffer \"*plock-chips*\" (box :padding 0.5 (v-stack :gap 0.1 \
         (subtree :key \"step-track-plocks-panel\" \
           (eseq.effects.track-panels/track-plocks-panel)))))",
    );
    h.sync();
    h.show_all();
    assert_eq!(laid_out_lit_plock_chips(&mut h, "*plock-chips*"), vec!["def"]);
    h.shared.selected_steps.lock().unwrap().extend([2, 6]);
    h.sync();
    h.show_all();
    assert_eq!(laid_out_lit_plock_chips(&mut h, "*plock-chips*"), vec!["A", "B"]);
    h.shared.selected_steps.lock().unwrap().clear();
    h.sync();
    h.show_all();
    assert_eq!(laid_out_lit_plock_chips(&mut h, "*plock-chips*"), vec!["def"]);
}

/// ConVerb publishes its IR fields (`ir-name`, `ir-category`, `ir-duration`,
/// `ir-waveform-key`, `ir-options`), registers its shaped waveform buffer,
/// and lays out every section + waveform widget with finite, nonzero rects.
#[test]
fn converb_panel_exposes_ir_fields_and_measures_nonzero_sections() {
    let mut h = Harness::with_root(UiRoot::Distro);
    let slot = h.add_effect(0, "ConVerb");
    h.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();

    h.eval_x("(def t0 (track 0)) (def cv (first t0.devices))");
    let ir_name = match h.eval_x("cv.ir-name") {
        Value::String(s) => s,
        other => panic!("expected string ir-name, got {other:?}"),
    };
    assert!(!ir_name.is_empty() && ir_name != "No IR", "ir_name={ir_name}");

    let wf_key = match h.eval_x("cv.ir-waveform-key") {
        Value::String(s) => s,
        other => panic!("expected string ir-waveform-key, got {other:?}"),
    };
    assert!(
        wf_key.starts_with("converb-ir#"),
        "expected registered converb waveform key, got {wf_key:?}"
    );
    assert!(
        eseqlisp::audio::sample::get_registered_sample(&wf_key).is_some(),
        "expected SampleBuffer registered under {wf_key}"
    );

    // Render the ConVerb panel and prove every major section and the waveform
    // widget measure to finite, nonzero rects.
    h.eval_x(
        "(effect-buffer \"*converb-test*\" \
           (eseq.effects.builtin.audio-fx/builtin-audio-fx-ui \
             (eseq.effects.panel-data/fx-panel-of (first t0.devices))))",
    );
    h.sync();
    h.show_all();
    let id = h
        .editor
        .buffers
        .iter()
        .find(|b| b.name == "*converb-test*")
        .expect("converb buffer")
        .id;
    h.editor.set_active_buffer(id);
    h.editor.set_layout_viewport(24, 120);
    h.editor.refresh_visible_layouts_for_buffer_named("*converb-test*");
    let layout = h.editor.widget_layout().expect("converb layout");

    let mut found_sections = std::collections::BTreeSet::new();
    let mut found_waveform = false;
    let mut ir_display_node: Option<eseqlisp::layout::LayoutNode> = None;
    let mut ir_dropdown_node: Option<eseqlisp::layout::LayoutNode> = None;
    fn walk(
        node: &eseqlisp::layout::LayoutNode,
        sections: &mut std::collections::BTreeSet<String>,
        waveform: &mut bool,
        ir_display: &mut Option<eseqlisp::layout::LayoutNode>,
        ir_dropdown: &mut Option<eseqlisp::layout::LayoutNode>,
    ) {
        let valid_rect = node.rect.width.is_finite()
            && node.rect.height.is_finite()
            && node.rect.width > 0.0
            && node.rect.height > 0.0;
        if let Some(Value::String(name)) = node.props.get("debug-name") {
            if valid_rect && name.starts_with("converb-") {
                sections.insert(name.clone());
            }
            if name == "converb-ir-display" {
                *ir_display = Some(node.clone());
            }
        }
        if node.widget_type == "dropdown" {
            if let Some(Value::String(key)) = node.props.get("key") {
                if key.starts_with("converb-ir-inner-") {
                    *ir_dropdown = Some(node.clone());
                }
            }
        }
        if node.widget_type == "waveform" && valid_rect {
            *waveform = true;
        }
        for child in &node.children {
            walk(child, sections, waveform, ir_display, ir_dropdown);
        }
    }
    walk(
        &layout,
        &mut found_sections,
        &mut found_waveform,
        &mut ir_display_node,
        &mut ir_dropdown_node,
    );

    for expected in [
        "converb-input-section",
        "converb-ir-display",
        "converb-inline-strip",
        "converb-bottom-row",
        "converb-output-section",
    ] {
        assert!(
            found_sections.contains(expected),
            "expected finite nonzero section {expected}, found {found_sections:?}"
        );
    }
    assert!(found_waveform, "expected finite nonzero waveform widget in ConVerb panel");

    // 1. Verify Lisp catalog helpers resolve categories, filter entries, and
    //    that invoking the rendered IR dropdown's :on-change callback actually
    //    dispatches `set-converb-ir` and swaps the live IR (regression for
    //    closure `set!` capture bug where find-ref-by-name returned nil).
    let cats = items(&h.eval_x("(eseq.effects.builtin.converb/unique-categories cv.ir-options)"));
    assert!(
        cats.len() >= 2 && cats[0] == s("All"),
        "expected All + discovered categories, got {cats:?}"
    );
    let ir_dropdown = ir_dropdown_node.expect("expected rendered IR dropdown node");
    let dd_options = items(
        ir_dropdown
            .props
            .get("options")
            .expect("IR dropdown should expose :options"),
    );
    assert!(
        dd_options.len() >= 2,
        "expected >= 2 factory IR options in dropdown, got {dd_options:?}"
    );
    let chosen_option = dd_options[1].clone();
    let dd_on_change = ir_dropdown
        .props
        .get("on-change")
        .expect("IR dropdown should expose :on-change")
        .clone();
    h.editor
        .runtime_mut()
        .invoke(dd_on_change, vec![chosen_option.clone()])
        .expect("invoking IR dropdown :on-change should succeed");
    h.drain();
    h.sync();
    assert_eq!(
        h.eval_x("cv.ir-name"),
        chosen_option,
        "selecting an option in the IR dropdown must load that IR"
    );

    // 2. Verify `converb-ir-display` accepts `"sample"` drops and that invoking
    //    its `:on-drop` callback with a sample payload loads the dropped audio
    //    file through the real `"set-converb-ir"` host command.
    let ir_display = ir_display_node.expect("expected rendered converb-ir-display node");
    let drop_types = items(
        ir_display
            .props
            .get("drop-types")
            .expect("converb-ir-display should declare :drop-types"),
    );
    assert!(
        drop_types.contains(&s("sample")),
        "converb-ir-display must accept \"sample\" drops, got {drop_types:?}"
    );
    let drop_meta = ir_display
        .props
        .get("drop-meta")
        .expect("converb-ir-display should declare :drop-meta")
        .clone();
    let on_drop = ir_display
        .props
        .get("on-drop")
        .expect("converb-ir-display should declare :on-drop")
        .clone();

    let drop_wav = std::env::temp_dir().join(format!(
        "converb-drop-regression-{}.wav",
        std::process::id()
    ));
    {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&drop_wav, spec).expect("create temp IR wav");
        for i in 0..512 {
            let env = (-(i as f32) / 120.0).exp();
            let v = if i == 0 { 1.0 } else { env * 0.25 };
            writer.write_sample(v).unwrap();
            writer.write_sample(v * 0.8).unwrap();
        }
        writer.finalize().unwrap();
    }
    let mut payload_map = std::collections::HashMap::new();
    payload_map.insert(
        "path".to_string(),
        std::rc::Rc::new(std::cell::RefCell::new(Value::String(
            drop_wav.to_string_lossy().to_string(),
        ))),
    );
    let mut drop_event = std::collections::HashMap::new();
    drop_event.insert(
        "drag-type".to_string(),
        std::rc::Rc::new(std::cell::RefCell::new(Value::String("sample".to_string()))),
    );
    drop_event.insert(
        "payload".to_string(),
        std::rc::Rc::new(std::cell::RefCell::new(Value::Map(payload_map))),
    );
    drop_event.insert(
        "target".to_string(),
        std::rc::Rc::new(std::cell::RefCell::new(drop_meta)),
    );
    h.editor
        .runtime_mut()
        .invoke(on_drop, vec![Value::Map(drop_event)])
        .expect("invoking converb-ir-display :on-drop should succeed");
    h.drain();
    h.sync();
    let expected_stem = drop_wav
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap()
        .to_string();
    assert_eq!(
        h.eval_x("cv.ir-name"),
        s(&expected_stem),
        "dropping a sample onto converb-ir-display must load it as the active IR"
    );
    let _ = std::fs::remove_file(&drop_wav);

    // 3. Switching to the Warp tab measures finite nonzero display, preset bar, and knob rack.
    h.eval_x("(eseq.effects.builtin.converb/select-device-tab cv \"warp\")");
    h.sync();
    h.show_all();
    h.editor.refresh_visible_layouts_for_buffer_named("*converb-test*");
    let warp_layout = h.editor.widget_layout().expect("converb warp layout");
    let mut warp_sections = std::collections::BTreeSet::new();
    let mut warp_wf = false;
    let mut dummy_disp = None;
    let mut dummy_dd = None;
    walk(
        &warp_layout,
        &mut warp_sections,
        &mut warp_wf,
        &mut dummy_disp,
        &mut dummy_dd,
    );
    for expected in [
        "converb-warp-display",
        "converb-warp-bar",
        "converb-warp-knobs",
    ] {
        assert!(
            warp_sections.contains(expected),
            "expected finite nonzero Warp section {expected}, found {warp_sections:?}"
        );
    }
    assert!(warp_wf, "expected finite nonzero waveform widget in ConVerb Warp tab");

    // 4. Stepping the IR updates the registered waveform key and IR name cleanly.
    let _ = h.app.step_converb_ir_target(Some(0), None, None, slot, 1);
    h.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    h.sync();
    let next_key = match h.eval_x("cv.ir-waveform-key") {
        Value::String(s) => s,
        other => panic!("expected string ir-waveform-key after step, got {other:?}"),
    };
    assert!(
        eseqlisp::audio::sample::get_registered_sample(&next_key).is_some(),
        "expected updated SampleBuffer registered under {next_key}"
    );
}
