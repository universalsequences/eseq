use std::cell::RefCell;
use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};

use super::{
    CellBuffer, EventOutput, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetKeyEvent,
    get_f32_prop, resolve_named_color, styled_cell,
};
use crate::layout::{
    Constraints, DEFAULT_FONT_SIZE, LayoutCtx, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32,
    get_prop_num, get_prop_str,
};
use crate::vm::Value;

use super::{
    GpuPrimitive, GpuProportionalTextPrimitive, GpuRectPrimitive, WidgetInstance,
    WidgetViewport, ndc_bounds,
};
use crate::backend::Color;

// ── Constants ────────────────────────────────────────────────────────────────

const TEXT_PADDING_H: f32 = 0.5;
const TEXT_PADDING_V: f32 = 0.15;
const RING_WIDTH: f32 = 0.15;
const ICON_GAP: f32 = 0.3;
const TEXTBOX_LINE_HEIGHT: f32 = 1.15;
const TEXTBOX_APPROX_CHAR_WIDTH: f32 = 0.62;

// ── Internal state ──────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextInputState {
    pub(crate) cursor_pos: usize,
    pub(crate) selection_anchor: Option<usize>,
    pub(crate) selecting: bool,
}

/// Bounded per-character cell-width table for one `(font_size, cell_w, ui_scale)`.
/// Storing advances per character rather than per full string keeps cache size
/// O(alphabet) instead of leaking O(N²) string snapshots across keystrokes.
#[derive(Clone, Debug)]
struct CharWidthTable {
    cell_w: f32,
    ui_scale_bits: u32,
    ascii: [f32; 128],
    other: HashMap<char, f32>,
}

impl CharWidthTable {
    fn new(cell_w: f32) -> Self {
        Self {
            cell_w,
            ui_scale_bits: super::ui_px_scale().to_bits(),
            ascii: [f32::NAN; 128],
            other: HashMap::new(),
        }
    }

    fn matches(&self, cell_w: f32) -> bool {
        (cell_w <= 0.0 || self.cell_w.to_bits() == cell_w.max(1.0).to_bits())
            && self.ui_scale_bits == super::ui_px_scale().to_bits()
    }

    fn get(&self, ch: char) -> Option<f32> {
        if let Some(&w) = self.ascii.get(ch as usize) {
            (!w.is_nan()).then_some(w)
        } else {
            self.other.get(&ch).copied()
        }
    }

    fn insert(&mut self, ch: char, width: f32) {
        if let Some(slot) = self.ascii.get_mut(ch as usize) {
            *slot = width;
        } else {
            self.other.insert(ch, width);
        }
    }
}

thread_local! {
    static STATES: RefCell<HashMap<u64, TextInputState>> = RefCell::new(HashMap::new());
    /// Per-character cell widths keyed by `font_size.to_bits()`.
    static CHAR_WIDTH_CACHE: RefCell<HashMap<u32, CharWidthTable>> = RefCell::new(HashMap::new());
    /// Most recent viewport `cell_w` observed during measure or render, used by
    /// keyboard vertical navigation in `textbox` where `key_event` has no viewport.
    static LAST_RENDER_CELL_W: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

fn note_render_cell_w(cell_w: f32) {
    if cell_w.is_finite() && cell_w > 0.0 {
        LAST_RENDER_CELL_W.with(|c| c.set(cell_w));
    }
}

fn last_render_cell_w() -> f32 {
    LAST_RENDER_CELL_W.with(std::cell::Cell::get)
}

pub(crate) fn get_state(widget_id: u64) -> TextInputState {
    STATES.with(|s| s.borrow().get(&widget_id).cloned().unwrap_or_default())
}

pub(crate) fn cache_char_widths(text: String, font_size: f32, ctx: &MeasureCtx<'_>) {
    let Some(measurer) = ctx.text_measurer else {
        return;
    };
    let cell_w = ctx.cell_w.max(1.0);
    note_render_cell_w(cell_w);
    let font_bits = font_size.to_bits();
    CHAR_WIDTH_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let table = cache
            .entry(font_bits)
            .or_insert_with(|| CharWidthTable::new(cell_w));
        if !table.matches(cell_w) {
            *table = CharWidthTable::new(cell_w);
        }
        for ch in text.chars() {
            if table.get(ch).is_none() {
                let width = measurer.char_advance_px(ch, font_size) / cell_w;
                table.insert(ch, width);
            }
        }
    });
}

pub(crate) fn text_width_from_char_cache(
    text: &str,
    font_size: f32,
    fallback_char_width_cells: f32,
) -> f32 {
    CHAR_WIDTH_CACHE.with(|c| {
        let cache = c.borrow();
        let Some(table) = cache
            .get(&font_size.to_bits())
            .filter(|table| table.matches(0.0))
        else {
            return text.chars().count() as f32 * fallback_char_width_cells;
        };
        text.chars()
            .map(|ch| table.get(ch).unwrap_or(fallback_char_width_cells))
            .sum()
    })
}

fn set_state(widget_id: u64, state: TextInputState) {
    let changed = STATES.with(|s| {
        let mut states = s.borrow_mut();
        if states.get(&widget_id) == Some(&state) {
            false
        } else {
            states.insert(widget_id, state);
            true
        }
    });
    if changed {
        super::bump_widget_state_revision(widget_id);
    }
}

/// Move a text-input's cursor/selection state to a new widget id. Used when a
/// relayout reassigns the focused input's widget_id: the remapped node is the
/// same logical widget, so the user's caret must survive the id change.
pub(crate) fn transfer_state(old_widget_id: u64, new_widget_id: u64) {
    if old_widget_id == new_widget_id {
        return;
    }
    STATES.with(|s| {
        let mut states = s.borrow_mut();
        if let Some(state) = states.remove(&old_widget_id) {
            states.insert(new_widget_id, state);
        }
    });
}

pub(crate) fn select_all(widget_id: u64, text: &str) {
    let char_count = text.chars().count();
    set_state(widget_id, TextInputState {
        cursor_pos: char_count,
        selection_anchor: (char_count > 0).then_some(0),
        selecting: false,
    });
}

pub(crate) fn selection_range(state: &TextInputState) -> Option<(usize, usize)> {
    let anchor = state.selection_anchor?;
    if anchor == state.cursor_pos {
        None
    } else if anchor < state.cursor_pos {
        Some((anchor, state.cursor_pos))
    } else {
        Some((state.cursor_pos, anchor))
    }
}

fn clear_selection(state: &mut TextInputState) {
    state.selection_anchor = None;
    state.selecting = false;
}

fn replace_range(text: &str, range: (usize, usize), replacement: &str) -> String {
    let chars = text.chars().collect::<Vec<_>>();
    let mut new = String::new();
    new.extend(chars[..range.0].iter());
    new.push_str(replacement);
    new.extend(chars[range.1..].iter());
    new
}

fn selected_text(text: &str, range: (usize, usize)) -> String {
    text.chars()
        .skip(range.0)
        .take(range.1.saturating_sub(range.0))
        .collect()
}

fn insert_text_edit(text: &str, state: &mut TextInputState, insertion: &str) -> String {
    let range = selection_range(state).unwrap_or((state.cursor_pos, state.cursor_pos));
    let new = replace_range(text, range, insertion);
    state.cursor_pos = range.0 + insertion.chars().count();
    clear_selection(state);
    new
}

fn backspace_edit(text: &str, state: &mut TextInputState) -> Option<String> {
    if let Some(range) = selection_range(state) {
        let new = replace_range(text, range, "");
        state.cursor_pos = range.0;
        clear_selection(state);
        return Some(new);
    }
    if state.cursor_pos == 0 {
        return None;
    }
    let range = (state.cursor_pos - 1, state.cursor_pos);
    let new = replace_range(text, range, "");
    state.cursor_pos -= 1;
    clear_selection(state);
    Some(new)
}

fn delete_edit(text: &str, state: &mut TextInputState) -> Option<String> {
    if let Some(range) = selection_range(state) {
        let new = replace_range(text, range, "");
        state.cursor_pos = range.0;
        clear_selection(state);
        return Some(new);
    }
    if state.cursor_pos >= text.chars().count() {
        return None;
    }
    let range = (state.cursor_pos, state.cursor_pos + 1);
    let new = replace_range(text, range, "");
    clear_selection(state);
    Some(new)
}

fn copy_selection_to_clipboard(text: &str, state: &TextInputState) {
    if let Some(range) = selection_range(state) {
        let _ = crate::clipboard::write(&selected_text(text, range));
    }
}

pub(crate) enum TextEditOutcome {
    Changed(String),
    StateOnly,
}

