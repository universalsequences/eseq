use crate::backend::{
    Cell, CellStyle, Color, CompletionEntry, CompletionFrame, InspectOverlay, RenderFrame,
    HostChrome, StatusIndicator, TileFrame, TiledRenderFrame,
};
use crate::buffer::{Buffer, BufferTextStyle, DisplayRow};
use crate::editor::{Editor, ViewMode};
use crate::layout::Rect;
use crate::mode::{TokenClass, TokenSpan, highlight_lines};
use crate::text::matching_paren;
use crate::theme;
use crate::tile::{TileFrameCacheKey, tile_body_rect, tile_tab_layouts_with_hover};
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Maps a token class to its foreground color.
pub fn token_color(class: TokenClass) -> Color {
    match class {
        TokenClass::Comment => theme::SYN_COMMENT(),
        TokenClass::String => theme::SYN_STRING(),
        TokenClass::Number => theme::SYN_NUMBER(),
        TokenClass::Keyword => theme::SYN_KEYWORD(),
        TokenClass::Builtin => theme::SYN_BUILTIN(),
        TokenClass::Special => theme::SYN_SPECIAL(),
        TokenClass::Delimiter => theme::SYN_DELIMITER(),
    }
}

/// Returns the fg Color for the token covering `col`, or the theme foreground.
fn token_fg(col: usize, spans: Option<&Vec<TokenSpan>>) -> Color {
    spans
        .and_then(|ss| ss.iter().find(|s| col >= s.start && col < s.end))
        .map(|s| token_color(s.class))
        .unwrap_or(theme::FG())
}

fn contrasting_text_for(bg: Color) -> Color {
    if bg.luma() >= 0.55 {
        theme::BG()
    } else {
        theme::FG()
    }
}

/// Returns true if `(row, col)` falls inside a highlighted range.
fn in_range(
    row: usize,
    col: usize,
    range: Option<((usize, usize), (usize, usize))>,
    line_len: usize,
) -> bool {
    let Some(((sr, sc), (er, ec))) = range else {
        return false;
    };
    if row < sr || row > er {
        return false;
    }
    let start = if row == sr { sc } else { 0 };
    let end = if row == er { ec } else { line_len };
    col >= start && col < end
}

fn status_cell(ch: char, fg: Color, bg: Option<Color>, bold: bool) -> Cell {
    Cell {
        ch,
        style: CellStyle { fg, bg, bold },
    }
}

fn push_status_text(cells: &mut Vec<Cell>, text: &str, fg: Color, bg: Option<Color>, bold: bool) {
    cells.extend(text.chars().map(|ch| status_cell(ch, fg, bg, bold)));
}

fn push_status_chip(cells: &mut Vec<Cell>, text: &str, fg: Color, bg: Color, bold: bool) {
    push_status_text(cells, text, fg, Some(bg), bold);
}

fn finalize_status_cells(mut cells: Vec<Cell>, width: usize) -> Vec<Cell> {
    if cells.len() > width {
        cells.truncate(width);
    }
    while cells.len() < width {
        cells.push(status_cell(
            ' ',
            theme::STATUS_FG(),
            Some(theme::STATUS_BG()),
            false,
        ));
    }
    cells
}

fn status_space() -> Cell {
    status_cell(' ', theme::STATUS_FG(), Some(theme::STATUS_BG()), false)
}

fn join_status_sections(mut left: Vec<Cell>, right: Vec<Cell>, width: usize) -> Vec<Cell> {
    if width == 0 {
        return Vec::new();
    }

    if left.len() + right.len() >= width {
        // Too narrow for both. The right section (mode, position) stays
        // whole while that leaves the left a readable prefix, else keeps its
        // tail. A cut buffer name ends in "…" and a space always separates it
        // from the right section's text (never "*expr node 1 · slot 2mode").
        const MIN_LEFT: usize = 12;
        let right_budget = if right.len() + MIN_LEFT <= width {
            right.len()
        } else {
            right.len().min(width / 3)
        };
        let left_budget = width.saturating_sub(right_budget);
        let right_tail: Vec<Cell> = {
            let take = width.saturating_sub(left.len().min(left_budget));
            let skip = right.len().saturating_sub(take);
            let mut tail: Vec<Cell> = right.into_iter().skip(skip).collect();
            // A cut chip loses its partial word ("mode" of "text-mode").
            if skip > 0 {
                let partial = tail.iter().take_while(|cell| cell.ch != ' ').count();
                if partial < tail.len() {
                    tail.drain(..partial);
                }
            }
            tail
        };
        let right_opens_with_space = right_tail.first().is_none_or(|cell| cell.ch == ' ');
        if left.len() > left_budget {
            let tail = if right_opens_with_space { 1 } else { 2 };
            let keep = left_budget.saturating_sub(tail);
            let style = left[keep].style;
            left.truncate(keep);
            if left_budget >= tail {
                left.push(Cell { ch: '…', style });
                if !right_opens_with_space {
                    left.push(status_space());
                }
            }
        }
        let mut cells = left;
        cells.extend(right_tail);
        return finalize_status_cells(cells, width);
    }

    let gap = width - left.len() - right.len();
    left.extend(std::iter::repeat_with(status_space).take(gap));
    left.extend(right);
    finalize_status_cells(left, width)
}

// Describe the status without constructing its styled cells. Cache lookup and
// drawing use the same description, and hidden rows have no display inputs.
enum StatusContent<'a> {
    Hidden,
    Message(Cow<'a, str>),
    Buffer {
        buffer: &'a Buffer,
        ui_available: bool,
        vim_status: Option<&'a str>,
    },
}

