use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{c_void, CString};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use eseqlisp::live_audio::{
    BandMeterFrame, ClipperMeterFrame, CompressorMeterFrame, SequencerNoteEvent,
    SequencerNoteRollFrame,
};
use eseqlisp::widget_render::clipper_display::{
    collect_clipper_meter_requests, ClipperMeterRequest,
};
use eseqlisp::widget_render::compressor_display::{
    collect_compressor_meter_requests, CompressorMeterRequest,
};
use eseqlisp::widget_render::live_audio::{LiveAudioSourceSelector, TapPoint};
use eseqlisp::widget_render::multiband_meter::{collect_band_meter_requests, BandMeterRequest};
use eseqlisp::widget_render::device_meter::collect_device_meter_sources;
use eseqlisp::widget_render::sdf_arrays::collect_sequencer_note_requests;
use eseqlisp::widget_render::gate_led::collect_gate_led_requests;
use eseqlisp::widget_render::limiter_meter::collect_limiter_meter_requests;
use eseqlisp::widget_render::mix_meter::collect_mix_meter_requests;
use eseqlisp::widget_render::probe_view::{collect_probe_view_requests, ProbeViewRequest};
use eseqlisp::widget_render::roar_shaper::collect_roar_meter_requests;
use eseqlisp::widget_render::scope::{collect_scope_requests, ScopeRequest};
use eseqlisp::widget_render::spectrogram::{collect_spectrogram_requests, SpectrogramRequest};
use sequencer::audio_tap::{self, SpectrogramProcessor};
use sequencer::audiograph::{self, LiveGraphPtr};
use sequencer::sequencer::BusId;
use sequencer::app;

use crate::constants::LIVE_AUDIO_ANALYZER_POLL_INTERVAL;

pub(crate) mod probes;