pub(crate) fn apply_text_entry_key(
    text: &str,
    state: &mut TextInputState,
    key: WidgetKeyEvent,
    allow_newline: bool,
    vertical_wrap_chars: Option<usize>,
) -> Option<TextEditOutcome> {
    let char_count = text.chars().count();
    state.cursor_pos = state.cursor_pos.min(char_count);

    if let Some(outcome) = apply_emacs_line_key(text, state, key, CURRENT_EMACS_LINE_KEYS) {
        return Some(outcome);
    }

    match key.code {
        KeyCode::Char('a') | KeyCode::Char('A') if clipboard_modifier(key.modifiers) => {
            state.cursor_pos = char_count;
            state.selection_anchor = Some(0);
            state.selecting = false;
            Some(TextEditOutcome::StateOnly)
        }
        KeyCode::Char('c') | KeyCode::Char('C') if clipboard_modifier(key.modifiers) => {
            copy_selection_to_clipboard(text, state);
            Some(TextEditOutcome::StateOnly)
        }
        KeyCode::Char('x') | KeyCode::Char('X') if clipboard_modifier(key.modifiers) => {
            copy_selection_to_clipboard(text, state);
            if let Some(range) = selection_range(state) {
                let new = replace_range(text, range, "");
                state.cursor_pos = range.0;
                clear_selection(state);
                Some(TextEditOutcome::Changed(new))
            } else {
                Some(TextEditOutcome::StateOnly)
            }
        }
        KeyCode::Char('v') | KeyCode::Char('V') if clipboard_modifier(key.modifiers) => {
            match crate::clipboard::read() {
                Ok(mut paste) if !paste.is_empty() => {
                    if !allow_newline {
                        paste = paste.replace("\r\n", " ").replace('\n', " ");
                    }
                    let new = insert_text_edit(text, state, &paste);
                    Some(TextEditOutcome::Changed(new))
                }
                _ => Some(TextEditOutcome::StateOnly),
            }
        }
        KeyCode::Char(c) if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT => {
            let new = insert_text_edit(text, state, &c.to_string());
            Some(TextEditOutcome::Changed(new))
        }
        KeyCode::Enter if allow_newline => {
            let new = insert_text_edit(text, state, "\n");
            Some(TextEditOutcome::Changed(new))
        }
        KeyCode::Backspace => {
            if let Some(new) = backspace_edit(text, state) {
                Some(TextEditOutcome::Changed(new))
            } else {
                Some(TextEditOutcome::StateOnly)
            }
        }
        KeyCode::Delete => {
            if let Some(new) = delete_edit(text, state) {
                Some(TextEditOutcome::Changed(new))
            } else {
                Some(TextEditOutcome::StateOnly)
            }
        }
        KeyCode::Left => {
            if state.cursor_pos > 0 {
                state.cursor_pos -= 1;
            }
            clear_selection(state);
            Some(TextEditOutcome::StateOnly)
        }
        KeyCode::Right => {
            if state.cursor_pos < char_count {
                state.cursor_pos += 1;
            }
            clear_selection(state);
            Some(TextEditOutcome::StateOnly)
        }
        KeyCode::Up => {
            if let Some(max_chars) = vertical_wrap_chars {
                state.cursor_pos = move_cursor_vertically(text, state.cursor_pos, max_chars, -1);
                clear_selection(state);
                Some(TextEditOutcome::StateOnly)
            } else {
                None
            }
        }
        KeyCode::Down => {
            if let Some(max_chars) = vertical_wrap_chars {
                state.cursor_pos = move_cursor_vertically(text, state.cursor_pos, max_chars, 1);
                clear_selection(state);
                Some(TextEditOutcome::StateOnly)
            } else {
                None
            }
        }
        KeyCode::Home => {
            state.cursor_pos = 0;
            clear_selection(state);
            Some(TextEditOutcome::StateOnly)
        }
        KeyCode::End => {
            state.cursor_pos = char_count;
            clear_selection(state);
            Some(TextEditOutcome::StateOnly)
        }
        _ => None,
    }
}

/// Whether plain Ctrl chords are the macOS/Emacs line-editing keys (Ctrl-A
/// start, Ctrl-E end, Ctrl-K kill to end). On macOS Cmd is the primary
/// modifier, so Cmd-A keeps select-all and Ctrl is free; elsewhere Ctrl is the
/// primary modifier and Ctrl-A stays select-all.
const CURRENT_EMACS_LINE_KEYS: bool = matches!(
    crate::ui::platform::CURRENT_SHORTCUT_PLATFORM,
    crate::ui::platform::ShortcutPlatform::MacOS
);

fn apply_emacs_line_key(
    text: &str,
    state: &mut TextInputState,
    key: WidgetKeyEvent,
    enabled: bool,
) -> Option<TextEditOutcome> {
    if !enabled || key.modifiers != KeyModifiers::CONTROL {
        return None;
    }
    let char_count = text.chars().count();
    match key.code {
        KeyCode::Char('a') | KeyCode::Char('A') => {
            state.cursor_pos = 0;
            clear_selection(state);
            Some(TextEditOutcome::StateOnly)
        }
        KeyCode::Char('e') | KeyCode::Char('E') => {
            state.cursor_pos = char_count;
            clear_selection(state);
            Some(TextEditOutcome::StateOnly)
        }
        KeyCode::Char('k') | KeyCode::Char('K') => {
            // Kill to the end of the line the caret is on (a textbox can
            // hold several); at a line end, join the next line, as in Emacs.
            let cursor = state.cursor_pos.min(char_count);
            let chars = text.chars().collect::<Vec<_>>();
            let line_end = chars[cursor..]
                .iter()
                .position(|c| *c == '\n')
                .map_or(char_count, |offset| cursor + offset);
            let end = if line_end == cursor && cursor < char_count { cursor + 1 } else { line_end };
            clear_selection(state);
            state.cursor_pos = cursor;
            if end == cursor {
                return Some(TextEditOutcome::StateOnly);
            }
            Some(TextEditOutcome::Changed(replace_range(text, (cursor, end), "")))
        }
        _ => None,
    }
}

fn text_entry_key_event(
    node: &LayoutNode,
    key: WidgetKeyEvent,
    allow_newline: bool,
    vertical_wrap_chars: Option<usize>,
) -> Option<WidgetEvent> {
    let text = get_text(&node.props);
    let mut state = get_state(node.widget_id);
    match apply_text_entry_key(&text, &mut state, key, allow_newline, vertical_wrap_chars)? {
        TextEditOutcome::Changed(new) => {
            set_state(node.widget_id, state);
            Some(WidgetEvent::Custom(Value::String(new)))
        }
        TextEditOutcome::StateOnly => {
            set_state(node.widget_id, state);
            Some(WidgetEvent::Custom(Value::Nil))
        }
    }
}

fn clipboard_modifier(modifiers: KeyModifiers) -> bool {
    modifiers.contains(KeyModifiers::SUPER) || modifiers.contains(KeyModifiers::CONTROL)
}