impl StatusContent<'_> {
    fn signature(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        std::mem::discriminant(self).hash(&mut hasher);
        match self {
            Self::Hidden => {},
            Self::Message(message) => message.hash(&mut hasher),
            Self::Buffer { buffer, ui_available, vim_status } => {
                (
                    &buffer.name, &buffer.mode, buffer.dirty, buffer.read_only,
                    vim_status, ui_available, buffer.view_mode, buffer.cursor,
                ).hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    fn build(&self, width: usize) -> (Vec<Cell>, StatusIndicator) {
        match self {
            Self::Hidden => (Vec::new(), StatusIndicator { toggle_cols: None }),
            Self::Message(message) => build_message_status_row(message, width),
            Self::Buffer { buffer, ui_available, vim_status } => {
                build_buffer_status_row(buffer, *ui_available, *vim_status, width)
            }
        }
    }
}

fn build_message_status_row(message: &str, width: usize) -> (Vec<Cell>, StatusIndicator) {
    let mut cells = Vec::new();
    push_status_chip(
        &mut cells,
        " :: ",
        theme::STATUS_ACCENT(),
        theme::STATUS_BG(),
        true,
    );
    push_status_text(
        &mut cells,
        message,
        theme::STATUS_FG(),
        Some(theme::STATUS_BG()),
        false,
    );
    (
        finalize_status_cells(cells, width),
        StatusIndicator { toggle_cols: None },
    )
}

fn build_buffer_status_row(
    buffer: &Buffer,
    ui_available: bool,
    vim_status: Option<&str>,
    width: usize,
) -> (Vec<Cell>, StatusIndicator) {
    let mut left = Vec::new();
    let mut right = Vec::new();
    let mut toggle_cols = None;

    if ui_available {
        let start = left.len();
        let (fg, bg) = match buffer.view_mode {
            ViewMode::UiOnly => (theme::STATUS_UI_FG(), theme::STATUS_UI_BG()),
            ViewMode::Both => (theme::STATUS_MIX_FG(), theme::STATUS_MIX_BG()),
            ViewMode::TextOnly => (theme::STATUS_UI_BG(), theme::STATUS_CHIP_MUTED()),
        };
        push_status_chip(&mut left, " <> ", fg, bg, true);
        toggle_cols = Some((start, left.len()));
        left.push(status_space());
    }

    if buffer.dirty {
        push_status_chip(
            &mut left,
            " + ",
            theme::STATUS_DIRTY_FG(),
            theme::STATUS_DIRTY_BG(),
            true,
        );
        left.push(status_space());
    }

    if buffer.read_only {
        push_status_chip(
            &mut left,
            " ro ",
            theme::STATUS_FG(),
            theme::STATUS_CHIP_BG(),
            false,
        );
        left.push(status_space());
    }

    if let Some(vim_status) = vim_status {
        push_status_chip(
            &mut left,
            &format!(" {vim_status} "),
            theme::STATUS_FG(),
            theme::STATUS_CHIP_BG(),
            false,
        );
        left.push(status_space());
    }

    left.push(status_space());
    push_status_text(
        &mut left,
        &buffer.name,
        theme::STATUS_FG(),
        Some(theme::STATUS_BG()),
        true,
    );

    push_status_chip(
        &mut right,
        &format!(" {} ", buffer.mode.name()),
        theme::STATUS_FG(),
        theme::STATUS_MODE_BG(),
        false,
    );
    right.push(status_space());
    push_status_chip(
        &mut right,
        &format!(" {}:{} ", buffer.cursor.0 + 1, buffer.cursor.1 + 1),
        theme::STATUS_FG(),
        theme::STATUS_POS_BG(),
        false,
    );

    (
        join_status_sections(left, right, width),
        StatusIndicator { toggle_cols },
    )
}

// ── Frame builder ─────────────────────────────────────────────────────────────

/// Build a backend-agnostic `RenderFrame` from the current editor state.
///
/// `viewport_height` is the number of text lines the backend can display
/// (excluding borders / status bar). The backend provides this via
/// `Backend::viewport_size()`.
pub fn build_render_frame(
    editor: &mut Editor,
    viewport_width: usize,
    viewport_height: usize,
) -> RenderFrame {
    // Single-tile path: the tile root area is the whole frame, which is the
    // layout engine's fallback when no frame viewport is set.
    editor.set_layout_frame_viewport(None);
    build_render_frame_with_layout_viewport(
        editor,
        viewport_width,
        viewport_height,
        viewport_width as f32,
        viewport_height as f32,
        true,
    )
}

fn build_render_frame_with_layout_viewport(
    editor: &mut Editor,
    viewport_width: usize,
    viewport_height: usize,
    layout_width: f32,
    layout_height: f32,
    show_status: bool,
) -> RenderFrame {
    editor.refresh_inline_widget_runtime_values();
    // Before any relayout this pass can run: frame-anchored widgets resolve
    // their rects against the frame viewport, which only lines up with the
    // content space those rects are drawn in once the tile's scroll is known.
    editor.sync_layout_content_scroll();
    editor.set_layout_viewport_exact(layout_width, layout_height);
    editor.position_inline_widget_layout(layout_width);
    {
        let leaf = editor.active_leaf_mut();
        leaf.widget_viewport_width = layout_width;
        leaf.widget_viewport_height = layout_height;
    }
    let view_mode = editor.active_buffer().view_mode;
    let (_, max_h) = if view_mode == ViewMode::UiOnly {
        editor.clamp_widget_scroll_offsets()
    } else {
        // Text and widget layouts share the leaf's horizontal offset. While
        // text is visible, its cursor-visibility policy owns that offset;
        // clamping it to widget bounds here would make every frame snap back
        // before the cursor scroll is synchronized.
        editor.clamp_widget_vertical_scroll_offset()
    };
    if view_mode == ViewMode::UiOnly {
        if editor.widget_layout().is_none() {
            editor.active_leaf_mut().widget_scroll_left = 0.0;
        } else if editor.active_leaf().widget_scroll_left > max_h {
            editor.active_leaf_mut().widget_scroll_left = max_h;
        }
    }
    let (text_cell_width_scale, text_cell_height_scale) = {
        let buffer = editor.active_buffer();
        editor.text_cell_scales_for_buffer(buffer)
    };
    let text_viewport_width = text_viewport_cells(layout_width, text_cell_width_scale);
    let text_viewport_height = text_viewport_cells(layout_height, text_cell_height_scale);
    if view_mode == ViewMode::UiOnly {
        let status = active_status_content(editor, show_status);
        let status_signature = status.signature();
        let (status_cells, status_indicator) = status.build(viewport_width);

        let text_cache_key = {
            let mut hasher = DefaultHasher::new();
            editor.active_buffer().id.hash(&mut hasher);
            editor.active_buffer().revision.hash(&mut hasher);
            editor.active_buffer().mode.hash(&mut hasher);
            view_mode.hash(&mut hasher);
            viewport_width.hash(&mut hasher);
            viewport_height.hash(&mut hasher);
            status_signature.hash(&mut hasher);
            hasher.finish()
        };

        let dirty_widget_ids = editor.take_dirty_widget_ids();
        let buf = editor.active_buffer();

        return RenderFrame {
            lines: Vec::new(),
            cursor: None,
            buffer_name: buf.name.clone(),
            dirty: buf.dirty,
            status_cells,
            status_indicator,
            completion: None,
            text_cache_key,
            widget_layout_cache_key: editor.widget_layout_revision(),
            widget_content_cache_key: buf.widget_tree_revision,
            dirty_widget_ids,
            widget_layout: editor.widget_layout(),
            focused_widget_id: editor.focused_widget_id(),
            widget_scroll_top: editor.widget_scroll_top(),
            widget_scroll_left: editor.widget_scroll_left(),
            widget_layout_scroll_left: editor.widget_layout_scroll_left(),
            text_scroll_top: 0,
            text_cell_width_scale: 1.0,
            text_cell_height_scale: 1.0,
            text_gutter_cols: 0,
        };
    }

    editor.sync_text_horizontal_scroll(text_viewport_width as u16);

    let display_map = editor.active_buffer().inline_display_row_map();
    if view_mode != ViewMode::UiOnly {
        let max_scroll = display_map.len().saturating_sub(text_viewport_height);
        let buffer = editor.active_buffer_mut();
        buffer.scroll_top = buffer.scroll_top.min(max_scroll);
    }

    let region_range = editor.active_region_range();
    let sexp_range = editor.active_sexp_range();
    let eval_flash_range = editor.active_eval_flash_range();
    let (scroll_top, match_pos, cursor_row, cursor_col) = {
        let buf = editor.active_buffer();
        (
            buf.scroll_top.min(display_map.len()),
            matching_paren(&buf.lines, buf.cursor),
            buf.cursor.0,
            buf.cursor.1,
        )
    };
    let visible_display_end = (scroll_top + text_viewport_height).min(display_map.len());
    let visible_buffer_lines = (scroll_top..visible_display_end)
        .filter_map(|display_row| display_map.buffer_line_for_display_row(display_row))
        .collect::<Vec<_>>();
    let highlight_start = visible_buffer_lines.first().copied().unwrap_or(0);
    let highlight_count = visible_buffer_lines
        .last()
        .copied()
        .map(|last| last - highlight_start + 1)
        .unwrap_or(0);
    let highlight_spans =
        editor.active_highlight_spans_for_visible(highlight_start, highlight_count);
    let buf = editor.active_buffer();
    let gutter_cols = editor.line_number_gutter_cols(buf);
    let lines: Vec<Vec<Cell>> = (scroll_top..visible_display_end)
        .map(|display_row| {
            let Some(DisplayRow::Text { buffer_line: row }) = display_map.row(display_row) else {
                return line_number_gutter_cells(None, cursor_row, gutter_cols);
            };
            let content = &buf.lines[row];
            let match_col = match_pos.and_then(|(mr, mc)| if mr == row { Some(mc) } else { None });
            let row_spans = highlight_spans.get(row.saturating_sub(highlight_start));
            let row_styles = buf
                .text_styles
                .iter()
                .filter(|style| style_applies_to_row(style, row, cursor_row))
                .collect::<Vec<_>>();
            let chars: Vec<char> = content.chars().collect();
            let line_len = chars.len();
            let render_cols = if row_styles.iter().any(|style| style.full_line) {
                text_viewport_width.max(line_len + 1)
            } else {
                line_len + 1
            };
            let mut cells: Vec<Cell> = Vec::with_capacity(render_cols);
            for col in 0..render_cols {
                let mut fg = token_fg(col, row_spans);
                let mut bg = None;
                let mut bold = false;
                for style in &row_styles {
                    if style_applies_to_col(style, col) {
                        if let Some(style_fg) = style.fg {
                            fg = style_fg;
                        }
                        if let Some(style_bg) = style.bg {
                            bg = Some(style_bg);
                        }
                        if style.bold {
                            bold = true;
                        }
                    }
                }
                let in_region = in_range(row, col, region_range, line_len);
                bg = if in_range(row, col, eval_flash_range, line_len) {
                    Some(theme::BG_EVAL_FLASH())
                } else if in_range(row, col, sexp_range, line_len) {
                    Some(theme::BG_SEXP())
                } else if in_region {
                    Some(theme::BG_REGION())
                } else {
                    bg
                };
                if match_col == Some(col) {
                    bg = Some(theme::BG_MATCH_PAREN());
                    fg = theme::FG_MATCH_PAREN();
                }
                if in_region {
                    bg = Some(theme::BG_REGION());
                    fg = contrasting_text_for(theme::BG_REGION());
                }
                cells.push(Cell {
                    style: CellStyle { bg, fg, bold },
                    ch: chars.get(col).copied().unwrap_or(' '),
                });
            }
            insert_inline_widget_cells(buf, row, &mut cells);
            prepend_line_number_gutter(cells, row, cursor_row, gutter_cols)
        })
        .collect();

    // Cursor in visible-area coordinates
    let cursor_display_row = display_map
        .display_row_for_buffer_line(cursor_row)
        .unwrap_or(cursor_row);
    let cursor = if cursor_display_row >= scroll_top
        && cursor_display_row < scroll_top + text_viewport_height
    {
        Some((
            cursor_display_row - scroll_top,
            gutter_cols + buf.display_col_for_buffer_col(cursor_row, cursor_col),
        ))
    } else {
        None
    };

    // Status bar
    let status = active_status_content(editor, show_status);
    let status_signature = status.signature();
    let (status_cells, status_indicator) = status.build(viewport_width);

    let completion = build_completion(
        editor,
        cursor_display_row,
        gutter_cols + buf.display_col_for_buffer_col(cursor_row, cursor_col),
        scroll_top,
        text_cell_width_scale,
        text_cell_height_scale,
    );
    if Editor::trace_completion_enabled() {
        eprintln!(
            "{} render_kind=buffer-frame show={} viewport={}x{} scroll_top={} cursor_visible={}",
            editor.completion_debug_summary("render:buffer-frame"),
            completion.is_some(),
            viewport_width,
            viewport_height,
            scroll_top,
            cursor.is_some()
        );
    }

    let text_cache_key = {
        let mut hasher = DefaultHasher::new();
        editor.active_buffer().id.hash(&mut hasher);
        editor.active_buffer().revision.hash(&mut hasher);
        editor
            .active_buffer()
            .inline_widget_revision
            .hash(&mut hasher);
        editor.active_buffer().mode.hash(&mut hasher);
        editor.runtime().symbol_revision().hash(&mut hasher);
        viewport_width.hash(&mut hasher);
        viewport_height.hash(&mut hasher);
        text_viewport_width.hash(&mut hasher);
        text_viewport_height.hash(&mut hasher);
        text_cell_width_scale.to_bits().hash(&mut hasher);
        text_cell_height_scale.to_bits().hash(&mut hasher);
        scroll_top.hash(&mut hasher);
        gutter_cols.hash(&mut hasher);
        cursor_row.hash(&mut hasher);
        cursor_col.hash(&mut hasher);
        region_range.hash(&mut hasher);
        sexp_range.hash(&mut hasher);
        eval_flash_range.hash(&mut hasher);
        status_signature.hash(&mut hasher);
        completion
            .as_ref()
            .map(|comp| {
                (
                    comp.anchor,
                    comp.entries
                        .iter()
                        .map(|e| (&e.label, e.selected))
                        .collect::<Vec<_>>(),
                    comp.doc.as_ref().map(|(title, body)| (title, body)),
                )
            })
            .hash(&mut hasher);
        hasher.finish()
    };

    let dirty_widget_ids = editor.take_dirty_widget_ids();
    let buf = editor.active_buffer();
    let view_mode = buf.view_mode;

    // In UI-only mode, suppress buffer text (but keep everything else intact)
    let (frame_lines, frame_cursor) = match view_mode {
        ViewMode::UiOnly => (vec![], None),
        _ => (lines, cursor),
    };

    // In text-only mode, suppress widget overlay
    let (frame_widget_layout, frame_focused_id) = match view_mode {
        ViewMode::TextOnly => (None, None),
        _ => (editor.widget_layout(), editor.focused_widget_id()),
    };

    let frame_text_scroll_top = if view_mode == ViewMode::UiOnly {
        0
    } else {
        scroll_top
    };

    RenderFrame {
        lines: frame_lines,
        cursor: frame_cursor,
        buffer_name: buf.name.clone(),
        dirty: buf.dirty,
        status_cells,
        status_indicator,
        completion,
        text_cache_key,
        widget_layout_cache_key: editor.widget_layout_revision(),
        widget_content_cache_key: buf.widget_tree_revision,
        dirty_widget_ids,
        widget_layout: frame_widget_layout,
        focused_widget_id: frame_focused_id,
        widget_scroll_top: editor.widget_scroll_top()
            + inline_text_scroll_compensation(buf, scroll_top, text_cell_height_scale),
        widget_scroll_left: editor.widget_scroll_left(),
        widget_layout_scroll_left: editor.widget_layout_scroll_left(),
        text_scroll_top: frame_text_scroll_top,
        text_cell_width_scale,
        text_cell_height_scale,
        text_gutter_cols: gutter_cols,
    }
}

fn active_status_content(editor: &Editor, show_status: bool) -> StatusContent<'_> {
    // A palette the GUI draws needs no status-line echo; the TUI, which
    // never draws it, keeps the echo as its only view.
    let palette_drawn = editor.palette_is_open() && crate::widget_render::command_palette::hit_map().is_some();
    if !show_status {
        StatusContent::Hidden
    } else if let Some(prompt) = editor.minibuffer_prompt().filter(|_| !palette_drawn) {
        StatusContent::Message(Cow::Owned(format!(" {prompt}")))
    } else if let Some(prompt) = editor.prompt_text() {
        StatusContent::Message(Cow::Owned(prompt))
    } else if let Some(prompt) = editor.pending_key_prompt() {
        StatusContent::Message(Cow::Owned(format!(" {prompt}")))
    } else if let Some(msg) = &editor.minibuffer {
        StatusContent::Message(Cow::Owned(format!(" {msg}")))
    } else {
        StatusContent::Buffer {
            buffer: editor.active_buffer(),
            ui_available: editor.active_buffer_has_ui(),
            vim_status: editor.vim_status_label(),
        }
    }
}

fn style_applies_to_row(style: &BufferTextStyle, row: usize, cursor_row: usize) -> bool {
    (style.current_line && row == cursor_row) || style.line == Some(row)
}

fn style_applies_to_col(style: &BufferTextStyle, col: usize) -> bool {
    if style.full_line {
        return true;
    }
    let start = style.start.unwrap_or(0);
    let end = style.end.unwrap_or(usize::MAX);
    col >= start && col < end
}

fn text_viewport_cells(layout_extent: f32, text_cell_scale: f32) -> usize {
    let scale = text_cell_scale.max(0.001);
    (layout_extent / scale).floor().max(1.0) as usize
}

fn insert_inline_widget_cells(buffer: &Buffer, buffer_line: usize, cells: &mut Vec<Cell>) {
    let mut inserted = 0usize;
    for insertion in buffer.inline_column_insertions(buffer_line) {
        let display_col = insertion.buffer_col + inserted;
        let blanks = std::iter::repeat_with(|| Cell::plain(' ')).take(insertion.width_cells);
        cells.splice(
            display_col.min(cells.len())..display_col.min(cells.len()),
            blanks,
        );
        inserted += insertion.width_cells;
    }
}

/// The `gutter_cols` gutter cells for one display row: the 1-based number of
/// `buffer_line` right-aligned before a separating space, or blanks for a row
/// that is not buffer text. The cursor's line is drawn bright.
fn line_number_gutter_cells(
    buffer_line: Option<usize>,
    cursor_row: usize,
    gutter_cols: usize,
) -> Vec<Cell> {
    if gutter_cols == 0 {
        return Vec::new();
    }
    let current = buffer_line == Some(cursor_row);
    let style = CellStyle {
        bg: None,
        fg: if current { theme::FG() } else { theme::FG_MUTED() },
        bold: current,
    };
    let label = buffer_line
        .map(|line| format!("{:>width$} ", line + 1, width = gutter_cols - 1))
        .unwrap_or_default();
    label
        .chars()
        .chain(std::iter::repeat(' '))
        .take(gutter_cols)
        .map(|ch| Cell { style, ch })
        .collect()
}

fn prepend_line_number_gutter(
    cells: Vec<Cell>,
    buffer_line: usize,
    cursor_row: usize,
    gutter_cols: usize,
) -> Vec<Cell> {
    if gutter_cols == 0 {
        return cells;
    }
    let mut row = line_number_gutter_cells(Some(buffer_line), cursor_row, gutter_cols);
    row.extend(cells);
    row
}

// ── Tiled frame builder ──────────────────────────────────────────────────────

/// Build a `TiledRenderFrame` from the current tile tree.
///
/// Each tile leaf gets its own `RenderFrame` rendered into its sub-rect.
/// The active tile uses full editor state (highlights, completion, etc.);
/// non-active tiles get simpler text-only rendering.
/// Build a tiled render frame.
/// `cell_borders`: if true, subtract 1-cell borders from each tile's content area (TUI).
///                 if false, content fills the full tile (Metal — borders are pixel lines).
pub fn build_tiled_render_frame(
    editor: &mut Editor,
    total_width: usize,
    total_height: usize,
) -> TiledRenderFrame {
    build_tiled_render_frame_impl(editor, total_width, total_height, true)
}

pub fn build_tiled_render_frame_borderless(
    editor: &mut Editor,
    total_width: usize,
    total_height: usize,
) -> TiledRenderFrame {
    build_tiled_render_frame_impl(editor, total_width, total_height, false)
}

/// Restore per-tile widget dirtiness when a tiled frame could not be presented.
///
/// Frame construction transfers these IDs out of the editor so the renderer can
/// update retained widget runs exactly once. If the platform has no drawable,
/// the transfer must be rolled back or a later clean frame can reuse stale GPU
/// scene data indefinitely.
pub fn requeue_unpresented_tiled_frame(editor: &mut Editor, tiled_frame: &TiledRenderFrame) {
    let mut restored_any = false;
    for tile in &tiled_frame.tiles {
        if tile.frame.dirty_widget_ids.is_empty() {
            continue;
        }
        let Some(leaf) = editor.tile_root.find_leaf_mut(tile.tile_id) else {
            continue;
        };
        for &widget_id in &tile.frame.dirty_widget_ids {
            if !leaf.dirty_widget_ids.contains(&widget_id) {
                leaf.dirty_widget_ids.push(widget_id);
            }
        }
        leaf.cached_inactive_frame = None;
        restored_any = true;
    }
    if restored_any {
        editor.mark_needs_redraw();
    }
}

fn metal_content_cells(logical_extent: f32) -> usize {
    logical_extent.max(0.0).floor() as usize
}

fn metal_tile_inner_extents(
    rect: Rect,
    show_status: bool,
    show_border: bool,
    border_width_px: f32,
    cell_w: f32,
    cell_h: f32,
) -> (f32, f32) {
    let tile_width_px = rect.width.max(0.0) * cell_w.max(1.0);
    let tile_height_px = rect.height.max(0.0) * cell_h.max(1.0);
    // `border_width_px` is authored in the 2x design-pixel space, and every
    // consumer that puts it on screen scales it: both backends draw the border
    // at `ui_design_px(border_width_px)`, and `tile_content_border_insets` maps
    // pointer coordinates through the same scale. Laying widgets out against
    // the raw value made this the one derivation that disagreed, so on any
    // window scale other than the 2.0 reference the layout viewport differed
    // from the one input routing computes (`metal_tile_content_viewport`) —
    // and every routed event then re-laid the tree out for one viewport while
    // the next frame re-laid it out for the other. See eseq-pzp.
    let border_inset_px = if show_border {
        crate::widget_render::ui_design_px(border_width_px)
            .max(0.0)
            .min(tile_width_px * 0.5)
            .min(tile_height_px * 0.5)
    } else {
        0.0
    };
    let content_width = rect.width - (border_inset_px * 2.0 / cell_w.max(1.0));
    let content_height = rect.height
        - (border_inset_px * 2.0 / cell_h.max(1.0))
        - if show_status { 1.0 } else { 0.0 };
    (content_width.max(0.0), content_height.max(0.0))
}

fn metal_tile_inner_cells(
    rect: Rect,
    show_status: bool,
    show_border: bool,
    border_width_px: f32,
    cell_w: f32,
    cell_h: f32,
) -> (usize, usize) {
    let (content_width, content_height) = metal_tile_inner_extents(
        rect,
        show_status,
        show_border,
        border_width_px,
        cell_w,
        cell_h,
    );
    (
        metal_content_cells(content_width),
        metal_content_cells(content_height),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        build_tiled_render_frame_borderless, metal_content_cells, metal_tile_inner_cells,
        metal_tile_inner_extents,
    };
    use crate::editor::{Editor, EditorConfig, ViewMode};
    use crate::layout::Rect;
    use crate::runtime::Runtime;

    #[test]
    fn metal_content_cells_never_round_fractional_tiles_up() {
        assert_eq!(metal_content_cells(120.0), 120);
        assert_eq!(metal_content_cells(120.49), 120);
        assert_eq!(metal_content_cells(120.99), 120);
    }

    #[test]
    fn narrow_status_row_ellipsizes_buffer_name_before_the_mode_chip() {
        let text = |cells: &[crate::backend::Cell]| cells.iter().map(|c| c.ch).collect::<String>();
        let cells_of = |s: &str| {
            let mut v = Vec::new();
            super::push_status_text(&mut v, s, crate::theme::STATUS_FG(), None, false);
            v
        };
        let row = super::join_status_sections(
            cells_of(" *expr node 1 · slot 2*"),
            cells_of(" text-mode   1:1 "),
            30,
        );
        assert_eq!(text(&row), " *expr node … text-mode   1:1 ");
        // Too narrow for the whole right section: its tail, still spaced.
        let row = super::join_status_sections(
            cells_of(" *expr node 1 · slot 2*"),
            cells_of(" text-mode   1:1 "),
            24,
        );
        assert_eq!(text(&row), " *expr node 1 ·…   1:1  ");
        // A row with room is unchanged: name, gap, then the right section.
        let row = super::join_status_sections(cells_of(" *seq*"), cells_of(" m  1:1 "), 20);
        assert_eq!(text(&row), " *seq*       m  1:1 ");
    }

    #[test]
    fn metal_content_cells_clamps_negative_extents() {
        assert_eq!(metal_content_cells(-0.25), 0);
    }

    #[test]
    fn metal_tile_inner_cells_subtracts_pixel_border_from_fill_width() {
        let (cols, rows) = metal_tile_inner_cells(
            Rect {
                col: 0.0,
                row: 0.0,
                width: 100.0,
                height: 10.0,
            },
            false,
            true,
            2.0,
            10.0,
            20.0,
        );

        assert_eq!(cols, 99);
        assert_eq!(rows, 9);
    }

    #[test]
    fn metal_tile_inner_cells_reserves_status_after_border_inset() {
        let (cols, rows) = metal_tile_inner_cells(
            Rect {
                col: 0.0,
                row: 0.0,
                width: 100.0,
                height: 10.0,
            },
            true,
            true,
            2.0,
            10.0,
            20.0,
        );

        assert_eq!(cols, 99);
        assert_eq!(rows, 8);
    }

    #[test]
    fn metal_tile_inner_extents_preserve_fractional_fill_space() {
        let (cols, rows) = metal_tile_inner_extents(
            Rect {
                col: 0.0,
                row: 0.0,
                width: 100.0,
                height: 10.0,
            },
            false,
            true,
            2.0,
            10.0,
            20.0,
        );

        assert_eq!(cols, 99.6);
        assert_eq!(rows, 9.8);
    }

    #[test]
    fn metal_tiled_fill_root_uses_fractional_content_height() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor
            .runtime_mut()
            .eval_str(r#"(effect (box :width :fill :height :fill :background-color :black))"#)
            .unwrap();
        editor.refresh_runtime_side_effects();
        editor.active_buffer_mut().view_mode = ViewMode::UiOnly;
        editor.active_leaf_mut().show_status = false;
        editor.active_leaf_mut().show_border = true;
        editor.active_leaf_mut().border_width_px = 0.25;

        let frame = build_tiled_render_frame_borderless(&mut editor, 20, 9);
        let layout = frame.tiles[0]
            .frame
            .widget_layout
            .as_ref()
            .expect("fill box should produce a widget layout");

        assert_eq!(layout.rect.height, 7.5);
    }

    #[test]
    fn cached_active_ui_frame_preserves_paint_only_dirty_widget_ids() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor
            .runtime_mut()
            .eval_str("(effect (box :width :fill :height :fill))")
            .unwrap();
        editor.refresh_runtime_side_effects();
        editor.active_buffer_mut().view_mode = ViewMode::UiOnly;

        let _ = build_tiled_render_frame_borderless(&mut editor, 20, 9);
        assert!(editor.active_leaf().cached_inactive_frame.is_some());
        editor.active_leaf_mut().dirty_widget_ids.push(42);

        let frame = build_tiled_render_frame_borderless(&mut editor, 20, 9);
        assert_eq!(frame.tiles[0].frame.dirty_widget_ids, vec![42]);
        assert!(editor.active_leaf().cached_inactive_frame.is_some());
    }

    #[test]
    fn hidden_status_rows_stay_empty_and_refresh_when_shown() {
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.runtime_mut().eval_str("(effect (box :width :fill :height :fill))").unwrap();
        editor.refresh_runtime_side_effects();
        editor.active_buffer_mut().view_mode = ViewMode::UiOnly;
        let inactive_tile = editor.split_active_tile(crate::tile::SplitDir::Vertical, 0).unwrap();
        editor.active_leaf_mut().show_status = false;
        editor.tile_root.find_leaf_mut(inactive_tile).unwrap().show_status = false;

        let hidden = build_tiled_render_frame_borderless(&mut editor, 80, 20);
        assert_eq!(hidden.tiles.len(), 2);
        for tile in &hidden.tiles {
            assert!(!tile.show_status);
            assert!(tile.frame.status_cells.is_empty());
            assert!(tile.frame.status_indicator.toggle_cols.is_none());
        }
        let revision = editor.active_leaf().cached_inactive_frame.as_ref().unwrap().0.frame_state_revision;
        editor.minibuffer = Some("status changed while hidden".to_string());
        let still_hidden = build_tiled_render_frame_borderless(&mut editor, 80, 20);
        assert!(still_hidden.tiles.iter().all(|tile| tile.frame.status_cells.is_empty()));
        assert_eq!(editor.active_leaf().cached_inactive_frame.as_ref().unwrap().0.frame_state_revision, revision);

        editor.active_leaf_mut().show_status = true;
        let shown = build_tiled_render_frame_borderless(&mut editor, 80, 20);
        let active = shown.tiles.iter().find(|tile| tile.is_active).unwrap();
        assert!(active.show_status);
        assert!(active.frame.status_cells.iter().map(|cell| cell.ch).collect::<String>()
            .contains("status changed while hidden"));

        editor.minibuffer = None;
        editor.tile_root.find_leaf_mut(inactive_tile).unwrap().show_status = true;
        let visible = build_tiled_render_frame_borderless(&mut editor, 80, 20);
        assert!(visible.tiles.iter().all(|tile| tile.frame.status_indicator.toggle_cols.is_some()));
        editor.active_buffer_mut().read_only = true;
        editor.active_buffer_mut().cursor = (1, 3);
        let changed = build_tiled_render_frame_borderless(&mut editor, 80, 20);
        for (before, after) in visible.tiles.iter().zip(&changed.tiles) {
            assert_ne!(before.frame.text_cache_key, after.frame.text_cache_key);
            assert_ne!(
                before.frame.status_cells.iter().map(|cell| cell.ch).collect::<String>(),
                after.frame.status_cells.iter().map(|cell| cell.ch).collect::<String>(),
            );
        }
    }

    #[test]
    fn cached_active_ui_frame_flushes_deferred_layout_before_cache_lookup() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor
            .runtime_mut()
            .eval_str("(effect (box :width :fill :height :fill))")
            .unwrap();
        editor.refresh_runtime_side_effects();
        editor.active_buffer_mut().view_mode = ViewMode::UiOnly;

        let _ = build_tiled_render_frame_borderless(&mut editor, 20, 9);
        let initial_revision = editor.widget_layout_revision();
        assert!(editor.active_leaf().cached_inactive_frame.is_some());

        editor.runtime_mut().invalidate_layout_deferred();
        let frame = build_tiled_render_frame_borderless(&mut editor, 20, 9);

        assert!(
            editor.widget_layout_revision() > initial_revision,
            "deferred widget layout must settle before an otherwise matching UI frame is reused"
        );
        assert_eq!(
            frame.tiles[0].frame.widget_layout_cache_key,
            editor.widget_layout_revision(),
        );
    }

    #[test]
    fn cached_active_ui_frame_tracks_widget_focus_changes() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor
            .runtime_mut()
            .eval_str(
                r#"
                  (effect
                    (v-stack
                      (number-picker :key "picker-a" :value 1 :min 0 :max 9
                                     :decimals 0 :width 8 :height 1.4)
                      (number-picker :key "picker-b" :value 2 :min 0 :max 9
                                     :decimals 0 :width 8 :height 1.4)))
                "#,
            )
            .unwrap();
        editor.refresh_runtime_side_effects();
        editor.active_buffer_mut().view_mode = ViewMode::UiOnly;

        let initial = build_tiled_render_frame_borderless(&mut editor, 30, 9);
        assert_eq!(initial.tiles[0].frame.focused_widget_id, None);
        assert!(editor.active_leaf().cached_inactive_frame.is_some());

        assert!(editor.focus_widget_by_stable_key("picker-a", Some("number-picker")));
        let picker_a = editor.focused_widget_id().expect("picker-a focused");
        let focused = build_tiled_render_frame_borderless(&mut editor, 30, 9);
        assert_eq!(
            focused.tiles[0].frame.focused_widget_id,
            Some(picker_a),
            "frame cache must rebuild when a widget gains focus"
        );

        assert!(editor.focus_widget_by_stable_key("picker-b", Some("number-picker")));
        let picker_b = editor.focused_widget_id().expect("picker-b focused");
        assert_ne!(picker_a, picker_b);
        let moved = build_tiled_render_frame_borderless(&mut editor, 30, 9);
        assert_eq!(
            moved.tiles[0].frame.focused_widget_id,
            Some(picker_b),
            "frame cache must rebuild when focus moves to another widget"
        );

        editor.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Esc,
            crossterm::event::KeyModifiers::NONE,
        ));
        assert_eq!(editor.focused_widget_id(), None);
        let blurred = build_tiled_render_frame_borderless(&mut editor, 30, 9);
        assert_eq!(
            blurred.tiles[0].frame.focused_widget_id, None,
            "frame cache must rebuild when the focused widget blurs"
        );
    }

    #[test]
    fn cached_active_ui_frame_tracks_widget_viewport_scroll() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        editor
            .runtime_mut()
            .eval_str("(effect (box :width 40 :height 30))")
            .unwrap();
        editor.refresh_runtime_side_effects();
        editor.active_buffer_mut().view_mode = ViewMode::UiOnly;

        let initial = build_tiled_render_frame_borderless(&mut editor, 20, 9);
        assert_eq!(initial.tiles[0].frame.widget_scroll_top, 0.0);
        assert_eq!(initial.tiles[0].frame.widget_scroll_left, 0.0);
        assert!(editor.active_leaf().cached_inactive_frame.is_some());

        editor.active_leaf_mut().widget_scroll_top = 4.5;
        editor.active_leaf_mut().widget_scroll_left = 7.25;
        let scrolled = build_tiled_render_frame_borderless(&mut editor, 20, 9);

        assert_eq!(scrolled.tiles[0].frame.widget_scroll_top, 4.5);
        assert_eq!(scrolled.tiles[0].frame.widget_scroll_left, 7.25);
    }

    #[test]
    fn text_buffer_background_tracks_view_mode_and_theme_in_all_tiles() {
        use crate::{backend::Color, theme, tile::SplitDir};

        let restore = theme::current();
        theme::set_current(theme::default_theme());
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.active_buffer_mut().set_text("(def answer 42)");
        editor.active_buffer_mut().view_mode = ViewMode::TextOnly;
        let authored = Color::rgba(0.2, 0.3, 0.4, 1.0);
        editor.active_leaf_mut().background_color = Some(authored);
        editor.active_leaf_mut().background_color_name = Some("buffer-bg".into());
        editor.split_active_tile(SplitDir::Vertical, 0).unwrap();

        // Without an override, the sequencer surface and an ordinary pane
        // retain their distinct fallback paths.
        let assert_fallback = |frame: &crate::backend::TiledRenderFrame| {
            let active = frame.tiles.iter().find(|tile| tile.is_active).unwrap();
            assert_eq!(active.background_color, Some(authored));
            assert_eq!(active.background_color_name.as_deref(), Some("buffer-bg"));
            let inactive = frame.tiles.iter().find(|tile| !tile.is_active).unwrap();
            assert_eq!(inactive.background_color, None);
            assert_eq!(inactive.background_color_name, None);
        };
        assert_fallback(&build_tiled_render_frame_borderless(&mut editor, 80, 20));

        editor.runtime_mut().eval_str(include_str!(
            "../../../../content/ui/themes/mac-osx-rune.lisp"
        )).unwrap();
        editor.refresh_runtime_side_effects();
        assert_eq!(theme::named_color("text-buffer-bg"), Some(Color::rgba(0.76, 0.78, 0.80, 1.0)));

        for mode in [ViewMode::TextOnly, ViewMode::Both] {
            editor.active_buffer_mut().view_mode = mode;
            let frame = build_tiled_render_frame_borderless(&mut editor, 80, 20);
            assert_eq!(frame.tiles.len(), 2);
            for tile in &frame.tiles {
                assert_eq!(tile.background_color, Some(theme::TEXT_BUFFER_BG()));
                assert_eq!(tile.background_color_name.as_deref(), Some("text-buffer-bg"));
                assert!(!tile.frame.lines.is_empty());
            }
        }

        editor.active_buffer_mut().view_mode = ViewMode::UiOnly;
        assert_fallback(&build_tiled_render_frame_borderless(&mut editor, 80, 20));
        editor.active_buffer_mut().view_mode = ViewMode::TextOnly;

        // The normal reactive theme path must update an already visible pane.
        editor.runtime_mut().eval_str(
            "(apply-theme (dict :text-buffer-bg '(0.8 0.82 0.84)))"
        ).unwrap();
        editor.refresh_runtime_side_effects();
        let frame = build_tiled_render_frame_borderless(&mut editor, 80, 20);
        assert!(frame.tiles.iter().all(|tile|
            tile.background_color == Some(Color::rgba(0.8, 0.82, 0.84, 1.0))));

        // Switching to another complete theme clears Rune's override.
        editor.runtime_mut().eval_str(include_str!(
            "../../../../content/ui/themes/mac-osx-haze.lisp"
        )).unwrap();
        editor.refresh_runtime_side_effects();
        assert_eq!(theme::TEXT_BUFFER_BG().a, 0.0);
        assert_fallback(&build_tiled_render_frame_borderless(&mut editor, 80, 20));
        theme::set_current(restore);
    }

    #[test]
    fn text_zoom_increases_text_only_rows_without_moving_statusline_grid() {
        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, EditorConfig::default());
        let source = (0..30)
            .map(|line| format!("line-{line:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        editor.active_buffer_mut().set_text(&source);
        editor.active_buffer_mut().view_mode = ViewMode::TextOnly;
        editor.active_leaf_mut().show_border = false;
        editor.set_text_zoom(1.0).unwrap();

        let unzoomed = build_tiled_render_frame_borderless(&mut editor, 20, 9);
        let unzoomed_rows = unzoomed.tiles[0].frame.lines.len();

        editor.set_text_zoom(0.5).unwrap();

        let frame = build_tiled_render_frame_borderless(&mut editor, 20, 9);
        let tile = &frame.tiles[0];

        assert!(tile.show_status);
        assert_eq!(tile.frame.status_cells.len(), 20);
        assert_eq!(tile.frame.lines.len(), unzoomed_rows * 2);
        assert_eq!(tile.frame.text_cell_height_scale, 0.5);
    }
}

