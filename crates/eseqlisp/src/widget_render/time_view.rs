use crate::layout::Rect;

/// Keep consecutive rendered timeline marks far enough apart that the ruler
/// remains readable. Timeline geometry is expressed in text cells; six
/// cells leave roughly three label-widths around a three-digit bar number,
/// which is enough separation to scan the ruler without wasting horizontal
/// breathing room at the normal UI scale.
const MIN_VISIBLE_GRID_SPACING_CELLS: f64 = 6.0;
/// Past this zoom (cells per beat) a bars/beats grid is "zoomed in": it
/// draws (and snaps to) `ZOOMED_GRID_SUBDIVISION` times finer, down to
/// `ZOOMED_MIN_GRID_SPACING_CELLS` apart, for micro edits.
const ZOOMED_CELLS_PER_BEAT: f64 = 48.0;
const ZOOMED_GRID_SUBDIVISION: f64 = 4.0;
const ZOOMED_MIN_GRID_SPACING_CELLS: f64 = 1.5;
/// A tempo grid subdivides its beat this far (sixteenths) once there is
/// room, and keeps its lines closer than a seconds grid: they are the thing
/// being read. Bar lines carry labels, and beats too ("1.2") once a beat is
/// `TEMPO_BEAT_LABEL_CELLS` wide.
const TEMPO_GRID_SUBDIVISION: f64 = 4.0;
const TEMPO_MIN_GRID_SPACING_CELLS: f64 = 3.0;
const TEMPO_BEAT_LABEL_CELLS: f64 = 7.0;

/// A tempo grid's finest step: a sixteenth of `beat` seconds.
fn tempo_sixteenth(beat: f64) -> f64 {
    beat.max(0.001) / TEMPO_GRID_SUBDIVISION
}

/// Where the grid's lines are counted from: a tempo ruler's bar 1, else 0.
fn grid_origin(ruler: Option<&TimeRuler>) -> f64 {
    match ruler.map(|r| &r.mode) {
        Some(TimeRulerMode::Tempo { origin, .. }) => *origin,
        _ => 0.0,
    }
}

#[derive(Clone)]
pub struct TimeRuler {
    pub mode: TimeRulerMode,
    /// Tempo rulers: warp markers as `(seconds, beat)` (beat 0 the origin's
    /// bar 1), sorted and strictly rising in both. With two or more, the
    /// grid's beats sit where the markers put them, piecewise between them
    /// and on the end segments' slopes past them.
    pub markers: Vec<(f64, f64)>,
}

impl TimeRuler {
    /// A widget's `:time-ruler` map: `(dict :mode :seconds)`, `(dict :mode
    /// :bars-beats :beats-per-bar n)` or `(dict :mode :tempo :bpm b :origin
    /// t :beats-per-bar n :markers ((seconds beat) ...))` (origin: bar 1's
    /// time, seconds; markers, two or more, warp the grid between them).
    pub fn from_map(map: &std::collections::HashMap<String, crate::vm::Value>) -> Option<Self> {
        use crate::vm::Value;
        let number = |key: &str| finite_number(map.get(key)?);
        let beats_per_bar = number("beats-per-bar").unwrap_or(4.0).max(1.0) as i64;
        let mode = match map.get("mode") {
            Some(Value::Keyword(mode) | Value::String(mode)) => mode.as_str(),
            _ => return None,
        };
        let mode = match mode {
            "seconds" => TimeRulerMode::Seconds,
            "bars-beats" => TimeRulerMode::BarsBeats { beats_per_bar },
            "tempo" => {
                let bpm = number("bpm").filter(|bpm| *bpm > 0.0)?;
                TimeRulerMode::Tempo { origin: number("origin").unwrap_or(0.0), beat: 60.0 / bpm, beats_per_bar }
            }
            _ => return None,
        };
        let markers = match (&mode, map.get("markers")) {
            (TimeRulerMode::Tempo { .. }, Some(Value::List(items))) => parse_markers(items),
            _ => Vec::new(),
        };
        Some(Self { mode, markers })
    }

    /// The piecewise markers, when there are enough to warp the grid.
    fn warp(&self) -> Option<&[(f64, f64)]> {
        (matches!(self.mode, TimeRulerMode::Tempo { .. }) && self.markers.len() >= 2).then_some(&self.markers)
    }

    /// Axis seconds to grid time, the uniform tempo time the grid is laid
    /// out in (`origin + beats * beat`): the same time unless warped.
    pub fn to_grid(&self, time: f64) -> f64 {
        match (self.warp(), &self.mode) {
            (Some(markers), TimeRulerMode::Tempo { origin, beat, .. }) => origin + interpolate(markers, time, false) * beat,
            _ => time,
        }
    }

