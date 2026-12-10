//! Musical-grid quantization math shared by post-record piano-roll and
//! step-sequencer quantize commands.

/// Musical subdivision grid for post-record note/step quantization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantizeGrid {
    Quarter,
    QuarterTriplet,
    Eighth,
    EighthTriplet,
    Sixteenth,
    SixteenthTriplet,
    ThirtySecond,
    ThirtySecondTriplet,
}

impl QuantizeGrid {
    pub const DEFAULT: Self = Self::Sixteenth;

    pub const ALL: [Self; 8] = [
        Self::Quarter,
        Self::QuarterTriplet,
        Self::Eighth,
        Self::EighthTriplet,
        Self::Sixteenth,
        Self::SixteenthTriplet,
        Self::ThirtySecond,
        Self::ThirtySecondTriplet,
    ];

    pub fn from_label(label: &str) -> Option<Self> {
        match label.trim().to_ascii_lowercase().as_str() {
            "1/4" | "4" | "quarter" => Some(Self::Quarter),
            "1/4t" | "4t" => Some(Self::QuarterTriplet),
            "1/8" | "8" | "eighth" => Some(Self::Eighth),
            "1/8t" | "8t" => Some(Self::EighthTriplet),
            "1/16" | "16" | "sixteenth" => Some(Self::Sixteenth),
            "1/16t" | "16t" => Some(Self::SixteenthTriplet),
            "1/32" | "32" | "thirty-second" => Some(Self::ThirtySecond),
            "1/32t" | "32t" => Some(Self::ThirtySecondTriplet),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Quarter => "1/4",
            Self::QuarterTriplet => "1/4T",
            Self::Eighth => "1/8",
            Self::EighthTriplet => "1/8T",
            Self::Sixteenth => "1/16",
            Self::SixteenthTriplet => "1/16T",
            Self::ThirtySecond => "1/32",
            Self::ThirtySecondTriplet => "1/32T",
        }
    }

    /// Grid spacing in quarter-note beats.
    pub const fn beats(self) -> f64 {
        match self {
            Self::Quarter => 1.0,
            Self::QuarterTriplet => 2.0 / 3.0,
            Self::Eighth => 0.5,
            Self::EighthTriplet => 1.0 / 3.0,
            Self::Sixteenth => 0.25,
            Self::SixteenthTriplet => 1.0 / 6.0,
            Self::ThirtySecond => 0.125,
            Self::ThirtySecondTriplet => 1.0 / 12.0,
        }
    }
}

/// Status line for a quantize that moved `moved` notes onto `grid` at
/// `amount` strength (`0.0..=1.0`); the percentage shows only below 100%.
pub fn quantize_summary(moved: usize, grid: QuantizeGrid, amount: f64) -> String {
    let pct = (amount * 100.0).round() as i32;
    if pct < 100 {
        format!("quantized {moved} note(s) to {} ({pct}%)", grid.label())
    } else {
        format!("quantized {moved} note(s) to {}", grid.label())
    }
}

/// Quantize a note onset `time_steps` (in track steps, `step + delay`) onto
/// `grid` for a track whose steps span `step_beats` beats across `num_steps`.
///
/// `strength` is clamped to `0.0..=1.0` (`1.0` = full snap, `0.5` = halfway).
/// When `wrap` is true (looping patterns), a position that snaps to or past
/// `num_steps` wraps modulo `num_steps` so an early pickup on the last step
/// lands on step 0. When `wrap` is false (linear takes), the target grid line
/// clamps strictly inside `0..num_steps`.
pub fn quantize_step_time(
    time_steps: f64,
    num_steps: usize,
    step_beats: f64,
    grid: QuantizeGrid,
    strength: f64,
    wrap: bool,
) -> (usize, f32) {
    const EPS: f64 = 1.0e-6;
    let num_steps = num_steps.max(1);
    let len = num_steps as f64;
    let strength = strength.clamp(0.0, 1.0);
    let grid_steps = (grid.beats() / step_beats.max(1.0e-9)).max(1.0e-9);

    let mut snapped = (time_steps / grid_steps).round() * grid_steps;
    if !wrap {
        if snapped < 0.0 {
            snapped = 0.0;
        } else if snapped >= len - EPS {
            snapped = (((len - EPS) / grid_steps).floor() * grid_steps).max(0.0);
        }
    }

    let mut target = time_steps + (snapped - time_steps) * strength;
    if wrap {
        target = target.rem_euclid(len);
        if (len - target).abs() < EPS {
            target = 0.0;
        }
    } else {
        target = target.clamp(0.0, (len - EPS).max(0.0));
    }

    let nearest_int = target.round();
    if (target - nearest_int).abs() < EPS {
        target = nearest_int;
    }
    if wrap && target >= len - EPS {
        target = target.rem_euclid(len);
    }

    let step = (target.floor() as usize).min(num_steps - 1);
    let delay = ((target - step as f64) as f32).clamp(0.0, 1.0);
    (step, if delay.abs() < 1.0e-6 { 0.0 } else { delay })
}

