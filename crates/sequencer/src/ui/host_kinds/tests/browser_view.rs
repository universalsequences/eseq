//! The factory browser, sample import (with their shared preview strip),
//! resample and sound palette views, ported to the kinds (kind-bindings
//! spec §13 stage 8, eseq-0l17.17).

use super::views::{assert_ported, distro, instance_bindings};
use super::*;

impl Harness {
    /// Evaluate `code` with the kinds these views read referred.
    fn eval_browser(&mut self, code: &str) -> Value {
        let source = format!("(import eseq.kinds :refer (project browser))\n{code}");
        self.editor
            .runtime_mut()
            .eval_str(&source)
            .unwrap_or_else(|error| panic!("{code}: {error:?}"))
            .unwrap_or(Value::Nil)
    }
}

/// The ported views' sources.
const PORTED: [(&str, &str); 5] = [
    (
        "ui/browser.lisp",
        include_str!("../../../../../../content/ui/browser.lisp"),
    ),
    (
        "ui/sample-import.lisp",
        include_str!("../../../../../../content/ui/sample-import.lisp"),
    ),
    (
        "ui/preview-strip.lisp",
        include_str!("../../../../../../content/ui/preview-strip.lisp"),
    ),
    (
        "ui/resample.lisp",
        include_str!("../../../../../../content/ui/resample.lisp"),
    ),
    (
        "ui/sound-palette.lisp",
        include_str!("../../../../../../content/ui/sound-palette.lisp"),
    ),
];

#[test]
fn ported_browser_views_use_no_legacy_binding_forms() {
    assert_ported(&PORTED);
    for (file, source) in PORTED {
        assert!(!source.contains("RESAMPLE."), "{file} reads RESAMPLE");
    }
}