    /// Grid time back to axis seconds.
    pub fn from_grid(&self, grid: f64) -> f64 {
        match (self.warp(), &self.mode) {
            (Some(markers), TimeRulerMode::Tempo { origin, beat, .. }) => {
                interpolate(markers, (grid - origin) / beat.max(0.001), true)
            }
            _ => grid,
        }
    }
}

/// A finite number, read through a reactive slot.
fn finite_number(value: &crate::vm::Value) -> Option<f64> {
    use crate::vm::Value;
    match value {
        Value::Number(n) => Some(*n),
        Value::ReactiveRef { slot, .. } => Some(crate::reactive::read_float_slot(slot)),
        _ => None,
    }
    .filter(|n| n.is_finite())
}

/// `((seconds beat) ...)` as pairs, keeping only a strictly rising run.
fn parse_markers(items: &[std::rc::Rc<std::cell::RefCell<crate::vm::Value>>]) -> Vec<(f64, f64)> {
    use crate::vm::Value;
    let number = finite_number;
    let mut markers: Vec<(f64, f64)> = Vec::new();
    for item in items {
        let Value::List(pair) = &*item.borrow() else { continue };
        let (Some(time), Some(beat)) = (
            pair.first().and_then(|value| number(&value.borrow())),
            pair.get(1).and_then(|value| number(&value.borrow())),
        ) else {
            continue;
        };
        if markers.last().is_none_or(|&(last_time, last_beat)| time > last_time && beat > last_beat) {
            markers.push((time, beat));
        }
    }
    markers
}

/// Piecewise-linear lookup in `(seconds, beat)` markers (two or more): a
/// beat from seconds, or (`inverse`) seconds from a beat; past the ends,
/// the end segments' slopes. Keep in step with the sequencer's
/// `instruments::warp_map::WarpMap` (which plays what this draws).
fn interpolate(markers: &[(f64, f64)], x: f64, inverse: bool) -> f64 {
    let key = |marker: &(f64, f64)| if inverse { marker.1 } else { marker.0 };
    let value = |marker: &(f64, f64)| if inverse { marker.0 } else { marker.1 };
    let i = markers.partition_point(|marker| key(marker) <= x).clamp(1, markers.len() - 1);
    let (a, b) = (&markers[i - 1], &markers[i]);
    value(a) + (x - key(a)) * (value(b) - value(a)) / (key(b) - key(a))
}

#[derive(Clone)]
pub enum TimeRulerMode {
    BarsBeats { beats_per_bar: i64 },
    Seconds,
    /// A seconds axis gridded on a tempo instead of round seconds: a line
    /// every `beat` seconds counted from `origin` (which need not be a round
    /// time), bar lines major and numbered from 1 at the origin. For fitting
    /// a loop to free-played material, where the grid has to follow the
    /// chosen start and tempo to say anything.
    Tempo { origin: f64, beat: f64, beats_per_bar: i64 },
}

/// One visible grid line: its grid time (what its label reads), the axis
/// time it is drawn at (the same unless warp markers bend the grid), its
/// column, and whether it is a major line.
#[derive(Clone, Copy)]
struct GridMark {
    mark: f64,
    time: f64,
    col: u16,
    is_major: bool,
}

#[derive(Clone, Copy)]
pub struct TimeViewport {
    pub rect: Rect,
    pub header_height: f32,
    pub sidebar_width: f32,
    pub view_start: f64,
    pub view_duration: f64,
    pub zoom_min_duration: f64,
    pub zoom_max_duration: f64,
    /// Divides the initial zoom-adaptive grid candidate. The result is then
    /// promoted by aligned powers of two until it has enough screen space to
    /// remain readable. The resolved step drives both rendering and editing.
    pub grid_density: f64,
    /// Bars/beats only: draw and snap to the zoomed-in subdivision at every
    /// zoom, not just past `ZOOMED_CELLS_PER_BEAT`. Ruler labels and major
    /// lines keep the readable grid's spacing.
    pub fine_grid: bool,
    /// Divides the RESOLVED grid (after readability promotion), so the grid
    /// is always this many times denser than the readable one at any zoom.
    /// Drives drawing and snapping; ruler labels and major lines keep the
    /// readable grid's spacing.
    pub grid_subdivide: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeZoom {
    pub anchor_time: f64,
    pub factor: f64,
}

impl TimeViewport {
    /// This view without `fine_grid`: the grid labels are spaced by.
    fn readable(&self) -> Self {
        Self {
            fine_grid: false,
            grid_subdivide: 1.0,
            ..*self
        }
    }