use probes::{
    collect_visible_patcher_paths, patcher_probe_sources, resolve_probe_instance,
    resolve_probe_instance_for_source, ProbePublisher,
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct TapKey {
    source: LiveAudioSourceSelector,
    tap_point: TapPoint,
}

impl TapKey {
    fn from_request(request: &SpectrogramRequest) -> Self {
        Self {
            source: request.source.clone(),
            tap_point: request.tap_point,
        }
    }

    fn from_scope_request(request: &ScopeRequest) -> Self {
        Self {
            source: request.source.clone(),
            tap_point: request.tap_point,
        }
    }

    fn label(&self) -> String {
        format!(
            "audio_tap_{}_{}",
            self.source.key_fragment().replace(':', "_"),
            self.tap_point.key_fragment().replace('-', "_")
        )
    }
}

struct TapNode {
    node_id: i32,
    source_node: i32,
    ring_frames: usize,
    state: Vec<f32>,
}

/// Read the readings at the head of a Limiter node's state and publish them
/// for its `limiter-meter` widget; returns whether they moved.
fn publish_limiter_meter(lg: LiveGraphPtr, node_id: i32, data_key: &str) -> bool {
    use eseqlisp::live_audio::{
        limiter_meter_frame, publish_limiter_meter_frame, LimiterMeterFrame,
    };
    use sequencer::effects::limiter as lim;
    let mut state = vec![0.0f32; lim::LIMITER_STATE_SIZE];
    let mut state_size = 0usize;
    let copied = unsafe {
        audiograph::get_node_state_into(
            lg.0,
            node_id,
            state.as_mut_ptr().cast(),
            state.len() * std::mem::size_of::<f32>(),
            &mut state_size as *mut usize,
        )
    };
    if !copied || state_size < lim::HEAD_FLOATS * std::mem::size_of::<f32>() {
        return false;
    }
    let level_db = [
        state[lim::STATE_METER_LEVEL_L_DB],
        state[lim::STATE_METER_LEVEL_R_DB],
    ];
    let peak_db = [
        state[lim::STATE_METER_PEAK_L_DB],
        state[lim::STATE_METER_PEAK_R_DB],
    ];
    let gr_db = [
        state[lim::STATE_METER_GR_L_DB],
        state[lim::STATE_METER_GR_R_DB],
    ];
    let gr_peak_db = [
        state[lim::STATE_METER_GR_PEAK_L_DB],
        state[lim::STATE_METER_GR_PEAK_R_DB],
    ];
    let clip_activity = state[lim::STATE_METER_CLIP_ACTIVITY];
    let last = limiter_meter_frame(data_key);
    let moved = last.map_or(true, |last| {
        (last.level_db[0] - level_db[0]).abs() > 0.05
            || (last.level_db[1] - level_db[1]).abs() > 0.05
            || (last.peak_db[0] - peak_db[0]).abs() > 0.05
            || (last.peak_db[1] - peak_db[1]).abs() > 0.05
            || (last.gr_db[0] - gr_db[0]).abs() > 0.05
            || (last.gr_db[1] - gr_db[1]).abs() > 0.05
            || (last.gr_peak_db[0] - gr_peak_db[0]).abs() > 0.05
            || (last.gr_peak_db[1] - gr_peak_db[1]).abs() > 0.05
            || (last.clip_activity - clip_activity).abs() > 0.02
    });
    if moved {
        publish_limiter_meter_frame(
            data_key,
            LimiterMeterFrame {
                revision: last.map_or(1, |last| last.revision + 1),
                level_db,
                peak_db,
                gr_db,
                gr_peak_db,
                clip_activity,
            },
        );
    }
    moved
}

/// Read the readings at the head of a Loudness Meter or Band Analyzer node's
/// state and publish them for its `mix-meter` widget; whether they moved.
fn publish_mix_meter(lg: LiveGraphPtr, node_id: i32, data_key: &str) -> bool {
    use eseqlisp::live_audio::{mix_meter_frame, publish_mix_meter_frame, MixMeterFrame, MIX_METER_VALUES};
    use sequencer::effects::mix_meter::{BAND_ANALYZER_STATE_SIZE, DISPLAY_START, HEAD_FLOATS, LOUDNESS_METER_STATE_SIZE};
    // Either effect may be behind the widget: room for the larger state.
    let mut state = vec![0.0f32; LOUDNESS_METER_STATE_SIZE.max(BAND_ANALYZER_STATE_SIZE)];
    let mut state_size = 0usize;
    let copied = unsafe {
        audiograph::get_node_state_into(
            lg.0,
            node_id,
            state.as_mut_ptr().cast(),
            state.len() * std::mem::size_of::<f32>(),
            &mut state_size as *mut usize,
        )
    };
    if !copied || state_size < HEAD_FLOATS * std::mem::size_of::<f32>() {
        return false;
    }
    let mut values = [0.0f32; MIX_METER_VALUES];
    values.copy_from_slice(&state[DISPLAY_START..DISPLAY_START + MIX_METER_VALUES]);
    let last = mix_meter_frame(data_key);
    let moved = last.map_or(true, |last| last.values.iter().zip(&values).any(|(before, now)| (before - now).abs() > 0.05));
    if moved {
        publish_mix_meter_frame(data_key, MixMeterFrame { revision: last.map_or(1, |last| last.revision + 1), values });
    }
    moved
}

/// One watched multiband-dynamics effect node whose state meters feed a
/// `multiband-meter` widget.
struct MeterNode {
    node_id: i32,
    revision: u64,
    last_frame: Option<BandMeterFrame>,
}

/// One watched Compressor effect node whose state meter ring feeds a
/// `compressor-display` widget.
struct CompressorMeterNode {
    node_id: i32,
    revision: u64,
    last_ring_write: f32,
}

/// One device (instrument or effect output) metered for a visible
/// `device-meter` widget through the graph's node-meter slots. `node_id` is
/// the device's output node at the last resolve; a rebuilt device moves to a
/// new node and the meter follows it.
struct DeviceMeterNode {
    node_id: i32,
    slot: i32,
    /// Linear peak after ballistics, per channel.
    level: [f32; 2],
    /// Last published display levels.
    published: Option<[f32; 2]>,
    last_blocks: u32,
    stalled_polls: u32,
}

/// Release time constant for device meters: the audio thread hands over the
/// raw peak since the last poll and the poller decays between polls, close to
/// the 0.92-per-block fall of the panner/peak-meter nodes the mixer uses.
const DEVICE_METER_RELEASE_SECONDS: f32 = 0.08;
/// Polls without a metered block before the attach edit is re-sent: the node
/// id may have been freed and reused by a node that starts unmetered.
const DEVICE_METER_REATTACH_POLLS: u32 = 15;

pub(crate) struct LiveAudioAnalyzerManager {
    lg: LiveGraphPtr,
    device_meters: HashMap<LiveAudioSourceSelector, DeviceMeterNode>,
    last_device_meter_poll_at: Instant,
    taps: HashMap<TapKey, TapNode>,
    processors: HashMap<String, SpectrogramProcessor>,
    meter_nodes: HashMap<String, MeterNode>,
    compressor_nodes: HashMap<String, CompressorMeterNode>,
    clipper_nodes: HashMap<String, CompressorMeterNode>,
    /// Probe values of the visible patchers' live instances.
    probes: ProbePublisher,
    /// Recent emitted note events per visible `seq-note-roll` slot id.
    seq_note_histories: HashMap<u64, VecDeque<sequencer::audio::sequencer_stage::SequencerVisualEvent>>,
    seq_note_latest_midi: HashMap<u64, f32>,
    seq_note_published_empty: HashSet<u64>,
    seq_note_drain_scratch: Vec<sequencer::audio::sequencer_stage::SequencerVisualEvent>,
    last_poll_at: Instant,
}

impl LiveAudioAnalyzerManager {
    pub(crate) fn new(lg: LiveGraphPtr) -> Self {
        Self {
            lg,
            device_meters: HashMap::new(),
            last_device_meter_poll_at: Instant::now(),
            taps: HashMap::new(),
            processors: HashMap::new(),
            meter_nodes: HashMap::new(),
            compressor_nodes: HashMap::new(),
            clipper_nodes: HashMap::new(),
            probes: ProbePublisher::new(),
            seq_note_histories: HashMap::new(),
            seq_note_latest_midi: HashMap::new(),
            seq_note_published_empty: HashSet::new(),
            seq_note_drain_scratch: Vec::with_capacity(64),
            last_poll_at: Instant::now() - LIVE_AUDIO_ANALYZER_POLL_INTERVAL,
        }
    }

    /// `sessions` names what each open patch-editor session edits
    /// (`patcher_probe_sources`); a visible patcher on one of those paths
    /// gets its live instance's probe values published. Probe work (the
    /// patcher walk, session sources, instance resolution) runs only on
    /// polls, and sources are built only when a patcher is visible.
    pub(crate) fn sync_visible(
        &mut self,
        editor: &eseqlisp::Editor,
        app: &app::App,
        sessions: &crate::loop_ctx::EditSessionState,
    ) -> bool {
        if app.has_pending_project_load() {
            return self.suspend_for_project_load();
        }

        let mut grouped: HashMap<TapKey, Vec<SpectrogramRequest>> = HashMap::new();
        let mut scope_grouped: HashMap<TapKey, Vec<ScopeRequest>> = HashMap::new();
        let mut meter_requests: HashMap<String, BandMeterRequest> = HashMap::new();
        let mut compressor_requests: HashMap<String, CompressorMeterRequest> = HashMap::new();
        let mut clipper_requests: HashMap<String, ClipperMeterRequest> = HashMap::new();
        let mut device_meter_sources = Vec::new();
        let mut seq_note_roll_requests: HashMap<u64, f32> = HashMap::new();
        let mut patcher_paths = HashSet::new();
        let mut probe_view_requests: Vec<ProbeViewRequest> = Vec::new();
        let poll_due = self.last_poll_at.elapsed() >= LIVE_AUDIO_ANALYZER_POLL_INTERVAL;
        for layout in editor.visible_widget_layouts() {
            collect_device_meter_sources(layout.as_ref(), &mut device_meter_sources);
            collect_sequencer_note_requests(layout.as_ref(), &mut seq_note_roll_requests);
            if poll_due {
                collect_visible_patcher_paths(layout.as_ref(), &mut patcher_paths);
                probe_view_requests.extend(collect_probe_view_requests(layout.as_ref()));
            }
            for request in collect_spectrogram_requests(layout.as_ref()) {
                grouped
                    .entry(TapKey::from_request(&request))
                    .or_default()
                    .push(request);
            }
            for request in collect_scope_requests(layout.as_ref()) {
                scope_grouped
                    .entry(TapKey::from_scope_request(&request))
                    .or_default()
                    .push(request);
            }
            for request in collect_band_meter_requests(layout.as_ref()) {
                meter_requests
                    .entry(request.data_key.clone())
                    .or_insert(request);
            }
            // Roar shaper views read their effect node's state meters over
            // the same watchlist path, keyed `roar-meter:`.
            for request in collect_roar_meter_requests(layout.as_ref()) {
                meter_requests
                    .entry(request.data_key.clone())
                    .or_insert(BandMeterRequest {
                        data_key: request.data_key,
                        source: request.source,
                    });
            }
            // Filterbank gate LEDs read their effect node's state meter tail
            // over the same watchlist path, keyed `filterbank-meter:`.
            for request in collect_gate_led_requests(layout.as_ref()) {
                meter_requests
                    .entry(request.data_key.clone())
                    .or_insert(BandMeterRequest {
                        data_key: request.data_key,
                        source: request.source,
                    });
            }
            // Loudness Meter and Band Analyzer displays read the head of their
            // effect node's state over the same watchlist path, keyed
            // `mix-meter:`.
            for request in collect_mix_meter_requests(layout.as_ref()) {
                meter_requests
                    .entry(request.data_key.clone())
                    .or_insert(BandMeterRequest {
                        data_key: request.data_key,
                        source: request.source,
                    });
            }
            for request in collect_limiter_meter_requests(layout.as_ref()) {
                meter_requests
                    .entry(request.data_key.clone())
                    .or_insert(BandMeterRequest {
                        data_key: request.data_key,
                        source: request.source,
                    });
            }
            for request in collect_compressor_meter_requests(layout.as_ref()) {
                compressor_requests
                    .entry(request.data_key.clone())
                    .or_insert(request);
            }
            for request in collect_clipper_meter_requests(layout.as_ref()) {
                clipper_requests
                    .entry(request.data_key.clone())
                    .or_insert(request);
            }
        }
        let probes_changed = poll_due && {
            let patcher_sources = if patcher_paths.is_empty() {
                Vec::new()
            } else {
                patcher_probe_sources(sessions)
            };
            let probe_bindings = patcher_paths
                .into_iter()
                .map(|path| {
                    let instance = patcher_sources
                        .iter()
                        .find(|source| source.path == path)
                        .and_then(|source| resolve_probe_instance(app, &source.target));
                    (path, instance)
                })
                .collect::<Vec<_>>();
            let mut source_instances: HashMap<String, Option<sequencer::lisp_host::ProbeInstance>> =
                HashMap::new();
            let mut history_targets = HashSet::new();
            for req in probe_view_requests {
                let instance = *source_instances
                    .entry(req.source_key)
                    .or_insert_with(|| resolve_probe_instance_for_source(app, &req.source));
                if req.needs_history {
                    if let Some(instance) = instance {
                        history_targets.insert((instance, req.probe_id, req.occurrence));
                    }
                }
            }
            let source_bindings: Vec<_> = source_instances.into_iter().collect();
            self.probes.set_sample_rate(app.graph.sample_rate as f32);
            self.probes.sync_with_sources(
                &probe_bindings,
                &source_bindings,
                &history_targets,
                Instant::now(),
            )
        };
        let meters_changed = self.sync_band_meters(app, meter_requests, poll_due)
            | self.sync_compressor_meters(app, compressor_requests, poll_due)
            | self.sync_clipper_meters(app, clipper_requests, poll_due)
            | self.sync_device_meters(app, device_meter_sources.into_iter().collect(), poll_due)
            | self.sync_sequencer_note_rolls(seq_note_roll_requests, poll_due)
            | probes_changed;

        let mut active_keys = HashSet::new();
        let mut active_scope_keys = HashSet::new();
        let mut topology_changed = false;
        let mut active_tap_keys = HashSet::new();
        let requested_tap_keys = grouped
            .keys()
            .chain(scope_grouped.keys())
            .cloned()
            .collect::<HashSet<_>>();
        for tap_key in requested_tap_keys {
            let Some(source_node) = resolve_source_node(app, &tap_key) else {
                continue;
            };
            active_tap_keys.insert(tap_key.clone());
            for request in grouped.get(&tap_key).into_iter().flatten() {
                active_keys.insert(request.data_key.clone());
            }
            for request in scope_grouped.get(&tap_key).into_iter().flatten() {
                active_scope_keys.insert(request.data_key.clone());
            }
            let required_ring_frames = grouped
                .get(&tap_key)
                .into_iter()
                .flatten()
                .map(|request| request.required_ring_frames + audio_tap::SPECTROGRAM_CATCH_UP_FRAMES)
                .chain(
                    scope_grouped
                        .get(&tap_key)
                        .into_iter()
                        .flatten()
                        .map(|request| request.frame_count),
                )
                .max()
                .map(audio_tap::normalize_ring_frames)
                .unwrap_or(audio_tap::MIN_TAP_RING_FRAMES);

            let needs_recreate = self
                .taps
                .get(&tap_key)
                .map(|tap| tap.source_node != source_node || tap.ring_frames < required_ring_frames)
                .unwrap_or(true);
            if needs_recreate {
                if let Some(old_tap) = self.taps.remove(&tap_key) {
                    self.destroy_tap(old_tap);
                }
                match self.create_tap(&tap_key, source_node, required_ring_frames) {
                    Some(tap) => {
                        self.taps.insert(tap_key.clone(), tap);
                        topology_changed = true;
                    }
                    None => {
                        for request in grouped.get(&tap_key).into_iter().flatten() {
                            active_keys.remove(&request.data_key);
                        }
                        for request in scope_grouped.get(&tap_key).into_iter().flatten() {
                            active_scope_keys.remove(&request.data_key);
                        }
                        active_tap_keys.remove(&tap_key);
                    }
                }
            }
        }

        let stale_tap_keys = self
            .taps
            .keys()
            .filter(|tap_key| !active_tap_keys.contains(*tap_key))
            .cloned()
            .collect::<Vec<_>>();
        for tap_key in stale_tap_keys {
            if let Some(tap) = self.taps.remove(&tap_key) {
                self.destroy_tap(tap);
                topology_changed = true;
            }
        }

        self.processors
            .retain(|data_key, _| active_keys.contains(data_key));
        active_keys.extend(self.probes.spectrogram_keys().cloned());
        eseqlisp::live_audio::retain_spectrogram_frames(&active_keys);
        eseqlisp::live_audio::retain_scope_frames(&active_scope_keys);

        let mut published_frame = false;
        if self.last_poll_at.elapsed() >= LIVE_AUDIO_ANALYZER_POLL_INTERVAL {
            for tap_key in active_tap_keys.iter().cloned().collect::<Vec<_>>() {
                if !active_tap_keys.contains(&tap_key) {
                    continue;
                }
                let Some(tap) = self.taps.get_mut(&tap_key) else {
                    continue;
                };
                let mut state_size = 0usize;
                let copied = unsafe {
                    audiograph::get_node_state_into(
                        self.lg.0,
                        tap.node_id,
                        tap.state.as_mut_ptr() as *mut c_void,
                        tap.state.len() * std::mem::size_of::<f32>(),
                        &mut state_size as *mut usize,
                    )
                };
                if !copied || state_size > tap.state.len() * std::mem::size_of::<f32>() {
                    continue;
                }
                let floats = state_size / std::mem::size_of::<f32>();
                let state = &tap.state[..floats.min(tap.state.len())];
                let mut unique_requests = HashMap::<String, SpectrogramRequest>::new();
                for request in grouped.remove(&tap_key).unwrap_or_default() {
                    unique_requests
                        .entry(request.data_key.clone())
                        .or_insert(request);
                }
                for request in unique_requests.into_values() {
                    let processor = self
                        .processors
                        .entry(request.data_key.clone())
                        .or_insert_with(|| {
                            SpectrogramProcessor::new(
                                request.fft_size,
                                request.time_slices,
                                request.min_db,
                                request.max_db,
                                request.smoothing,
                            )
                        });
                    if processor.fft_size() != request.fft_size
                        || processor.time_slices() != request.time_slices
                    {
                        *processor = SpectrogramProcessor::new(
                            request.fft_size,
                            request.time_slices,
                            request.min_db,
                            request.max_db,
                            request.smoothing,
                        );
                    }
                    let slice = processor.update_from_tap_state(state);
                    // Published every poll, slice or not: the waterfall
                    // scrolls by it between slices.
                    let phase = processor.slice_phase();
                    if eseqlisp::live_audio::spectrogram_scroll_phase(&request.data_key) != phase {
                        eseqlisp::live_audio::set_spectrogram_scroll_phase(&request.data_key, phase);
                        published_frame = true;
                    }
                    if let Some(frame) = slice {
                        eseqlisp::live_audio::publish_spectrogram_frame(
                            request.data_key,
                            eseqlisp::live_audio::SpectrogramFrame {
                                revision: frame.revision,
                                bins: frame.bins,
                                time_slices: frame.time_slices,
                                write_head: frame.write_head,
                                sample_rate: frame.sample_rate,
                                waterfall: Arc::new(frame.waterfall),
                                smoothed: Arc::new(frame.smoothed),
                            },
                        );
                        published_frame = true;
                    }
                }
                let metadata = audio_tap::tap_metadata(state);
                let mut unique_scope_requests = HashMap::<String, ScopeRequest>::new();
                for request in scope_grouped.remove(&tap_key).unwrap_or_default() {
                    unique_scope_requests
                        .entry(request.data_key.clone())
                        .or_insert(request);
                }
                for request in unique_scope_requests.into_values() {
                    let samples = if request.channels == 2 {
                        audio_tap::read_latest_stereo(state, request.frame_count)
                    } else {
                        audio_tap::read_latest_mono(state, request.frame_count)
                    };
                    let Some(samples) = samples else {
                        continue;
                    };
                    let Some(metadata) = metadata else {
                        continue;
                    };
                    eseqlisp::live_audio::publish_scope_frame(
                        request.data_key,
                        eseqlisp::live_audio::ScopeFrame {
                            revision: metadata.write_head as u64,
                            sample_rate: metadata.sample_rate,
                            samples: Arc::new(samples),
                        },
                    );
                    published_frame = true;
                }
            }
            self.last_poll_at = Instant::now();
        }

        topology_changed || published_frame || meters_changed
    }

    /// Watches the effect nodes behind visible `multiband-meter` widgets and
    /// republishes their state meters when the values move.
    fn sync_band_meters(
        &mut self,
        app: &app::App,
        requests: HashMap<String, BandMeterRequest>,
        poll_due: bool,
    ) -> bool {
        let mut changed = false;
        let stale_keys = self
            .meter_nodes
            .keys()
            .filter(|key| !requests.contains_key(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            if let Some(node) = self.meter_nodes.remove(&key) {
                let _ = unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
            }
        }
        eseqlisp::live_audio::retain_band_meter_frames(&requests.keys().cloned().collect());
        eseqlisp::live_audio::retain_mix_meter_frames(&requests.keys().cloned().collect());
        eseqlisp::live_audio::retain_limiter_meter_frames(&requests.keys().cloned().collect());

        for (data_key, request) in requests {
            let Some(node_id) = resolve_effect_node(app, &request.source) else {
                if let Some(node) = self.meter_nodes.remove(&data_key) {
                    let _ =
                        unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
                }
                continue;
            };
            let needs_watch = self
                .meter_nodes
                .get(&data_key)
                .map(|node| node.node_id != node_id)
                .unwrap_or(true);
            if needs_watch {
                if let Some(node) = self.meter_nodes.remove(&data_key) {
                    let _ =
                        unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
                }
                if !unsafe { audiograph::add_node_to_watchlist(self.lg.0, node_id) } {
                    continue;
                }
                self.meter_nodes.insert(
                    data_key.clone(),
                    MeterNode {
                        node_id,
                        revision: 0,
                        last_frame: None,
                    },
                );
            }
            if !poll_due {
                continue;
            }
            let Some(node) = self.meter_nodes.get_mut(&data_key) else {
                continue;
            };
            if data_key.starts_with("mix-meter:") {
                changed |= publish_mix_meter(self.lg, node.node_id, &data_key);
                continue;
            }
            if data_key.starts_with("limiter-meter:") {
                changed |= publish_limiter_meter(self.lg, node.node_id, &data_key);
                continue;
            }
            let is_roar = data_key.starts_with("roar-meter:");
            let is_filterbank = data_key.starts_with("filterbank-meter:");
            let state_len = if is_roar {
                sequencer::effects::roar::ROAR_STATE_SIZE
            } else if is_filterbank {
                sequencer::effects::filterbank::FILTERBANK_STATE_SIZE
            } else {
                sequencer::effects::ott::OTT_STATE_SIZE
            };
            let mut state = vec![0.0f32; state_len];
            let state_bytes = state_len * std::mem::size_of::<f32>();
            let mut state_size = 0usize;
            let copied = unsafe {
                audiograph::get_node_state_into(
                    self.lg.0,
                    node.node_id,
                    state.as_mut_ptr().cast(),
                    state_bytes,
                    &mut state_size as *mut usize,
                )
            };
            if !copied || state_size < state_bytes {
                continue;
            }
            let mut frame = BandMeterFrame {
                revision: node.revision + 1,
                level_db: [[0.0; 2]; 3],
                gain_db: [0.0; 3],
            };
            if is_roar {
                // Per stage: (pre-shaper min, max) as the level pair (linear
                // curve-domain values) and the post-stage dB as the gain.
                for stage in 0..3 {
                    for slot in 0..2 {
                        frame.level_db[stage][slot] =
                            state[sequencer::effects::roar::STATE_METER_PRE + stage * 2 + slot];
                    }
                    frame.gain_db[stage] =
                        state[sequencer::effects::roar::STATE_METER_POST_DB + stage];
                }
            } else if is_filterbank {
                // Filterbank meter tail (§9 of docs/sherman-filterbank-spec.md):
                // env in gain_db[0], the 0/1 gate flag in gain_db[1]. The
                // gate-led widget decodes this layout.
                frame.gain_db[0] = state[sequencer::effects::filterbank::FILTERBANK_METER_ENV];
                frame.gain_db[1] = state[sequencer::effects::filterbank::FILTERBANK_METER_GATE];
            } else {
                for band in 0..3 {
                    for ch in 0..2 {
                        frame.level_db[band][ch] =
                            state[sequencer::effects::ott::STATE_METER_LEVEL_DB + band * 2 + ch];
                    }
                    frame.gain_db[band] =
                        state[sequencer::effects::ott::STATE_METER_GAIN_DB + band];
                }
            }
            let moved = node.last_frame.map_or(true, |last| {
                (0..3).any(|band| {
                    (frame.gain_db[band] - last.gain_db[band]).abs() > 0.05
                        || (0..2).any(|ch| {
                            (frame.level_db[band][ch] - last.level_db[band][ch]).abs() > 0.05
                        })
                })
            });
            if moved {
                node.revision += 1;
                node.last_frame = Some(frame);
                eseqlisp::live_audio::publish_band_meter_frame(data_key, frame);
                changed = true;
            }
        }
        changed
    }

    /// Meters the devices behind visible `device-meter` widgets through the
    /// graph's node-meter slots and publishes their display levels. Each
    /// source is re-resolved to its current output node every pass, so a
    /// device rebuilt under a panel that did not rerun (a rack slot whose
    /// instrument finished compiling) is followed rather than left on its
    /// muted predecessor. Hidden meters release their slot, which stops the
    /// audio-thread scan.
    fn sync_device_meters(
        &mut self,
        app: &app::App,
        requested: HashSet<LiveAudioSourceSelector>,
        poll_due: bool,
    ) -> bool {
        let lg = self.lg.0;
        let resolved: HashMap<LiveAudioSourceSelector, i32> = requested
            .iter()
            .filter_map(|source| Some((source.clone(), resolve_device_output_node(app, source)?)))
            .collect();
        self.device_meters.retain(|source, meter| {
            let keep = resolved.get(source) == Some(&meter.node_id);
            if !keep {
                unsafe { audiograph::graph_node_meter_detach(lg, meter.slot) };
            }
            keep
        });
        eseqlisp::live_audio::retain_device_meter_levels(
            &self.device_meters.keys().chain(resolved.keys()).map(|source| source.key_fragment()).collect(),
        );
        for (source, node_id) in resolved {
            if self.device_meters.contains_key(&source) {
                continue;
            }
            let slot = unsafe { audiograph::graph_node_meter_attach(lg, node_id) };
            if slot >= 0 {
                self.device_meters.insert(
                    source,
                    DeviceMeterNode {
                        node_id,
                        slot,
                        level: [0.0; 2],
                        published: None,
                        last_blocks: 0,
                        stalled_polls: 0,
                    },
                );
            }
        }
        if !poll_due || self.device_meters.is_empty() {
            return false;
        }
        let elapsed = self.last_device_meter_poll_at.elapsed().as_secs_f32();
        self.last_device_meter_poll_at = Instant::now();
        let decay = (-elapsed / DEVICE_METER_RELEASE_SECONDS).exp();
        let mut changed = false;
        for (source, meter) in &mut self.device_meters {
            let (mut peak_l, mut peak_r, mut blocks) = (0.0f32, 0.0f32, 0u32);
            if !unsafe {
                audiograph::graph_node_meter_take(lg, meter.slot, &mut peak_l, &mut peak_r, &mut blocks)
            } {
                continue;
            }
            if blocks == meter.last_blocks {
                meter.stalled_polls += 1;
                if meter.stalled_polls % DEVICE_METER_REATTACH_POLLS == 0 {
                    unsafe { audiograph::graph_node_meter_reattach(lg, meter.slot) };
                }
            } else {
                meter.stalled_polls = 0;
                meter.last_blocks = blocks;
            }
            meter.level = [
                peak_l.max(meter.level[0] * decay),
                peak_r.max(meter.level[1] * decay),
            ];
            let display = [
                crate::state_values::meter_display_level(meter.level[0]) as f32,
                crate::state_values::meter_display_level(meter.level[1]) as f32,
            ];
            if meter.published != Some(display) {
                meter.published = Some(display);
                eseqlisp::live_audio::publish_device_meter_level(&source.key_fragment(), display);
                changed = true;
            }
        }
        changed
    }

    fn clear_device_meters(&mut self) {
        for (_, meter) in std::mem::take(&mut self.device_meters) {
            unsafe { audiograph::graph_node_meter_detach(self.lg.0, meter.slot) };
        }
        eseqlisp::live_audio::retain_device_meter_levels(&HashSet::new());
    }

    /// Drains the audio-thread sequencer event telemetry queue and publishes
    /// scrolling note-roll frames for visible `seq-note-roll` widgets.
    fn sync_sequencer_note_rolls(
        &mut self,
        requests: HashMap<u64, f32>,
        poll_due: bool,
    ) -> bool {
        self.seq_note_drain_scratch.clear();
        sequencer::audio::sequencer_stage::drain_sequencer_visual_events(
            &mut self.seq_note_drain_scratch,
        );

        let active_slots: HashSet<u64> = requests.keys().copied().collect();
        self.seq_note_histories.retain(|id, _| active_slots.contains(id));
        self.seq_note_latest_midi.retain(|id, _| active_slots.contains(id));
        self.seq_note_published_empty.retain(|id| active_slots.contains(id));
        eseqlisp::live_audio::retain_sequencer_note_rolls(&active_slots);

        let mut received_for_visible = false;
        for ev in self.seq_note_drain_scratch.drain(..) {
            if requests.contains_key(&ev.slot_id) {
                let history = self.seq_note_histories.entry(ev.slot_id).or_default();
                if history.len() >= 192 {
                    history.pop_front();
                }
                history.push_back(ev);
                self.seq_note_latest_midi.insert(ev.slot_id, ev.midi_note);
                received_for_visible = true;
            }
        }

        if requests.is_empty() || (!poll_due && !received_for_visible) {
            return false;
        }

        let (now_samples, fallback_sr) =
            sequencer::audio::sequencer_stage::sequencer_visual_clock();
        let mut changed = false;
        for (slot_id, window_secs) in requests {
            let max_keep_secs = window_secs + 4.5;
            let history = self.seq_note_histories.entry(slot_id).or_default();
            while let Some(front) = history.front() {
                let sr = front.sample_rate.max(fallback_sr).max(1) as f32;
                let age = now_samples.saturating_sub(front.sample_pos) as f32 / sr;
                if age > max_keep_secs {
                    history.pop_front();
                } else {
                    break;
                }
            }
            let notes: Vec<SequencerNoteEvent> = history
                .iter()
                .filter_map(|ev| {
                    let sr = ev.sample_rate.max(fallback_sr).max(1) as f32;
                    let age_secs = now_samples.saturating_sub(ev.sample_pos) as f32 / sr;
                    if age_secs > window_secs + ev.duration_secs {
                        return None;
                    }
                    Some(SequencerNoteEvent {
                        age_secs,
                        duration_secs: ev.duration_secs,
                        midi_note: ev.midi_note,
                        velocity: ev.velocity,
                    })
                })
                .collect();

            if notes.is_empty() {
                if self.seq_note_published_empty.insert(slot_id) {
                    eseqlisp::live_audio::publish_sequencer_note_roll(
                        slot_id,
                        SequencerNoteRollFrame {
                            window_secs,
                            notes,
                            latest_midi: self.seq_note_latest_midi.get(&slot_id).copied(),
                        },
                    );
                    changed = true;
                }
            } else {
                self.seq_note_published_empty.remove(&slot_id);
                eseqlisp::live_audio::publish_sequencer_note_roll(
                    slot_id,
                    SequencerNoteRollFrame {
                        window_secs,
                        notes,
                        latest_midi: self.seq_note_latest_midi.get(&slot_id).copied(),
                    },
                );
                changed = true;
            }
        }
        changed
    }

    /// Watches the Compressor effect nodes behind visible
    /// `compressor-display` widgets and republishes their meter rings.
    fn sync_compressor_meters(
        &mut self,
        app: &app::App,
        requests: HashMap<String, CompressorMeterRequest>,
        poll_due: bool,
    ) -> bool {
        use sequencer::effects::compressor as comp;

        let mut changed = false;
        let stale_keys = self
            .compressor_nodes
            .keys()
            .filter(|key| !requests.contains_key(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            if let Some(node) = self.compressor_nodes.remove(&key) {
                let _ = unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
            }
        }
        eseqlisp::live_audio::retain_compressor_meter_frames(&requests.keys().cloned().collect());

        for (data_key, request) in requests {
            let Some(node_id) = resolve_effect_node(app, &request.source) else {
                if let Some(node) = self.compressor_nodes.remove(&data_key) {
                    let _ =
                        unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
                }
                continue;
            };
            let needs_watch = self
                .compressor_nodes
                .get(&data_key)
                .map(|node| node.node_id != node_id)
                .unwrap_or(true);
            if needs_watch {
                if let Some(node) = self.compressor_nodes.remove(&data_key) {
                    let _ =
                        unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
                }
                if !unsafe { audiograph::add_node_to_watchlist(self.lg.0, node_id) } {
                    continue;
                }
                self.compressor_nodes.insert(
                    data_key.clone(),
                    CompressorMeterNode {
                        node_id,
                        revision: 0,
                        last_ring_write: -1.0,
                    },
                );
            }
            if !poll_due {
                continue;
            }
            let Some(node) = self.compressor_nodes.get_mut(&data_key) else {
                continue;
            };
            let mut state = vec![0.0f32; comp::COMPRESSOR_STATE_SIZE];
            let state_bytes = state.len() * std::mem::size_of::<f32>();
            let mut state_size = 0usize;
            let copied = unsafe {
                audiograph::get_node_state_into(
                    self.lg.0,
                    node.node_id,
                    state.as_mut_ptr().cast(),
                    state_bytes,
                    &mut state_size as *mut usize,
                )
            };
            if !copied || state_size < state_bytes {
                continue;
            }
            let ring_write = state[comp::STATE_RING_WRITE];
            if ring_write == node.last_ring_write {
                continue;
            }
            node.last_ring_write = ring_write;
            node.revision += 1;
            // Unroll the ring so history reads oldest..newest.
            let head = (ring_write.max(0.0) as usize) % comp::METER_RING_LEN;
            let mut history = Vec::with_capacity(comp::METER_RING_LEN);
            for i in 0..comp::METER_RING_LEN {
                let entry = (head + i) % comp::METER_RING_LEN;
                history.push([
                    state[comp::STATE_METER_RING + entry * 2],
                    state[comp::STATE_METER_RING + entry * 2 + 1],
                ]);
            }
            eseqlisp::live_audio::publish_compressor_meter_frame(
                data_key,
                CompressorMeterFrame {
                    revision: node.revision,
                    gr_db: state[comp::STATE_METER_GR_DB],
                    out_db: state[comp::STATE_METER_OUT_DB],
                    sample_rate: state[comp::STATE_SAMPLE_RATE],
                    stride: comp::METER_STRIDE,
                    history: Arc::new(history),
                },
            );
            changed = true;
        }
        changed
    }

    /// Watches the Clipper effect nodes behind visible `clipper-display`
    /// widgets and republishes their scrolling pre/post-clip meter rings.
    fn sync_clipper_meters(
        &mut self,
        app: &app::App,
        requests: HashMap<String, ClipperMeterRequest>,
        poll_due: bool,
    ) -> bool {
        use sequencer::effects::clipper as cl;

        let mut changed = false;
        let stale_keys = self
            .clipper_nodes
            .keys()
            .filter(|key| !requests.contains_key(*key))
            .cloned()
            .collect::<Vec<_>>();
        for key in stale_keys {
            if let Some(node) = self.clipper_nodes.remove(&key) {
                let _ = unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
            }
        }
        eseqlisp::live_audio::retain_clipper_meter_frames(&requests.keys().cloned().collect());

        for (data_key, request) in requests {
            let Some(node_id) = resolve_effect_node(app, &request.source) else {
                if let Some(node) = self.clipper_nodes.remove(&data_key) {
                    let _ =
                        unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
                }
                continue;
            };
            let needs_watch = self
                .clipper_nodes
                .get(&data_key)
                .map(|node| node.node_id != node_id)
                .unwrap_or(true);
            if needs_watch {
                if let Some(node) = self.clipper_nodes.remove(&data_key) {
                    let _ =
                        unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
                }
                if !unsafe { audiograph::add_node_to_watchlist(self.lg.0, node_id) } {
                    continue;
                }
                self.clipper_nodes.insert(
                    data_key.clone(),
                    CompressorMeterNode {
                        node_id,
                        revision: 0,
                        last_ring_write: -1.0,
                    },
                );
            }
            if !poll_due {
                continue;
            }
            let Some(node) = self.clipper_nodes.get_mut(&data_key) else {
                continue;
            };
            let mut state = vec![0.0f32; cl::CLIPPER_STATE_SIZE];
            let state_bytes = state.len() * std::mem::size_of::<f32>();
            let mut state_size = 0usize;
            let copied = unsafe {
                audiograph::get_node_state_into(
                    self.lg.0,
                    node.node_id,
                    state.as_mut_ptr().cast(),
                    state_bytes,
                    &mut state_size as *mut usize,
                )
            };
            if !copied || state_size < state_bytes {
                continue;
            }
            let ring_write = state[cl::STATE_RING_WRITE];
            if ring_write == node.last_ring_write {
                continue;
            }
            node.last_ring_write = ring_write;
            node.revision += 1;
            let head = (ring_write.max(0.0) as usize) % cl::METER_RING_LEN;
            let mut history = Vec::with_capacity(cl::METER_RING_LEN);
            for i in 0..cl::METER_RING_LEN {
                let entry = (head + i) % cl::METER_RING_LEN;
                history.push([
                    state[cl::STATE_METER_RING + entry * 2],
                    state[cl::STATE_METER_RING + entry * 2 + 1],
                ]);
            }
            eseqlisp::live_audio::publish_clipper_meter_frame(
                data_key,
                ClipperMeterFrame {
                    revision: node.revision,
                    clip_db: state[cl::STATE_METER_CLIP_DB],
                    sample_rate: state[cl::STATE_SAMPLE_RATE],
                    stride: cl::METER_STRIDE,
                    history: Arc::new(history),
                },
            );
            changed = true;
        }
        changed
    }

    pub(crate) fn suspend_for_project_load(&mut self) -> bool {
        let had_live_data = !self.taps.is_empty()
            || !self.processors.is_empty()
            || !self.meter_nodes.is_empty()
            || !self.compressor_nodes.is_empty()
            || !self.clipper_nodes.is_empty()
            || !self.device_meters.is_empty()
            || !self.seq_note_histories.is_empty();
        let had_probes = self.probes.clear();
        self.clear_device_meters();
        self.clear_taps();
        self.processors.clear();
        self.clear_meter_nodes();
        self.seq_note_histories.clear();
        self.seq_note_latest_midi.clear();
        self.seq_note_published_empty.clear();
        eseqlisp::live_audio::retain_spectrogram_frames(&HashSet::<String>::new());
        eseqlisp::live_audio::retain_scope_frames(&HashSet::<String>::new());
        eseqlisp::live_audio::retain_band_meter_frames(&HashSet::<String>::new());
        eseqlisp::live_audio::retain_mix_meter_frames(&HashSet::<String>::new());
        eseqlisp::live_audio::retain_limiter_meter_frames(&HashSet::<String>::new());
        eseqlisp::live_audio::retain_compressor_meter_frames(&HashSet::<String>::new());
        eseqlisp::live_audio::retain_clipper_meter_frames(&HashSet::<String>::new());
        eseqlisp::live_audio::retain_sequencer_note_rolls(&HashSet::<u64>::new());
        had_live_data || had_probes
    }

    fn create_tap(
        &self,
        tap_key: &TapKey,
        source_node: i32,
        requested_ring_frames: usize,
    ) -> Option<TapNode> {
        let ring_frames = audio_tap::normalize_ring_frames(requested_ring_frames);
        let initial_state = audio_tap::initial_state(ring_frames);
        let name = CString::new(tap_key.label()).ok()?;
        let node_id = unsafe {
            let _batch = GraphEditBatchGuard::new(self.lg);
            let node_id = audiograph::add_node(
                self.lg.0,
                audio_tap::audio_tap_vtable(),
                audio_tap::state_size_bytes(ring_frames),
                name.as_ptr(),
                2,
                0,
                initial_state.as_ptr() as *const c_void,
                initial_state.len() * std::mem::size_of::<f32>(),
            );
            if node_id < 0 {
                return None;
            }
            let connected_l = audiograph::graph_connect(self.lg.0, source_node, 0, node_id, 0);
            let connected_r = audiograph::graph_connect(self.lg.0, source_node, 1, node_id, 1);
            if !connected_l || !connected_r {
                let _ = audiograph::graph_disconnect(self.lg.0, source_node, 0, node_id, 0);
                let _ = audiograph::graph_disconnect(self.lg.0, source_node, 1, node_id, 1);
                let _ = audiograph::delete_node(self.lg.0, node_id);
                return None;
            }
            node_id
        };
        let watched = unsafe { audiograph::add_node_to_watchlist(self.lg.0, node_id) };
        if !watched {
            self.destroy_tap(TapNode {
                node_id,
                source_node,
                ring_frames,
                state: Vec::new(),
            });
            return None;
        }

        Some(TapNode {
            node_id,
            source_node,
            ring_frames,
            state: vec![0.0; audio_tap::state_len_floats(ring_frames)],
        })
    }

    fn destroy_tap(&self, tap: TapNode) {
        let _ = unsafe { audiograph::remove_node_from_watchlist(self.lg.0, tap.node_id) };
        unsafe {
            let _batch = GraphEditBatchGuard::new(self.lg);
            let _ = audiograph::graph_disconnect(self.lg.0, tap.source_node, 0, tap.node_id, 0);
            let _ = audiograph::graph_disconnect(self.lg.0, tap.source_node, 1, tap.node_id, 1);
            let _ = audiograph::delete_node(self.lg.0, tap.node_id);
        }
    }

    fn clear_taps(&mut self) {
        let taps = std::mem::take(&mut self.taps);
        for (_, tap) in taps {
            self.destroy_tap(tap);
        }
    }

    fn clear_meter_nodes(&mut self) {
        for (_, node) in std::mem::take(&mut self.meter_nodes) {
            let _ = unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
        }
        for (_, node) in std::mem::take(&mut self.compressor_nodes) {
            let _ = unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
        }
        for (_, node) in std::mem::take(&mut self.clipper_nodes) {
            let _ = unsafe { audiograph::remove_node_from_watchlist(self.lg.0, node.node_id) };
        }
    }
}

impl Drop for LiveAudioAnalyzerManager {
    fn drop(&mut self) {
        self.clear_taps();
        self.clear_meter_nodes();
        self.clear_device_meters();
    }
}

struct GraphEditBatchGuard {
    lg: LiveGraphPtr,
}

impl GraphEditBatchGuard {
    fn new(lg: LiveGraphPtr) -> Self {
        unsafe { audiograph::begin_graph_edit_batch(lg.0) };
        Self { lg }
    }
}

impl Drop for GraphEditBatchGuard {
    fn drop(&mut self) {
        unsafe { audiograph::end_graph_edit_batch(self.lg.0) };
    }
}

/// A device meter's node: the device's own output. Tracks meter the panner
/// that feeds their insert chain (the instrument's output), rack slots their
/// slot panner, effects their effect node. Masters and buses are not devices.
fn resolve_device_output_node(app: &app::App, source: &LiveAudioSourceSelector) -> Option<i32> {
    match source {
        LiveAudioSourceSelector::Master | LiveAudioSourceSelector::Bus { .. } => None,
        _ => resolve_source_node(
            app,
            &TapKey { source: source.clone(), tap_point: TapPoint::PreFx },
        ),
    }
    .filter(|node_id| *node_id > 0)
}

/// Resolves an effect-slot source straight to its node id (for widgets that
/// read the effect node's own state rather than tapping its audio).
fn resolve_effect_node(app: &app::App, source: &LiveAudioSourceSelector) -> Option<i32> {
    match source {
        LiveAudioSourceSelector::TrackEffect { index, slot } => app
            .state
            .pattern
            .effect_chains
            .get(*index)
            .and_then(|chain| chain.get(*slot))
            .map(|slot| slot.node_id.load(Ordering::Relaxed) as i32)
            .filter(|node_id| *node_id > 0),
        LiveAudioSourceSelector::RackEffect {
            index,
            rack_slot,
            slot,
        } => app
            .state
            .pattern
            .rack_tracks
            .lock()
            .unwrap()
            .get(*index)
            .and_then(Option::as_ref)
            .and_then(|rack| rack.slots.get(*rack_slot))
            .and_then(|rack_slot| rack_slot.effect_slots.get(*slot))
            .map(|slot| slot.node_id as i32)
            .filter(|node_id| *node_id > 0),
        LiveAudioSourceSelector::BusEffect {
            id: Some(bus_id),
            slot,
            ..
        } => app
            .buses
            .iter()
            .find(|bus| bus.id == BusId(*bus_id))
            .and_then(|bus| bus.effect_slots.get(*slot))
            .map(|slot| slot.node_id as i32)
            .filter(|node_id| *node_id > 0),
        LiveAudioSourceSelector::BusEffect {
            id: None,
            index: Some(index),
            slot,
        } => app
            .buses
            .get(*index)
            .and_then(|bus| bus.effect_slots.get(*slot))
            .map(|slot| slot.node_id as i32)
            .filter(|node_id| *node_id > 0),
        _ => None,
    }
}

fn resolve_source_node(app: &app::App, tap_key: &TapKey) -> Option<i32> {
    match &tap_key.source {
        LiveAudioSourceSelector::Master => app
            .graph
            .bus_node_ids
            .iter()
            .find(|bus| bus.id == BusId::MIX)
            .map(|bus| node_for_bus(bus, tap_key.tap_point)),
        LiveAudioSourceSelector::Track { index } => {
            app.graph
                .track_node_ids
                .get(*index)
                .map(|track| match tap_key.tap_point {
                    TapPoint::PreFx => track.pan_id,
                    TapPoint::PostFx if track.pdc_id > 0 => track.pdc_id,
                    TapPoint::PostFx => track.delay_id,
                })
        }
        LiveAudioSourceSelector::TrackEffect { index, slot } => app
            .state
            .pattern
            .effect_chains
            .get(*index)
            .and_then(|chain| chain.get(*slot))
            .map(|slot| slot.node_id.load(Ordering::Relaxed) as i32)
            .filter(|node_id| *node_id > 0),
        LiveAudioSourceSelector::RackEffect {
            index,
            rack_slot,
            slot,
        } => app
            .state
            .pattern
            .rack_tracks
            .lock()
            .unwrap()
            .get(*index)
            .and_then(Option::as_ref)
            .and_then(|rack| rack.slots.get(*rack_slot))
            .and_then(|rack_slot| rack_slot.effect_slots.get(*slot))
            .map(|slot| slot.node_id as i32)
            .filter(|node_id| *node_id > 0),
        LiveAudioSourceSelector::RackSlot { index, rack_slot } => app
            .graph
            .track_node_ids
            .get(*index)
            .and_then(|track| track.rack_slots.get(*rack_slot))
            .map(|slot| slot.slot_pan_id)
            .filter(|node_id| *node_id > 0),
        LiveAudioSourceSelector::Bus {
            id: Some(bus_id), ..
        } => app
            .graph
            .bus_node_ids
            .iter()
            .find(|bus| bus.id == BusId(*bus_id))
            .map(|bus| node_for_bus(bus, tap_key.tap_point)),
        LiveAudioSourceSelector::Bus {
            id: None,
            index: Some(index),
        } => app
            .graph
            .bus_node_ids
            .get(*index)
            .map(|bus| node_for_bus(bus, tap_key.tap_point)),
        LiveAudioSourceSelector::Bus {
            id: None,
            index: None,
        } => None,
        LiveAudioSourceSelector::BusEffect {
            id: Some(bus_id),
            slot,
            ..
        } => app
            .buses
            .iter()
            .find(|bus| bus.id == BusId(*bus_id))
            .and_then(|bus| bus.effect_slots.get(*slot))
            .map(|slot| slot.node_id as i32)
            .filter(|node_id| *node_id > 0),
        LiveAudioSourceSelector::BusEffect {
            id: None,
            index: Some(index),
            slot,
        } => app
            .buses
            .get(*index)
            .and_then(|bus| bus.effect_slots.get(*slot))
            .map(|slot| slot.node_id as i32)
            .filter(|node_id| *node_id > 0),
        LiveAudioSourceSelector::BusEffect {
            id: None,
            index: None,
            ..
        } => None,
    }
}

fn node_for_bus(bus: &app::BusNodeIds, tap_point: TapPoint) -> i32 {
    match tap_point {
        TapPoint::PreFx => bus.gate_id,
        TapPoint::PostFx if bus.pdc_id > 0 => bus.pdc_id,
        TapPoint::PostFx => bus.volume_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_post_fx_tap_uses_the_compensated_output() {
        let bus = app::BusNodeIds {
            id: BusId(7),
            left_id: 1,
            right_id: 2,
            merge_id: 3,
            gate_id: 4,
            volume_id: 5,
            pdc_id: 6,
            meter_id: 7,
            mod_in_clip_ids: [0; sequencer::sequencer::EXT_MOD_INPUT_COUNT],
        };
        assert_eq!(node_for_bus(&bus, TapPoint::PreFx), bus.gate_id);
        assert_eq!(node_for_bus(&bus, TapPoint::PostFx), bus.pdc_id);

        let mix = app::BusNodeIds { pdc_id: 0, ..bus };
        assert_eq!(node_for_bus(&mix, TapPoint::PostFx), mix.volume_id);
    }

    unsafe extern "C" fn constant_source(
        _inp: *const *mut f32,
        out: *const *mut f32,
        nframes: std::os::raw::c_int,
        _state: *mut c_void,
        _buffers: *mut c_void,
    ) {
        std::slice::from_raw_parts_mut(*out, nframes as usize).fill(0.5);
    }

    /// User report 2026-10-01: rack slot meters stayed at zero. The panel's
    /// dicts outlive a slot rebuild (non-structural patches do not rerun the
    /// layout), so a meter pinned to a node id kept metering the muted
    /// outgoing slot panner. Meters name the device; the poller follows it.
    #[test]
    fn device_meter_follows_a_rebuilt_rack_slot_to_its_new_panner() {
        unsafe { audiograph::initialize_engine(64, 44_100) };
        let lg = LiveGraphPtr(unsafe {
            audiograph::create_live_graph(32, 64, c"device-meter-rack".as_ptr(), 2)
        });
        assert!(!lg.0.is_null());
        let (keyboard_tx, _keyboard_rx) = std::sync::mpsc::channel();
        let mut app = app::App::new(
            Arc::new(sequencer::sequencer::SequencerState::new(0, Vec::new())),
            lg,
            44_100,
            app::AudioBuses {
                bus_l_id: 0,
                bus_r_id: 0,
                default_bus_nodes: Vec::new(),
                bus_effect_runtime: Arc::new(std::sync::Mutex::new(Arc::new(Vec::new()))),
                reverb_bus_id: 0,
                reverb_node_id: 0,
            },
            Arc::new(sequencer::recorder::MasterRecorder::new(44_100, 2)),
            keyboard_tx,
        );
        app.graph_controller().add_blank_sampler_track().expect("add track");
        app.graph_controller().group_track_to_instrument_rack(0).expect("group into rack");

        let feed_slot = |app: &app::App| {
            let slot = &app.graph.track_node_ids[0].rack_slots[0];
            let vtable = audiograph::NodeVTable {
                process: Some(constant_source),
                ..audiograph::NodeVTable::default()
            };
            for sum in [slot.slot_sum_l_id, slot.slot_sum_r_id] {
                let node = unsafe {
                    audiograph::add_node(lg.0, vtable, 0, c"src".as_ptr(), 0, 1, std::ptr::null(), 0)
                };
                assert!(unsafe { audiograph::graph_connect(lg.0, node, 0, sum, 0) });
            }
            slot.slot_pan_id
        };
        let render = || {
            let mut out = vec![0.0f32; 64 * 2];
            for _ in 0..6 {
                unsafe { audiograph::process_next_block(lg.0, out.as_mut_ptr(), 64) };
            }
        };
        let source = LiveAudioSourceSelector::RackSlot { index: 0, rack_slot: 0 };
        let key = source.key_fragment();
        let mut manager = LiveAudioAnalyzerManager::new(lg);
        let mut meter = |app: &app::App| {
            manager.sync_device_meters(app, HashSet::from([source.clone()]), true);
            render();
            manager.sync_device_meters(app, HashSet::from([source.clone()]), true);
            let node = manager.device_meters.get(&source).expect("metered").node_id;
            let level = eseqlisp::live_audio::device_meter_level(&key).expect("published")[0];
            (node, level)
        };

        let first_pan = feed_slot(&app);
        let (node, level) = meter(&app);
        assert_eq!(node, first_pan);
        assert!(level > 0.5, "slot audio should light the meter, got {level}");

        app.graph_controller()
            .replace_rack_slot_with_sampler(
                0,
                0,
                std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav"),
            )
            .expect("rebuild the slot");
        let second_pan = feed_slot(&app);
        assert_ne!(second_pan, first_pan, "the rebuilt slot gets a new panner");
        let (node, level) = meter(&app);
        assert_eq!(node, second_pan, "the meter follows the slot, not the old node");
        assert!(level > 0.5, "the rebuilt slot's audio should light the meter, got {level}");
        drop(manager);
        drop(app);
        unsafe { audiograph::destroy_live_graph(lg.0) };
    }

    #[test]
    fn project_load_suspension_clears_analyzer_publish_state() {
        eseqlisp::live_audio::clear_spectrogram_frames();
        let mut manager = LiveAudioAnalyzerManager::new(LiveGraphPtr(std::ptr::null_mut()));
        manager.processors.insert(
            "spectrogram:test".to_string(),
            SpectrogramProcessor::new(2048, 8, -72.0, 0.0, 0.5),
        );
        eseqlisp::live_audio::publish_spectrogram_frame(
            "spectrogram:test",
            eseqlisp::live_audio::SpectrogramFrame {
                revision: 1,
                bins: 2,
                time_slices: 2,
                write_head: 1,
                sample_rate: 48_000.0,
                waterfall: Arc::new(vec![0.0; 4]),
                smoothed: Arc::new(vec![0.0; 2]),
            },
        );

        assert!(manager.suspend_for_project_load());

        assert!(manager.processors.is_empty());
        assert!(eseqlisp::live_audio::spectrogram_frame("spectrogram:test").is_none());
        eseqlisp::live_audio::clear_spectrogram_frames();
    }
}
