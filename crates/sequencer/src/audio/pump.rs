//! A device stand-in for host-level tests: the real playback callback and
//! the scheduler, driven one block at a time on the caller's thread.
//!
//! Unlike `offline` (an isolated, frozen graph for bounces), this follows a
//! live app: transport, topology and tempo may change between blocks, and
//! retargets, live params and macro writes land exactly as they would from
//! the CPAL stream. Tests interleave UI frames with `render` calls.

use super::*;
use crate::scheduler::{SchedulerDriver, SchedulerInput};

#[doc(hidden)]
pub struct HeadlessPump {
    data: Box<AudioCallbackData>,
    scheduler: SchedulerDriver,
    block: usize,
}

impl HeadlessPump {
    pub fn new(
        lg: LiveGraphPtr,
        state: Arc<SequencerState>,
        sample_rate: u32,
        master_recorder: Arc<MasterRecorder>,
        bus_effect_runtime: Arc<Mutex<Arc<Vec<BusEffectRuntimeState>>>>,
    ) -> Self {
        let block = engine::ENGINE_BLOCK_FRAMES;
        let queue = Arc::new(ScheduledEventQueue::new());
        let (_tx, rx) = std::sync::mpsc::channel();
        let data = new_audio_callback_data(
            lg.0, Arc::clone(&state), sample_rate, 2, block, master_recorder, rx,
            bus_effect_runtime, Arc::clone(&queue), Arc::new(AtomicU64::new(0)),
        );
        let scheduler = SchedulerDriver::new(state, sample_rate, block, queue);
        Self { data, scheduler, block }
    }

    pub fn block_frames(&self) -> usize {
        self.block
    }

    /// The render timeline in beats (the clock retarget boundaries use).
    pub fn transport_beats(&self) -> f64 {
        self.data.transport_beats
    }

    /// Render one block of interleaved stereo (`2 × block_frames`).
    pub fn render(&mut self, output: &mut [f32]) {
        assert_eq!(output.len(), self.block * 2);
        let start = self.data.rendered_samples.load(Ordering::Acquire);
        self.scheduler.advance(start, start + self.block as u64, SchedulerInput::Offline);
        audio_callback(&mut self.data, output);
    }
}