pub(crate) fn get_text(props: &HashMap<String, Value>) -> String {
    match props.get("value") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

fn get_placeholder(props: &HashMap<String, Value>) -> String {
    match props.get("placeholder") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

fn max_line_chars(width_cells: f32, font_size: f32, cell_w: f32, padding_h: f32) -> usize {
    let content_width = (width_cells - padding_h * 2.0).max(1.0);
    let char_width_cells = (font_size * TEXTBOX_APPROX_CHAR_WIDTH / cell_w.max(1.0)).max(0.25);
    (content_width / char_width_cells).floor().max(1.0) as usize
}

fn wrap_text_to_lines(text: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut line_len = 0usize;
        for word in paragraph.split_inclusive(' ') {
            let word_len = word.chars().count();
            if line_len > 0 && line_len + word_len > max_chars {
                lines.push(std::mem::take(&mut line));
                line_len = 0;
            }
            if word_len > max_chars {
                for ch in word.chars() {
                    if line_len >= max_chars {
                        lines.push(std::mem::take(&mut line));
                        line_len = 0;
                    }
                    line.push(ch);
                    line_len += 1;
                }
            } else {
                line.push_str(word);
                line_len += word_len;
            }
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct WrappedLine {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) text: String,
}

fn char_widths_for_text(text: &str, font_size: f32, cell_w: f32) -> Vec<f32> {
    ensure_char_widths_cached_at_render(text, font_size, cell_w);
    let fallback = font_size * TEXTBOX_APPROX_CHAR_WIDTH / cell_w.max(1.0);
    CHAR_WIDTH_CACHE.with(|cache| {
        let cache = cache.borrow();
        let table = cache
            .get(&font_size.to_bits())
            .filter(|table| table.matches(cell_w));
        text.chars()
            .map(|ch| table.and_then(|t| t.get(ch)).unwrap_or(fallback))
            .collect()
    })
}

pub(crate) fn wrap_text_to_measured_lines(
    text: &str,
    max_width_cells: f32,
    font_size: f32,
    cell_w: f32,
) -> Vec<WrappedLine> {
    let max_width_cells = max_width_cells.max(0.25);
    let chars = text.chars().collect::<Vec<_>>();
    if chars.is_empty() {
        return vec![WrappedLine {
            start: 0,
            end: 0,
            text: String::new(),
        }];
    }
    let widths = char_widths_for_text(text, font_size, cell_w);
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut idx = 0usize;
    let mut width = 0.0f32;
    let mut last_break_after: Option<usize> = None;

    while idx < chars.len() {
        if chars[idx] == '\n' {
            lines.push(WrappedLine {
                start,
                end: idx,
                text: chars[start..idx].iter().collect(),
            });
            idx += 1;
            start = idx;
            width = 0.0;
            last_break_after = None;
            continue;
        }

        let next_width = width + widths.get(idx).copied().unwrap_or(0.0);
        if idx > start && next_width > max_width_cells {
            let break_after = last_break_after
                .filter(|break_after| *break_after > start)
                .unwrap_or(idx);
            lines.push(WrappedLine {
                start,
                end: break_after,
                text: chars[start..break_after].iter().collect(),
            });
            start = break_after;
            idx = break_after;
            width = 0.0;
            last_break_after = None;
            continue;
        }

        width = next_width;
        idx += 1;
        if chars[idx - 1].is_whitespace() {
            last_break_after = Some(idx);
        }
    }

    lines.push(WrappedLine {
        start,
        end: chars.len(),
        text: chars[start..].iter().collect(),
    });
    lines
}

fn cursor_line_col(text: &str, cursor_pos: usize, max_chars: usize) -> (usize, usize) {
    let before_cursor: String = text.chars().take(cursor_pos).collect();
    let lines = wrap_text_to_lines(&before_cursor, max_chars);
    let row = lines.len().saturating_sub(1);
    let col = lines.last().map(|line| line.chars().count()).unwrap_or(0);
    (row, col.min(max_chars))
}

fn measured_cursor_line(lines: &[WrappedLine], cursor_pos: usize) -> usize {
    lines
        .iter()
        .position(|line| cursor_pos >= line.start && cursor_pos <= line.end)
        .unwrap_or_else(|| lines.len().saturating_sub(1))
}

fn line_start_char_indices(text: &str, max_chars: usize) -> Vec<usize> {
    let mut starts = vec![0];
    let mut pos = 0usize;
    for paragraph in text.split('\n') {
        let mut line_len = 0usize;
        for word in paragraph.split_inclusive(' ') {
            let word_len = word.chars().count();
            if line_len > 0 && line_len + word_len > max_chars {
                starts.push(pos);
                line_len = 0;
            }
            for _ in word.chars() {
                if line_len >= max_chars {
                    starts.push(pos);
                    line_len = 0;
                }
                line_len += 1;
                pos += 1;
            }
        }
        pos += 1;
        starts.push(pos);
    }
    starts.pop();
    starts
}

fn move_cursor_vertically(text: &str, cursor_pos: usize, max_chars: usize, delta: isize) -> usize {
    let starts = line_start_char_indices(text, max_chars);
    if starts.is_empty() {
        return 0;
    }
    let (row, col) = cursor_line_col(text, cursor_pos, max_chars);
    let target_row = (row as isize + delta).clamp(0, starts.len() as isize - 1) as usize;
    let target_start = starts[target_row];
    let next_start = starts
        .get(target_row + 1)
        .copied()
        .unwrap_or_else(|| text.chars().count());
    (target_start + col).min(next_start)
}

/// Populate CHAR_WIDTH_CACHE for `text` at render or pointer hit-test time if
/// the measure pass skipped it or if `cell_w` / UI zoom scale changed since the
/// last measurement.
fn ensure_char_widths_cached_at_render(text: &str, font_size: f32, cell_w: f32) {
    if cell_w <= 0.0 {
        return;
    }
    let cell_w = cell_w.max(1.0);
    note_render_cell_w(cell_w);
    if text.is_empty() {
        return;
    }
    let font_bits = font_size.to_bits();
    let needs_measure = CHAR_WIDTH_CACHE.with(|c| {
        let cache = c.borrow();
        let Some(table) = cache.get(&font_bits) else {
            return true;
        };
        if !table.matches(cell_w) {
            return true;
        }
        text.chars().any(|ch| table.get(ch).is_none())
    });
    if !needs_measure {
        return;
    }
    super::with_render_text_measurer(|measurer| {
        CHAR_WIDTH_CACHE.with(|c| {
            let mut cache = c.borrow_mut();
            let table = cache
                .entry(font_bits)
                .or_insert_with(|| CharWidthTable::new(cell_w));
            if !table.matches(cell_w) {
                *table = CharWidthTable::new(cell_w);
            }
            for ch in text.chars() {
                if table.get(ch).is_none() {
                    let width = measurer.char_advance_px(ch, font_size) / cell_w;
                    table.insert(ch, width);
                }
            }
        });
    });
}

/// Sum per-character widths up to cursor_pos from cache. Falls back to approximation.
pub(crate) fn cursor_x_from_char_cache(
    text: &str,
    font_size: f32,
    cursor_pos: usize,
    cell_w: f32,
) -> f32 {
    ensure_char_widths_cached_at_render(text, font_size, cell_w);
    let fallback = font_size * 0.55 / cell_w.max(1.0);
    CHAR_WIDTH_CACHE.with(|c| {
        let cache = c.borrow();
        let Some(table) = cache
            .get(&font_size.to_bits())
            .filter(|table| table.matches(cell_w))
        else {
            return cursor_pos as f32 * fallback;
        };
        text.chars()
            .take(cursor_pos)
            .map(|ch| table.get(ch).unwrap_or(fallback))
            .sum()
    })
}

fn text_range_width_from_char_cache(
    text: &str,
    font_size: f32,
    start: usize,
    end: usize,
    cell_w: f32,
) -> f32 {
    ensure_char_widths_cached_at_render(text, font_size, cell_w);
    let fallback = font_size * TEXTBOX_APPROX_CHAR_WIDTH / cell_w.max(1.0);
    CHAR_WIDTH_CACHE.with(|c| {
        let cache = c.borrow();
        let Some(table) = cache
            .get(&font_size.to_bits())
            .filter(|table| table.matches(cell_w))
        else {
            return end.saturating_sub(start) as f32 * fallback;
        };
        text.chars()
            .skip(start)
            .take(end.saturating_sub(start))
            .map(|ch| table.get(ch).unwrap_or(fallback))
            .sum()
    })
}

pub(crate) fn closest_char_index_for_x(
    text: &str,
    font_size: f32,
    target_x: f32,
    cell_w: f32,
) -> usize {
    ensure_char_widths_cached_at_render(text, font_size, cell_w);
    let fallback = (font_size * 0.55 / cell_w.max(1.0)).max(0.25);
    CHAR_WIDTH_CACHE.with(|cache| {
        let cache = cache.borrow();
        let Some(table) = cache
            .get(&font_size.to_bits())
            .filter(|table| table.matches(cell_w))
        else {
            return (target_x / fallback).round().max(0.0) as usize;
        };
        let mut x = 0.0f32;
        let mut count = 0usize;
        for (idx, ch) in text.chars().enumerate() {
            let width = table.get(ch).unwrap_or(fallback);
            if target_x < x + width * 0.5 {
                return idx;
            }
            x += width;
            count = idx + 1;
        }
        count
    })
}

fn closest_char_index_in_range_for_x(
    text: &str,
    font_size: f32,
    start: usize,
    end: usize,
    target_x: f32,
    cell_w: f32,
) -> usize {
    ensure_char_widths_cached_at_render(text, font_size, cell_w);
    let fallback = (font_size * TEXTBOX_APPROX_CHAR_WIDTH / cell_w.max(1.0)).max(0.25);
    CHAR_WIDTH_CACHE.with(|cache| {
        let cache = cache.borrow();
        let Some(table) = cache
            .get(&font_size.to_bits())
            .filter(|table| table.matches(cell_w))
        else {
            return (start + (target_x / fallback).round().max(0.0) as usize).min(end);
        };
        let mut x = 0.0f32;
        for (offset, ch) in text
            .chars()
            .skip(start)
            .take(end.saturating_sub(start))
            .enumerate()
        {
            let width = table.get(ch).unwrap_or(fallback);
            if target_x < x + width * 0.5 {
                return start + offset;
            }
            x += width;
        }
        end
    })
}

fn closest_char_index_for_text_input(
    node: &LayoutNode,
    local_col: f32,
    font_size: f32,
    cell_w: f32,
) -> usize {
    let text = get_text(&node.props);
    let icon_width = if !node.children.is_empty() {
        node.children[0].rect.width + ICON_GAP
    } else {
        0.0
    };
    let target_x = local_col - node.rect.col - TEXT_PADDING_H - icon_width;
    closest_char_index_for_x(&text, font_size, target_x.max(0.0), cell_w)
        .min(text.chars().count())
}

fn closest_char_index_for_textbox(
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
    font_size: f32,
    cell_w: f32,
) -> usize {
    let text = get_text(&node.props);
    let content_width = (node.rect.width - TEXT_PADDING_H * 2.0).max(1.0);
    let lines = wrap_text_to_measured_lines(&text, content_width, font_size, cell_w);
    let max_lines = ((node.rect.height - TEXT_PADDING_V * 2.0) / TEXTBOX_LINE_HEIGHT)
        .floor()
        .max(1.0) as usize;
    let state = get_state(node.widget_id);
    let cursor_row = measured_cursor_line(&lines, state.cursor_pos.min(text.chars().count()));
    let first_visible_line = if cursor_row >= max_lines {
        cursor_row + 1 - max_lines
    } else {
        0
    };
    let visible_row = ((local_row - node.rect.row - TEXT_PADDING_V) / TEXTBOX_LINE_HEIGHT)
        .floor()
        .max(0.0) as usize;
    let line_idx = (first_visible_line + visible_row).min(lines.len().saturating_sub(1));
    let Some(line) = lines.get(line_idx) else {
        return 0;
    };
    let target_x = (local_col - node.rect.col - TEXT_PADDING_H).max(0.0);
    closest_char_index_in_range_for_x(&text, font_size, line.start, line.end, target_x, cell_w)
}

/// The round clear button a `:clearable` field draws at its right edge
/// while it holds text, sized and placed like the command palette's.
fn clear_button_rect(node: &LayoutNode, cell_w: f32, cell_h: f32) -> Option<Rect> {
    let has_text = matches!(node.props.get("value"), Some(Value::String(s)) if !s.is_empty());
    (has_text && super::get_bool_prop(&node.props, "clearable", false))
        .then(|| super::menu_style::clear_button_rect(node.rect, TEXT_PADDING_H, cell_w, cell_h))
}

// ── Widget definition ───────────────────────────────────────────────────────

pub struct TextInputWidget;
pub struct TextboxWidget;
pub static TEXT_INPUT_WIDGET: TextInputWidget = TextInputWidget;
pub static TEXTBOX_WIDGET: TextboxWidget = TextboxWidget;

impl WidgetDefinition for TextInputWidget {
    fn names(&self) -> &'static [&'static str] {
        &["text-input"]
    }

    fn is_container(&self) -> bool {
        true // first child is positioned as a leading icon
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height", "font-size"]
    }

    fn doc(&self) -> &'static str {
        "A one-line text field (a name, a search box, a rename). :value is the current \
string and :placeholder the dim hint shown while it is empty. The field does not \
keep its own text: every edit calls :on-change with ONE string, the whole new \
text, so store it and pass it back as :value. Enter calls :on-submit and Esc calls \
:on-cancel, both with no arguments (only when given; otherwise the keys are \
ordinary edits), and :on-blur (no arguments) fires when focus leaves. Click to \
place the caret, drag to select; the usual editing keys work. :auto-focus true \
focuses it when it appears and :select-all-on-focus true selects the text on \
focus, handy for rename fields. :clearable true draws a round × button at the \
right edge while there is text; clicking it calls :on-change with \"\". A child \
widget (e.g. an icon label) is drawn as a leading icon. Colours: :text-color, \
:placeholder-color, :bg-color (or :bg :transparent), :cursor-color, :ring-color; \
:font-size. It fills the available width (20 cells when unconstrained) and is \
1.5 tall. Example: \
(text-input :value name :placeholder \"Preset name\" :width 24 \
:on-change (lambda (s) (set! name s)) :on-submit (lambda () (save-as name)))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "value", "placeholder", "width", "height", "font-size", "text-color",
            "placeholder-color", "bg", "bg-color", "cursor-color", "ring-color", "on-change",
            "on-submit", "on-cancel", "on-blur", "auto-focus", "select-all-on-focus", "clearable",
        ]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let width = get_prop_num(node, "width")
            .map(f64_to_f32)
            .unwrap_or_else(|| {
                if constraints.max_width < f32::MAX {
                    constraints.max_width
                } else {
                    20.0
                }
            });

        let height = get_prop_num(node, "height").map(f64_to_f32).unwrap_or(1.5);

        // Cache per-character widths for cursor positioning (O(n) measurements)
        let font_size = get_prop_num(node, "font-size")
            .map(f64_to_f32)
            .unwrap_or(ctx.inherited_font_size);
        cache_char_widths(
            get_prop_str(node, "value").unwrap_or_default(),
            font_size,
            ctx,
        );

        Some(Size { width, height })
    }

    fn layout_children(
        &self,
        _node: &Value,
        area: Rect,
        children: &[&Value],
        _aspect: f32,
        _measure_ctx: &MeasureCtx<'_>,
        _layout_ctx: LayoutCtx,
        measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
        build_child: &mut dyn FnMut(&Value, Rect, LayoutCtx) -> LayoutNode,
    ) -> Vec<LayoutNode> {
        if children.is_empty() {
            return vec![];
        }
        let child = &children[0];
        let child_constraints = Constraints {
            min_width: 0.0,
            max_width: area.height * 2.0,
            min_height: 0.0,
            max_height: area.height,
            aspect: 1.0,
        };
        let child_size = measure_child(child, child_constraints).unwrap_or(Size {
            width: 1.0,
            height: 1.0,
        });
        let child_rect = Rect {
            row: area.row + (area.height - child_size.height) * 0.5,
            col: area.col + TEXT_PADDING_H,
            width: child_size.width,
            height: child_size.height,
        };
        vec![build_child(child, child_rect, LayoutCtx::default())]
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
        _drag_start: Option<(f32, f32)>,
        _gesture: Option<&Value>,
        _modifiers: KeyModifiers,
        cell_w: f32,
        cell_h: f32,
    ) -> MouseEventOutcome {
        if let Some(button) = clear_button_rect(node, cell_w, cell_h)
            && button.contains(local_col, local_row)
        {
            if matches!(mouse_kind, MouseEventKind::Down(MouseButton::Left)) {
                set_state(node.widget_id, TextInputState::default());
                return MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::String(String::new())));
            }
            return MouseEventOutcome::Consume;
        }
        let font_size = get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE);
        let cursor_pos = closest_char_index_for_text_input(node, local_col, font_size, cell_w);
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let mut state = get_state(node.widget_id);
                state.cursor_pos = cursor_pos;
                state.selection_anchor = Some(cursor_pos);
                state.selecting = true;
                set_state(node.widget_id, state);
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let mut state = get_state(node.widget_id);
                if state.selection_anchor.is_none() {
                    state.selection_anchor = Some(state.cursor_pos);
                }
                state.cursor_pos = cursor_pos;
                state.selecting = true;
                set_state(node.widget_id, state);
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let mut state = get_state(node.widget_id);
                // Only a press that began a caret placement or drag ends
                // one: the release after a double-click select-all must not
                // collapse the selection back to the click point.
                if !state.selecting {
                    return MouseEventOutcome::Consume;
                }
                state.cursor_pos = cursor_pos;
                state.selecting = false;
                if selection_range(&state).is_none() {
                    state.selection_anchor = None;
                }
                set_state(node.widget_id, state);
            }
            _ => {}
        }
        MouseEventOutcome::Consume
    }

    /// Double-click selects the whole value, like a native single-line
    /// field.
    fn double_click_event(
        &self,
        node: &LayoutNode,
        _local_col: f32,
        _local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<WidgetEvent> {
        select_all(node.widget_id, &get_text(&node.props));
        Some(WidgetEvent::Custom(Value::Nil))
    }

    fn key_event(&self, node: &LayoutNode, key: WidgetKeyEvent) -> Option<WidgetEvent> {
        match key.code {
            KeyCode::Enter if node.props.contains_key("on-submit") => {
                Some(WidgetEvent::Custom(Value::Keyword("submit".to_string())))
            }
            KeyCode::Esc if node.props.contains_key("on-cancel") => {
                Some(WidgetEvent::Custom(Value::Keyword("cancel".to_string())))
            }
            _ => text_entry_key_event(node, key, false, None),
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let WidgetEvent::Custom(ref value) = event else {
            return None;
        };
        if matches!(value, Value::Nil) {
            return None;
        }
        let (prop, args) = match value {
            Value::String(new_text) => ("on-change", vec![Value::String(new_text.clone())]),
            Value::Keyword(action) if action == "submit" => ("on-submit", Vec::new()),
            Value::Keyword(action) if action == "cancel" => ("on-cancel", Vec::new()),
            _ => return None,
        };
        let callback = node
            .props
            .get(prop)
            .filter(|v| !matches!(v, Value::Nil | Value::Bool(false)))
            .cloned()?;
        Some(EventOutput { callback, args })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let text = get_text(props);
        let placeholder = get_placeholder(props);
        let display = if text.is_empty() { &placeholder } else { &text };

        let fg = crate::backend::Color {
            r: if text.is_empty() { 0.4 } else { 0.9 },
            g: if text.is_empty() { 0.4 } else { 0.9 },
            b: if text.is_empty() { 0.45 } else { 0.92 },
            a: 1.0,
        };
        let row = rect.row.round() as u16;
        let col_start = rect.col.round() as u16 + 1;
        let max_col = rect.col.round() as u16 + rect.width.round() as u16;
        for (i, ch) in display.chars().enumerate() {
            let c = col_start + i as u16;
            if c >= max_col {
                break;
            }
            buf.set(row, c, styled_cell(ch, fg, None));
        }
    }

    fn renders_own_focus(&self) -> bool {
        true
    }

    fn captures_drag(&self) -> bool {
        true
    }

    fn fragment_shader(
        &self,
        _widget_type: &str,
        backend: super::ShaderBackend,
    ) -> Option<&'static str> {
        super::ROUNDED_RECT_SHADER.source(backend)
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let text = get_text(&node.props);
        let placeholder = get_placeholder(&node.props);
        let state = get_state(node.widget_id);
        let is_focused = viewport.focused_widget_id == Some(node.widget_id);

        let font_size = get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE);

        let bg_transparent = matches!(
            node.props.get("bg"),
            Some(Value::Keyword(k)) if k == "transparent"
        );

        let bg_color = resolve_named_color(&node.props, "bg-color", crate::theme::TEXT_INPUT_BG());
        let text_color = resolve_named_color(&node.props, "text-color", crate::theme::FG());
        let placeholder_color =
            resolve_named_color(&node.props, "placeholder-color", crate::theme::FG_MUTED());
        let ring_color = resolve_named_color(&node.props, "ring-color", crate::theme::ACCENT());
        let cursor_color = resolve_named_color(&node.props, "cursor-color", crate::theme::CURSOR());
        let selection_color = Color {
            r: ring_color.r,
            g: ring_color.g,
            b: ring_color.b,
            a: 0.35,
        };

        let mut prims = Vec::new();

        // ── Focus ring (larger blue rounded rect behind background) ──
        if is_focused && !bg_transparent {
            // Cells are typically taller than wide; scale horizontal margin
            // so the ring looks the same thickness on all sides.
            let ring_v = RING_WIDTH;
            let ring_h = RING_WIDTH * viewport.cell_h / viewport.cell_w;
            let ring_rect = Rect {
                row: node.rect.row - ring_v,
                col: node.rect.col - ring_h,
                width: node.rect.width + ring_h * 2.0,
                height: node.rect.height + ring_v * 2.0,
            };
            let (ndc_min, ndc_max) = ndc_bounds(ring_rect, viewport);
            let px_w = ring_rect.width * viewport.cell_w;
            let px_h = ring_rect.height * viewport.cell_h;
            prims.push(GpuPrimitive::WidgetInstance {
                widget_type: "text-input".to_string(),
                instance: WidgetInstance {
                    ndc_min,
                    ndc_max,
                    value_t: 0.0,
                    orientation: 0.0,
                    itime: viewport.time_seconds,
                    uniform_a: [0.0; 4],
                    uniform_b: [0.0; 4],
                    uniform_c: [0.0; 4],
                    uniform_d: [0.0; 4],
                    color_a: [ring_color.r, ring_color.g, ring_color.b, ring_color.a],
                    color_b: [0.0; 4],
                    color_c: [0.0; 4],
                    color_d: [0.0; 4],
                    corner_radius: 0.0,
                    pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                },
                is_background: true,
            });
        }

        // ── Background rounded rect ──
        if !bg_transparent {
            let (ndc_min, ndc_max) = ndc_bounds(node.rect, viewport);
            let px_w = node.rect.width * viewport.cell_w;
            let px_h = node.rect.height * viewport.cell_h;
            prims.push(GpuPrimitive::WidgetInstance {
                widget_type: "text-input".to_string(),
                instance: WidgetInstance {
                    ndc_min,
                    ndc_max,
                    value_t: 0.0,
                    orientation: 0.0,
                    itime: viewport.time_seconds,
                    uniform_a: [0.0; 4],
                    uniform_b: [0.0; 4],
                    uniform_c: [0.0; 4],
                    uniform_d: [0.0; 4],
                    color_a: [bg_color.r, bg_color.g, bg_color.b, bg_color.a],
                    color_b: [0.0; 4],
                    color_c: [0.0; 4],
                    color_d: [0.0; 4],
                    corner_radius: 0.0,
                    pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                },
                is_background: true,
            });
        }

        // ── Text position ──
        let icon_width = if !node.children.is_empty() {
            node.children[0].rect.width + ICON_GAP
        } else {
            0.0
        };
        let text_col = node.rect.col + TEXT_PADDING_H + icon_width;
        let text_row = node.rect.row + (node.rect.height - 1.0) * 0.5;
        let transparent = Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };

        // ── Clear button; the text is clipped short of it ──
        let clear = clear_button_rect(node, viewport.cell_w, viewport.cell_h);
        if let Some(button) = clear {
            let field_bg = if bg_transparent { crate::theme::TEXT_INPUT_BG() } else { bg_color };
            prims.extend(super::menu_style::clear_button_primitives(
                button, text_color, field_bg, font_size, viewport,
            ));
            prims.push(GpuPrimitive::PushClipRect(Rect {
                width: (button.col - ICON_GAP - node.rect.col).max(0.0),
                ..node.rect
            }));
        }

        // ── Display text or placeholder ──
        let (display_text, display_color) = if text.is_empty() {
            (placeholder.clone(), placeholder_color)
        } else {
            (text.clone(), text_color)
        };
        ensure_char_widths_cached_at_render(&display_text, font_size, viewport.cell_w);

        if !text.is_empty()
            && let Some((sel_start, sel_end)) = selection_range(&state)
        {
            let x0 = text_col
                + text_range_width_from_char_cache(&text, font_size, 0, sel_start, viewport.cell_w);
            let selection_width = text_range_width_from_char_cache(
                &text,
                font_size,
                sel_start,
                sel_end,
                viewport.cell_w,
            );
            if selection_width > 0.0 {
                prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                    rect: Rect {
                        row: node.rect.row + TEXT_PADDING_V,
                        col: x0,
                        width: selection_width,
                        height: node.rect.height - TEXT_PADDING_V * 2.0,
                    },
                    color: selection_color,
                }));
            }
        }

        if !display_text.is_empty() {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: text_row,
                    col: text_col,
                    align_width: 0.0,
                    h_align: 0.0,
                    text: display_text,
                    font_size,
                    scale: 1.0,
                    fg: display_color,
                    bg: transparent,
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }

        // ── Cursor ──
        if is_focused {
            let cursor_pos = state.cursor_pos.min(text.chars().count());
            let cursor_x_offset =
                cursor_x_from_char_cache(&text, font_size, cursor_pos, viewport.cell_w);

            let cursor_col = text_col + cursor_x_offset;
            let cursor_rect = Rect {
                row: node.rect.row + TEXT_PADDING_V + 0.05,
                col: cursor_col,
                width: 0.08,
                height: node.rect.height - TEXT_PADDING_V * 2.0 - 0.1,
            };
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: cursor_rect,
                color: cursor_color,
            }));
        }
        if clear.is_some() {
            prims.push(GpuPrimitive::PopClipRect);
        }

        prims
    }
}