    pub fn content_rect(&self) -> Rect {
        let top = self.rect.row + self.header_height.min(self.rect.height);
        let left = self.rect.col + self.sidebar_width.min(self.rect.width);
        Rect {
            row: top,
            col: left,
            width: (self.rect.width - self.sidebar_width.min(self.rect.width)).max(0.0),
            height: (self.rect.height - self.header_height.min(self.rect.height)).max(0.0),
        }
    }

    pub fn time_at_col(&self, local_col: f32) -> f64 {
        let content = self.content_rect();
        if content.width == 0.0 {
            return self.view_start;
        }
        let t = ((local_col - content.col) / content.width).clamp(0.0, 1.0) as f64;
        self.view_start + self.view_duration * t
    }

    pub fn col_for_time(&self, time: f64) -> u16 {
        let content = self.content_rect();
        if content.width <= 1.0 {
            return content.col.round() as u16;
        }
        let edge = self.edge_for_time(time);
        (content.col + edge.min((content.width - 1.0).max(0.0))).round() as u16
    }

    pub fn edge_for_time(&self, time: f64) -> f32 {
        let content = self.content_rect();
        if content.width == 0.0 {
            return 0.0;
        }
        let span = self.view_duration.max(0.0001);
        let t = ((time - self.view_start) / span).clamp(0.0, 1.0);
        (content.width as f64 * t).floor() as f32
    }

    pub fn x_for_time(&self, time: f64) -> f32 {
        let content = self.content_rect();
        if content.width == 0.0 {
            return content.col;
        }
        let span = self.view_duration.max(0.0001);
        let t = ((time - self.view_start) / span).clamp(0.0, 1.0);
        content.col + (content.width as f64 * t) as f32
    }

    pub fn playhead_col(&self, playhead_time: Option<f64>) -> Option<u16> {
        let playhead_time = playhead_time?;
        if playhead_time < self.view_start || playhead_time > self.view_start + self.view_duration {
            return None;
        }
        Some(self.col_for_time(playhead_time))
    }

    pub fn metal_playhead_x(&self, playhead_time: Option<f64>) -> Option<f32> {
        let playhead_time = playhead_time?;
        if playhead_time < self.view_start || playhead_time > self.view_start + self.view_duration {
            return None;
        }
        Some(self.x_for_time(playhead_time))
    }

    pub fn grid_columns(&self, ruler: Option<&TimeRuler>) -> Vec<(u16, bool)> {
        self.visible_grid_marks(ruler).into_iter().map(|mark| (mark.col, mark.is_major)).collect()
    }

    pub fn time_ruler_labels(&self, ruler: Option<&TimeRuler>) -> Vec<(u16, String)> {
        let Some(ruler) = ruler else {
            return Vec::new();
        };
        let mut labels = Vec::new();
        let mut last_end = None;
        let minor_labels = self.minor_labels(ruler);
        for GridMark { mark, col, is_major, .. } in self.readable().visible_grid_marks(Some(ruler)) {
            if !minor_labels && !is_major {
                continue;
            }
            let Some(label) = ruler.label_for_mark(mark, is_major) else {
                continue;
            };
            let label_len = label.chars().count() as u16;
            let min_col = self.content_rect().col.round() as u16;
            let max_col = (self.rect.col + self.rect.width).round() as u16;
            let start_col = col.max(min_col);
            let end_col = start_col + label_len;
            if end_col > max_col {
                continue;
            }
            if last_end.is_some_and(|prev| start_col <= prev) {
                continue;
            }
            labels.push((start_col, label));
            last_end = Some(end_col);
        }
        labels
    }

    pub fn metal_grid_lines(&self, ruler: Option<&TimeRuler>) -> Vec<(f32, bool)> {
        let mut lines = Vec::new();
        let mut last_x: Option<f32> = None;
        for GridMark { time, is_major, .. } in self.visible_grid_marks(ruler) {
            let x = self.x_for_time(time);
            if last_x.is_some_and(|last| (x - last).abs() < 0.01) {
                continue;
            }
            lines.push((x, is_major));
            last_x = Some(x);
        }
        lines
    }

    /// Whether marks between the major lines may carry labels: a tempo
    /// ruler names beats only when they are wide enough that a beat label
    /// never crowds out the bar label after it.
    fn minor_labels(&self, ruler: &TimeRuler) -> bool {
        match ruler.mode {
            TimeRulerMode::Tempo { beat, .. } => {
                self.content_rect().width as f64 / self.view_duration.max(0.0001) * beat >= TEMPO_BEAT_LABEL_CELLS
            }
            _ => true,
        }
    }