fn build_tiled_render_frame_impl(
    editor: &mut Editor,
    total_width: usize,
    total_height: usize,
    cell_borders: bool,
) -> TiledRenderFrame {
    // Ensure cached rects are up to date, then reuse them.
    editor.update_tile_rects(total_width as u16, total_height as u16);
    editor.sync_reactive_bindings_for_visible_layouts();
    // Widget input can defer layout until frame construction. Settle that work
    // before snapshotting tile revisions or consulting the frame cache: the
    // new layout may contain measurements required by the current widget
    // state (for example proportional-text caret geometry in the patcher).
    editor.runtime_mut().flush_deferred_layout_invalidation();
    let layout_width = editor.runtime().layout_cols_exact();
    editor.position_inline_widget_layout(layout_width);
    editor.sync_layout_to_active_leaf();
    let dirty_widget_ids = editor.take_dirty_widget_ids();
    if !dirty_widget_ids.is_empty() {
        let tile_ids = editor.tile_root.leaf_ids();
        for tile_id in tile_ids {
            let matching_dirty_ids = {
                let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) else {
                    continue;
                };
                let Some(index) = leaf.layout_index() else {
                    continue;
                };
                dirty_widget_ids
                    .iter()
                    .copied()
                    .filter(|widget_id| index.widget_ids.contains(widget_id))
                    .collect::<Vec<_>>()
            };
            if matching_dirty_ids.is_empty() {
                continue;
            }
            if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
                for widget_id in matching_dirty_ids {
                    if !leaf.dirty_widget_ids.contains(&widget_id) {
                        leaf.dirty_widget_ids.push(widget_id);
                    }
                }
            }
        }
    }
    let tile_rects: Vec<_> = editor.tile_rects().to_vec();
    let active_tile = editor.active_tile;
    let (cell_w, cell_h) = editor.layout_cell_dims();

    let buf = editor.active_buffer();
    let (cursor_row, cursor_col) = buf.cursor;
    let scroll_top = buf.scroll_top;
    let text_visible = buf.view_mode != ViewMode::UiOnly;
    let completion = if text_visible {
        let (text_cell_width_scale, text_cell_height_scale) = {
            let buffer = editor.active_buffer();
            editor.text_cell_scales_for_buffer(buffer)
        };
        build_completion(
            editor,
            cursor_row,
            cursor_col,
            scroll_top,
            text_cell_width_scale,
            text_cell_height_scale,
        )
    } else {
        None
    };
    if Editor::trace_completion_enabled() {
        let show = completion.is_some();
        eprintln!(
            "{} render_kind=tiled-global show={} cursor_row={} cursor_col={} scroll_top={}",
            editor.completion_debug_summary("render:tiled-global"),
            show,
            cursor_row,
            cursor_col,
            scroll_top
        );
    }

    // Resolve this per frame, without changing the leaf's authored surface:
    // switching back to UI-only must restore the tile's original background.
    let text_buffer_bg = theme::TEXT_BUFFER_BG();

    // Pre-collect per-tile metadata to avoid borrow conflicts
    let tile_info: Vec<_> = tile_rects
        .iter()
        .map(|(tile_id, rect)| {
            let leaf = editor.tile_root.find_leaf(*tile_id).unwrap();
            let buf = &editor.buffers[leaf.buffer_idx];
            let body_rect = tile_body_rect(*rect, !leaf.tabs.is_empty());
            let content_rect = leaf.content_body_rect(*rect);
            let tabs = tile_tab_layouts_with_hover(
                *rect,
                &leaf.tabs,
                leaf.selected_tab,
                editor.hovered_tab_for_tile(*tile_id),
            );
            let show_status = editor
                .tile_effective_show_status(*tile_id)
                .unwrap_or(leaf.show_status);
            let (text_cell_width_scale, text_cell_height_scale) =
                editor.text_cell_scales_for_buffer(buf);
            let text_background = buf.view_mode != ViewMode::UiOnly && text_buffer_bg.a > 0.0;
            (
                *tile_id,
                *rect,
                body_rect,
                content_rect,
                tabs,
                leaf.buffer_idx,
                show_status,
                leaf.show_border,
                leaf.border_width_px,
                leaf.border_radius_px,
                if text_background { Some(text_buffer_bg) } else { leaf.background_color },
                if text_background {
                    Some("text-buffer-bg".to_string())
                } else {
                    leaf.background_color_name.clone()
                },
                leaf.focused_widget_id,
                if buf.inline_code_widgets().is_empty() {
                    leaf.widget_scroll_top
                } else {
                    0.0
                },
                leaf.widget_scroll_left,
                leaf.layout_revision,
                leaf.cached_layout.clone(),
                leaf.dirty_widget_ids.clone(),
                buf.id,
                buf.revision,
                buf.widget_tree_revision,
                buf.scroll_top,
                buf.view_mode,
                text_cell_width_scale,
                text_cell_height_scale,
                leaf.cached_inactive_frame.clone(),
            )
        })
        .collect();

    // Only compute symbols if we actually need to rebuild an inactive tile
    let mut symbols: Option<std::rc::Rc<Vec<String>>> = None;
    let mut tiles = Vec::with_capacity(tile_info.len());

    for (
        tile_id,
        rect,
        body_rect,
        content_rect,
        tabs,
        buffer_idx,
        show_status,
        show_border,
        border_width_px,
        border_radius_px,
        background_color,
        background_color_name,
        focused_widget_id,
        widget_scroll_top,
        widget_scroll_left,
        layout_revision,
        cached_layout,
        dirty_widget_ids,
        buffer_id,
        buffer_revision,
        widget_tree_revision,
        buffer_scroll_top,
        view_mode,
        text_cell_width_scale,
        text_cell_height_scale,
        cached_frame,
    ) in tile_info
    {
        let is_active = tile_id == active_tile;
        let inspect_status_message = editor
            .tile_inspect_status_message(tile_id)
            .map(str::to_string);
        let inspect_overlay =
            editor
                .tile_inspect_overlay_rect(tile_id)
                .map(|rect| InspectOverlay {
                    rect,
                    fill: theme::INSPECT_OVERLAY_FILL(),
                    border: theme::INSPECT_OVERLAY_BORDER(),
                });

        // Compute inner dimensions
        let inner_width;
        let inner_height;
        let inner_width_exact;
        let inner_height_exact;
        if cell_borders {
            // TUI: subtract 1-cell borders on each side
            inner_width = (content_rect.width.round() as usize).saturating_sub(2);
            inner_height = if show_status {
                (content_rect.height.round() as usize).saturating_sub(3) // border top/bottom + status
            } else {
                (content_rect.height.round() as usize).saturating_sub(2) // border top/bottom
            };
            inner_width_exact = inner_width as f32;
            inner_height_exact = inner_height as f32;
        } else {
            // Metal tile rects can be fractional because margins/splits are
            // stored in logical cell units, and the Metal backend clips content
            // inside pixel borders. Lay widgets out to the same inset content
            // rect so :width :fill children do not clip their right edge.
            let (cols_exact, rows_exact) = metal_tile_inner_extents(
                content_rect,
                show_status,
                show_border,
                border_width_px,
                cell_w,
                cell_h,
            );
            let (cols, rows) = metal_tile_inner_cells(
                content_rect,
                show_status,
                show_border,
                border_width_px,
                cell_w,
                cell_h,
            );
            inner_width = cols;
            inner_height = rows;
            inner_width_exact = cols_exact;
            inner_height_exact = rows_exact;
        }

        if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
            leaf.widget_viewport_width = inner_width_exact;
            leaf.widget_viewport_height = inner_height_exact;
        }

        let status_signature = if !show_status {
            StatusContent::Hidden.signature()
        } else if is_active {
            active_status_content(editor, true).signature()
        } else {
            let buffer = &editor.buffers[buffer_idx];
            StatusContent::Buffer {
                buffer,
                ui_available: buffer.widget_tree.is_some() || cached_layout.is_some(),
                vim_status: None,
            }.signature()
        };
        let frame_state_revision = {
            let mut hasher = DefaultHasher::new();
            buffer_revision.hash(&mut hasher);
            editor.buffers[buffer_idx].name.hash(&mut hasher);
            editor.buffers[buffer_idx].dirty.hash(&mut hasher);
            status_signature.hash(&mut hasher);
            if view_mode != ViewMode::UiOnly {
                editor.buffers[buffer_idx].mode.hash(&mut hasher);
                editor.runtime().symbol_revision().hash(&mut hasher);
            }
            hasher.finish()
        };
        let frame_key = TileFrameCacheKey {
            buffer_id,
            frame_state_revision,
            widget_tree_revision,
            layout_revision,
            text_scroll_top: buffer_scroll_top,
            widget_scroll_top_bits: widget_scroll_top.to_bits(),
            widget_scroll_left_bits: widget_scroll_left.to_bits(),
            viewport_width: inner_width,
            viewport_height: inner_height,
            exact_viewport_width_bits: inner_width_exact.to_bits(),
            exact_viewport_height_bits: inner_height_exact.to_bits(),
            text_cell_width_scale_bits: text_cell_width_scale.to_bits(),
            text_cell_height_scale_bits: text_cell_height_scale.to_bits(),
            view_mode,
            focused_widget_id,
        };
        let cached = cached_frame
            .as_ref()
            .filter(|_| inspect_status_message.is_none())
            .filter(|(key, _)| *key == frame_key)
            .map(|(_, frame)| frame.clone());

        if is_active {
            // Active and inactive tiles use the same full-frame geometry
            // derivation, so frame-anchored widgets survive active-tile
            // changes and resize without shifting coordinate systems.
            editor.set_layout_frame_viewport(editor.tile_layout_frame_viewport(tile_id));
            // Active tile: use full build_render_frame for highlights/cursor, but
            // completion is rendered once globally by the tiled backend.
            let cacheable_ui_frame =
                view_mode == ViewMode::UiOnly && inspect_status_message.is_none();
            let mut frame = if cacheable_ui_frame {
                cached.unwrap_or_else(|| {
                    build_render_frame_with_layout_viewport(
                        editor,
                        inner_width,
                        inner_height,
                        inner_width_exact,
                        inner_height_exact,
                        show_status,
                    )
                })
            } else {
                build_render_frame_with_layout_viewport(
                    editor,
                    inner_width,
                    inner_height,
                    inner_width_exact,
                    inner_height_exact,
                    show_status,
                )
            };
            if let Some(message) = inspect_status_message.as_deref().filter(|_| show_status) {
                let (status_cells, status_indicator) =
                    build_message_status_row(&format!(" {message}"), inner_width);
                frame.status_cells = status_cells;
                frame.status_indicator = status_indicator;
            }
            frame.completion = None;
            frame.dirty_widget_ids = dirty_widget_ids.clone();
            if Editor::trace_completion_enabled() {
                eprintln!(
                    "{} render_kind=active-tile frame_show={} tile_id={} inner={}x{}",
                    editor.completion_debug_summary("render:active-tile"),
                    frame.completion.is_some(),
                    tile_id,
                    inner_width,
                    inner_height
                );
            }
            if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
                leaf.dirty_widget_ids.clear();
                if cacheable_ui_frame {
                    let mut clean_frame = frame.clone();
                    clean_frame.dirty_widget_ids.clear();
                    leaf.cached_inactive_frame = Some((frame_key, clean_frame));
                }
            }
            tiles.push(TileFrame {
                tile_id,
                rect,
                body_rect,
                header_rows: (content_rect.row - body_rect.row).max(0.0),
                footer_rows: (body_rect.height - content_rect.height
                    - (content_rect.row - body_rect.row))
                    .max(0.0),
                tabs,
                is_active: true,
                show_status,
                show_border,
                border_width_px,
                border_radius_px,
                background_color,
                background_color_name,
                inspect_overlay,
                host_chrome: None,
                frame,
            });
        } else {
            // Inactive tile: reuse cached frame if content is unchanged
            let mut frame = if let Some(frame) = cached {
                frame
            } else {
                let syms = if view_mode == ViewMode::UiOnly {
                    None
                } else {
                    Some(
                        symbols
                            .get_or_insert_with(|| editor.runtime_mut().completion_symbols())
                            .as_slice(),
                    )
                };
                let frame = build_inactive_tile_frame_from_parts(
                    &editor.buffers[buffer_idx],
                    focused_widget_id,
                    widget_scroll_top,
                    widget_scroll_left,
                    layout_revision,
                    cached_layout,
                    dirty_widget_ids.clone(),
                    syms,
                    editor.runtime().symbol_revision(),
                    inner_width,
                    inner_height,
                    text_cell_width_scale,
                    text_cell_height_scale,
                    editor.line_number_gutter_cols(&editor.buffers[buffer_idx]),
                    show_status,
                );
                // Cache for next frame
                if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
                    leaf.dirty_widget_ids.clear();
                    if inspect_status_message.is_none() {
                        let mut clean_frame = frame.clone();
                        clean_frame.dirty_widget_ids.clear();
                        leaf.cached_inactive_frame = Some((frame_key, clean_frame));
                    }
                }
                frame
            };
            if let Some(message) = inspect_status_message.as_deref().filter(|_| show_status) {
                let (status_cells, status_indicator) =
                    build_message_status_row(&format!(" {message}"), inner_width);
                frame.status_cells = status_cells;
                frame.status_indicator = status_indicator;
            }
            frame.dirty_widget_ids = dirty_widget_ids.clone();
            if let Some(leaf) = editor.tile_root.find_leaf_mut(tile_id) {
                leaf.dirty_widget_ids.clear();
            }
            let frame = apply_view_mode(frame, editor.buffers[buffer_idx].view_mode);
            tiles.push(TileFrame {
                tile_id,
                rect,
                body_rect,
                header_rows: (content_rect.row - body_rect.row).max(0.0),
                footer_rows: (body_rect.height - content_rect.height
                    - (content_rect.row - body_rect.row))
                    .max(0.0),
                tabs,
                is_active: false,
                show_status,
                show_border,
                border_width_px,
                border_radius_px,
                background_color,
                background_color_name,
                inspect_overlay,
                host_chrome: None,
                frame,
            });
        }
    }

    // A docked band draws after its host: hand it the host's chrome so the
    // backend can round the band to the host's corners.
    for idx in 0..tiles.len() {
        let Some(host) = editor.tile_root.footer_host(tiles[idx].tile_id) else {
            continue;
        };
        let Some(host_tile) = tiles.iter().find(|tile| tile.tile_id == host) else {
            continue;
        };
        let chrome = HostChrome {
            body_rect: host_tile.body_rect,
            is_active: host_tile.is_active,
            show_border: host_tile.show_border,
            border_width_px: host_tile.border_width_px,
            border_radius_px: host_tile.border_radius_px,
            background_color: host_tile.background_color,
            background_color_name: host_tile.background_color_name.clone(),
        };
        tiles[idx].host_chrome = Some(chrome);
    }

    editor.drain_pending_preview_scrolls();
    editor.flush_pending_scroll_group_reveals(&mut tiles);
    let (cell_w, cell_h) = editor.runtime().layout_cell_dims();
    let offscreen_jobs = editor.plan_offscreen_surface_jobs(
        &tiles,
        [cell_w.max(1.0), cell_h.max(1.0)],
    );
    let toast = editor.toast_frame();
    editor.set_toast_placement(
        toast
            .as_ref()
            .and_then(|toast| crate::backend::toast_placement(toast, total_width, total_height)),
    );
    TiledRenderFrame {
        tiles,
        completion,
        toast,
        titlebar_tile: editor.tile_root.titlebar_id(),
        overlay_tile: editor.tile_root.overlay_id(),
        tile_drop_preview: editor.tile_drop_preview_rect(),
        tile_drag_ghost: editor.tile_drag_ghost_tab(),
        palette: editor.palette_frame(),
        offscreen_jobs,
    }
}