impl WidgetDefinition for TextboxWidget {
    fn names(&self) -> &'static [&'static str] {
        &["textbox"]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &[
            "value",
            "placeholder",
            "width",
            "height",
            "font-size",
            "min-lines",
            "max-lines",
        ]
    }

    fn doc(&self) -> &'static str {
        "A multi-line, word-wrapping text area (notes, a description, a prompt). \
:value is the current string and :placeholder the dim hint while it is empty. Every \
edit calls :on-change with ONE string, the whole new text; store it and pass it \
back as :value. Enter inserts a newline (there is no :on-submit); :on-blur (no \
arguments) fires when focus leaves and :auto-focus true focuses it on appear. \
Without :height it grows with its wrapped text between :min-lines (default 2) and \
:max-lines (default 6). Colours: :text-color, :placeholder-color, :bg-color, \
:cursor-color, :ring-color; :font-size. It fills the available width (32 cells \
when unconstrained). Example: \
(textbox :value notes :placeholder \"Notes...\" :max-lines 10 \
:on-change (lambda (s) (set! notes s)))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "value", "placeholder", "width", "height", "font-size", "min-lines", "max-lines",
            "text-color", "placeholder-color", "bg", "bg-color", "cursor-color", "ring-color",
            "on-change", "on-blur", "auto-focus",
        ]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let width = get_prop_num(node, "width")
            .map(f64_to_f32)
            .unwrap_or_else(|| {
                if constraints.max_width < f32::MAX {
                    constraints.max_width
                } else {
                    32.0
                }
            });
        let font_size = get_prop_num(node, "font-size")
            .map(f64_to_f32)
            .unwrap_or(ctx.inherited_font_size);
        let text = get_prop_str(node, "value")
            .or_else(|| get_prop_str(node, "placeholder"))
            .unwrap_or_default();
        cache_char_widths(text.clone(), font_size, ctx);
        if let Some(height) = get_prop_num(node, "height").map(f64_to_f32) {
            return Some(Size { width, height });
        }

        let content_width = (width - TEXT_PADDING_H * 2.0).max(1.0);
        let line_count =
            wrap_text_to_measured_lines(&text, content_width, font_size, ctx.cell_w).len();
        let min_lines = get_prop_num(node, "min-lines")
            .map(|value| value.max(1.0) as usize)
            .unwrap_or(2);
        let max_lines = get_prop_num(node, "max-lines")
            .map(|value| value.max(1.0) as usize)
            .unwrap_or(6);
        let visible_lines = line_count.clamp(min_lines, max_lines);
        let height = TEXT_PADDING_V * 2.0 + visible_lines as f32 * TEXTBOX_LINE_HEIGHT;
        Some(Size { width, height })
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
        _drag_start: Option<(f32, f32)>,
        _gesture: Option<&Value>,
        _modifiers: KeyModifiers,
        cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        let local_row = super::scroll::event_content_row(local_row);
        let font_size = get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE);
        let cursor_pos =
            closest_char_index_for_textbox(node, local_col, local_row, font_size, cell_w)
                .min(get_text(&node.props).chars().count());
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let mut state = get_state(node.widget_id);
                state.cursor_pos = cursor_pos;
                state.selection_anchor = Some(cursor_pos);
                state.selecting = true;
                set_state(node.widget_id, state);
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let mut state = get_state(node.widget_id);
                if state.selection_anchor.is_none() {
                    state.selection_anchor = Some(state.cursor_pos);
                }
                state.cursor_pos = cursor_pos;
                state.selecting = true;
                set_state(node.widget_id, state);
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let mut state = get_state(node.widget_id);
                state.cursor_pos = cursor_pos;
                state.selecting = false;
                if selection_range(&state).is_none() {
                    state.selection_anchor = None;
                }
                set_state(node.widget_id, state);
            }
            _ => {}
        }
        MouseEventOutcome::Consume
    }

    fn key_event(&self, node: &LayoutNode, key: WidgetKeyEvent) -> Option<WidgetEvent> {
        let font_size = get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE);
        let cell_w = last_render_cell_w();
        if matches!(key.code, KeyCode::Up | KeyCode::Down) && cell_w > 0.0 {
            let text = get_text(&node.props);
            let mut state = get_state(node.widget_id);
            let delta = if key.code == KeyCode::Up { -1 } else { 1 };
            let content_width = (node.rect.width - TEXT_PADDING_H * 2.0).max(1.0);
            let lines = wrap_text_to_measured_lines(&text, content_width, font_size, cell_w);
            if !lines.is_empty() {
                let char_count = text.chars().count();
                let cur_pos = state.cursor_pos.min(char_count);
                let cur_line = measured_cursor_line(&lines, cur_pos);
                let target_line =
                    (cur_line as isize + delta).clamp(0, lines.len() as isize - 1) as usize;
                let target_x = text_range_width_from_char_cache(
                    &text,
                    font_size,
                    lines[cur_line].start,
                    cur_pos,
                    cell_w,
                );
                let line = &lines[target_line];
                state.cursor_pos = closest_char_index_in_range_for_x(
                    &text,
                    font_size,
                    line.start,
                    line.end,
                    target_x,
                    cell_w,
                )
                .min(char_count);
                clear_selection(&mut state);
                set_state(node.widget_id, state);
                return Some(WidgetEvent::Custom(Value::Nil));
            }
        }
        let max_chars = max_line_chars(
            node.rect.width,
            font_size,
            if cell_w > 0.0 { cell_w } else { 10.0 },
            TEXT_PADDING_H,
        );
        text_entry_key_event(node, key, true, Some(max_chars))
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        TEXT_INPUT_WIDGET.handle_event(node, event)
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let text = get_text(props);
        let placeholder = get_placeholder(props);
        let display = if text.is_empty() { &placeholder } else { &text };
        let font_size = get_f32_prop(props, "font-size", DEFAULT_FONT_SIZE);
        let max_chars = max_line_chars(rect.width, font_size, 10.0, TEXT_PADDING_H);
        let fg = crate::backend::Color {
            r: if text.is_empty() { 0.4 } else { 0.9 },
            g: if text.is_empty() { 0.4 } else { 0.9 },
            b: if text.is_empty() { 0.45 } else { 0.92 },
            a: 1.0,
        };
        let row_start = rect.row.round() as u16;
        let col_start = rect.col.round() as u16 + 1;
        let max_rows = rect.height.floor().max(1.0) as usize;
        for (line_idx, line) in wrap_text_to_lines(display, max_chars)
            .into_iter()
            .take(max_rows)
            .enumerate()
        {
            let row = row_start + line_idx as u16;
            for (i, ch) in line.chars().enumerate() {
                let c = col_start + i as u16;
                if c >= rect.col.round() as u16 + rect.width.round() as u16 {
                    break;
                }
                buf.set(row, c, styled_cell(ch, fg, None));
            }
        }
    }

    fn renders_own_focus(&self) -> bool {
        true
    }

    fn captures_drag(&self) -> bool {
        true
    }

    fn fragment_shader(
        &self,
        _widget_type: &str,
        backend: super::ShaderBackend,
    ) -> Option<&'static str> {
        super::ROUNDED_RECT_SHADER.source(backend)
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let text = get_text(&node.props);
        let placeholder = get_placeholder(&node.props);
        let state = get_state(node.widget_id);
        let is_focused = viewport.focused_widget_id == Some(node.widget_id);
        let font_size = get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE);
        let bg_transparent = matches!(
            node.props.get("bg"),
            Some(Value::Keyword(k)) if k == "transparent"
        );

        let bg_color = resolve_named_color(&node.props, "bg-color", crate::theme::TEXT_INPUT_BG());
        let text_color = resolve_named_color(&node.props, "text-color", crate::theme::FG());
        let placeholder_color =
            resolve_named_color(&node.props, "placeholder-color", crate::theme::FG_MUTED());
        let ring_color = resolve_named_color(&node.props, "ring-color", crate::theme::ACCENT());
        let cursor_color = resolve_named_color(&node.props, "cursor-color", crate::theme::CURSOR());
        let selection_color = Color {
            r: ring_color.r,
            g: ring_color.g,
            b: ring_color.b,
            a: 0.35,
        };

        let mut prims = Vec::new();
        if is_focused && !bg_transparent {
            let ring_v = RING_WIDTH;
            let ring_h = RING_WIDTH * viewport.cell_h / viewport.cell_w;
            let ring_rect = Rect {
                row: node.rect.row - ring_v,
                col: node.rect.col - ring_h,
                width: node.rect.width + ring_h * 2.0,
                height: node.rect.height + ring_v * 2.0,
            };
            let (ndc_min, ndc_max) = ndc_bounds(ring_rect, viewport);
            let px_w = ring_rect.width * viewport.cell_w;
            let px_h = ring_rect.height * viewport.cell_h;
            prims.push(GpuPrimitive::WidgetInstance {
                widget_type: "textbox".to_string(),
                instance: WidgetInstance {
                    ndc_min,
                    ndc_max,
                    value_t: 0.0,
                    orientation: 0.0,
                    itime: viewport.time_seconds,
                    uniform_a: [0.0; 4],
                    uniform_b: [0.0; 4],
                    uniform_c: [0.0; 4],
                    uniform_d: [0.0; 4],
                    color_a: [ring_color.r, ring_color.g, ring_color.b, ring_color.a],
                    color_b: [0.0; 4],
                    color_c: [0.0; 4],
                    color_d: [0.0; 4],
                    corner_radius: 0.0,
                    pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                },
                is_background: true,
            });
        }

        if !bg_transparent {
            let (ndc_min, ndc_max) = ndc_bounds(node.rect, viewport);
            let px_w = node.rect.width * viewport.cell_w;
            let px_h = node.rect.height * viewport.cell_h;
            prims.push(GpuPrimitive::WidgetInstance {
                widget_type: "textbox".to_string(),
                instance: WidgetInstance {
                    ndc_min,
                    ndc_max,
                    value_t: 0.0,
                    orientation: 0.0,
                    itime: viewport.time_seconds,
                    uniform_a: [0.0; 4],
                    uniform_b: [0.0; 4],
                    uniform_c: [0.0; 4],
                    uniform_d: [0.0; 4],
                    color_a: [bg_color.r, bg_color.g, bg_color.b, bg_color.a],
                    color_b: [0.0; 4],
                    color_c: [0.0; 4],
                    color_d: [0.0; 4],
                    corner_radius: 0.0,
                    pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                },
                is_background: true,
            });
        }

        let content_width = (node.rect.width - TEXT_PADDING_H * 2.0).max(1.0);
        let (display_text, display_color) = if text.is_empty() {
            (placeholder.clone(), placeholder_color)
        } else {
            (text.clone(), text_color)
        };
        let transparent = Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        let line_height = TEXTBOX_LINE_HEIGHT;
        let max_lines = ((node.rect.height - TEXT_PADDING_V * 2.0) / line_height)
            .floor()
            .max(1.0) as usize;
        ensure_char_widths_cached_at_render(&display_text, font_size, viewport.cell_w);
        let wrapped_lines =
            wrap_text_to_measured_lines(&display_text, content_width, font_size, viewport.cell_w);
        let cursor_pos = state.cursor_pos.min(text.chars().count());
        let empty_cursor_lines;
        let cursor_lines: &[WrappedLine] = if text.is_empty() {
            empty_cursor_lines = [WrappedLine {
                start: 0,
                end: 0,
                text: String::new(),
            }];
            &empty_cursor_lines
        } else {
            &wrapped_lines
        };
        let cursor_row = measured_cursor_line(cursor_lines, cursor_pos);
        let first_visible_line = if is_focused && cursor_row >= max_lines {
            cursor_row + 1 - max_lines
        } else {
            0
        };
        if !text.is_empty()
            && let Some((sel_start, sel_end)) = selection_range(&state)
        {
            for (line_idx, line) in wrapped_lines
                .iter()
                .skip(first_visible_line)
                .take(max_lines)
                .enumerate()
            {
                let start = sel_start.max(line.start);
                let end = sel_end.min(line.end);
                if start >= end {
                    continue;
                }
                let x0 = node.rect.col
                    + TEXT_PADDING_H
                    + text_range_width_from_char_cache(
                        &text,
                        font_size,
                        line.start,
                        start,
                        viewport.cell_w.max(1.0),
                    );
                let width = text_range_width_from_char_cache(
                    &text,
                    font_size,
                    start,
                    end,
                    viewport.cell_w.max(1.0),
                );
                if width > 0.0 {
                    prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                        rect: Rect {
                            row: node.rect.row + TEXT_PADDING_V + line_idx as f32 * line_height,
                            col: x0,
                            width,
                            height: line_height,
                        },
                        color: selection_color,
                    }));
                }
            }
        }

        for (line_idx, line) in wrapped_lines
            .iter()
            .skip(first_visible_line)
            .take(max_lines)
            .enumerate()
        {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: node.rect.row + TEXT_PADDING_V + line_idx as f32 * line_height,
                    col: node.rect.col + TEXT_PADDING_H,
                    align_width: 0.0,
                    h_align: 0.0,
                    text: line.text.clone(),
                    font_size,
                    scale: 1.0,
                    fg: display_color,
                    bg: transparent,
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }

        if is_focused {
            let visible_cursor_row = cursor_row.saturating_sub(first_visible_line);
            let line_start = cursor_lines
                .get(cursor_row)
                .map(|line| line.start)
                .unwrap_or(0);
            let cursor_col = node.rect.col
                + TEXT_PADDING_H
                + text_range_width_from_char_cache(
                    &text,
                    font_size,
                    line_start,
                    cursor_pos,
                    viewport.cell_w.max(1.0),
                );
            let cursor_rect = Rect {
                row: node.rect.row
                    + TEXT_PADDING_V
                    + visible_cursor_row as f32 * line_height
                    + 0.05,
                col: cursor_col,
                width: 0.08,
                height: (line_height - 0.1).max(0.2),
            };
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: cursor_rect,
                color: cursor_color,
            }));
        }

        prims
    }
}

