use crate::layout::MeasureCtx;
use std::cell::RefCell;
use std::collections::HashMap;

/// Bounded per-character advance table in layout cells for one `(font_size, cell_w, ui_scale)`.
/// Measuring per character rather than per full string avoids O(N²) memory growth
/// and eliminates redundant re-measurement of every node label on each layout pass.
#[derive(Clone, Debug)]
struct CharAdvanceTable {
    cell_w: f32,
    ui_scale_bits: u32,
    ascii: [f32; 128],
    other: HashMap<char, f32>,
    /// Running sample totals across characters seen by `cache_text_widths`, used
    /// by `measured_average_advance_cells_per_point`.
    sample_sum_cells: f32,
    sample_chars: usize,
}

impl CharAdvanceTable {
    fn new(cell_w: f32) -> Self {
        Self {
            cell_w,
            ui_scale_bits: super::super::ui_px_scale().to_bits(),
            ascii: [f32::NAN; 128],
            other: HashMap::new(),
            sample_sum_cells: 0.0,
            sample_chars: 0,
        }
    }

    fn matches(&self, cell_w: f32) -> bool {
        (cell_w <= 0.0 || self.cell_w.to_bits() == cell_w.max(1.0).to_bits())
            && self.ui_scale_bits == super::super::ui_px_scale().to_bits()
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
    /// Exact per-character advances in layout cells, keyed by `font_size.to_bits()`.
    /// A cell-width change resets the table for that font size so geometry from
    /// an older viewport is never reused.
    static CHAR_ADVANCES: RefCell<HashMap<u32, CharAdvanceTable>> =
        RefCell::new(HashMap::new());
    /// Most recent viewport `cell_w` observed during measure or render, used to
    /// lazily initialize font-size tables (e.g. 10.5pt port tooltips or 13pt
    /// agentic bubbles) that first appear on a paint-only interaction without a
    /// full relayout.
    static LAST_RENDER_CELL_W: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

pub(super) fn note_render_cell_w(cell_w: f32) {
    if cell_w.is_finite() && cell_w > 0.0 {
        LAST_RENDER_CELL_W.with(|c| c.set(cell_w));
    }
}

/// The measured geometry used by a preview belongs to the editing viewport,
/// even when source/layout preparation runs on a worker.
pub(super) struct TextMetricsSnapshot(HashMap<u32, CharAdvanceTable>);

impl TextMetricsSnapshot {
    pub(super) fn capture() -> Self {
        Self(CHAR_ADVANCES.with(|cache| cache.borrow().clone()))
    }

    pub(super) fn with<R>(self, work: impl FnOnce() -> R) -> R {
        struct Restore(TextMetricsSnapshot);
        impl Drop for Restore {
            fn drop(&mut self) {
                CHAR_ADVANCES.with(|cache| {
                    *cache.borrow_mut() = std::mem::take(&mut self.0.0);
                });
            }
        }
        let previous = CHAR_ADVANCES.with(|cache| {
            std::mem::replace(&mut *cache.borrow_mut(), self.0)
        });
        let _restore = Restore(TextMetricsSnapshot(previous));
        work()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct MeasuredLine {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) text: String,
}

pub(super) fn cache_text_widths(text: String, font_size: f32, ctx: &MeasureCtx<'_>) {
    cache_text_widths_str(&text, font_size, ctx);
}

pub(super) fn cache_text_widths_str(text: &str, font_size: f32, ctx: &MeasureCtx<'_>) {
    let Some(measurer) = ctx.text_measurer else {
        return;
    };
    let cell_w = ctx.cell_w.max(1.0);
    note_render_cell_w(cell_w);
    let font_bits = font_size.to_bits();
    CHAR_ADVANCES.with(|cache| {
        let mut cache = cache.borrow_mut();
        let table = cache
            .entry(font_bits)
            .or_insert_with(|| CharAdvanceTable::new(cell_w));
        if !table.matches(cell_w) {
            *table = CharAdvanceTable::new(cell_w);
        }
        for ch in text.chars() {
            let width = match table.get(ch) {
                Some(existing) => existing,
                None => {
                    let measured = measurer.char_advance_px(ch, font_size) / cell_w;
                    table.insert(ch, measured);
                    measured
                }
            };
            if width.is_finite() && width > 0.0 && table.sample_chars < 4096 {
                table.sample_sum_cells += width;
                table.sample_chars += 1;
            }
        }
    });
}

fn ensure_table_mut(
    cache: &mut HashMap<u32, CharAdvanceTable>,
    font_size: f32,
) -> Option<&mut CharAdvanceTable> {
    let font_bits = font_size.to_bits();
    let cell_w = LAST_RENDER_CELL_W.with(std::cell::Cell::get);
    if cache
        .get(&font_bits)
        .is_some_and(|table| table.matches(cell_w))
    {
        return cache.get_mut(&font_bits);
    }
    if !(cell_w.is_finite() && cell_w > 0.0) {
        return None;
    }
    // Only lazily initialize or rebuild a font-size table when a live render
    // text measurer is registered; headless tests without a measurer keep
    // returning `None`.
    let has_measurer = super::super::with_render_text_measurer(|_| ()).is_some();
    if !has_measurer {
        return None;
    }
    let table = cache
        .entry(font_bits)
        .or_insert_with(|| CharAdvanceTable::new(cell_w.max(1.0)));
    if !table.matches(cell_w) {
        *table = CharAdvanceTable::new(cell_w.max(1.0));
    }
    Some(table)
}

fn char_width_in_table(table: &mut CharAdvanceTable, ch: char, font_size: f32) -> Option<f32> {
    if let Some(width) = table.get(ch) {
        return Some(width);
    }
    let cell_w = table.cell_w.max(1.0);
    let measured = super::super::with_render_text_measurer(|measurer| {
        measurer.char_advance_px(ch, font_size) / cell_w
    })?;
    table.insert(ch, measured);
    Some(measured)
}

pub(super) fn measured_cursor_offset(text: &str, font_size: f32, cursor_pos: usize) -> Option<f32> {
    CHAR_ADVANCES.with(|cache| {
        let mut cache = cache.borrow_mut();
        let table = ensure_table_mut(&mut cache, font_size)?;
        let mut sum = 0.0f32;
        for ch in text.chars().take(cursor_pos) {
            sum += char_width_in_table(table, ch, font_size)?;
        }
        Some(sum)
    })
}

pub(super) fn measured_text_width(text: &str, font_size: f32) -> Option<f32> {
    CHAR_ADVANCES.with(|cache| {
        let mut cache = cache.borrow_mut();
        let table = ensure_table_mut(&mut cache, font_size)?;
        let mut sum = 0.0f32;
        for ch in text.chars() {
            sum += char_width_in_table(table, ch, font_size)?;
        }
        Some(sum)
    })
}

/// Sane bounds for an average glyph advance expressed in layout cells per point
/// of font size. The patcher font renders around 0.06; anything outside this
/// range means the sample was degenerate, not that the font changed.
const MIN_ADVANCE_CELLS_PER_POINT: f32 = 0.03;
const MAX_ADVANCE_CELLS_PER_POINT: f32 = 0.12;
/// Minimum number of measured characters before the sample is trusted.
const MIN_ADVANCE_SAMPLE_CHARS: usize = 8;

/// Average glyph advance in layout cells per point of font size, derived from
/// whatever the renderer has already measured on this thread.
///
/// Cached advances are already in cells, so this calibration carries no pixel
/// units and is therefore immune to the display scale factor. Returns `None`
/// until enough text has been measured to sample.
pub(super) fn measured_average_advance_cells_per_point() -> Option<f32> {
    CHAR_ADVANCES.with(|cache| {
        let cache = cache.borrow();
        let mut cells_per_point = 0.0_f32;
        let mut chars = 0usize;
        for (font_bits, table) in cache.iter() {
            let font_size = f32::from_bits(*font_bits);
            if !font_size.is_finite() || font_size <= 0.0 || table.sample_chars == 0 {
                continue;
            }
            if !table.sample_sum_cells.is_finite() || table.sample_sum_cells <= 0.0 {
                continue;
            }
            cells_per_point += table.sample_sum_cells / font_size;
            chars += table.sample_chars;
        }
        (chars >= MIN_ADVANCE_SAMPLE_CHARS)
            .then(|| cells_per_point / chars as f32)
            .filter(|advance| {
                (MIN_ADVANCE_CELLS_PER_POINT..=MAX_ADVANCE_CELLS_PER_POINT).contains(advance)
            })
    })
}

pub(super) fn measured_closest_char_index(
    text: &str,
    font_size: f32,
    target_x: f32,
) -> Option<usize> {
    CHAR_ADVANCES.with(|cache| {
        let mut cache = cache.borrow_mut();
        let table = ensure_table_mut(&mut cache, font_size)?;
        let mut x = 0.0f32;
        let mut count = 0usize;
        for (idx, ch) in text.chars().enumerate() {
            let width = char_width_in_table(table, ch, font_size)?;
            if target_x < x + width * 0.5 {
                return Some(idx);
            }
            x += width;
            count = idx + 1;
        }
        Some(count)
    })
}

pub(super) fn wrap_measured_text(
    text: &str,
    max_width_cells: f32,
    font_size: f32,
) -> Option<Vec<MeasuredLine>> {
    let widths = measured_glyph_widths(text, font_size)?;
    Some(wrap_text_with_widths(text, &widths, max_width_cells))
}

/// Per-glyph advances of `text` in layout cells, as the measure pass cached
/// them.
pub(super) fn measured_glyph_widths(text: &str, font_size: f32) -> Option<Vec<f32>> {
    CHAR_ADVANCES.with(|cache| {
        let mut cache = cache.borrow_mut();
        let table = ensure_table_mut(&mut cache, font_size)?;
        let mut widths = Vec::with_capacity(text.len());
        for ch in text.chars() {
            widths.push(char_width_in_table(table, ch, font_size)?);
        }
        Some(widths)
    })
}

/// Greedy word wrap of `text` against `widths` (one advance per char): breaks
/// after the last whitespace that fits, mid-word only when a word is wider
/// than the line, and always at `\n`.
pub(super) fn wrap_text_with_widths(
    text: &str,
    widths: &[f32],
    max_width_cells: f32,
) -> Vec<MeasuredLine> {
    let max_width_cells = max_width_cells.max(0.25);
    let chars = text.chars().collect::<Vec<_>>();
    if chars.is_empty() {
        return vec![MeasuredLine {
            start: 0,
            end: 0,
            text: String::new(),
        }];
    }

    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut idx = 0usize;
    let mut width = 0.0f32;
    let mut last_break_after: Option<usize> = None;
    while idx < chars.len() {
        if chars[idx] == '\n' {
            lines.push(MeasuredLine {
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
            lines.push(MeasuredLine {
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
    lines.push(MeasuredLine {
        start,
        end: chars.len(),
        text: chars[start..].iter().collect(),
    });
    lines
}