/// Build a standalone, overlay-free [`RenderFrame`] for an offscreen buffer
/// preview snapshot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_offscreen_buffer_frame(
    buffer: &Buffer,
    widget_scroll_top: f32,
    widget_scroll_left: f32,
    layout_revision: u64,
    cached_layout: Option<std::sync::Arc<crate::layout::LayoutNode>>,
    viewport_width: usize,
    viewport_height: usize,
    text_cell_width_scale: f32,
    text_cell_height_scale: f32,
    gutter_cols: usize,
) -> RenderFrame {
    let frame = build_inactive_tile_frame_from_parts(
        buffer,
        None,
        widget_scroll_top,
        widget_scroll_left,
        layout_revision,
        cached_layout,
        Vec::new(),
        None,
        0,
        viewport_width,
        viewport_height,
        text_cell_width_scale,
        text_cell_height_scale,
        gutter_cols,
        false,
    );
    apply_view_mode(frame, buffer.view_mode)
}

/// Build a simple RenderFrame for an inactive (non-focused) tile.
fn build_inactive_tile_frame_from_parts(
    buffer: &Buffer,
    focused_widget_id: Option<u64>,
    widget_scroll_top: f32,
    widget_scroll_left: f32,
    layout_revision: u64,
    cached_layout: Option<std::sync::Arc<crate::layout::LayoutNode>>,
    dirty_widget_ids: Vec<u64>,
    symbols: Option<&[String]>,
    symbol_revision: u64,
    viewport_width: usize,
    viewport_height: usize,
    text_cell_width_scale: f32,
    text_cell_height_scale: f32,
    gutter_cols: usize,
    show_status: bool,
) -> RenderFrame {
    let display_map = buffer.inline_display_row_map();
    let scroll_top = buffer.scroll_top.min(display_map.len());
    let (cursor_row, cursor_col) = buffer.cursor;
    let text_viewport_width = text_viewport_cells(viewport_width as f32, text_cell_width_scale);
    let text_viewport_height = text_viewport_cells(viewport_height as f32, text_cell_height_scale);
    let cached_layout = cached_layout.map(|layout| {
        crate::editor::positioned_inline_layout_for_buffer(
            buffer,
            layout,
            viewport_width as f32,
            text_cell_width_scale,
            text_cell_height_scale,
        )
    });

    let status = if show_status {
        StatusContent::Buffer {
            buffer,
            ui_available: buffer.widget_tree.is_some() || cached_layout.is_some(),
            vim_status: None,
        }
    } else {
        StatusContent::Hidden
    };
    let status_signature = status.signature();
    let (status_cells, status_indicator) = status.build(viewport_width);

    let text_cache_key = {
        let mut hasher = DefaultHasher::new();
        buffer.id.hash(&mut hasher);
        buffer.revision.hash(&mut hasher);
        buffer.inline_widget_revision.hash(&mut hasher);
        buffer.mode.hash(&mut hasher);
        if buffer.view_mode != ViewMode::UiOnly { symbol_revision.hash(&mut hasher); }
        buffer.view_mode.hash(&mut hasher);
        viewport_width.hash(&mut hasher);
        viewport_height.hash(&mut hasher);
        text_viewport_width.hash(&mut hasher);
        text_viewport_height.hash(&mut hasher);
        text_cell_width_scale.to_bits().hash(&mut hasher);
        text_cell_height_scale.to_bits().hash(&mut hasher);
        scroll_top.hash(&mut hasher);
        gutter_cols.hash(&mut hasher);
        status_signature.hash(&mut hasher);
        hasher.finish()
    };

    if buffer.view_mode == ViewMode::UiOnly {
        return RenderFrame {
            lines: Vec::new(),
            cursor: None,
            buffer_name: buffer.name.clone(),
            dirty: buffer.dirty,
            status_cells,
            status_indicator,
            completion: None,
            text_cache_key,
            widget_layout_cache_key: layout_revision,
            widget_content_cache_key: buffer.widget_tree_revision,
            dirty_widget_ids,
            widget_layout: cached_layout,
            focused_widget_id,
            widget_scroll_top,
            widget_scroll_left,
            widget_layout_scroll_left: inline_layout_scroll_left(
                buffer,
                widget_scroll_left,
                text_cell_width_scale,
            ),
            text_scroll_top: 0,
            text_cell_width_scale: 1.0,
            text_cell_height_scale: 1.0,
            text_gutter_cols: 0,
        };
    }

    let visible_end = (scroll_top + text_viewport_height).min(display_map.len());
    let visible_buffer_lines = (scroll_top..visible_end)
        .filter_map(|display_row| display_map.buffer_line_for_display_row(display_row))
        .collect::<Vec<_>>();
    let symbols = symbols.expect("inactive text frame requires completion symbols");

    // Only highlight visible lines — not the entire buffer.
    let highlight_spans = highlight_lines(
        &buffer.mode,
        visible_buffer_lines.iter().map(|line| &buffer.lines[*line]),
        symbols,
        buffer,
    );
    let highlight_by_buffer_line = visible_buffer_lines
        .iter()
        .copied()
        .zip(highlight_spans.iter())
        .collect::<HashMap<_, _>>();

    let lines: Vec<Vec<Cell>> = (scroll_top..visible_end)
        .map(|display_row| {
            let Some(DisplayRow::Text { buffer_line }) = display_map.row(display_row) else {
                return line_number_gutter_cells(None, cursor_row, gutter_cols);
            };
            let content = &buffer.lines[buffer_line];
            let row_spans = highlight_by_buffer_line.get(&buffer_line).copied();
            let chars: Vec<char> = content.chars().collect();
            let line_len = chars.len();
            let mut cells: Vec<Cell> = Vec::with_capacity(line_len + 1);
            for col in 0..line_len + 1 {
                let fg = token_fg(col, row_spans);
                cells.push(Cell {
                    style: CellStyle {
                        bg: None,
                        fg,
                        bold: false,
                    },
                    ch: chars.get(col).copied().unwrap_or(' '),
                });
            }
            insert_inline_widget_cells(buffer, buffer_line, &mut cells);
            prepend_line_number_gutter(cells, buffer_line, cursor_row, gutter_cols)
        })
        .collect();

    let cursor = if !buffer.read_only
        && display_map
            .display_row_for_buffer_line(cursor_row)
            .is_some_and(|row| row >= scroll_top && row < scroll_top + text_viewport_height)
    {
        Some((
            display_map
                .display_row_for_buffer_line(cursor_row)
                .unwrap_or(cursor_row)
                - scroll_top,
            gutter_cols + buffer.display_col_for_buffer_col(cursor_row, cursor_col),
        ))
    } else {
        None
    };

    RenderFrame {
        lines,
        cursor,
        buffer_name: buffer.name.clone(),
        dirty: buffer.dirty,
        status_cells,
        status_indicator,
        completion: None,
        text_cache_key,
        widget_layout_cache_key: layout_revision,
        widget_content_cache_key: buffer.widget_tree_revision,
        dirty_widget_ids,
        widget_layout: cached_layout,
        focused_widget_id,
        widget_scroll_top: widget_scroll_top
            + inline_text_scroll_compensation(buffer, scroll_top, text_cell_height_scale),
        widget_scroll_left,
        widget_layout_scroll_left: inline_layout_scroll_left(
            buffer,
            widget_scroll_left,
            text_cell_width_scale,
        ),
        text_scroll_top: scroll_top,
        text_cell_width_scale,
        text_cell_height_scale,
        text_gutter_cols: gutter_cols,
    }
}