#[cfg(test)]
mod tests {

    fn ctrl(c: char) -> WidgetKeyEvent {
        WidgetKeyEvent { code: KeyCode::Char(c), modifiers: KeyModifiers::CONTROL }
    }

    #[test]
    fn emacs_line_keys_move_to_start_and_end() {
        let mut state = TextInputState { cursor_pos: 3, selection_anchor: Some(1), selecting: false };
        assert!(matches!(
            apply_emacs_line_key("hello", &mut state, ctrl('a'), true),
            Some(TextEditOutcome::StateOnly)
        ));
        assert_eq!((state.cursor_pos, state.selection_anchor), (0, None));
        apply_emacs_line_key("hello", &mut state, ctrl('e'), true);
        assert_eq!(state.cursor_pos, 5);
    }

    #[test]
    fn emacs_ctrl_k_kills_to_end_of_line() {
        let mut state = TextInputState { cursor_pos: 4, ..Default::default() };
        let Some(TextEditOutcome::Changed(new)) =
            apply_emacs_line_key("kick drum", &mut state, ctrl('k'), true)
        else {
            panic!("ctrl-k should edit");
        };
        assert_eq!((new.as_str(), state.cursor_pos), ("kick", 4));
        // At the end there is nothing to kill.
        assert!(matches!(
            apply_emacs_line_key("kick", &mut state, ctrl('k'), true),
            Some(TextEditOutcome::StateOnly)
        ));
        // Multi-line: kill stops at the newline, then a second kill joins.
        let mut state = TextInputState { cursor_pos: 1, ..Default::default() };
        let Some(TextEditOutcome::Changed(new)) = apply_emacs_line_key("ab\ncd", &mut state, ctrl('k'), true) else { panic!() };
        assert_eq!(new, "a\ncd");
        let Some(TextEditOutcome::Changed(new)) = apply_emacs_line_key(&new, &mut state, ctrl('k'), true) else { panic!() };
        assert_eq!(new, "acd");
    }