/// The sample preview strip binds the preview player's position (a live
/// field) and the browser lists the package instances from the project.
#[test]
fn the_browser_binds_the_preview_through_kinds_and_lists_package_instances() {
    let mut h = distro();
    h.eval_browser(
        "(let ((v eseq.browser/browser-view) (p eseq.browser/sample-preview))
           (set! v.tab \"samples\")
           (set! p.path \"samples/kick.wav\")
           (set! p.buffer (dict :duration 1.5)))",
    );
    h.sync();
    h.show_all();
    let (tree, revision) = h.buffer_tree("*samples*");
    let (mut bound, mut legacy) = (Vec::new(), Vec::new());
    instance_bindings(&tree, &mut bound, &mut legacy);
    assert_eq!(legacy, Vec::<String>::new(), "legacy bindings");
    let browser = h.singleton(BROWSER);
    assert!(
        bound.contains(&(browser, "preview-position".to_string())),
        "the strip's playhead binds browser.preview-position: {bound:?}"
    );
    // An idle sync re-renders nothing.
    h.sync();
    h.show_all();
    assert_eq!(h.buffer_tree("*samples*").1, revision);

    // The package instances, as the Packages tree takes them: pushed only
    // while observed, so the Samples tab leaves them unpushed.
    assert_eq!(
        h.eval_browser("(let ((p project)) p.instances)"),
        Value::List(vec![])
    );
    h.app
        .instances
        .list
        .push(sequencer::project::ProjectInstance {
            id: 7,
            kind: "alez/neural:neural".to_string(),
            owner: Default::default(),
            label: "neural 1".to_string(),
        });
    h.sync();
    assert_eq!(
        h.eval_browser("(len project.instances)"),
        Value::Number(0.0),
        "unobserved, project.instances is not pushed"
    );
    // The Packages tree observes them: the next sync pushes.
    h.eval_browser("(eseq.browser/select-tab \"packages\")");
    h.show_all();
    h.sync();
    assert_eq!(
        h.eval_browser("(len project.instances)"),
        Value::Number(1.0)
    );
    assert_eq!(
        h.eval_browser("(get (first project.instances) :label)"),
        Value::String("neural 1".to_string())
    );
    assert_eq!(
        h.eval_browser("(get (first project.instances) :id)"),
        Value::Number(7.0)
    );
}

/// Resample reports a failed command through the modal's own state, not a
/// host namespace; a fresh print clears it.
#[test]
fn resample_errors_and_prints_land_in_the_modal_state() {
    let mut h = distro();
    let view = |h: &mut Harness, field: &str| {
        h.eval_browser(&format!(
            "(let ((v eseq.resample/resample-view)) v.{field})"
        ))
    };
    h.eval_browser("(eseq.resample/show-error \"Nothing has played yet\")");
    assert_eq!(
        view(&mut h, "error"),
        Value::String("Nothing has played yet".to_string())
    );
    h.eval_browser("(eseq.resample/open 0.5 2 \"Print\" (list \"Resampled\") false 4)");
    assert_eq!(view(&mut h, "error"), Value::String(String::new()));
    assert_eq!(view(&mut h, "duration"), Value::Number(4.0));
    assert_eq!(view(&mut h, "open"), Value::Bool(true));
    h.eval_browser("(eseq.resample/close)");
    assert_eq!(view(&mut h, "open"), Value::Bool(false));
    assert_eq!(view(&mut h, "buffer"), Value::Bool(false));
}

/// Each sidebar tab keeps its own search text: hopping to Presets and back
/// to Instruments finds the instrument search still typed.
#[test]
fn each_browser_tab_keeps_its_search_across_tab_switches() {
    let mut h = distro();
    let search = |h: &mut Harness| {
        h.eval_browser("(let ((v eseq.browser/browser-view)) v.search)")
    };
    h.eval_browser("(eseq.browser/select-tab \"instruments\")");
    h.eval_browser("(eseq.browser/set-search-filter \"mono-2k\")");
    h.eval_browser("(eseq.browser/select-tab \"presets\")");
    assert_eq!(search(&mut h), Value::String(String::new()), "a fresh tab starts empty");
    h.eval_browser("(eseq.browser/set-search-filter \"bass\")");
    h.eval_browser("(eseq.browser/select-tab \"instruments\")");
    assert_eq!(search(&mut h), Value::String("mono-2k".into()));
    h.eval_browser("(eseq.browser/select-tab \"presets\")");
    assert_eq!(search(&mut h), Value::String("bass".into()));
}

/// The views-rail sidebar (`*samples*`) sits flush against the window's left
/// edge so its search separator spans the full sidebar width from `col = 0`,
/// while hiding the sidebar preserves the workspace's outer margin.
#[test]
fn views_rail_sidebar_is_flush_with_full_bleed_search_separator() {
    fn find_key<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if node
            .stable_key
            .as_deref()
            .is_some_and(|k| k == key || k.ends_with(&format!("/{key}")))
        {
            return Some(node);
        }
        node.children.iter().find_map(|child| find_key(child, key))
    }
    let settle = |h: &mut Harness| {
        for _ in 0..3 {
            h.drain();
            h.sync();
            h.show_all();
            h.editor.update_tile_rects(200, 60);
            let _ = eseqlisp::ui::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
        }
    };
    let tile_id_for = |h: &Harness, name: &str| {
        h.editor
            .tile_root
            .content_leaf_ids()
            .into_iter()
            .find(|id| {
                h.editor
                    .tile_root
                    .find_leaf(*id)
                    .and_then(|leaf| h.editor.buffers.get(leaf.buffer_idx))
                    .is_some_and(|buf| buf.name == name)
            })
    };

    let mut h = distro();
    h.eval(
        "(setopt eseq.seq-layout/transport-row false) (setopt eseq.seq-layout/titlebar-corner true)
         (setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)",
    );
    settle(&mut h);

    let samples_id = tile_id_for(&h, "*samples*").expect("*samples* tile");
    let seq_id = tile_id_for(&h, "*sequencer*").expect("*sequencer* tile");
    let samples_rect = h.editor.tile_rect(samples_id).expect("*samples* rect");
    let seq_rect = h.editor.tile_rect(seq_id).expect("*sequencer* rect");
    assert!(
        samples_rect.col.abs() < 1e-3,
        "flush sidebar must start at col 0, got {}",
        samples_rect.col
    );
    assert!(
        seq_rect.col + seq_rect.width < 200.0 - 0.5,
        "workspace must keep its right outer gap, got {}",
        seq_rect.col + seq_rect.width
    );

    let layout = h
        .editor
        .tile_root
        .find_leaf(samples_id)
        .and_then(|leaf| leaf.cached_layout.clone())
        .expect("*samples* layout");
    let search = find_key(&layout, "search-input").expect("search-input node");
    let sep = find_key(&layout, "sidebar-search-separator").expect("sidebar-search-separator node");
    assert!(search.rect.width.is_finite() && search.rect.width > 1.0);
    assert!(search.rect.height.is_finite() && search.rect.height > 0.5);
    assert!(sep.rect.width.is_finite() && sep.rect.height.is_finite());
    assert!(sep.rect.height > 0.0, "separator must have nonzero height");
    assert!(
        sep.rect.col.abs() < 1e-3,
        "separator must start at local col 0 (flush left edge), got {}",
        sep.rect.col
    );
    assert!(
        sep.rect.width >= samples_rect.width - 0.2,
        "separator must span full sidebar width ({} vs {})",
        sep.rect.width,
        samples_rect.width
    );
    assert!(
        sep.rect.row >= search.rect.row + search.rect.height,
        "separator must sit below the search bar ({} vs {})",
        sep.rect.row,
        search.rect.row + search.rect.height
    );

    // Hiding the sidebar keeps the workspace's left outer gap.
    h.eval("(eseq.seq-layout/toggle-views-rail) (eseq.seq-layout/refresh-current-layout)");
    settle(&mut h);
    let seq_only_id = tile_id_for(&h, "*sequencer*").expect("*sequencer* tile after hide");
    let seq_only_rect = h.editor.tile_rect(seq_only_id).expect("*sequencer* rect after hide");
    assert!(
        seq_only_rect.col > 0.5,
        "hidden sidebar must leave workspace with its left outer gap, got {}",
        seq_only_rect.col
    );
}