    pub fn metal_time_ruler_labels(&self, ruler: Option<&TimeRuler>) -> Vec<(f32, String)> {
        let Some(ruler) = ruler else {
            return Vec::new();
        };
        let mut labels = Vec::new();
        let mut last_end = None;
        let content = self.content_rect();
        let max_x = self.rect.col + self.rect.width;
        let minor_labels = self.minor_labels(ruler);
        for GridMark { mark, time, is_major, .. } in self.readable().visible_grid_marks(Some(ruler)) {
            if !minor_labels && !is_major {
                continue;
            }
            let Some(label) = ruler.label_for_mark(mark, is_major) else {
                continue;
            };
            let x = self.x_for_time(time).max(content.col);
            let label_width = label.chars().count() as f32 * 0.58 + 0.28;
            let end_x = x + label_width;
            if end_x > max_x {
                continue;
            }
            if last_end.is_some_and(|prev| x <= prev) {
                continue;
            }
            labels.push((x, label));
            last_end = Some(end_x);
        }
        labels
    }

    pub fn zoom_action(&self, anchor_time: f64, factor: f64) -> Option<TimeZoom> {
        let min_duration = self.zoom_min_duration.min(self.zoom_max_duration);
        let max_duration = self.zoom_max_duration.max(self.zoom_min_duration);
        let next_duration = (self.view_duration / factor).clamp(min_duration, max_duration);
        if (next_duration - self.view_duration).abs() < f64::EPSILON {
            return None;
        }
        Some(TimeZoom {
            anchor_time,
            factor,
        })
    }

    pub fn grid_step(&self, ruler: Option<&TimeRuler>) -> f64 {
        self.grid_spec(ruler).0
    }

    /// `time` on the nearest line of the grid this viewport draws.
    pub fn snap_to_grid(&self, time: f64, ruler: Option<&TimeRuler>) -> f64 {
        let step = self.grid_step(ruler);
        if !(step.is_finite() && step > 0.0) {
            return time;
        }
        let origin = grid_origin(ruler);
        let grid = ruler.map_or(time, |ruler| ruler.to_grid(time));
        let snapped = origin + ((grid - origin) / step).round() * step;
        ruler.map_or(snapped, |ruler| ruler.from_grid(snapped))
    }

    fn grid_step_candidate(&self, ruler: Option<&TimeRuler>) -> f64 {
        let content = self.content_rect();
        match ruler.map(|r| &r.mode) {
            Some(TimeRulerMode::BarsBeats { .. }) => {
                let cells_per_beat = content.width as f64 / self.view_duration.max(0.0001);
                // Deep zoom keeps halving, so grid-quantized moves and trims
                // can make micro edits (Ableton zooms to a few ms).
                let step = if cells_per_beat >= 1536.0 {
                    0.0078125
                } else if cells_per_beat >= 768.0 {
                    0.015625
                } else if cells_per_beat >= 384.0 {
                    0.03125
                } else if cells_per_beat >= 192.0 {
                    0.0625
                } else if cells_per_beat >= 96.0 {
                    0.125
                } else if cells_per_beat >= 48.0 {
                    0.25
                } else if cells_per_beat >= 24.0 {
                    0.5
                } else if cells_per_beat >= 8.0 {
                    1.0
                } else if cells_per_beat >= 4.0 {
                    2.0
                } else if cells_per_beat >= 2.0 {
                    4.0
                } else if cells_per_beat >= 1.0 {
                    8.0
                } else {
                    16.0
                };
                let zoomed = if self.fine_grid || cells_per_beat >= ZOOMED_CELLS_PER_BEAT {
                    ZOOMED_GRID_SUBDIVISION
                } else {
                    1.0
                };
                step / self.grid_density.clamp(1.0, 8.0) / zoomed
            }
            Some(TimeRulerMode::Tempo { beat, .. }) => tempo_sixteenth(*beat),
            _ => {
                let cells_per_second = content.width as f64 / self.view_duration.max(0.0001);
                let step = if cells_per_second >= 200.0 {
                    0.01
                } else if cells_per_second >= 100.0 {
                    0.02
                } else if cells_per_second >= 50.0 {
                    0.05
                } else if cells_per_second >= 20.0 {
                    0.1
                } else if cells_per_second >= 10.0 {
                    0.25
                } else if cells_per_second >= 5.0 {
                    0.5
                } else if cells_per_second >= 2.0 {
                    1.0
                } else if cells_per_second >= 1.0 {
                    2.0
                } else if cells_per_second >= 0.5 {
                    5.0
                } else {
                    10.0
                };
                step / self.grid_density.clamp(1.0, 8.0)
            }
        }
    }

