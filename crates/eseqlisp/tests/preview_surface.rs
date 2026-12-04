#![cfg(target_os = "macos")]

use eseqlisp::frame::build_tiled_render_frame;
use eseqlisp::metal_backend::MetalBackend;
use eseqlisp::{Editor, EditorConfig, Runtime};

fn has_pixel_near(
    rgba: &[u8],
    width: u32,
    y_range: std::ops::Range<u32>,
    x_range: std::ops::Range<u32>,
    target: [u8; 3],
    tolerance: i32,
) -> bool {
    for y in y_range {
        for x in x_range.clone() {
            let idx = ((y * width + x) * 4) as usize;
            if idx + 2 >= rgba.len() {
                continue;
            }
            let dr = (rgba[idx] as i32 - target[0] as i32).abs();
            let dg = (rgba[idx + 1] as i32 - target[1] as i32).abs();
            let db = (rgba[idx + 2] as i32 - target[2] as i32).abs();
            if dr <= tolerance && dg <= tolerance && db <= tolerance {
                return true;
            }
        }
    }
    false
}

fn eval_and_flush(editor: &mut Editor, code: &str) {
    editor.runtime_mut().eval_str(code).expect("eval");
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
}

#[test]
fn offscreen_preview_renders_wide_content_omits_hidden_chrome_renders_hidden_buffer_and_tracks_scroll() {
    let width = 1280u32;
    let height = 720u32;
    let mut backend = MetalBackend::new_capture(width, height).ok().expect("metal capture backend");
    backend.initialize_offscreen(1.0).ok().expect("initialize metal offscreen");

    let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
    let (cell_w, cell_h) = backend.cell_dimensions();
    if let Some((text_cell_w, text_cell_h)) = backend.sync_text_zoom(editor.text_zoom()) {
        editor.set_text_cell_dimensions(cell_w, cell_h, text_cell_w, text_cell_h);
    }
    if let Some(measurer) = backend.create_text_measurer() {
        editor.set_text_measurer(measurer, cell_w, cell_h);
    }

    let cols = (width as f32 / cell_w).floor().max(1.0) as usize;
    let rows = (height as f32 / cell_h).floor().max(1.0) as usize;
    editor.set_layout_viewport(cols as u16, rows as u16);

    eval_and_flush(
        &mut editor,
        r#"
        ;; Wide overflowing FX-like chain: 4 colored devices (total 200 cells > viewport)
        ;; plus a bright magenta drop-placeholder omitted from previews.
        (effect-buffer "*fx-demo*"
          (h-stack :gap 1
            (box :width 50 :height 14 :background-color (rgba 0.90 0.20 0.20 1.0) :padding 1
              (label "Device 1" :color :white :font-size 14))
            (box :width 50 :height 14 :background-color (rgba 0.18 0.78 0.28 1.0) :padding 1
              (label "Device 2" :color :white :font-size 14))
            (box :width 50 :height 14 :background-color (rgba 0.20 0.45 0.95 1.0) :padding 1
              (label "Device 3" :color :white :font-size 14))
            (box :width 50 :height 14 :background-color (rgba 0.92 0.58 0.12 1.0) :padding 1
              (label "Device 4" :color :white :font-size 14))
            (box :width 40 :height 14 :omit-in-preview true :background-color (rgba 0.95 0.05 0.95 1.0))))

        ;; Unmounted hidden buffer (Mission Control / hidden card use case).
        (effect-buffer "*hidden-card*"
          (box :width 36 :height 14 :background-color (rgba 0.10 0.78 0.85 1.0) :padding 1
            (label "Hidden Panel" :color :black :font-size 14)))

        ;; Bottom preview strip with both FX content minimap + hidden buffer card.
        (effect-buffer "*strip*"
          (h-stack :gap 2 :padding 1 :align :center
            (preview "*fx-demo*"
              :extent :content
              :width 52 :height 6
              :fit :contain
              :show-viewport true
              :interactive-scroll true
              :viewport-color (rgba 1.0 0.92 0.15 1.0)
              :viewport-border-width 3
              :bg (rgba 0.12 0.12 0.14 1.0))
            (preview "*hidden-card*"
              :extent :content
              :width 24 :height 6
              :fit :contain
              :corner-radius 6
              :bg (rgba 0.12 0.12 0.14 1.0))))

        (set-layout
          (list :rows :gap 1
            0.62 (list :buf "*fx-demo*" :hide-status true)
            0.38 (list :buf "*strip*" :hide-status true)))
        "#,
    );

    let target = backend
        .create_tiled_capture_target(width, height)
        .ok()
        .expect("capture target");

    // Frame 1 captures both previews (within MAX_SURFACE_CAPTURES_PER_FRAME = 2).
    let tiled1 = build_tiled_render_frame(&mut editor, cols, rows);
    assert_eq!(tiled1.offscreen_jobs.len(), 2, "expected 2 cold preview jobs");
    backend
        .render_tiled_capture(&tiled1, &target)
        .ok()
        .expect("render frame 1");

    let rgba1 = target.rgba();
    let strip_y = (height * 63 / 100)..height;
    let fx_preview_x = 0..(width * 50 / 100);
    let hidden_preview_x = (width * 40 / 100)..width;

    // All 4 devices — including offscreen Devices 3 (blue) and 4 (amber) — appear in the FX preview!
    assert!(
        has_pixel_near(&rgba1, width, strip_y.clone(), fx_preview_x.clone(), [230, 51, 51], 25),
        "FX preview should show Device 1 (red)"
    );
    assert!(
        has_pixel_near(&rgba1, width, strip_y.clone(), fx_preview_x.clone(), [46, 199, 71], 25),
        "FX preview should show Device 2 (green)"
    );
    assert!(
        has_pixel_near(&rgba1, width, strip_y.clone(), fx_preview_x.clone(), [51, 115, 242], 25),
        "FX preview should show offscreen Device 3 (blue)"
    );
    assert!(
        has_pixel_near(&rgba1, width, strip_y.clone(), fx_preview_x.clone(), [235, 148, 31], 25),
        "FX preview should show offscreen Device 4 (amber)"
    );
    // The :omit-in-preview true magenta box must NOT appear in the strip!
    assert!(
        !has_pixel_near(&rgba1, width, strip_y.clone(), fx_preview_x.clone(), [242, 13, 242], 30),
        "FX preview must exclude :omit-in-preview magenta box"
    );
    // The hidden unmounted buffer must render its cyan pixels!
    assert!(
        has_pixel_near(&rgba1, width, strip_y.clone(), hidden_preview_x, [26, 199, 217], 25),
        "Hidden buffer preview should render cyan pixels"
    );
    // The live yellow viewport box must appear in the left half of the FX preview.
    assert!(
        has_pixel_near(&rgba1, width, strip_y.clone(), 0..(width * 30 / 100), [255, 235, 38], 25),
        "Viewport indicator should appear on the left at scroll_left = 0"
    );

    // Programmatically scroll *fx-demo* all the way to the right and verify:
    // (a) 0 offscreen jobs are re-rendered, and
    // (b) the rendered frame changes (viewport box + main tile scrolled right).
    eval_and_flush(&mut editor, r#"(set-tile-scroll! "*fx-demo*" :left 9999)"#);
    let tiled2 = build_tiled_render_frame(&mut editor, cols, rows);
    assert_eq!(
        tiled2.offscreen_jobs.len(),
        0,
        "scrolling must reuse cached offscreen textures with 0 jobs"
    );
    backend
        .render_tiled_capture(&tiled2, &target)
        .ok()
        .expect("render frame 2");
    let rgba2 = target.rgba();
    assert_ne!(rgba1, rgba2, "scrolling must update pixels");

    // Save PNG for visual inspection during verification.
    let out_path = std::env::temp_dir().join("eseqlisp-preview-surface-test.png");
    let img = image::RgbaImage::from_raw(width, height, rgba2).expect("rgba image");
    img.save(&out_path).expect("save png");
}
