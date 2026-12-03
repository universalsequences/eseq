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