    /// Resolve the shared rendering and editing grid, plus the number of
    /// resolved steps between major lines. Promotion is always by powers of
    /// two, so coarser zoom levels stay aligned with finer ones.
    fn grid_spec(&self, ruler: Option<&TimeRuler>) -> (f64, i64) {
        let content = self.content_rect();
        let cells_per_time = content.width as f64 / self.view_duration.max(0.0001);
        let mut step = self.grid_step_candidate(ruler);
        let zoomed_bars = matches!(ruler.map(|r| &r.mode), Some(TimeRulerMode::BarsBeats { .. }))
            && (self.fine_grid || cells_per_time >= ZOOMED_CELLS_PER_BEAT);
        let min_spacing = if zoomed_bars {
            ZOOMED_MIN_GRID_SPACING_CELLS
        } else if matches!(ruler.map(|r| &r.mode), Some(TimeRulerMode::Tempo { .. })) {
            TEMPO_MIN_GRID_SPACING_CELLS
        } else {
            MIN_VISIBLE_GRID_SPACING_CELLS
        };
        if cells_per_time.is_finite() && cells_per_time > 0.0 {
            while step.is_finite() && step * cells_per_time < min_spacing {
                step *= 2.0;
            }
        }
        step /= self.grid_subdivide.clamp(1.0, 8.0);
        // A tempo grid is never finer than sixteenths, subdivided or not.
        if let Some(TimeRulerMode::Tempo { beat, .. }) = ruler.map(|r| &r.mode) {
            step = step.max(tempo_sixteenth(*beat));
        }

        let major_every = match ruler.map(|ruler| &ruler.mode) {
            Some(TimeRulerMode::BarsBeats { beats_per_bar }) => {
                ((*beats_per_bar).max(1) as f64 / step).round().max(1.0) as i64
            }
            // Past one bar per line every line is a bar line.
            Some(TimeRulerMode::Tempo { beat, beats_per_bar, .. }) => {
                ((*beats_per_bar).max(1) as f64 * beat.max(0.001) / step).round().max(1.0) as i64
            }
            _ => {
                (if step < 0.1 {
                    10.0
                } else if step < 1.0 {
                    5.0
                } else {
                    4.0
                }) as i64
            }
        };
        (step, major_every)
    }

