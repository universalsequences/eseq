//! The arrangement's combo lane as playback sees it, and the recording of
//! one (docs/combo-recording-spec.md).
//!
//! Shared, like the voice pool, between the control threads: the App
//! publishes the committed lane (targets resolved to what plays them now)
//! and opens and closes a recording; the scheduler fires the lane's
//! launches and slices, lets a region keep sequencers off what it plays
//! into, and notes every slice a sequencer fires while a recording is
//! open. The audio thread never touches it.

use std::sync::{Arc, Mutex};

use crate::combo_values::ChopValue;
use crate::sequencer::ComboEvent;

/// What a region plays into, as the scheduler names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LaneTarget {
    /// A combo, by id.
    Combo(u64),
    /// An audio track, by index.
    Track(usize),
}

/// One region of the committed lane.
#[derive(Clone, Debug, PartialEq)]
pub struct LaneRegion {
    /// The region's `ClipId`.
    pub id: u64,
    pub target: LaneTarget,
    pub start_beat: f64,
    pub end_beat: f64,
    /// Sorted, in beats after `start_beat`.
    pub events: Vec<ComboEvent>,
}

/// What a recording noted, at song beat `beat`.
#[derive(Clone, Debug, PartialEq)]
pub struct Recorded {
    pub target: LaneTarget,
    pub beat: f64,
    pub kind: RecordedKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RecordedKind {
    /// A combo recalled by hand: the value's hash.
    Recall { value: String },
    /// A combo launched by hand.
    Launch { value: String, dur: Option<f64>, fade_in: f32, fade_out: f32 },
    /// A slice a sequencer fired: the span it played, and the clip it read.
    Slice { voice: Option<String>, chop: ChopValue, clip: u64, dur: Option<f64>, fade_in: f32, fade_out: f32 },
}

/// The most events one recording keeps (a sixteenth-note sequencer fires
/// about 11,500 an hour at 120 BPM).
pub const MAX_RECORDED_EVENTS: usize = 200_000;

/// One pass of an arrangement recording.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaneRecording {
    /// Each target played into, with the beat of the first event: from
    /// there the pass has it, and the lane's own region of it is silent.
    pub touched: Vec<(LaneTarget, f64)>,
    pub events: Vec<Recorded>,
    /// Events lost to [`MAX_RECORDED_EVENTS`].
    pub overflowed: usize,
}

impl LaneRecording {
    fn touched_by(&self, target: LaneTarget, beat: f64) -> bool {
        self.touched.iter().any(|(touched, from)| *touched == target && *from <= beat)
    }
}

#[derive(Default)]
struct LaneState {
    regions: Arc<Vec<LaneRegion>>,
    recording: Option<LaneRecording>,
    /// Lane events that could not play (their chop's audio is not in the
    /// project, their combo is gone, the queue was full).
    dropped: u64,
}

/// The shared lane (see the module docs).
#[derive(Default)]
pub struct ComboLaneRuntime {
    state: Mutex<LaneState>,
}

impl ComboLaneRuntime {
    /// The committed lane changed (or what its targets resolve to did).
    pub fn publish(&self, regions: Vec<LaneRegion>) {
        let mut state = self.state.lock().unwrap();
        if *state.regions != regions {
            state.regions = Arc::new(regions);
        }
    }

    pub fn regions(&self) -> Arc<Vec<LaneRegion>> {
        Arc::clone(&self.state.lock().unwrap().regions)
    }

    /// Forget the lane and any recording (a project was opened).
    pub fn reset(&self) {
        *self.state.lock().unwrap() = LaneState::default();
    }

    pub fn begin_recording(&self) {
        self.state.lock().unwrap().recording = Some(LaneRecording::default());
    }

    /// End the recording and hand over what it noted.
    pub fn finish_recording(&self) -> Option<LaneRecording> {
        self.state.lock().unwrap().recording.take()
    }

    pub fn is_recording(&self) -> bool {
        self.state.lock().unwrap().recording.is_some()
    }

    /// How many events the open recording holds.
    pub fn recorded_len(&self) -> usize {
        self.state.lock().unwrap().recording.as_ref().map_or(0, |recording| recording.events.len())
    }