/// The Packages tab provides high-order filters (`All | Modules | Panels |
/// Packages`) plus tag filter chips, separates flat instantiable modules from
/// loose packages (like skins/sample packs), and lays out with finite,
/// nonzero geometry across every mode.
#[test]
fn packages_tab_filters_modules_panels_packages_and_tags_with_nonzero_layout() {
    fn find_key<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if node
            .stable_key
            .as_deref()
            .is_some_and(|k| k == key || k.ends_with(&format!("/{key}")))
        {
            return Some(node);
        }
        node.children.iter().find_map(|child| find_key(child, key))
    }
    fn tree_labels(node: &eseqlisp::layout::LayoutNode) -> Vec<String> {
        let Some(Value::List(items)) = node.props.get("items") else {
            return Vec::new();
        };
        items
            .iter()
            .filter_map(|item| {
                let Value::Map(map) = &*item.borrow() else {
                    return None;
                };
                match map.get("label").map(|v| v.borrow().clone()) {
                    Some(Value::String(label)) => Some(label),
                    _ => None,
                }
            })
            .collect()
    }

    let mut h = distro();
    h.eval(
        "(setopt eseq.seq-layout/views-rail true)
         (eseq.browser/select-tab \"packages\")",
    );
    h.sync();
    h.show_all();

    let layout_of = |h: &mut Harness| {
        let (tree, _) = h.buffer_tree("*samples*");
        h.editor
            .runtime_mut()
            .layout_snapshot_for_tree_with_viewport(&tree, Some((28.0, 48.0)))
            .expect("packages tab lays out")
    };

    // 1. Default "all" view: all 4 filter pills lay out with finite nonzero rects,
    //    and Modules, Panels, and Packages sections are all present.
    let layout = layout_of(&mut h);
    for pill in [
        "package-filter-all",
        "package-filter-modules",
        "package-filter-panels",
        "package-filter-packages",
    ] {
        let node = find_key(&layout, pill).unwrap_or_else(|| panic!("missing {pill}"));
        assert!(
            node.rect.width.is_finite() && node.rect.width > 1.0 && node.rect.height > 0.5,
            "{pill} must have finite nonzero rect, got {:?}",
            node.rect
        );
    }
    let mod_tree = find_key(&layout, "packages-modules-tree").expect("modules tree in All");
    let pkg_tree = find_key(&layout, "packages-tab-tree").expect("packages tree in All");
    let mod_labels = tree_labels(mod_tree);
    let pkg_labels = tree_labels(pkg_tree);
    assert!(
        mod_labels.contains(&"neural".to_string())
            && mod_labels.contains(&"cascade".to_string())
            && mod_labels.contains(&"analyzer".to_string()),
        "flat modules should list kind names directly: {mod_labels:?}"
    );
    assert!(
        pkg_labels.contains(&"alez/lanes".to_string())
            && !pkg_labels.contains(&"alez/neural".to_string()),
        "packages should keep non-module packages separate from module packages: {pkg_labels:?}"
    );

    // 2. Modules filter + "sequencer" tag narrows to sequencer modules only.
    h.eval("(eseq.browser/set-package-filter \"modules\")");
    h.sync();
    h.show_all();
    let layout = layout_of(&mut h);
    assert!(find_key(&layout, "packages-tab-tree").is_none());
    let seq_chip = find_key(&layout, "package-tag-sequencer").expect("sequencer tag chip");
    assert!(seq_chip.rect.width > 1.0 && seq_chip.rect.height > 0.4);

    h.eval("(eseq.browser/toggle-package-tag \"sequencer\")");
    h.sync();
    h.show_all();
    let layout = layout_of(&mut h);
    let filtered_mods = tree_labels(find_key(&layout, "packages-modules-tree").unwrap());
    assert!(filtered_mods.contains(&"neural".to_string()));
    assert!(filtered_mods.contains(&"jaki".to_string()));
    assert!(
        !filtered_mods.contains(&"analyzer".to_string()),
        "analyzer is not tagged sequencer: {filtered_mods:?}"
    );

    // 3. Switching to Panels clears tags, hides tag strip, and shows panels.
    h.eval("(eseq.browser/set-package-filter \"panels\")");
    h.sync();
    h.show_all();
    let layout = layout_of(&mut h);
    assert!(find_key(&layout, "package-tag-filter").is_none());
    assert!(find_key(&layout, "panel-tray").is_some());

    // 4. Switching to Packages + "skins" tag narrows to skins (alez/lanes).
    h.eval("(eseq.browser/set-package-filter \"packages\")");
    h.sync();
    h.show_all();
    let layout = layout_of(&mut h);
    let skins_chip = find_key(&layout, "package-tag-skins").expect("skins tag chip");
    assert!(skins_chip.rect.width > 1.0 && skins_chip.rect.height > 0.4);

    h.eval("(eseq.browser/toggle-package-tag \"skins\")");
    h.sync();
    h.show_all();
    let layout = layout_of(&mut h);
    let skin_pkgs = tree_labels(find_key(&layout, "packages-tab-tree").unwrap());
    assert!(skin_pkgs.contains(&"alez/lanes".to_string()));
    assert!(
        !skin_pkgs.contains(&"universalsequences/factory-samples".to_string()),
        "samples pack is not tagged skins: {skin_pkgs:?}"
    );
}

