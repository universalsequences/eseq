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

/// How far past sixteenths a tempo grid keeps halving as it zooms in
/// (to 1/1024 notes), so the lines keep up with the zoom.
const TEMPO_ZOOM_HALVINGS: i32 = 6;

/// A tempo grid's finest step (before `grid_subdivide`): sixteenths of
/// `beat` seconds halved `TEMPO_ZOOM_HALVINGS` times.
fn tempo_finest_step(beat: f64) -> f64 {
    beat.max(0.001) / TEMPO_GRID_SUBDIVISION / 2f64.powi(TEMPO_ZOOM_HALVINGS)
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
}

impl TimeRuler {
    /// A widget's `:time-ruler` map: `(dict :mode :seconds)`, `(dict :mode
    /// :bars-beats :beats-per-bar n)` or `(dict :mode :tempo :bpm b :origin
    /// t :beats-per-bar n)` (origin: bar 1's time, seconds).
    pub fn from_map(map: &std::collections::HashMap<String, crate::vm::Value>) -> Option<Self> {
        use crate::vm::Value;
        let number = |key: &str| {
            match map.get(key)? {
                Value::Number(n) => Some(*n),
                Value::ReactiveRef { slot, .. } => Some(crate::reactive::read_float_slot(slot)),
                _ => None,
            }
            .filter(|n| n.is_finite())
        };
        let beats_per_bar = number("beats-per-bar").unwrap_or(4.0).max(1.0) as i64;
        // How many time units make one beat: 1 when the axis is in beats
        // (the arrangement), 4 for a piano roll whose axis is 1/16 steps.
        let units_per_beat = number("steps-per-beat").filter(|n| *n > 0.0).unwrap_or(1.0);
        let mode = match map.get("mode") {
            Some(Value::Keyword(mode) | Value::String(mode)) => mode.as_str(),
            _ => return None,
        };
        let mode = match mode {
            "seconds" => TimeRulerMode::Seconds,
            "bars-beats" => TimeRulerMode::BarsBeats { beats_per_bar, units_per_beat },
            "tempo" => {
                let bpm = number("bpm").filter(|bpm| *bpm > 0.0)?;
                TimeRulerMode::Tempo { origin: number("origin").unwrap_or(0.0), beat: 60.0 / bpm, beats_per_bar }
            }
            _ => return None,
        };
        Some(Self { mode })
    }
}