    #[test]
    fn emacs_line_keys_off_platform_leave_ctrl_a_to_select_all() {
        let mut state = TextInputState { cursor_pos: 2, ..Default::default() };
        assert!(apply_emacs_line_key("hello", &mut state, ctrl('a'), false).is_none());
        // Cmd-A is never an Emacs key.
        let cmd_a = WidgetKeyEvent { modifiers: KeyModifiers::SUPER, ..ctrl('a') };
        assert!(apply_emacs_line_key("hello", &mut state, cmd_a, true).is_none());
        apply_text_entry_key("hello", &mut state, cmd_a, false, None);
        assert_eq!(selection_range(&state), Some((0, 5)));
    }
    use super::*;

    #[test]
    fn select_all_on_focus_selects_the_full_unicode_value() {
        let widget_id = u64::MAX - 41;
        select_all(widget_id, "Aurora ✨");
        let state = get_state(widget_id);
        assert_eq!(state.cursor_pos, 8);
        assert_eq!(selection_range(&state), Some((0, 8)));
    }

    #[test]
    fn render_pass_populates_char_cache_on_measure_miss() {
        struct FixedMeasurer;
        impl crate::layout::TextMeasurer for FixedMeasurer {
            fn measure_text_px(&self, text: &str, font_size: f32) -> f32 {
                text.chars().count() as f32 * font_size
            }
            fn line_height_px(&self, font_size: f32) -> f32 {
                font_size
            }
        }
        crate::widget_render::set_render_text_measurer(std::rc::Rc::new(FixedMeasurer));

        // No measure() ran for this value (subtree layout reuse skips measure
        // when the size is unchanged), so the render path must populate the
        // cache itself instead of using the narrow 0.55*font_size fallback.
        let text = "lush sound";
        let font_size = 17.5;
        let cell_w = 2.0;
        let char_count = text.chars().count();
        let expected_end = char_count as f32 * font_size / cell_w;

        let cursor_x = cursor_x_from_char_cache(text, font_size, char_count, cell_w);
        assert!(
            (cursor_x - expected_end).abs() < 1e-4,
            "caret must sit at the true end of text, got {cursor_x} expected {expected_end}"
        );

        // The select-all-on-focus highlight uses the same metrics source.
        let sel_width = text_range_width_from_char_cache(text, font_size, 0, char_count, cell_w);
        assert!(
            (sel_width - expected_end).abs() < 1e-4,
            "selection highlight must cover the full rendered text width"
        );
    }