#[cfg(test)]
mod tests {
    use super::{quantize_step_time, QuantizeGrid};
    use crate::sequencer::Timebase;

    #[test]
    fn labels_round_trip() {
        for grid in QuantizeGrid::ALL {
            assert_eq!(QuantizeGrid::from_label(grid.label()), Some(grid));
            assert_eq!(
                QuantizeGrid::from_label(&grid.label().to_ascii_lowercase()),
                Some(grid)
            );
        }
        assert_eq!(QuantizeGrid::from_label("1/3"), None);
    }

    #[test]
    fn sixteenth_quantize_snaps_late_and_early_notes_and_wraps_end_pickup() {
        let step_beats = Timebase::Sixteenth.step_beats(16);
        assert_eq!(
            quantize_step_time(2.22, 16, step_beats, QuantizeGrid::Sixteenth, 1.0, true),
            (2, 0.0)
        );
        assert_eq!(
            quantize_step_time(2.75, 16, step_beats, QuantizeGrid::Sixteenth, 1.0, true),
            (3, 0.0)
        );
        // Early downbeat pickup at the end of a looping 16-step bar wraps to step 0.
        assert_eq!(
            quantize_step_time(15.85, 16, step_beats, QuantizeGrid::Sixteenth, 1.0, true),
            (0, 0.0)
        );
    }

    #[test]
    fn non_wrapping_take_clamps_end_pickup_inside_length() {
        let step_beats = Timebase::Sixteenth.step_beats(16);
        assert_eq!(
            quantize_step_time(15.85, 16, step_beats, QuantizeGrid::Sixteenth, 1.0, false),
            (15, 0.0)
        );
        let (step, delay) =
            quantize_step_time(15.8, 16, step_beats, QuantizeGrid::Sixteenth, 0.5, false);
        assert_eq!(step, 15);
        assert!((delay - 0.4).abs() < 1.0e-5, "got {delay}");
    }

    #[test]
    fn partial_strength_and_sub_step_grids_preserve_fractional_delay() {
        let step_beats = Timebase::Sixteenth.step_beats(16);
        let (step, delay) =
            quantize_step_time(2.4, 16, step_beats, QuantizeGrid::Sixteenth, 0.5, true);
        assert_eq!(step, 2);
        assert!((delay - 0.2).abs() < 1.0e-5, "got {delay}");

        // 1/32 grid on a 1/16 track snaps to half-step boundaries.
        let (step, delay) =
            quantize_step_time(2.38, 16, step_beats, QuantizeGrid::ThirtySecond, 1.0, true);
        assert_eq!(step, 2);
        assert!((delay - 0.5).abs() < 1.0e-5, "got {delay}");

        // 1/8 grid on a 1/16 track snaps to even steps.
        assert_eq!(
            quantize_step_time(1.2, 16, step_beats, QuantizeGrid::Eighth, 1.0, true),
            (2, 0.0)
        );
        assert_eq!(
            quantize_step_time(0.8, 16, step_beats, QuantizeGrid::Eighth, 1.0, true),
            (0, 0.0)
        );
    }

    #[test]
    fn respects_non_sixteenth_track_timebase() {
        let step_beats = Timebase::Eighth.step_beats(16);
        // 1/16 grid on an 8th-note track is 0.5 steps.
        let (step, delay) =
            quantize_step_time(1.4, 16, step_beats, QuantizeGrid::Sixteenth, 1.0, true);
        assert_eq!(step, 1);
        assert!((delay - 0.5).abs() < 1.0e-5, "got {delay}");
    }
}