fn inline_text_scroll_compensation(
    buffer: &Buffer,
    text_scroll_top: usize,
    text_cell_height_scale: f32,
) -> f32 {
    if buffer.inline_code_widgets().is_empty() {
        0.0
    } else {
        text_scroll_top as f32 * (text_cell_height_scale - 1.0)
    }
}

fn inline_layout_scroll_left(
    buffer: &Buffer,
    text_scroll_left: f32,
    text_cell_width_scale: f32,
) -> f32 {
    if buffer.inline_code_widgets().is_empty() {
        text_scroll_left
    } else {
        text_scroll_left * text_cell_width_scale
    }
}

/// Apply view mode filtering to a RenderFrame.
fn apply_view_mode(mut frame: RenderFrame, mode: ViewMode) -> RenderFrame {
    match mode {
        ViewMode::UiOnly => {
            frame.lines = vec![];
            frame.cursor = None;
            frame.text_scroll_top = 0;
        }
        ViewMode::TextOnly => {
            frame.widget_layout = None;
            frame.focused_widget_id = None;
        }
        ViewMode::Both => {}
    }
    frame
}

fn build_completion(
    editor: &Editor,
    cursor_display_row: usize,
    cursor_col: usize,
    scroll_top: usize,
    text_cell_width_scale: f32,
    text_cell_height_scale: f32,
) -> Option<CompletionFrame> {
    let Some(comp) = editor.completion_state() else {
        if Editor::trace_completion_enabled() {
            eprintln!(
                "{} build_completion=none reason=no-editor-completion-state anchor=({}, {}) scroll_top={}",
                editor.completion_debug_summary("render:build-completion"),
                cursor_display_row.saturating_sub(scroll_top),
                cursor_col,
                scroll_top
            );
        }
        return None;
    };
    let frame = {
        let visible_count = comp.items.len().min(8);
        let start = comp
            .scroll
            .min(comp.items.len().saturating_sub(visible_count));
        let entries = comp
            .items
            .iter()
            .enumerate()
            .skip(start)
            .take(visible_count)
            .map(|(idx, item)| CompletionEntry {
                label: item.label.clone(),
                category: item.category.clone(),
                selected: idx == comp.selected,
            })
            .collect();
        let doc = comp.items.get(comp.selected).map(|item| {
            let title = item.signature.clone().unwrap_or_else(|| item.label.clone());
            let body = item
                .docs
                .clone()
                .unwrap_or_else(|| "No documentation.".to_string())
                .lines()
                .map(str::to_string)
                .collect();
            (title, body)
        });
        CompletionFrame {
            entries,
            anchor: (cursor_display_row.saturating_sub(scroll_top), cursor_col),
            text_cell_width_scale,
            text_cell_height_scale,
            doc,
        }
    };
    if Editor::trace_completion_enabled() {
        eprintln!(
            "{} build_completion=some entries={} anchor=({}, {}) selected_doc={}",
            editor.completion_debug_summary("render:build-completion"),
            frame.entries.len(),
            frame.anchor.0,
            frame.anchor.1,
            frame.doc.is_some()
        );
    }
    Some(frame)
}