#[derive(Clone)]
pub enum TimeRulerMode {
    /// Bars and beats over an axis of `units_per_beat` time units a beat (1
    /// for a beats axis; a step axis passes its steps per beat).
    BarsBeats { beats_per_bar: i64, units_per_beat: f64 },
    Seconds,
    /// A seconds axis gridded on a tempo instead of round seconds: a line
    /// every `beat` seconds counted from `origin` (which need not be a round
    /// time), bar lines major and numbered from 1 at the origin. For fitting
    /// a loop to free-played material, where the grid has to follow the
    /// chosen start and tempo to say anything.
    Tempo { origin: f64, beat: f64, beats_per_bar: i64 },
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
        self.visible_grid_marks(ruler)
            .into_iter()
            .map(|(_, col, is_major)| (col, is_major))
            .collect()
    }

    pub fn time_ruler_labels(&self, ruler: Option<&TimeRuler>) -> Vec<(u16, String)> {
        let Some(ruler) = ruler else {
            return Vec::new();
        };
        let mut labels = Vec::new();
        let mut last_end = None;
        let minor_labels = self.minor_labels(ruler);
        for (mark, col, is_major) in self.readable().visible_grid_marks(Some(ruler)) {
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
        self.drawn_marks(ruler)
            .into_iter()
            .map(|(_, x, is_major)| (x, is_major))
            .collect()
    }

    /// The visible grid marks as `(time, x, is_major)`, one per distinct x.
    fn drawn_marks(&self, ruler: Option<&TimeRuler>) -> Vec<(f64, f32, bool)> {
        let mut last_x: Option<f32> = None;
        self.visible_grid_marks(ruler)
            .into_iter()
            .filter_map(|(mark, _, is_major)| {
                let x = self.x_for_time(mark);
                if last_x.is_some_and(|last| (x - last).abs() < 0.01) {
                    return None;
                }
                last_x = Some(x);
                Some((mark, x, is_major))
            })
            .collect()
    }

    /// The ruler's ticks: the readable grid's marks as `(x, labelled)`, a
    /// labelled one being a mark the ruler names (Ableton draws those tall
    /// and the rest as short ticks).
    pub fn ruler_ticks(&self, ruler: Option<&TimeRuler>) -> Vec<(f32, bool)> {
        let Some(named) = ruler else {
            return Vec::new();
        };
        let minor_labels = self.minor_labels(named);
        // x on this view's axis (the readable view's is the same).
        self.readable()
            .drawn_marks(ruler)
            .into_iter()
            .map(|(mark, x, is_major)| {
                (
                    x,
                    (minor_labels || is_major) && named.label_for_mark(mark, is_major).is_some(),
                )
            })
            .collect()
    }

    /// The x spans (start, end) of every other labelled interval in view,
    /// for alternating background shades (Ableton's clip view shades every
    /// other beat, or bar once beats go unlabelled). Parity counts from the
    /// grid's origin, so a band keeps its shade as the view scrolls.
    pub fn shade_bands(&self, ruler: Option<&TimeRuler>) -> Vec<(f32, f32)> {
        let Some(ruler) = ruler else {
            return Vec::new();
        };
        let readable = self.readable();
        let (step, major_every) = readable.grid_spec(Some(ruler));
        let band = if self.minor_labels(ruler) {
            step
        } else {
            step * major_every as f64
        };
        if !(band.is_finite() && band > 0.0) {
            return Vec::new();
        }
        let origin = grid_origin(Some(ruler));
        let view_end = self.view_start + self.view_duration;
        let first = ((self.view_start - origin) / band).floor() as i64;
        let last = ((view_end - origin) / band).ceil() as i64;
        (first..last)
            .filter(|index| index.rem_euclid(2) == 1)
            .filter_map(|index| {
                let start = (origin + index as f64 * band).max(self.view_start);
                let end = (origin + (index + 1) as f64 * band).min(view_end);
                (end > start).then(|| (self.x_for_time(start), self.x_for_time(end)))
            })
            .collect()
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
        for (mark, _, is_major) in self.readable().visible_grid_marks(Some(ruler)) {
            if !minor_labels && !is_major {
                continue;
            }
            let Some(label) = ruler.label_for_mark(mark, is_major) else {
                continue;
            };
            let x = self.x_for_time(mark).max(content.col);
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
        origin + ((time - origin) / step).round() * step
    }

    fn grid_step_candidate(&self, ruler: Option<&TimeRuler>) -> f64 {
        let content = self.content_rect();
        match ruler.map(|r| &r.mode) {
            Some(TimeRulerMode::BarsBeats { units_per_beat, .. }) => {
                let units_per_beat = *units_per_beat;
                let cells_per_beat =
                    content.width as f64 / self.view_duration.max(0.0001) * units_per_beat;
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
                step * units_per_beat / self.grid_density.clamp(1.0, 8.0) / zoomed
            }
            // The finest step; the readability floor doubles it back up to
            // what the zoom can show.
            Some(TimeRulerMode::Tempo { beat, .. }) => tempo_finest_step(*beat),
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
        let zoomed_bars = match ruler.map(|r| &r.mode) {
            Some(TimeRulerMode::BarsBeats { units_per_beat, .. }) => {
                self.fine_grid || cells_per_time * units_per_beat >= ZOOMED_CELLS_PER_BEAT
            }
            _ => false,
        };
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
        let subdivide = self.grid_subdivide.clamp(1.0, 8.0);
        step /= subdivide;

        let major_every = match ruler.map(|ruler| &ruler.mode) {
            Some(TimeRulerMode::BarsBeats { beats_per_bar, units_per_beat }) => {
                ((*beats_per_bar).max(1) as f64 * units_per_beat / step).round().max(1.0) as i64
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

    fn visible_grid_marks(&self, ruler: Option<&TimeRuler>) -> Vec<(f64, u16, bool)> {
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
        let origin = grid_origin(ruler);
        let start = ((self.view_start - origin) / step).ceil() as i64;
        let end = ((self.view_start + self.view_duration - origin) / step).ceil() as i64;
        let mut cols = Vec::new();
        let mut last = None;

        for index in start..=end {
            let mark = origin + index as f64 * step;
            if mark < 0.0 {
                continue;
            }
            let edge = self.edge_for_time(mark);
            let col = (content.col + edge.min((content.width - 1.0).max(0.0))).round() as u16;
            let is_major = index.rem_euclid(major_every) == 0;
            if last != Some(col) {
                cols.push((mark, col, is_major));
                last = Some(col);
            }
        }
        cols
    }
}

impl TimeRuler {
    pub fn label_for_mark(&self, mark: f64, is_major: bool) -> Option<String> {
        match self.mode {
            TimeRulerMode::BarsBeats { beats_per_bar, units_per_beat } => {
                let mark = mark / units_per_beat;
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
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4, units_per_beat: 1.0 },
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
    fn bars_beats_on_a_step_axis_counts_four_steps_a_beat() {
        let ruler = TimeRuler {
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4, units_per_beat: 4.0 },
        };
        assert_eq!(ruler.label_for_mark(0.0, true).as_deref(), Some("1"));
        assert_eq!(ruler.label_for_mark(4.0, false).as_deref(), Some("1.2"));
        assert_eq!(ruler.label_for_mark(16.0, true).as_deref(), Some("2"));
        assert_eq!(ruler.label_for_mark(2.0, false), None);
        let viewport = TimeViewport {
            rect: Rect { row: 0.0, col: 0.0, width: 129.0, height: 8.0 },
            header_height: 1.0,
            sidebar_width: 0.0,
            view_start: 0.0,
            view_duration: 64.0,
            zoom_min_duration: 8.0,
            zoom_max_duration: 256.0,
            grid_density: 1.0,
            fine_grid: false,
            grid_subdivide: 1.0,
        };
        let (step, major_every) = viewport.grid_spec(Some(&ruler));
        // A bar is 16 steps: major lines land on bar lines.
        assert_eq!((step * major_every as f64).round() as i64 % 16, 0);
    }

    #[test]
    fn bars_beats_grid_gets_finer_when_zoomed_in() {
        let ruler = TimeRuler {
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4, units_per_beat: 1.0 },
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
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4, units_per_beat: 1.0 },
        };

        assert_eq!(
            viewport.grid_step(Some(&ruler)),
            32.0,
            "rendering and editing share an eight-bar grid at this zoom"
        );
        let marks = viewport.visible_grid_marks(Some(&ruler));
        assert_eq!(
            marks[1].0 - marks[0].0,
            32.0,
            "the rendered ruler promotes to one mark every eight bars"
        );
        assert!(
            marks.iter().all(|(_, _, is_major)| *is_major),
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
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4, units_per_beat: 1.0 },
        };

        assert_eq!(
            viewport.grid_step(Some(&ruler)),
            4.0,
            "the cursor and selection share the visible one-bar grid"
        );
        let marks = viewport.visible_grid_marks(Some(&ruler));
        assert_eq!(
            marks[1].0 - marks[0].0,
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
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4, units_per_beat: 1.0 },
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
            mode: TimeRulerMode::BarsBeats { beats_per_bar: 4, units_per_beat: 1.0 },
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
        };
        let marks = viewport.visible_grid_marks(Some(&ruler));
        let majors: Vec<f64> = marks.iter().filter(|m| m.2).map(|m| m.0).collect();
        assert!(majors.iter().any(|m| (m - 21.484).abs() < 1e-9), "{majors:?}");
        assert!(majors.iter().any(|m| (m - 23.404).abs() < 1e-9), "{majors:?}");
        for pair in majors.windows(2) {
            assert!((pair[1] - pair[0] - 1.92).abs() < 1e-9, "{majors:?}");
        }
        // 10 cells per second: beats (4.8 cells) fit, sixteenths do not.
        assert!((viewport.grid_step(Some(&ruler)) - 0.48).abs() < 1e-9);
        assert!(marks.iter().all(|m| m.0 >= 20.0));
        assert_eq!(ruler.label_for_mark(21.484, true).as_deref(), Some("1"));
        assert_eq!(ruler.label_for_mark(23.404, true).as_deref(), Some("2"));
        assert_eq!(ruler.label_for_mark(19.564, true).as_deref(), Some("-1"));
        assert_eq!(ruler.label_for_mark(21.964, false).as_deref(), Some("1.2"));
        assert_eq!(ruler.label_for_mark(22.084, false), None, "a sixteenth has no label");
        // 4.8 cells a beat is too narrow for beat labels: bars only.
        assert!(viewport.time_ruler_labels(Some(&ruler)).iter().all(|(_, label)| !label.contains('.')));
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
        };
        let labels: Vec<String> = viewport
            .time_ruler_labels(Some(&ruler))
            .into_iter()
            .map(|(_, label)| label)
            .collect();
        assert!(labels.iter().any(|label| label.ends_with("ms")));
    }
}