    fn visible_grid_marks(&self, ruler: Option<&TimeRuler>) -> Vec<GridMark> {
        let content = self.content_rect();
        if content.width == 0.0 {
            return Vec::new();
        }

        let (step, mut major_every) = self.grid_spec(ruler);
        if self.fine_grid || self.grid_subdivide > 1.0 {
            // The fine grid's major lines are the readable grid's, so only
            // minor lines are added between them.
            let (readable_step, readable_major) = self.readable().grid_spec(ruler);
            major_every = ((readable_step * readable_major as f64) / step).round().max(1.0) as i64;
        }

        // First mark at or after view_start: a mark before it would clamp to
        // the content's left edge and draw an invented grid line/label there.
        // Marks are laid out in grid time (warp markers bend it) and drawn
        // at the axis time each maps to.
        let origin = grid_origin(ruler);
        let to_grid = |time: f64| ruler.map_or(time, |ruler| ruler.to_grid(time));
        let start = ((to_grid(self.view_start) - origin) / step).ceil() as i64;
        let end = ((to_grid(self.view_start + self.view_duration) - origin) / step).ceil() as i64;
        let mut cols = Vec::new();
        let mut last = None;
        // A steep warp segment can put millions of grid steps on screen;
        // at most a few per column can draw (the rest share a column).
        let stride = ((end - start) as f64 / (4.0 * f64::from(content.width).max(1.0))).ceil().max(1.0) as i64;

        for index in (start.div_euclid(stride) * stride..=end).step_by(stride as usize) {
            let mark = origin + index as f64 * step;
            let time = ruler.map_or(mark, |ruler| ruler.from_grid(mark));
            if time < 0.0 {
                continue;
            }
            let edge = self.edge_for_time(time);
            let col = (content.col + edge.min((content.width - 1.0).max(0.0))).round() as u16;
            let is_major = index.rem_euclid(major_every) == 0;
            if last != Some(col) {
                cols.push(GridMark { mark, time, col, is_major });
                last = Some(col);
            }
        }
        cols
    }
}

impl TimeRuler {
    pub fn label_for_mark(&self, mark: f64, is_major: bool) -> Option<String> {
        match self.mode {
            TimeRulerMode::BarsBeats { beats_per_bar } => {
                if (mark - mark.round()).abs() > 1e-6 {
                    return None;
                }
                let beat = mark.round() as i64;
                let beats_per_bar = beats_per_bar.max(1);
                let bar = beat.div_euclid(beats_per_bar) + 1;
                let beat_in_bar = beat.rem_euclid(beats_per_bar) + 1;
                if beat_in_bar == 1 {
                    Some(format!("{bar}"))
                } else {
                    Some(format!("{bar}.{beat_in_bar}"))
                }
            }
            TimeRulerMode::Tempo { origin, beat, beats_per_bar } => {
                // Bar 1 starts at the origin; the bar before it is -1. A
                // mark on a beat inside a bar reads bar.beat ("1.2").
                let beats = (mark - origin) / beat.max(0.001);
                if (beats - beats.round()).abs() > 1e-6 {
                    return None;
                }
                let beats = beats.round() as i64;
                let beats_per_bar = beats_per_bar.max(1);
                let bar = beats.div_euclid(beats_per_bar);
                let bar = if bar >= 0 { bar + 1 } else { bar };
                match beats.rem_euclid(beats_per_bar) + 1 {
                    1 => Some(format!("{bar}")),
                    _ if is_major => None,
                    beat_in_bar => Some(format!("{bar}.{beat_in_bar}")),
                }
            }
            TimeRulerMode::Seconds => {
                if !is_major {
                    return None;
                }
                if mark >= 1.0 {
                    Some(format!("{mark:.2}s"))
                } else {
                    Some(format!("{:.0}ms", mark * 1000.0))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_beats_labels_include_sub_beats() {
        let viewport = TimeViewport {
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 129.0,
                height: 8.0,
            },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 0.0,
            view_duration: 16.0,
            zoom_min_duration: 8.0,
            zoom_max_duration: 128.0,
            grid_density: 1.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        let ruler = TimeRuler {
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4 },
            markers: Vec::new(),
        };
        let labels: Vec<String> = viewport
            .time_ruler_labels(Some(&ruler))
            .into_iter()
            .map(|(_, label)| label)
            .collect();
        assert!(labels.iter().any(|label| label == "1"));
        assert!(labels.iter().any(|label| label == "1.2"));
        assert!(labels.iter().any(|label| label == "2"));
    }

    #[test]
    fn bars_beats_grid_gets_finer_when_zoomed_in() {
        let ruler = TimeRuler {
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4 },
            markers: Vec::new(),
        };
        let wide = TimeViewport {
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 0.0,
            view_duration: 4.0,
            zoom_min_duration: 0.25,
            zoom_max_duration: 128.0,
            grid_density: 1.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        let closer = TimeViewport {
            view_duration: 1.0,
            ..wide
        };

        assert_eq!(wide.grid_step(Some(&ruler)), 0.5);
        // From 48 cells a beat the grid is 4x finer, for micro edits: 128
        // cells a beat draws 128ths (0.125 / 4).
        assert_eq!(closer.grid_step(Some(&ruler)), 0.03125);
    }

    #[test]
    fn zoomed_out_bars_promote_the_shared_grid_to_eight_bar_marks() {
        let viewport = TimeViewport {
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 96.0,
                height: 8.0,
            },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 0.0,
            view_duration: 512.0,
            zoom_min_duration: 4.0,
            zoom_max_duration: 1024.0,
            grid_density: 2.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        let ruler = TimeRuler {
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4 },
            markers: Vec::new(),
        };

        assert_eq!(
            viewport.grid_step(Some(&ruler)),
            32.0,
            "rendering and editing share an eight-bar grid at this zoom"
        );
        let marks = viewport.visible_grid_marks(Some(&ruler));
        assert_eq!(
            marks[1].mark - marks[0].mark,
            32.0,
            "the rendered ruler promotes to one mark every eight bars"
        );
        assert!(
            marks.iter().all(|mark| mark.is_major),
            "at this scale every visible eight-bar mark is major"
        );
        let labels: Vec<String> = viewport
            .metal_time_ruler_labels(Some(&ruler))
            .into_iter()
            .map(|(_, label)| label)
            .take(4)
            .collect();
        assert_eq!(labels, ["1", "9", "17", "25"]);
    }

    #[test]
    fn default_arrangement_zoom_uses_one_bar_grid_for_rendering_and_editing() {
        let viewport = TimeViewport {
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 144.0,
                height: 8.0,
            },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 0.0,
            view_duration: 64.0,
            zoom_min_duration: 4.0,
            zoom_max_duration: 1024.0,
            grid_density: 2.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        let ruler = TimeRuler {
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4 },
            markers: Vec::new(),
        };

        assert_eq!(
            viewport.grid_step(Some(&ruler)),
            4.0,
            "the cursor and selection share the visible one-bar grid"
        );
        let marks = viewport.visible_grid_marks(Some(&ruler));
        assert_eq!(
            marks[1].mark - marks[0].mark,
            4.0,
            "the resolved grid renders one line per bar"
        );
    }

    #[test]
    fn fine_grid_keeps_the_zoomed_density_but_not_its_labels_or_bars() {
        let coarse = TimeViewport {
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 144.0,
                height: 8.0,
            },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 0.0,
            view_duration: 64.0,
            zoom_min_duration: 4.0,
            zoom_max_duration: 1024.0,
            grid_density: 2.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        let fine = TimeViewport {
            fine_grid: true,
            ..coarse
        };
        let ruler = TimeRuler {
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4 },
            markers: Vec::new(),
        };

        assert_eq!(coarse.grid_step(Some(&ruler)), 4.0);
        assert_eq!(fine.grid_step(Some(&ruler)), 1.0, "a line per beat at a bar-grid zoom");
        assert_eq!(
            fine.metal_time_ruler_labels(Some(&ruler)),
            coarse.metal_time_ruler_labels(Some(&ruler)),
            "labels keep the readable spacing"
        );
        let majors = |view: &TimeViewport| {
            view.metal_grid_lines(Some(&ruler))
                .into_iter()
                .filter(|(_, major)| *major)
                .map(|(x, _)| x)
                .collect::<Vec<_>>()
        };
        assert_eq!(majors(&fine), majors(&coarse), "the bar lines stay where they were");
    }