#[test]
fn activating_sample_in_browser_replaces_selected_instrument_rack_sampler_slot() {
    use super::panel_extras::wav_fixture;

    let mut h = distro();
    let sample_a = wav_fixture("rack-browser-sample-a", 44_100);
    let sample_b = wav_fixture("rack-browser-sample-b", 44_100);
    let rack = h
        .app
        .graph_controller()
        .add_empty_layer_rack_track()
        .expect("instrument rack track");
    let synth_slot = h
        .app
        .add_saved_instrument_slot_to_rack_sync(rack, "factory:Synths/Digi Drift")
        .expect("synth slot in rack");
    let sampler_slot = h
        .app
        .graph_controller()
        .add_sampler_slot_to_rack(rack, &sample_a)
        .expect("sampler slot in rack");
    assert_eq!((synth_slot, sampler_slot), (0, 1));

    let settle = |h: &mut Harness| {
        for _ in 0..3 {
            h.editor.runtime_mut().run_reactive_cycle();
            h.editor.refresh_runtime_side_effects();
            h.share_buses_and_groups();
            h.sync();
            h.show_all();
        }
    };
    let slot_sample_name = |h: &Harness, slot: usize| -> Option<String> {
        h.app
            .state
            .live_rack_track_snapshot(rack)
            .and_then(|r| {
                r.slots
                    .get(slot)
                    .and_then(|s| s.sample_id.as_ref().map(|(_, name, _)| name.clone()))
            })
    };
    let slot_types = |h: &Harness| -> Vec<sequencer::sequencer::InstrumentType> {
        h.app
            .state
            .live_rack_track_snapshot(rack)
            .expect("rack snapshot")
            .slots
            .iter()
            .map(|s| s.instrument_type)
            .collect()
    };

    h.shared.current_track.store(rack, Ordering::Relaxed);
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    crate::state_values::sync_sidebar_browser(&h.app, rack);

    // 1. With the SYNTH slot selected, activating a sample in the browser
    // does not overwrite the synth slot or collapse the rack.
    let select_slot = |h: &mut Harness, slot: usize| {
        let payload = h.eval(&format!("(dict :track {rack} :slot {slot})"));
        h.command("select-rack-slot", payload);
        settle(h);
    };
    select_slot(&mut h, synth_slot);
    let _ = h.custom_commands();
    h.eval(&format!(
        "(eseq.browser/activate-sample (dict :label \"b.wav\" :path {:?}))",
        sample_b.to_string_lossy()
    ));
    assert!(
        h.custom_commands().is_empty(),
        "activating a sample while a rack synth slot is selected must not replace it"
    );

    // 2. With the SAMPLER slot selected, double-clicking / activating a sample
    // replaces that sampler slot in place while keeping the synth slot intact.
    select_slot(&mut h, sampler_slot);
    let before_name = slot_sample_name(&h, sampler_slot).expect("initial sampler slot sample");
    let undo_before = h.app.history.undo_len();
    let _ = h.custom_commands();
    h.eval(&format!(
        "(eseq.browser/activate-sample (dict :label \"b.wav\" :path {:?}))",
        sample_b.to_string_lossy()
    ));
    let commands = h.custom_commands();
    assert_eq!(commands.len(), 1, "expected one replace command: {commands:?}");
    assert_eq!(commands[0].0, "replace-rack-slot-sample");
    for (name, payload) in commands {
        h.command(&name, payload);
    }
    settle(&mut h);

    assert_eq!(
        slot_types(&h),
        vec![
            sequencer::sequencer::InstrumentType::Custom,
            sequencer::sequencer::InstrumentType::Sampler,
        ],
        "rack must keep both slots intact"
    );
    let after_name = slot_sample_name(&h, sampler_slot).expect("replaced sampler slot sample");
    assert_ne!(after_name, before_name, "sampler slot should now hold sample B");
    assert_eq!(h.app.history.undo_len(), undo_before + 1);

    // 3. Direct `audition-sample` on the selected rack sampler slot also
    // replaces that slot instead of collapsing the multi-slot rack.
    let payload = h.eval(&format!("(dict :path {:?})", sample_a.to_string_lossy()));
    h.command("audition-sample", payload);
    settle(&mut h);
    assert_eq!(
        slot_types(&h),
        vec![
            sequencer::sequencer::InstrumentType::Custom,
            sequencer::sequencer::InstrumentType::Sampler,
        ],
        "audition-sample must not collapse a multi-slot instrument rack"
    );
    assert_eq!(
        slot_sample_name(&h, sampler_slot).as_deref(),
        Some(before_name.as_str()),
        "audition-sample should replace the selected sampler slot with sample A"
    );

    let _ = std::fs::remove_file(sample_a);
    let _ = std::fs::remove_file(sample_b);
}