    fn clearable_field(value: &str) -> LayoutNode {
        let props = HashMap::from([
            ("value".to_string(), Value::String(value.to_string())),
            ("clearable".to_string(), Value::Bool(true)),
        ]);
        LayoutNode {
            widget_id: u64::MAX - 42,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "text-input".to_string(),
            rect: Rect { row: 0.0, col: 0.0, width: 20.0, height: 1.5 },
            props,
            children: Vec::new(),
            focusable: true,
            animation: Default::default(),
        }
    }

    #[test]
    fn clearable_field_clears_from_its_button_only_while_it_has_text() {
        let node = clearable_field("kick");
        let button = clear_button_rect(&node, 10.0, 20.0).expect("button while there is text");
        assert!(button.col + button.width <= node.rect.width, "button sits inside the field");
        let (col, row) = (button.col + button.width * 0.5, button.row + button.height * 0.5);
        let down = MouseEventKind::Down(MouseButton::Left);
        let outcome = TEXT_INPUT_WIDGET.mouse_event(
            &node, down, col, row, None, None, KeyModifiers::NONE, 10.0, 20.0,
        );
        let MouseEventOutcome::Dispatch(event) = outcome else {
            panic!("a click on the button dispatches a clear");
        };
        assert!(matches!(&event, WidgetEvent::Custom(Value::String(text)) if text.is_empty()));

        assert!(clear_button_rect(&clearable_field(""), 10.0, 20.0).is_none(), "no button when empty");
        let mut plain = clearable_field("kick");
        plain.props.remove("clearable");
        assert!(clear_button_rect(&plain, 10.0, 20.0).is_none(), "opt-in only");
    }

    #[test]
    fn textbox_wraps_long_words_and_keeps_explicit_breaks() {
        assert_eq!(
            wrap_text_to_lines("abc defghij\nz", 5),
            vec![
                "abc ".to_string(),
                "defgh".to_string(),
                "ij".to_string(),
                "z".to_string()
            ]
        );
    }