    /// `grid_subdivide` doubles whatever grid the readability floor
    /// resolved, at every zoom, and leaves the labels and bar lines alone.
    #[test]
    fn grid_subdivide_doubles_the_resolved_grid_at_every_zoom() {
        let ruler = TimeRuler {
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4 },
            markers: Vec::new(),
        };
        for view_duration in [8.0, 16.0, 64.0, 256.0] {
            let readable = TimeViewport {
                rect: Rect { row: 0.0, col: 0.0, width: 144.0, height: 8.0 },
                header_height: 1.0,
                sidebar_width: 0.0,
                view_start: 0.0,
                view_duration,
                zoom_min_duration: 4.0,
                zoom_max_duration: 1024.0,
                grid_density: 1.0,
                fine_grid: false,
                grid_subdivide: 1.0,
            };
            let doubled = TimeViewport { grid_subdivide: 2.0, ..readable };
            let step = readable.grid_step(Some(&ruler));
            assert_eq!(doubled.grid_step(Some(&ruler)), step / 2.0, "{view_duration}");
            assert_eq!(
                doubled.metal_time_ruler_labels(Some(&ruler)),
                readable.metal_time_ruler_labels(Some(&ruler)),
                "{view_duration}: labels keep the readable spacing"
            );
            let majors = |view: &TimeViewport| {
                view.metal_grid_lines(Some(&ruler))
                    .into_iter()
                    .filter(|(_, major)| *major)
                    .map(|(x, _)| x)
                    .collect::<Vec<_>>()
            };
            assert_eq!(majors(&doubled), majors(&readable), "{view_duration}: bar lines stay");
        }
    }

