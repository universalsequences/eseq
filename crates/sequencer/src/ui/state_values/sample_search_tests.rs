use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn install_browser(editor: &mut Editor, db: sequencer::sample_db::SampleDb) -> Rc<RefCell<DebouncedSampleBrowser>> {
    let browser = Rc::new(RefCell::new(DebouncedSampleBrowser::new(db, Duration::ZERO)));
    register_sample_browser_native(editor.runtime_mut(), browser.clone());
    browser
}

fn settle_browser(editor: &mut Editor, browser: &RefCell<DebouncedSampleBrowser>) -> Duration {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ui_time = Duration::ZERO;
    while browser.borrow().is_pending() {
        let start = Instant::now();
        publish_sample_browser_results(editor, browser).unwrap();
        ui_time += start.elapsed();
        assert!(Instant::now() < deadline, "search timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
    ui_time
}

fn focus_search(editor: &mut Editor) {
    set_browser_view_field(editor, "browser-view", "tab", r#""samples""#);
    editor.refresh_runtime_side_effects();
    editor.set_active_buffer(browser_id(editor));
    editor.set_layout_viewport(72, 60);
    let layout = editor.widget_layout().unwrap();
    let input = find_layout_node_by_stable_key_suffix(&layout, "/search-input").unwrap();
    assert_finite_nonzero_rect(input, "sample search input");
    assert!(editor.focus_widget_by_stable_key(input.stable_key.as_ref().unwrap(), Some("text-input")));
}

#[test]
fn sample_search_result_arrival_keeps_focus_and_accepts_more_typing() {
    let mut db = sequencer::sample_db::SampleDb::open_in_memory().unwrap();
    for i in 0..2000 {
        db.insert_sample_with_tags(&format!("hash{i}"), Some(&format!("Kick {i}")), &[]).unwrap();
    }
    let mut editor = browser_editor_on_instrument_tab();
    let browser = install_browser(&mut editor, db);
    editor.runtime_mut().eval_str(r#"
        (effect-buffer "*embedded-sample-test*"
          (eseq.browser/sample-browser-widget true "" ""))
    "#).unwrap();
    focus_search(&mut editor);
    settle_browser(&mut editor, &browser);
    let focus = editor.focused_widget_id();
    editor.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE));
    settle_browser(&mut editor, &browser);
    let layout = editor.widget_layout().unwrap();
    let tree = find_layout_node_by_stable_key_suffix(&layout, "/samples-tab-tree").unwrap();
    assert_finite_nonzero_rect(tree, "sample results");
    let Value::List(items) = &tree.props["items"] else { panic!("result items"); };
    assert_eq!(items.len(), 2000);
    assert_eq!(editor.focused_widget_id(), focus);
    editor.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    assert_eq!(
        browser_view_field(&mut editor, "browser-view", "search"),
        Value::String("ki".to_string())
    );
    settle_browser(&mut editor, &browser);
    assert_eq!(editor.focused_widget_id(), focus);
    let embedded_id = editor.buffers.iter().find(|b| b.name == "*embedded-sample-test*").unwrap().id;
    editor.set_active_buffer(embedded_id);
    let layout = editor.widget_layout().unwrap();
    let tree = find_layout_node_by_stable_key_suffix(&layout, "/learn-target-samples-tree")
        .unwrap_or_else(|| panic!("embedded picker layout: {layout:?}"));
    let Value::List(items) = &tree.props["items"] else { panic!("embedded result items"); };
    assert_eq!(items.len(), 2000, "query completion must refresh the embedded picker too");
}

#[test]
fn sample_browser_loading_and_settled_layouts_have_finite_geometry() {
    let mut db = sequencer::sample_db::SampleDb::open_in_memory().unwrap();
    for i in 0..40 {
        db.insert_sample_with_tags(
            &format!("hash{i}"),
            Some(&format!("Kick {i}")),
            &["kick".to_string(), "808".to_string()],
        )
        .unwrap();
    }
    let mut editor = browser_editor_on_instrument_tab();
    let browser = install_browser(&mut editor, db);
    // Switch to the samples tab without settling yet (loading state).
    set_browser_view_field(&mut editor, "browser-view", "tab", r#""samples""#);
    editor.refresh_runtime_side_effects();
    editor.set_active_buffer(browser_id(&editor));
    editor.set_layout_viewport(72, 60);
    let loading_layout = editor.widget_layout().unwrap();
    let loading_filter =
        find_layout_node_by_stable_key_suffix(&loading_layout, "/sample-tag-filter").unwrap();
    assert_finite_nonzero_rect(loading_filter, "loading sample filter container");
    let loading_tags =
        find_layout_node_by_stable_key_suffix(&loading_layout, "/sample-drawer-tags").unwrap();
    assert_finite_nonzero_rect(loading_tags, "loading tags accordion");
    // Without chips yet, the Tags accordion must stay compact instead of forcing
    // a multi-row blank gap under the empty Tags header.
    assert!(
        loading_tags.rect.height < 2.5,
        "empty loading Tags accordion should not reserve multi-row chip height: {:?}",
        loading_tags.rect
    );

    // After settling, chips and items populate with finite nonzero geometry.
    settle_browser(&mut editor, &browser);
    editor.refresh_runtime_side_effects();
    let settled_layout = editor.widget_layout().unwrap();
    let settled_filter =
        find_layout_node_by_stable_key_suffix(&settled_layout, "/sample-tag-filter").unwrap();
    assert_finite_nonzero_rect(settled_filter, "settled sample filter container");
    let tree = find_layout_node_by_stable_key_suffix(&settled_layout, "/samples-tab-tree").unwrap();
    assert_finite_nonzero_rect(tree, "settled sample results tree");
    let Value::List(items) = &tree.props["items"] else { panic!("result items"); };
    assert_eq!(items.len(), 40);
}

#[test]
fn sample_browser_categories_separate_library_slices_and_resamples_with_finite_geometry() {
    use sequencer::sample_db::{RegionOrigin, RESAMPLE_METHOD, SLICE_METHOD};

    let mut db = sequencer::sample_db::SampleDb::open_in_memory().unwrap();
    db.insert_sample_with_tags("lib1", Some("Kick 909"), &["kick".into()]).unwrap();
    db.insert_sample_with_tags("lib2", Some("Snare 808"), &["snare".into()]).unwrap();
    db.insert_derived_sample("slc1", Some("Vocal slice 1"), &[], SLICE_METHOD, Some("lib1"), None).unwrap();
    db.insert_derived_sample("slc2", Some("Vocal slice 2"), &[], SLICE_METHOD, Some("lib1"), None).unwrap();
    db.insert_derived_sample("slc3", Some("Vocal slice 3"), &[], SLICE_METHOD, Some("lib1"), None).unwrap();
    db.insert_region_sample(
        "reg1",
        Some("Kick region 1"),
        &[],
        &RegionOrigin {
            parent_hash: "lib1".into(),
            parent_title: Some("Kick 909".into()),
            start_frame: 0,
            end_frame: 11_025,
            sample_rate: 44_100,
        },
    )
    .unwrap();
    db.insert_derived_sample("res1", Some("Group A (fx)"), &[], RESAMPLE_METHOD, None, None).unwrap();
    db.insert_derived_sample("res2", Some("Clip B (dry)"), &[], RESAMPLE_METHOD, None, None).unwrap();

    let mut editor = browser_editor_on_instrument_tab();
    let browser = install_browser(&mut editor, db);
    set_browser_view_field(&mut editor, "browser-view", "tab", r#""samples""#);
    editor.refresh_runtime_side_effects();
    editor.set_active_buffer(browser_id(&editor));
    editor.set_layout_viewport(72, 60);
    settle_browser(&mut editor, &browser);
    editor.refresh_runtime_side_effects();

    // Default Sample view shows only the 2 curated Library samples (zero slices,
    // regions, or resamples) and renders both Ableton-style accordions (Type + Tags)
    // inside 1 single scroll container with finite nonzero geometry.
    let lib_layout = editor.widget_layout().unwrap();
    for key in [
        "/sample-tag-filter-scroll",
        "/sample-drawer-type",
        "/sample-drawer-type-title",
        "/sample-drawer-tags",
        "/sample-drawer-tags-title",
        "/sample-category-library",
        "/sample-category-slices",
        "/sample-category-resamples",
    ] {
        let node = find_layout_node_by_stable_key_suffix(&lib_layout, key)
            .unwrap_or_else(|| panic!("missing accordion/type node {key}"));
        assert_finite_nonzero_rect(node, key);
    }
    let lib_tree = find_layout_node_by_stable_key_suffix(&lib_layout, "/samples-tab-tree").unwrap();
    assert_finite_nonzero_rect(lib_tree, "library sample tree");
    let Value::List(lib_items) = &lib_tree.props["items"] else { panic!("library items"); };
    assert_eq!(lib_items.len(), 2, "Sample (library) must exclude slices, regions, and resamples");

    // Switch to Slices -> shows all 3 clip slices + 1 merged region sample.
    editor.runtime_mut().eval_str(r#"(eseq.browser/pick-sample-category "made/slice")"#).unwrap();
    editor.refresh_runtime_side_effects();
    settle_browser(&mut editor, &browser);
    editor.refresh_runtime_side_effects();
    let slice_layout = editor.widget_layout().unwrap();
    let slice_tree = find_layout_node_by_stable_key_suffix(&slice_layout, "/samples-tab-tree").unwrap();
    assert_finite_nonzero_rect(slice_tree, "slices sample tree");
    let Value::List(slice_items) = &slice_tree.props["items"] else { panic!("slice items"); };
    assert_eq!(slice_items.len(), 4, "Slices must include both clip slices and saved regions");

    // Switch to Resamples -> shows only the 2 resamples.
    editor.runtime_mut().eval_str(r#"(eseq.browser/pick-sample-category "made/resample")"#).unwrap();
    editor.refresh_runtime_side_effects();
    settle_browser(&mut editor, &browser);
    editor.refresh_runtime_side_effects();
    let res_layout = editor.widget_layout().unwrap();
    let res_tree = find_layout_node_by_stable_key_suffix(&res_layout, "/samples-tab-tree").unwrap();
    assert_finite_nonzero_rect(res_tree, "resamples sample tree");
    let Value::List(res_items) = &res_tree.props["items"] else { panic!("resample items"); };
    assert_eq!(res_items.len(), 2, "Resamples must show all 2 resamples");
}

#[test]
fn sample_browser_packs_tab_renders_pack_folders_and_single_select_pack_origin() {
    let dir = std::env::temp_dir().join(format!(
        "eseq-packs-tab-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("samples.db");
    {
        let mut db = sequencer::sample_db::SampleDb::open(&db_path).unwrap();
        db.insert_sample_with_tags("k1", Some("Kick A"), &["kick".into()]).unwrap();
        db.insert_sample_with_tags("k2", Some("Kick B"), &["kick".into()]).unwrap();
        db.insert_sample_with_tags("s1", Some("Snare A"), &["snare".into()]).unwrap();
        db.add_to_pack("Kicks", "k1").unwrap();
        db.add_to_pack("Kicks", "k2").unwrap();
        db.add_to_pack("Snares", "s1").unwrap();
    }

    let browser_db = sequencer::sample_db::SampleDb::open(&db_path).unwrap();
    let pack_db = sequencer::sample_db::SampleDb::open(&db_path).unwrap();

    let mut editor = browser_editor_on_instrument_tab();
    let browser = install_browser(&mut editor, browser_db);
    editor.runtime_mut().register_native("seq-sample-pack-tree", move |args, _ctx| {
        let query = match args.first() {
            Some(Value::String(s)) => s.as_str(),
            _ => "",
        };
        build_sample_pack_tree_value(&pack_db, query).map_err(|e| e.to_string())
    });

    editor.runtime_mut().eval_str("(setopt eseq.seq-layout/views-rail true)").unwrap();
    set_browser_view_field(&mut editor, "browser-view", "tab", r#""packs""#);
    editor.refresh_runtime_side_effects();
    editor.set_active_buffer(browser_id(&editor));
    editor.set_layout_viewport(36, 48);

    // Dedicated Packs tab renders one folder per pack with its member samples.
    let packs_layout = editor.widget_layout().unwrap();
    let packs_tree = find_layout_node_by_stable_key_suffix(&packs_layout, "/packs-tab-tree")
        .expect("packs tab should render packs-tab-tree");
    assert_finite_nonzero_rect(packs_tree, "packs folder tree");
    let Value::List(folders) = &packs_tree.props["items"] else { panic!("pack folders"); };
    assert_eq!(folders.len(), 2, "expected 2 pack folders (Kicks, Snares)");

    // Filtering by search narrows pack folders to matching packs/samples.
    set_browser_view_field(&mut editor, "browser-view", "search", r#""snare""#);
    editor.refresh_runtime_side_effects();
    let filtered_layout = editor.widget_layout().unwrap();
    let filtered_tree = find_layout_node_by_stable_key_suffix(&filtered_layout, "/packs-tab-tree").unwrap();
    let Value::List(filtered_folders) = &filtered_tree.props["items"] else { panic!("filtered folders"); };
    assert_eq!(filtered_folders.len(), 1, "search should keep only the matching Snares pack");

    // On the Samples tab, single-select pack origin invariant still holds:
    // selecting Pack B while Pack A is active replaces Pack A rather than AND-ing to 0.
    set_browser_view_field(&mut editor, "browser-view", "search", r#""""#);
    set_browser_view_field(&mut editor, "browser-view", "tab", r#""samples""#);
    editor.refresh_runtime_side_effects();
    settle_browser(&mut editor, &browser);
    editor.refresh_runtime_side_effects();

    let samples_layout = editor.widget_layout().unwrap();
    let lib = find_layout_node_by_stable_key_suffix(&samples_layout, "/sample-category-library").unwrap();
    let slices = find_layout_node_by_stable_key_suffix(&samples_layout, "/sample-category-slices").unwrap();
    let resamples = find_layout_node_by_stable_key_suffix(&samples_layout, "/sample-category-resamples").unwrap();
    assert_finite_nonzero_rect(lib, "Sample type chip");
    assert_finite_nonzero_rect(slices, "Slices type chip");
    assert_finite_nonzero_rect(resamples, "Resamples type chip");
    assert!((lib.rect.row - slices.rect.row).abs() < 0.05, "Type chips should share one row");
    assert!((lib.rect.row - resamples.rect.row).abs() < 0.05, "Type chips should share one row");

    editor.runtime_mut().eval_str(r#"(eseq.browser/toggle-origin "pack/Kicks")"#).unwrap();
    editor.refresh_runtime_side_effects();
    settle_browser(&mut editor, &browser);
    editor.refresh_runtime_side_effects();
    let layout = editor.widget_layout().unwrap();
    let tree = find_layout_node_by_stable_key_suffix(&layout, "/samples-tab-tree").unwrap();
    let Value::List(items) = &tree.props["items"] else { panic!("items"); };
    assert_eq!(items.len(), 2, "Kicks pack origin should show 2 samples");

    editor.runtime_mut().eval_str(r#"(eseq.browser/toggle-origin "pack/Snares")"#).unwrap();
    assert_eq!(
        editor.runtime_mut().eval_str("(let ((p eseq.browser/sample-pick)) (len p.origins))").unwrap(),
        Some(Value::Number(1.0)),
        "only one pack origin may be active at a time"
    );
    editor.refresh_runtime_side_effects();
    settle_browser(&mut editor, &browser);
    editor.refresh_runtime_side_effects();
    let layout = editor.widget_layout().unwrap();
    let tree = find_layout_node_by_stable_key_suffix(&layout, "/samples-tab-tree").unwrap();
    let Value::List(items) = &tree.props["items"] else { panic!("items"); };
    assert_eq!(items.len(), 1, "switching pack origin must replace previous pack and show Snares");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Compare the old synchronous query and the worker using the same library,
/// UI, and binary. This measures CPU work through primitive collection, not
/// display/input-device latency. No audio engine or interactive window.
#[test]
#[ignore = "local sample library timing probe; run in release with --no-capture"]
fn sample_search_local_library_latency() {
    let path = sequencer::app_paths::app_paths().sample_db_path();
    for synchronous in [true, false] {
        let mut editor = browser_editor_on_instrument_tab();
        let db = sequencer::sample_db::SampleDb::open_read_only(&path).unwrap();
        let browser = if synchronous {
            // Preserve the previous browser's exact-request cache. The only
            // difference being measured is executing a matured query inline.
            let cached: RefCell<Option<(String, Value)>> = RefCell::new(None);
            let requested: RefCell<String> = RefCell::new(String::new());
            editor.runtime_mut().register_reactive("SAMPLE_BROWSER", vec![("generation", Value::Number(0.0))], false);
            editor.runtime_mut().register_native("seq-sample-browser", move |args, ctx| {
                if matches!(args.first(), Some(Value::Keyword(k)) if k == "request") {
                    let query = match args.get(1) { Some(Value::String(s)) => s.as_str(), _ => "" };
                    *requested.borrow_mut() = query.to_string();
                    let next = build_sample_browser_value_from_db(&db, query, &[]).map_err(|e| e.to_string())?;
                    *cached.borrow_mut() = Some((query.to_string(), next));
                    return Ok(Value::Nil);
                }
                ctx.track_reactive_read("SAMPLE_BROWSER", "generation");
                let query = if args.is_empty() {
                    requested.borrow().clone()
                } else {
                    match args.first() { Some(Value::String(s)) => s.clone(), _ => String::new() }
                };
                if let Some((key, value)) = &*cached.borrow() {
                    if key == &query { return Ok(value.deep_clone()); }
                }
                let value = build_sample_browser_value_from_db(&db, &query, &[]).map_err(|e| e.to_string())?;
                *cached.borrow_mut() = Some((query, value.deep_clone()));
                Ok(value)
            });
            None
        } else { Some(install_browser(&mut editor, db)) };
        focus_search(&mut editor);
        if let Some(browser) = &browser { settle_browser(&mut editor, browser); }
        for (i, ch) in "kick".chars().enumerate() {
            let start = Instant::now();
            editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
            if synchronous {
                editor.runtime_mut().set_reactive("SAMPLE_BROWSER", "generation", Value::Number((i + 1) as f64));
                editor.runtime_mut().run_reactive_cycle();
            }
            let input = start.elapsed();
            let publish = browser.as_ref().map(|b| settle_browser(&mut editor, b)).unwrap_or_default();
            let start = Instant::now();
            editor.refresh_runtime_side_effects();
            let layout = editor.widget_layout().unwrap();
            let layout_time = start.elapsed();
            let viewport = paint_viewport(&editor, 72.0, 60.0);
            let start = Instant::now();
            let (primitives, _) = eseqlisp::widget_render::collect_gpu_primitives(&layout, viewport, 0.0, 60);
            eprintln!("sample-search sync={synchronous} char={ch} input={input:?} publish={publish:?} layout={layout_time:?} paint={:?} primitives={}", start.elapsed(), primitives.len());
        }
    }
}

/// Time the Packs tab's tree build against the local sample library.
#[test]
#[ignore = "local sample library timing probe; run in release with --no-capture"]
fn sample_pack_tree_local_library_latency() {
    let path = std::env::var_os("ESEQ_PROBE_SAMPLE_DB")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| sequencer::app_paths::app_paths().sample_db_path());
    let db = sequencer::sample_db::SampleDb::open_read_only(&path).unwrap();
    for _ in 0..5 {
        let start = Instant::now();
        let value = build_sample_pack_tree_value(&db, "").unwrap();
        let Value::List(folders) = &value else { panic!("folders") };
        eprintln!("pack tree: {} packs in {:?}", folders.len(), start.elapsed());
    }
}

/// A focused `cols` by `rows` viewport of 10x20 cells.
fn paint_viewport(editor: &Editor, cols: f32, rows: f32) -> eseqlisp::widget_render::WidgetViewport {
    eseqlisp::widget_render::WidgetViewport {
        cell_w: 10.0, cell_h: 20.0, vp_w: cols * 10.0, vp_h: rows * 20.0,
        time_seconds: 0.0, focused_widget_id: editor.focused_widget_id(),
        focused_branch: true, overlay_viewport_bottom: rows,
        scroll_top: 0.0, scroll_left: 0.0, inherited_hover: false,
    }
}

/// Clicking a row in a scrolled Packs list must leave the list where it is,
/// also when the sample belongs to an earlier pack as well: the selection is
/// the row that was clicked, not the first row with the same `:path`.
#[test]
fn clicking_a_pack_sample_keeps_the_list_still() {
    check_pack_click_keeps_the_list_still(false);
}

#[test]
fn clicking_a_sample_of_two_packs_keeps_the_list_still() {
    check_pack_click_keeps_the_list_still(true);
}

fn check_pack_click_keeps_the_list_still(shared_with_earlier_pack: bool) {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use eseqlisp::widget_render::scroll::{get_scroll_state, scroll_state_key, set_scroll_state};

    let mut db = sequencer::sample_db::SampleDb::open_in_memory().unwrap();
    for i in 0..60 {
        let hash = format!("b{i:02}");
        db.insert_sample_with_tags(&hash, Some(&format!("Beta {i:02}")), &[]).unwrap();
        db.add_to_pack("Beta", &hash).unwrap();
        let hash = format!("a{i:02}");
        db.insert_sample_with_tags(&hash, Some(&format!("Alpha {i:02}")), &[]).unwrap();
        db.add_to_pack("Alpha", &hash).unwrap();
    }
    if shared_with_earlier_pack {
        for i in 0..60 {
            db.add_to_pack("Alpha", &format!("b{i:02}")).unwrap();
        }
    }
    let mut editor = browser_editor_on_instrument_tab();
    editor.runtime_mut().register_native("seq-sample-pack-tree", move |_args, _ctx| {
        build_sample_pack_tree_value(&db, "").map_err(|e| e.to_string())
    });
    set_browser_view_field(&mut editor, "browser-view", "tab", r#""packs""#);
    editor.refresh_runtime_side_effects();
    editor.set_active_buffer(browser_id(&editor));
    editor.set_layout_viewport(36, 48);

    let click = |editor: &mut Editor, tree_row: usize| {
        // Each click is a first click, never half of a double-click.
        editor.active_leaf_mut().last_widget_click = None;
        let layout = editor.widget_layout().unwrap();
        let scroll = find_layout_node_by_stable_key_suffix(&layout, "/packs-tab-scroll").unwrap();
        let tree = find_layout_node_by_stable_key_suffix(&layout, "/packs-tab-tree").unwrap();
        let Value::Number(row_height) = tree.props["row-height"] else { panic!("row height"); };
        let offset = get_scroll_state(scroll_state_key(scroll)).offset_y;
        let col = tree.rect.col + 8.0;
        let row = tree.rect.row + (tree_row as f32 + 0.5) * row_height as f32 - offset;
        assert!(row > scroll.rect.row && row < scroll.rect.row + scroll.rect.height);
        for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
            let event = MouseEvent {
                kind, column: col as u16, row: row as u16, modifiers: KeyModifiers::NONE,
            };
            editor.handle_mouse_precise(event, 0, 0, 36, 48, col, row);
        }
        editor.refresh_runtime_side_effects();
        // The frame relayouts an opened folder; painting is what syncs the
        // scroll offset to the tree's selection.
        let _ = eseqlisp::frame::build_tiled_render_frame_borderless(editor, 36, 48);
        let layout = editor.widget_layout().unwrap();
        let viewport = paint_viewport(editor, 36.0, 48.0);
        let _ = eseqlisp::widget_render::collect_gpu_primitives(&layout, viewport, 0.0, 48);
    };
    // Beta is the second folder row; opening it leaves Alpha folded.
    click(&mut editor, 1);
    let layout = editor.widget_layout().unwrap();
    let scroll = find_layout_node_by_stable_key_suffix(&layout, "/packs-tab-scroll").unwrap();
    let key = scroll_state_key(scroll);
    let mut state = get_scroll_state(key);
    assert!(state.content_height > state.viewport_height * 1.5, "Beta should be open: {state:?}");
    state.offset_y = 15.0;
    set_scroll_state(key, state);

    // Row 0 Alpha, row 1 Beta, row 2 Beta 00.
    let tree = find_layout_node_by_stable_key_suffix(&layout, "/packs-tab-tree").unwrap();
    let Value::Number(rh) = tree.props["row-height"] else { panic!("row height"); };
    let target = ((15.0 + scroll.rect.height * 0.5) / rh as f32) as usize;
    click(&mut editor, target);
    let layout = editor.widget_layout().unwrap();
    let scroll = find_layout_node_by_stable_key_suffix(&layout, "/packs-tab-scroll").unwrap();
    let after = get_scroll_state(scroll_state_key(scroll));
    let picked = editor.runtime_mut()
        .eval_str("(let ((p eseq.browser/sample-pick)) p.sample)").unwrap();
    assert_eq!(picked, Some(Value::String(format!("samples/b{:02}.wav", target - 2))));
    assert!((after.offset_y - 15.0).abs() < 1e-3,
        "shared={shared_with_earlier_pack}: list moved from 15 to {after:?}");
}