#[test]
#[ignore]
fn bench_instrument_tab_search_typing() {
    let mut h = distro();
    // Wait for startup preset index thread so steady-state typing is measured.
    let wait_start = Instant::now();
    while sequencer::lisp_host::preset_name_index_building() && wait_start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(5));
    }
    eprintln!(
        "preset_name_index ready after {:.1} ms",
        wait_start.elapsed().as_secs_f64() * 1000.0
    );

    let (cols, rows) = (200usize, 60usize);
    let viewport = eseqlisp::widget_render::WidgetViewport::window(10.0, 20.0, 2000.0, 1200.0, 0.0);

    h.editor.set_layout_viewport(cols as u16, rows as u16);
    h.editor.update_tile_rects(cols as u16, rows as u16);
    h.eval_browser("(eseq.browser/select-tab \"instruments\")");
    for _ in 0..3 {
        h.drain();
        h.sync();
        h.show_all();
        h.editor.update_tile_rects(cols as u16, rows as u16);
        let _ = eseqlisp::ui::frame::build_tiled_render_frame_borderless(&mut h.editor, cols, rows);
    }

    let queries = ["f", "fa", "fas", "fast", "", "a", "b", "ba", "bas", "bass", ""];
    let favorites = crate::instrument_favorites::favorite_instruments();
    let engines = crate::browser::project_instrument_engine_names(&h.app);

    eprintln!("\n=== Isolated build_instrument_tree_value_with_favorites ===");
    let mut iso_total = 0.0f64;
    for q in queries {
        let t0 = Instant::now();
        let val = crate::browser::build_instrument_tree_value_with_favorites(q, &engines, "", &favorites, false)
            .expect("build tree");
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        iso_total += ms;
        let top_len = match &val { Value::List(l) => l.len(), _ => 0 };
        eprintln!("  query={q:?} -> {ms:6.2} ms (top_items={top_len})");
    }
    eprintln!("  isolated avg={:.2} ms, total={:.2} ms", iso_total / queries.len() as f64, iso_total);

    eprintln!("\n=== End-to-end keystroke -> reactive -> frame -> GPU primitives ===");
    let mut e2e_total = 0.0f64;
    let mut reactive_sum = 0.0f64;
    let mut frame_sum = 0.0f64;
    let mut prim_sum = 0.0f64;
    for q in queries {
        let t0 = Instant::now();
        h.eval_browser(&format!("(eseq.browser/set-search-filter {q:?})"));
        let set_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        h.show_all();
        let reactive_ms = t1.elapsed().as_secs_f64() * 1000.0;

        let t2 = Instant::now();
        let tiled = eseqlisp::ui::frame::build_tiled_render_frame_borderless(&mut h.editor, cols, rows);
        let frame_ms = t2.elapsed().as_secs_f64() * 1000.0;

        let t3 = Instant::now();
        let mut prim_count = 0usize;
        for tile in &tiled.tiles {
            if let Some(layout) = &tile.frame.widget_layout {
                let (prims, overlay) = eseqlisp::widget_render::collect_gpu_primitives(
                    layout,
                    viewport,
                    tile.frame.widget_scroll_top,
                    tile.rect.height as u16,
                );
                prim_count += prims.len() + overlay.len();
            }
        }
        let prim_ms = t3.elapsed().as_secs_f64() * 1000.0;

        let tot = t0.elapsed().as_secs_f64() * 1000.0;
        e2e_total += tot;
        reactive_sum += reactive_ms;
        frame_sum += frame_ms;
        prim_sum += prim_ms;
        eprintln!(
            "  query={q:?}: total={tot:6.2} ms (set={set_ms:4.2}, reactive={reactive_ms:6.2}, frame={frame_ms:6.2}, prims={prim_ms:6.2}, n_prims={prim_count})"
        );
    }
    let n = queries.len() as f64;
    eprintln!(
        "  e2e avg={:.2} ms (reactive={:.2}, frame={:.2}, prims={:.2}), total={:.2} ms",
        e2e_total / n,
        reactive_sum / n,
        frame_sum / n,
        prim_sum / n,
        e2e_total
    );
}