    /// Note `event` in the open recording; its target is the pass's from
    /// its beat on. False when nothing records.
    pub fn record(&self, event: Recorded) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(recording) = state.recording.as_mut() else {
            return false;
        };
        match recording.touched.iter_mut().find(|(target, _)| *target == event.target) {
            Some((_, from)) => *from = from.min(event.beat),
            None => recording.touched.push((event.target, event.beat)),
        }
        if recording.events.len() < MAX_RECORDED_EVENTS {
            recording.events.push(event);
        } else {
            recording.overflowed += 1;
        }
        true
    }

    /// Whether a committed region has `target` at song beat `beat`: its
    /// events play there and a sequencer's slices into the target do not.
    /// A recording takes a target over from the first event it notes.
    pub fn region_has(&self, target: LaneTarget, beat: f64) -> bool {
        let state = self.state.lock().unwrap();
        if state.recording.as_ref().is_some_and(|recording| recording.touched_by(target, beat)) {
            return false;
        }
        state.regions.iter().any(|region| region.target == target && beat >= region.start_beat && beat < region.end_beat)
    }

    /// Whether a sequencer's slice into `target` at `beat` gives way to the
    /// lane. Never while a recording is open: what is played is recorded.
    pub fn silences_live(&self, target: LaneTarget, beat: f64) -> bool {
        let state = self.state.lock().unwrap();
        state.recording.is_none()
            && state.regions.iter().any(|region| region.target == target && beat >= region.start_beat && beat < region.end_beat)
    }

    /// Whether the open recording has played into `target`.
    pub fn recording_touched(&self, target: LaneTarget) -> bool {
        let state = self.state.lock().unwrap();
        state.recording.as_ref().is_some_and(|recording| recording.touched.iter().any(|(touched, _)| *touched == target))
    }

    pub fn note_dropped(&self) {
        self.state.lock().unwrap().dropped += 1;
    }

    pub fn dropped(&self) -> u64 {
        self.state.lock().unwrap().dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice(target: LaneTarget, beat: f64) -> Recorded {
        Recorded {
            target,
            beat,
            kind: RecordedKind::Slice {
                voice: None,
                chop: ChopValue { source: "a.wav".into(), start: 0.0, len: 100.0, rate: 1.0, pitch: 0.0, gain: 1.0 },
                clip: 1,
                dur: None,
                fade_in: 0.0,
                fade_out: 0.0,
            },
        }
    }

    /// A region has its target while the arrangement plays through it, and
    /// a recording takes a target over from the first event it notes.
    #[test]
    fn a_region_has_its_target_until_a_recording_plays_into_it() {
        let lane = ComboLaneRuntime::default();
        let (a, b) = (LaneTarget::Combo(1), LaneTarget::Track(2));
        lane.publish(vec![
            LaneRegion { id: 1, target: a, start_beat: 4.0, end_beat: 12.0, events: Vec::new() },
            LaneRegion { id: 2, target: b, start_beat: 0.0, end_beat: 8.0, events: Vec::new() },
        ]);
        assert!(lane.region_has(a, 4.0) && lane.silences_live(a, 11.9));
        assert!(!lane.region_has(a, 12.0) && !lane.silences_live(a, 3.9));
        assert!(!lane.silences_live(LaneTarget::Combo(2), 5.0));
        assert!(!lane.record(slice(a, 5.0)), "nothing records yet");

        lane.begin_recording();
        assert!(!lane.silences_live(a, 5.0), "what is played while recording is heard");
        assert!(lane.region_has(a, 5.0) && lane.region_has(b, 5.0), "untouched, the lane still plays");
        assert!(lane.record(slice(a, 6.0)));
        assert!(lane.region_has(a, 5.9) && !lane.region_has(a, 6.0), "from its first event the pass has the combo");
        assert!(lane.region_has(b, 6.0));
        assert!(lane.record(slice(a, 7.0)));
        let recording = lane.finish_recording().unwrap();
        assert_eq!(recording.touched, vec![(a, 6.0)]);
        assert_eq!(recording.events.len(), 2);
        assert!(lane.silences_live(a, 6.0) && lane.finish_recording().is_none());
    }
}