    /// The capture modal's grid: lines sit on the crop's start and tempo, not
    /// on round seconds, and the bar lines are numbered from the start.
    #[test]
    fn tempo_ruler_anchors_bar_lines_on_its_origin() {
        let viewport = TimeViewport {
            rect: Rect { row: 0.0, col: 0.0, width: 100.0, height: 8.0 },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 20.0,
            view_duration: 10.0,
            zoom_min_duration: 0.1,
            zoom_max_duration: 30.0,
            grid_density: 2.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        // 125 BPM from 21.484 s: a beat is 0.48 s, a bar 1.92 s.
        let ruler = TimeRuler {
            mode: TimeRulerMode::Tempo { origin: 21.484, beat: 0.48, beats_per_bar: 4 },
            markers: Vec::new(),
        };
        let marks = viewport.visible_grid_marks(Some(&ruler));
        let majors: Vec<f64> = marks.iter().filter(|m| m.is_major).map(|m| m.mark).collect();
        assert!(majors.iter().any(|m| (m - 21.484).abs() < 1e-9), "{majors:?}");
        assert!(majors.iter().any(|m| (m - 23.404).abs() < 1e-9), "{majors:?}");
        for pair in majors.windows(2) {
            assert!((pair[1] - pair[0] - 1.92).abs() < 1e-9, "{majors:?}");
        }
        // 10 cells per second: beats (4.8 cells) fit, sixteenths do not.
        assert!((viewport.grid_step(Some(&ruler)) - 0.48).abs() < 1e-9);
        assert!(marks.iter().all(|m| m.mark >= 20.0));
        assert_eq!(ruler.label_for_mark(21.484, true).as_deref(), Some("1"));
        assert_eq!(ruler.label_for_mark(23.404, true).as_deref(), Some("2"));
        assert_eq!(ruler.label_for_mark(19.564, true).as_deref(), Some("-1"));
        assert_eq!(ruler.label_for_mark(21.964, false).as_deref(), Some("1.2"));
        assert_eq!(ruler.label_for_mark(22.084, false), None, "a sixteenth has no label");
        // 4.8 cells a beat is too narrow for beat labels: bars only.
        assert!(viewport.time_ruler_labels(Some(&ruler)).iter().all(|(_, label)| !label.contains('.')));
    }

    #[test]
    fn warp_markers_bend_a_tempo_rulers_grid_and_snap() {
        let viewport = TimeViewport {
            rect: Rect { row: 0.0, col: 0.0, width: 120.0, height: 8.0 },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 0.0,
            view_duration: 6.0,
            zoom_min_duration: 0.1,
            zoom_max_duration: 30.0,
            grid_density: 1.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        // 120 BPM; bar 1 at 0 s takes 2 s, bar 2 is stretched to 3 s.
        let ruler = TimeRuler {
            mode: TimeRulerMode::Tempo { origin: 0.0, beat: 0.5, beats_per_bar: 4 },
            markers: vec![(0.0, 0.0), (2.0, 4.0), (5.0, 8.0)],
        };
        let marks = viewport.visible_grid_marks(Some(&ruler));
        let bars: Vec<(f64, f64)> = marks.iter().filter(|m| m.is_major).map(|m| (m.mark, m.time)).collect();
        // Bar lines read as bars 1, 2, 3 and sit at 0, 2 and 5 s.
        assert_eq!(bars.iter().map(|bar| bar.1).collect::<Vec<_>>(), vec![0.0, 2.0, 5.0], "{bars:?}");
        assert_eq!(ruler.label_for_mark(bars[2].0, true).as_deref(), Some("3"));
        // Beat 6 (bar 2 beat 3) is at 3.5 s; a time near it snaps there.
        let beat = viewport.grid_step(Some(&ruler));
        assert!(beat <= 0.5, "{beat}");
        assert!((viewport.snap_to_grid(3.45, Some(&ruler)) - 3.5).abs() < 1e-9);
        assert!((viewport.snap_to_grid(0.97, Some(&ruler)) - 1.0).abs() < 1e-9, "bar 1 keeps 0.5 s beats");
        // Past the last marker, the last segment's slope (0.75 s a beat).
        assert!((ruler.from_grid(4.5) - 5.75).abs() < 1e-9);
    }

    #[test]
    fn a_steep_warp_segment_draws_a_bounded_grid() {
        let viewport = TimeViewport {
            rect: Rect { row: 0.0, col: 0.0, width: 120.0, height: 8.0 },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 0.0,
            view_duration: 60.0,
            zoom_min_duration: 0.1,
            zoom_max_duration: 600.0,
            grid_density: 1.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        // A thousand beats in a millisecond, extended past the end: billions
        // of grid steps in view.
        let ruler = TimeRuler {
            mode: TimeRulerMode::Tempo { origin: 0.0, beat: 0.5, beats_per_bar: 4 },
            markers: vec![(0.0, 0.0), (0.001, 1000.0)],
        };
        let marks = viewport.visible_grid_marks(Some(&ruler));
        assert!(!marks.is_empty() && marks.len() <= 120, "{}", marks.len());
    }

    #[test]
    fn seconds_ruler_prefers_ms_when_zoomed_in() {
        let viewport = TimeViewport {
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 80.0,
                height: 8.0,
            },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 0.0,
            view_duration: 0.25,
            zoom_min_duration: 0.001,
            zoom_max_duration: 128.0,
            grid_density: 1.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        let ruler = TimeRuler {
            mode: TimeRulerMode::Seconds,
            markers: Vec::new(),
        };
        let labels: Vec<String> = viewport
            .time_ruler_labels(Some(&ruler))
            .into_iter()
            .map(|(_, label)| label)
            .collect();
        assert!(labels.iter().any(|label| label.ends_with("ms")));
    }
}