#[test]
fn sample_preview_shows_sample_tags_above_waveform() {
    use std::cell::RefCell;
    use std::rc::Rc;

    fn find_key<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if node
            .stable_key
            .as_deref()
            .is_some_and(|k| k == key || k.ends_with(&format!("/{key}")))
        {
            return Some(node);
        }
        node.children.iter().find_map(|child| find_key(child, key))
    }

    fn collect_tag_buttons<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        out: &mut Vec<&'a eseqlisp::layout::LayoutNode>,
    ) {
        if node.widget_type == "button"
            && node
                .stable_key
                .as_deref()
                .is_some_and(|k| k.contains("sample-preview-tag-"))
        {
            out.push(node);
        }
        for child in &node.children {
            collect_tag_buttons(child, out);
        }
    }

    let mut h = distro();
    h.editor
        .runtime_mut()
        .register_native("seq-sample-tags-for-path", |args, _ctx| {
            let tags: &[&str] = match args.first() {
                Some(Value::String(p)) if p == "/tmp/tagged-kick.wav" => {
                    &["kick", "808", "analog"]
                }
                Some(Value::String(p)) if p == "/tmp/many-tags.wav" => &[
                    "kick",
                    "808",
                    "analog",
                    "punchy",
                    "layered",
                    "saturated",
                    "acoustic",
                    "vintage",
                    "percussion",
                    "sub-bass",
                ],
                _ => &[],
            };
            Ok(Value::List(
                tags.iter()
                    .map(|tag| Rc::new(RefCell::new(Value::String((*tag).to_string()))))
                    .collect(),
            ))
        });

    let layout_of = |h: &mut Harness| {
        let (tree, _) = h.buffer_tree("*samples*");
        h.editor
            .runtime_mut()
            .layout_snapshot_for_tree_with_viewport(&tree, Some((28.0, 48.0)))
            .expect("samples tab lays out")
    };

    // 1. Untagged sample still reserves the fixed 1-row tag area (no layout shift).
    h.eval(
        "(eseq.browser/select-tab \"samples\")
         (eseq.browser/sync-sample-preview \"/tmp/untagged.wav\")",
    );
    h.sync();
    h.show_all();
    let untagged_layout = layout_of(&mut h);
    let untagged_box = find_key(&untagged_layout, "sample-preview-tags")
        .expect("sample-preview-tags reserves 1 row even when untagged");
    let reserved_height = untagged_box.rect.height;
    assert!(
        reserved_height.is_finite() && reserved_height > 0.5,
        "reserved height must be finite nonzero, got {reserved_height}"
    );
    let mut untagged_buttons = Vec::new();
    collect_tag_buttons(untagged_box, &mut untagged_buttons);
    assert!(untagged_buttons.is_empty());

    // 2. Tagged sample renders its chips above the waveform and info line with identical height.
    h.eval("(eseq.browser/sync-sample-preview \"/tmp/tagged-kick.wav\")");
    h.sync();
    h.show_all();
    let layout = layout_of(&mut h);
    let info_line = find_key(&layout, "sample-info-line").expect("sample-info-line");
    let tags_box = find_key(&layout, "sample-preview-tags").expect("sample-preview-tags");
    assert!(
        (tags_box.rect.height - reserved_height).abs() < 1e-3,
        "tagged row height ({}) must match untagged reserved height ({reserved_height})",
        tags_box.rect.height
    );
    assert!(
        tags_box.rect.row + tags_box.rect.height <= info_line.rect.row + 1e-3,
        "sample-preview-tags ({:?}) must sit above the waveform/info line ({:?})",
        tags_box.rect,
        info_line.rect
    );
    for (idx, tag) in [(0, "kick"), (1, "808"), (2, "analog")] {
        let key = format!("sample-preview-tag-{idx}-{tag}");
        let chip = find_key(&layout, &key).unwrap_or_else(|| panic!("missing {key}"));
        assert!(
            chip.rect.width.is_finite()
                && chip.rect.width > 1.0
                && chip.rect.height.is_finite()
                && chip.rect.height > 0.4,
            "{key} must have finite nonzero rect, got {:?}",
            chip.rect
        );
    }

    // 3. Many tags stay strictly on 1 row, omit overflow tags, never overflow
    //    horizontally, and never grow the box height.
    h.eval("(eseq.browser/sync-sample-preview \"/tmp/many-tags.wav\")");
    h.sync();
    h.show_all();
    let many_layout = layout_of(&mut h);
    let many_box = find_key(&many_layout, "sample-preview-tags").expect("sample-preview-tags");
    assert!(
        (many_box.rect.height - reserved_height).abs() < 1e-3,
        "many-tags height ({}) must not grow past 1 row ({reserved_height})",
        many_box.rect.height
    );
    let mut many_buttons = Vec::new();
    collect_tag_buttons(many_box, &mut many_buttons);
    assert!(
        !many_buttons.is_empty() && many_buttons.len() < 10,
        "only the tags that fit on 1 row should render (got {})",
        many_buttons.len()
    );
    let first_row = many_buttons[0].rect.row;
    let right_limit = many_box.rect.col + many_box.rect.width + 1e-3;
    for chip in &many_buttons {
        assert!(
            (chip.rect.row - first_row).abs() < 1e-3,
            "all visible tag chips must share row {first_row}, got {:?}",
            chip.rect
        );
        assert!(
            chip.rect.col + chip.rect.width <= right_limit,
            "tag chip {:?} must not overflow container right edge {right_limit}",
            chip.rect
        );
    }
}