    #[test]
    fn textbox_cursor_tracks_wrapped_rows() {
        assert_eq!(cursor_line_col("abc def", 7, 4), (1, 3));
    }

    #[test]
    fn measured_textbox_wraps_at_cached_widths() {
        let text = "abcd efghij";
        CHAR_WIDTH_CACHE.with(|cache| {
            let mut table = CharWidthTable::new(10.0);
            for ch in ['a', 'b', 'c', 'd'] {
                table.insert(ch, 2.0);
            }
            table.insert(' ', 0.5);
            for ch in ['e', 'f', 'g', 'h', 'i', 'j'] {
                table.insert(ch, 1.0);
            }
            cache.borrow_mut().insert(12.0f32.to_bits(), table);
        });
        let lines = wrap_text_to_measured_lines(text, 5.0, 12.0, 10.0);
        assert_eq!(
            lines,
            vec![
                WrappedLine {
                    start: 0,
                    end: 2,
                    text: "ab".to_string()
                },
                WrappedLine {
                    start: 2,
                    end: 5,
                    text: "cd ".to_string()
                },
                WrappedLine {
                    start: 5,
                    end: 10,
                    text: "efghi".to_string()
                },
                WrappedLine {
                    start: 10,
                    end: 11,
                    text: "j".to_string()
                },
            ]
        );
    }

    #[test]
    fn inserting_text_replaces_selection_and_moves_cursor() {
        let mut state = TextInputState {
            cursor_pos: 5,
            selection_anchor: Some(1),
            selecting: false,
        };
        let new = insert_text_edit("abcdef", &mut state, "X");
        assert_eq!(new, "aXf");
        assert_eq!(state.cursor_pos, 2);
        assert_eq!(selection_range(&state), None);
    }

    #[test]
    fn delete_removes_selection_before_single_character() {
        let mut state = TextInputState {
            cursor_pos: 2,
            selection_anchor: Some(5),
            selecting: false,
        };
        let new = delete_edit("abcdef", &mut state).expect("delete selection");
        assert_eq!(new, "abf");
        assert_eq!(state.cursor_pos, 2);
        assert_eq!(selection_range(&state), None);
    }

    #[test]
    fn text_input_state_change_does_not_bump_layout_generation() {
        let widget_id = 0x5445_5854_0001u64;
        set_state(
            widget_id,
            TextInputState {
                cursor_pos: 0,
                selection_anchor: None,
                selecting: false,
            },
        );
        let gen_before = crate::widget_render::widget_state_generation();
        let layout_gen_before = crate::widget_render::widget_layout_state_generation();
        set_state(
            widget_id,
            TextInputState {
                cursor_pos: 3,
                selection_anchor: None,
                selecting: false,
            },
        );
        assert_ne!(
            crate::widget_render::widget_state_generation(),
            gen_before,
            "caret move must bump the widget's own revision"
        );
        assert_eq!(
            crate::widget_render::widget_layout_state_generation(),
            layout_gen_before,
            "caret move must not invalidate layout or cross-tile scenes"
        );
    }

    #[test]
    fn textbox_and_text_input_clicks_use_live_cell_width_and_scale_after_zoom_change() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};

        struct ZoomableMeasurer {
            scale_bits: Arc<AtomicU32>,
        }
        impl crate::layout::TextMeasurer for ZoomableMeasurer {
            fn measure_text_px(&self, text: &str, font_size: f32) -> f32 {
                text.chars()
                    .map(|ch| self.char_advance_px(ch, font_size))
                    .sum()
            }
            fn char_advance_face_px(
                &self,
                ch: char,
                font_size: f32,
                _face: crate::ui::glyph_atlas::TextFace,
            ) -> f32 {
                let scale = f32::from_bits(self.scale_bits.load(Ordering::Relaxed));
                let factor = match ch {
                    'i' | 'l' | ' ' => 0.30,
                    'm' | 'w' => 0.95,
                    _ => 0.55,
                };
                font_size * factor * scale
            }
            fn line_height_px(&self, font_size: f32) -> f32 {
                let scale = f32::from_bits(self.scale_bits.load(Ordering::Relaxed));
                font_size * scale
            }
        }

        let scale_bits = Arc::new(AtomicU32::new(3.0f32.to_bits()));
        crate::widget_render::set_ui_scale_factor(3.0);
        crate::widget_render::set_render_text_measurer(std::rc::Rc::new(ZoomableMeasurer {
            scale_bits: Arc::clone(&scale_bits),
        }));

        // Populate cache at initial "saved zoom" (1.5x on 2x Retina -> scale=3.0, cell_w=24.0).
        let font_size = 12.0;
        let text = "iiiiii mmmmmm iiiiii mmmmmm";
        let initial_cell_w = 24.0;
        ensure_char_widths_cached_at_render(text, font_size, initial_cell_w);

        // Simulate changing zoom (e.g. down to 1.0x -> scale=2.0, cell_w=16.0) without
        // having re-measured the widget first, then clicking on both lines of a wrapped
        // textbox and inside a single-line text-input.
        let new_scale = 2.0f32;
        let new_cell_w = 16.0f32;
        scale_bits.store(new_scale.to_bits(), Ordering::Relaxed);
        crate::widget_render::set_ui_scale_factor(new_scale);

        let textbox = LayoutNode {
            widget_id: 0x5445_5854_0010,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "textbox".to_string(),
            rect: Rect { row: 2.0, col: 4.0, width: 14.0, height: 4.0 },
            props: HashMap::from([
                ("value".to_string(), Value::String(text.to_string())),
                ("font-size".to_string(), Value::Number(font_size as f64)),
            ]),
            children: Vec::new(),
            focusable: true,
            animation: Default::default(),
        };
        let content_width = textbox.rect.width - TEXT_PADDING_H * 2.0;
        let wrapped = wrap_text_to_measured_lines(text, content_width, font_size, new_cell_w);
        assert!(wrapped.len() >= 2, "expected wrapped lines at width {content_width}: {wrapped:?}");

        // Click near the end of line 0 and in the middle of line 1 using exact rendered X.
        for (line_idx, line) in wrapped.iter().enumerate() {
            let line_len = line.end - line.start;
            let target_offset = line_len.saturating_sub(2);
            let target_char = line.start + target_offset;
            let x_cells = text_range_width_from_char_cache(
                text,
                font_size,
                line.start,
                target_char,
                new_cell_w,
            );
            let click_col = textbox.rect.col + TEXT_PADDING_H + x_cells + 0.01;
            let click_row = textbox.rect.row + TEXT_PADDING_V + (line_idx as f32 + 0.5) * TEXTBOX_LINE_HEIGHT;
            TEXTBOX_WIDGET.mouse_event(
                &textbox,
                MouseEventKind::Down(MouseButton::Left),
                click_col,
                click_row,
                None,
                None,
                KeyModifiers::NONE,
                new_cell_w,
                32.0,
            );
            assert_eq!(
                get_state(textbox.widget_id).cursor_pos,
                target_char,
                "textbox click on line {line_idx} must land on exact rendered char {target_char}"
            );
        }

        // Now change scale again WITHOUT calling any render/measure helper first, and click
        // an unfocused text-input where a stale cache from the prior scale is still sitting
        // in CHAR_WIDTH_CACHE.
        let zoom2_scale = 3.6f32;
        let zoom2_cell_w = 29.0f32;
        scale_bits.store(zoom2_scale.to_bits(), Ordering::Relaxed);
        crate::widget_render::set_ui_scale_factor(zoom2_scale);

        let input_text = "illicit mammoth";
        let input = LayoutNode {
            widget_id: 0x5445_5854_0011,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "text-input".to_string(),
            rect: Rect { row: 0.0, col: 1.0, width: 30.0, height: 1.5 },
            props: HashMap::from([
                ("value".to_string(), Value::String(input_text.to_string())),
                ("font-size".to_string(), Value::Number(font_size as f64)),
            ]),
            children: Vec::new(),
            focusable: true,
            animation: Default::default(),
        };
        let target_char = 10usize;
        let expected_x: f32 = input_text
            .chars()
            .take(target_char)
            .map(|ch| {
                let factor = match ch {
                    'i' | 'l' | ' ' => 0.30,
                    'm' | 'w' => 0.95,
                    _ => 0.55,
                };
                font_size * factor * zoom2_scale / zoom2_cell_w
            })
            .sum();
        TEXT_INPUT_WIDGET.mouse_event(
            &input,
            MouseEventKind::Down(MouseButton::Left),
            input.rect.col + TEXT_PADDING_H + expected_x + 0.01,
            input.rect.row + 0.5,
            None,
            None,
            KeyModifiers::NONE,
            zoom2_cell_w,
            58.0,
        );
        assert_eq!(
            get_state(input.widget_id).cursor_pos,
            target_char,
            "text-input click after zoom change must land on exact char {target_char}"
        );

        crate::widget_render::set_ui_scale_factor(crate::widget_render::UI_DESIGN_REFERENCE_SCALE);
    }
}