#[test]
fn projects_tab_stars_tags_context_menu_and_edit_tags_palette() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::{Duration, SystemTime};

    fn find_key<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        key: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if node
            .stable_key
            .as_deref()
            .is_some_and(|k| k == key || k.ends_with(&format!("/{key}")))
        {
            return Some(node);
        }
        node.children.iter().find_map(|child| find_key(child, key))
    }

    fn assert_nonzero(node: &eseqlisp::layout::LayoutNode, name: &str) {
        assert!(
            node.rect.width.is_finite()
                && node.rect.width > 0.5
                && node.rect.height.is_finite()
                && node.rect.height > 0.4,
            "{name} must have finite nonzero rect, got {:?}",
            node.rect
        );
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    let mut h = distro();
    let now = SystemTime::now();
    let entries = vec![
        sequencer::project::ProjectListEntry {
            name: "jam-01".to_string(),
            modified_at: Some(now - Duration::from_secs(60)),
        },
        sequencer::project::ProjectListEntry {
            name: "untitled-42".to_string(),
            modified_at: Some(now - Duration::from_secs(300)),
        },
    ];
    let store = Rc::new(RefCell::new(crate::project_meta::ProjectMetaStore::default()));
    {
        let mut s = store.borrow_mut();
        s.toggle_star("jam-01");
        s.add_tags_from_input("jam-01", "techno, live");
        s.add_tags_from_input("untitled-42", "ambient");
    }

    let entries_rc = Rc::new(entries);
    {
        let entries_rc = Rc::clone(&entries_rc);
        let store = Rc::clone(&store);
        h.editor.runtime_mut().register_native("seq-project-browser", move |args, _ctx| {
            let query = match args.first() {
                Some(Value::String(s)) => s.as_str(),
                _ => "",
            };
            let starred_only = matches!(args.get(1), Some(Value::Bool(true)));
            let tags = crate::natives::value_string_list(args.get(2));
            Ok(crate::browser::build_project_browser_from_entries(
                (*entries_rc).clone(),
                &store.borrow(),
                query,
                starred_only,
                &tags,
            ))
        });
    }
    {
        let store = Rc::clone(&store);
        h.editor.runtime_mut().register_native("seq-project-toggle-star", move |args, _ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Err("expected name".into());
            };
            Ok(Value::Bool(store.borrow_mut().toggle_star(name)))
        });
    }
    {
        let store = Rc::clone(&store);
        h.editor.runtime_mut().register_native("seq-project-starred?", move |args, _ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Ok(Value::Bool(false));
            };
            Ok(Value::Bool(store.borrow().is_starred(name)))
        });
    }
    {
        let store = Rc::clone(&store);
        h.editor.runtime_mut().register_native("seq-project-tags", move |args, _ctx| {
            let Some(Value::String(name)) = args.first() else {
                return Ok(Value::List(vec![]));
            };
            Ok(crate::values::list_value(
                store.borrow().tags_of(name).into_iter().map(Value::String),
            ))
        });
    }
    {
        let store = Rc::clone(&store);
        h.editor.runtime_mut().register_native("seq-project-add-tags", move |args, _ctx| {
            let (Some(Value::String(name)), Some(Value::String(input))) =
                (args.first(), args.get(1))
            else {
                return Err("expected name and tags".into());
            };
            Ok(crate::values::list_value(
                store
                    .borrow_mut()
                    .add_tags_from_input(name, input)
                    .into_iter()
                    .map(Value::String),
            ))
        });
    }
    {
        let store = Rc::clone(&store);
        h.editor.runtime_mut().register_native("seq-project-remove-tag", move |args, _ctx| {
            let (Some(Value::String(name)), Some(Value::String(tag))) =
                (args.first(), args.get(1))
            else {
                return Err("expected name and tag".into());
            };
            Ok(Value::Bool(store.borrow_mut().remove_tag(name, tag)))
        });
    }
    {
        let store = Rc::clone(&store);
        h.editor.runtime_mut().register_native("seq-project-all-tags", move |_args, _ctx| {
            Ok(crate::values::list_value(
                store.borrow().all_tags().into_iter().map(Value::String),
            ))
        });
    }

    let layout_of = |h: &mut Harness| {
        let (tree, _) = h.buffer_tree("*samples*");
        h.editor
            .runtime_mut()
            .layout_snapshot_for_tree_with_viewport(&tree, Some((34.0, 44.0)))
            .expect("projects tab lays out")
    };

    h.eval("(eseq.browser/select-tab \"projects\")");
    h.sync();
    h.show_all();

    // 1. Layout check: filter bar, tag chips, and project tree all measure finite & nonzero.
    let layout = layout_of(&mut h);
    for key_name in [
        "project-filter-row",
        "project-filter-all",
        "project-filter-starred",
        "project-tag-filter",
        "project-tag-techno",
        "project-tag-live",
        "project-tag-ambient",
        "projects-tab-tree",
    ] {
        let node = find_key(&layout, key_name).unwrap_or_else(|| panic!("missing {key_name}"));
        assert_nonzero(node, key_name);
    }

    // Tree rows carry star status-icon and tag badges.
    let tree_node = find_key(&layout, "projects-tab-tree").unwrap();
    let Value::List(rows) = tree_node.props.get("items").expect("items") else {
        panic!("items list");
    };
    assert_eq!(rows.len(), 2);
    let Value::Map(first_row) = &*rows[0].borrow() else { panic!("first row") };
    assert_eq!(first_row["label"].borrow().clone(), Value::String("jam-01".into()));
    assert_eq!(first_row["status-icon"].borrow().clone(), Value::Keyword("star".into()));
    assert_eq!(
        first_row["tags"].borrow().clone(),
        crate::values::list_value([Value::String("techno".into()), Value::String("live".into())])
    );

    // 2. Filter by Starred narrows to starred projects only.
    h.eval("(eseq.browser/set-project-filter \"starred\")");
    h.sync();
    h.show_all();
    let layout = layout_of(&mut h);
    let tree_node = find_key(&layout, "projects-tab-tree").unwrap();
    let Value::List(starred_rows) = tree_node.props.get("items").expect("items") else {
        panic!("items list");
    };
    assert_eq!(starred_rows.len(), 1);
    let Value::Map(only_row) = &*starred_rows[0].borrow() else { panic!("row") };
    assert_eq!(only_row["label"].borrow().clone(), Value::String("jam-01".into()));

    // 3. Right-click opens project context menu with Star/Unstar + Edit Tags.
    h.eval("(eseq.browser/set-project-filter \"all\")");
    h.eval("(eseq.browser/open-project-menu (dict :at (dict :col 5 :row 5) :item (dict :label \"untitled-42\")))");
    h.sync();
    h.show_all();
    let (tree, _) = h.buffer_tree("*samples*");
    assert!(super::views::widget_keyed(&tree, "project-menu-star").is_some());
    assert!(super::views::widget_keyed(&tree, "project-menu-edit-tags").is_some());

    // 4. Starring from menu updates store and row star icon.
    h.eval("(eseq.browser/toggle-project-star \"untitled-42\")");
    assert!(store.borrow().is_starred("untitled-42"));

    // 5. Edit Tags command palette lets you add and delete tags in one flow.
    h.eval("(eseq.browser/open-project-tags-palette \"untitled-42\")");
    h.editor.refresh_runtime_side_effects();
    let frame = h.editor.palette_frame().expect("Edit Tags palette open");
    assert_eq!(frame.badge.as_deref(), Some("Edit Tags"));
    let row_labels: Vec<String> = frame.rows.iter().map(|r| r.label.clone()).collect();
    assert_eq!(row_labels, vec!["Add Tag", "ambient", "live", "techno"]);
    assert!(frame.rows[1].checked, "existing tag is checked");
    assert_eq!(frame.rows[1].detail.as_deref(), Some("Remove"));
    assert!(!frame.rows[2].checked, "suggested tag is unchecked");
    assert_eq!(frame.rows[2].detail.as_deref(), Some("Add"));

    // Type a brand-new tag and press Enter: adds it and refreshes the palette.
    for ch in "bass".chars() {
        h.editor.handle_key(key(KeyCode::Char(ch)));
    }
    h.editor.handle_key(key(KeyCode::Enter));
    assert_eq!(store.borrow().tags_of("untitled-42"), vec!["ambient", "bass"]);
    let frame = h.editor.palette_frame().expect("palette remains open");
    assert_eq!(frame.input, "");
    assert!(frame.rows.iter().any(|r| r.label == "bass" && r.checked));

    // Arrow down to "ambient" (row 1) and press Enter: deletes "ambient" and refreshes.
    h.editor.handle_key(key(KeyCode::Down));
    h.editor.handle_key(key(KeyCode::Enter));
    assert_eq!(store.borrow().tags_of("untitled-42"), vec!["bass"]);
    let frame = h.editor.palette_frame().expect("palette remains open after remove");
    assert!(!frame.rows.iter().any(|r| r.label == "ambient" && r.checked));

    // Press Enter on empty field: closes palette cleanly.
    h.editor.handle_key(key(KeyCode::Enter));
    assert!(h.editor.palette_frame().is_none());
}
