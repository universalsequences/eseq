//! The shared float buffer behind 2-D `defwidget` array states
//! (`lang/sdf_codegen/arrays.rs`, docs/defwidget-array-states-spec.md).
//!
//! Each widget instance with array states owns one block of the buffer: a
//! header of given lengths, then its arrays, each padded to its declared
//! length. [`pack_instance`] writes an instance's props into its block when
//! its primitives are built and returns the block's base and revision, which
//! the instance carries in its state uniforms. A block keeps its base for as
//! long as the instance is drawn with the same layout, so instance data the
//! renderer cached stays valid; the revision changes with the data, so the
//! cached draw does not.
//!
//! An instance is the widget itself or a container drawing it as its
//! `:background`, which gives the arrays as its own props. The first block
//! (base 0) is all zeros and belongs to no instance: a shader drawn without
//! a block (a face inlined into another widget) reads zeros.
//!
//! The backend uploads what [`with_changes`] hands it when [`generation`]
//! moved. The buffer never grows past [`MAX_STORE_FLOATS`]: an instance that
//! finds no room reads the zero block.
//!
//! # Live audio feeds
//!
//! An array's prop may be a *feed* instead of a list: a dict naming live
//! audio the host captures, written into the array each time the instance
//! is painted (it repaints when the host publishes a new frame). The dict
//! takes the `scope` / `spectrogram` widgets' own selectors (`:source`,
//! `:tap-point`) and analysis props, so a feed shares its tap with them:
//!
//!   (dict :feed :scope :source :master :frames 1024)
//!       the last `:frames` samples (-1..1), oldest first, resampled to the
//!       array's length
//!   (dict :feed :spectrum :fft-size 2048 :min-db -60 :max-db 0 :smoothing 0.65)
//!       the smoothed spectrum, 0..1, low to high; `:freq-scale :log`
//!       (default) or `:linear` between `:freq-min` and `:freq-max`
//!   (dict :feed :waterfall :bins 64 :fft-size 2048 …)
//!       spectra over time, newest first: row r (r slices ago) is entries
//!       `r * bins` to `r * bins + bins - 1`; the array's length / `:bins`
//!       rows
//!   (dict :feed :sequencer-notes :slot-id id :window 4.0)
//!       recent notes emitted by sequencer slot `id`, newest first, 4 floats
//!       per note: `[age_norm, dur_norm, midi_note, velocity]` where
//!       `age_norm = age_secs / window` (`0` = right edge / just fired, `1` =
//!       left edge) and `dur_norm = duration_secs / window`
//!
//! The host captures audio only for feeds of visible instances
//! ([`feed_requests`], collected with the scope and spectrogram requests).

use std::cell::RefCell;
use std::collections::HashMap;

use crate::lang::sdf_codegen::{
    MAX_MESH_ARRAY_FLOATS, MeshArrayState, SDF_ARRAY_HEADER_FLOATS, mesh_array_offsets,
};
use crate::vm::Value;

use super::scope::ScopeRequest;
use super::spectrogram::SpectrogramRequest;

/// The zero block: as large as any instance's block can be.
const ZERO_BLOCK_FLOATS: usize = SDF_ARRAY_HEADER_FLOATS + MAX_MESH_ARRAY_FLOATS;
/// The buffer's most floats (4 MB). When a block would pass it, blocks of
/// instances not packed for longest are reclaimed (nothing reports which
/// instances are still drawn).
pub const MAX_STORE_FLOATS: usize = 1 << 20;
/// Revisions wrap here: every value is exact in an f32.
const REVISION_WRAP: u32 = 1 << 20;

struct Block {
    base: usize,
    floats: usize,
    revision: u32,
    /// [`Store::clock`] when last packed.
    packed_at: u64,
}

struct Store {
    data: Vec<f32>,
    blocks: HashMap<u64, Block>,
    /// Freed (base, floats) ranges.
    free: Vec<(usize, usize)>,
    generation: u64,
    /// The floats written since `dirty_since`, a generation.
    dirty: std::ops::Range<usize>,
    dirty_since: u64,
    clock: u64,
    /// Instances that packed a live audio feed.
    fed: std::collections::HashSet<u64>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            data: vec![0.0; ZERO_BLOCK_FLOATS],
            blocks: HashMap::new(),
            free: Vec::new(),
            generation: 1,
            dirty: 0..0,
            dirty_since: 0,
            clock: 0,
            fed: Default::default(),
        }
    }
}

impl Store {
    /// A block of `floats`, or None when the buffer is full.
    fn allocate(&mut self, floats: usize) -> Option<usize> {
        let freed = |store: &mut Self| {
            let index = store.free.iter().position(|&(_, size)| size == floats)?;
            Some(store.free.swap_remove(index).0)
        };
        if let Some(base) = freed(self) {
            return Some(base);
        }
        if self.data.len() + floats > MAX_STORE_FLOATS {
            self.reclaim(floats);
            return freed(self);
        }
        let base = self.data.len();
        self.data.resize(base + floats, 0.0);
        Some(base)
    }

    /// Zero and free instance `id`'s block.
    fn release(&mut self, id: u64) {
        let Some(block) = self.blocks.remove(&id) else { return };
        self.fed.remove(&id);
        self.data[block.base..block.base + block.floats].fill(0.0);
        self.touch(block.base..block.base + block.floats);
        self.free.push((block.base, block.floats));
    }

    /// Note `range` as written.
    fn touch(&mut self, range: std::ops::Range<usize>) {
        self.dirty = if self.dirty.is_empty() {
            range
        } else {
            self.dirty.start.min(range.start)..self.dirty.end.max(range.end)
        };
        self.generation += 1;
    }

    /// Free the blocks packed longest ago until one of `floats` is free or
    /// half are gone.
    fn reclaim(&mut self, floats: usize) {
        let mut oldest: Vec<(u64, u64)> =
            self.blocks.iter().map(|(id, block)| (block.packed_at, *id)).collect();
        oldest.sort_unstable();
        for (_, id) in oldest.iter().take(oldest.len().div_ceil(2)) {
            let freed = self.blocks[id].floats;
            self.release(*id);
            if freed == floats {
                break;
            }
        }
    }
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::default());
}

/// Write instance `widget_id`'s arrays (each the prop named like the array
/// state: a list of numbers, flat or nested; missing entries are 0, extra
/// ones dropped) into its block. Returns the block's base and its revision,
/// which moves whenever the block's contents do.
pub fn pack_instance(
    widget_id: u64,
    arrays: &[MeshArrayState],
    props: &HashMap<String, Value>,
) -> (f32, f32) {
    let floats = SDF_ARRAY_HEADER_FLOATS + arrays.iter().map(|array| array.len).sum::<usize>();
    let mut block = vec![0.0_f32; floats];
    let mut values = Vec::new();
    let mut fed = false;
    for (slot, (array, offset)) in arrays.iter().zip(mesh_array_offsets(arrays)).enumerate() {
        values.clear();
        match props.get(&array.name) {
            Some(value) => match Feed::with_len(value, array.len) {
                Some(feed) => {
                    fed = true;
                    feed.read(array.len, &mut values);
                }
                None => {
                    super::matrix::flatten_numbers(value, &mut values);
                    values.truncate(array.len);
                }
            },
            None => {}
        }
        if slot < SDF_ARRAY_HEADER_FLOATS {
            block[slot] = values.len() as f32;
        }
        let start = SDF_ARRAY_HEADER_FLOATS + offset;
        block[start..start + values.len()].copy_from_slice(&values);
    }
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        store.clock += 1;
        let clock = store.clock;
        // A redefined widget may need a block of another size.
        if store.blocks.get(&widget_id).is_some_and(|held| held.floats != floats) {
            store.release(widget_id);
        }
        let (base, mut revision, fresh) = match store.blocks.get(&widget_id) {
            Some(held) => (held.base, held.revision, false),
            None => match store.allocate(floats) {
                Some(base) => (base, 0, true),
                // Full: the zero block.
                None => return (0.0, 0.0),
            },
        };
        if fed {
            store.fed.insert(widget_id);
        } else {
            store.fed.remove(&widget_id);
        }
        if fresh || store.data[base..base + floats] != block[..] {
            store.data[base..base + floats].copy_from_slice(&block);
            revision = (revision + 1) % REVISION_WRAP;
            store.touch(base..base + floats);
        }
        store.blocks.insert(widget_id, Block { base, floats, revision, packed_at: clock });
        (base as f32, revision as f32)
    })
}

/// A live audio feed: what an array prop's dict asks the host for.
enum Feed {
    Scope(ScopeRequest),
    Spectrum { request: SpectrogramRequest, range: FreqRange },
    Waterfall { request: SpectrogramRequest, range: FreqRange, bins: usize },
    SequencerNotes { slot_id: u64, window_secs: f32 },
}

/// How a spectrum's linear bins are laid along an array.
#[derive(Clone, Copy)]
struct FreqRange {
    log: bool,
    /// None: up to the spectrum's top.
    min_hz: Option<f32>,
    max_hz: Option<f32>,
}

impl Feed {
    /// The feed `value` describes: a dict with `:feed`. A waterfall keeps
    /// as many slices as an array of `array_len` holds.
    fn with_len(value: &Value, array_len: usize) -> Option<Self> {
        let Value::Map(map) = value else { return None };
        let kind = super::live_audio::keyword_or_string(&map.get("feed")?.borrow())?;
        let mut props: HashMap<String, Value> =
            map.iter().map(|(key, cell)| (key.clone(), cell.borrow().clone())).collect();
        let number = |props: &HashMap<String, Value>, key: &str| match props.get(key) {
            Some(Value::Number(n)) if n.is_finite() => Some(*n as f32),
            _ => None,
        };
        let range = FreqRange {
            log: !matches!(
                props.get("freq-scale"),
                Some(Value::Keyword(scale) | Value::String(scale)) if scale == "linear"
            ),
            min_hz: number(&props, "freq-min"),
            max_hz: number(&props, "freq-max"),
        };
        match kind.as_str() {
            "scope" => Some(Self::Scope(super::scope::request_from_props(&props))),
            "spectrum" => {
                // One spectrum: the shortest history the analyzer keeps.
                props.insert("time-slices".into(), Value::Number(8.0));
                Some(Self::Spectrum { request: super::spectrogram::request_from_props(&props), range })
            }
            "waterfall" => {
                let bins = number(&props, "bins").map_or(64, |bins| (bins as usize).max(1));
                props.insert("time-slices".into(), Value::Number((array_len / bins).max(1) as f64));
                Some(Self::Waterfall { request: super::spectrogram::request_from_props(&props), range, bins })
            }
            "sequencer-notes" => {
                let slot_id = number(&props, "slot-id")
                    .filter(|n| *n > 0.0)
                    .map(|n| n.round() as u64)?;
                let window_secs = number(&props, "window").unwrap_or(4.0).clamp(0.5, 16.0);
                Some(Self::SequencerNotes { slot_id, window_secs })
            }
            _ => None,
        }
    }

    /// The feed's current data for an array of `len` floats, onto `out`
    /// (nothing while the host has published no frame).
    fn read(&self, len: usize, out: &mut Vec<f32>) {
        match self {
            Self::Scope(request) => {
                let Some(frame) = crate::live_audio::scope_frame(&request.data_key) else { return };
                let samples = &frame.samples;
                let count = len.min(samples.len());
                out.extend((0..count).map(|index| {
                    let source = if count > 1 { index * (samples.len() - 1) / (count - 1) } else { samples.len() - 1 };
                    samples[source].clamp(-1.0, 1.0)
                }));
            }
            Self::Spectrum { request, range } => {
                let Some(frame) = crate::live_audio::spectrogram_frame(&request.data_key) else { return };
                resample_spectrum(&frame.smoothed, frame.sample_rate, *range, len, out);
            }
            Self::Waterfall { request, range, bins } => {
                let Some(frame) = crate::live_audio::spectrogram_frame(&request.data_key) else { return };
                let (source_bins, slices) = (frame.bins as usize, frame.time_slices as usize);
                let rows = (len / bins).min(slices);
                for row in 0..rows {
                    // The slice written `row` slices ago.
                    let slice = (frame.write_head as usize + slices - 1 - row) % slices;
                    let spectrum = &frame.waterfall[slice * source_bins..(slice + 1) * source_bins];
                    resample_spectrum(spectrum, frame.sample_rate, *range, *bins, out);
                }
            }
            Self::SequencerNotes { slot_id, window_secs } => {
                let Some(frame) = crate::live_audio::sequencer_note_roll(*slot_id) else { return };
                let win = frame.window_secs.max(*window_secs).max(0.5);
                let max_notes = len / 4;
                for ev in frame.notes.iter().rev().take(max_notes) {
                    out.push((ev.age_secs / win).max(0.0));
                    out.push((ev.duration_secs / win).max(0.0));
                    out.push(ev.midi_note);
                    out.push(ev.velocity.clamp(0.0, 1.0));
                }
            }
        }
    }
}

/// `count` values along `range` from `spectrum` (linear bins from 0 Hz to
/// half the sample rate), each the largest bin its span covers, or the
/// interpolated value where the span is narrower than a bin.
fn resample_spectrum(spectrum: &[f32], sample_rate: f32, range: FreqRange, count: usize, out: &mut Vec<f32>) {
    if spectrum.is_empty() || count == 0 {
        return;
    }
    let nyquist = (sample_rate * 0.5).max(1.0);
    let top = range.max_hz.unwrap_or(if range.log { 18_000.0 } else { nyquist }).min(nyquist);
    let bottom = range.min_hz.unwrap_or(if range.log { 30.0 } else { 0.0 }).clamp(0.0, top);
    let bottom = if range.log { bottom.max(1.0) } else { bottom };
    let hz_at = |t: f32| {
        if range.log { bottom * (top / bottom).max(1.0).powf(t) } else { bottom + (top - bottom) * t }
    };
    let bin_at = |hz: f32| hz / nyquist * spectrum.len() as f32;
    let last = spectrum.len() - 1;
    for index in 0..count {
        let lo = bin_at(hz_at(index as f32 / count as f32));
        let hi = bin_at(hz_at((index + 1) as f32 / count as f32));
        let value = if hi - lo <= 1.0 {
            let center = ((lo + hi) * 0.5).clamp(0.0, last as f32);
            let below = center.floor() as usize;
            let above = (below + 1).min(last);
            spectrum[below] + (spectrum[above] - spectrum[below]) * (center - below as f32)
        } else {
            let first = (lo.floor().max(0.0) as usize).min(last);
            let end = (hi.ceil() as usize).clamp(first + 1, spectrum.len());
            spectrum[first..end].iter().copied().fold(0.0, f32::max)
        };
        out.push(if value.is_finite() { value } else { 0.0 });
    }
}

/// The live audio a visible instance's array feeds ask for.
pub struct FeedRequests {
    pub scopes: Vec<ScopeRequest>,
    pub spectrograms: Vec<SpectrogramRequest>,
    pub sequencer_notes: Vec<(u64, f32)>,
}

/// Whether any instance has packed a feed: without one, layouts need no walk.
pub fn any_feeds() -> bool {
    STORE.with(|store| !store.borrow().fed.is_empty())
}

/// The feeds of `node` itself, if it is an instance that packed one.
pub fn feed_requests(node: &crate::layout::LayoutNode) -> Option<FeedRequests> {
    if !STORE.with(|store| store.borrow().fed.contains(&node.widget_id)) {
        return None;
    }
    // The instance is the widget itself, or a container it backgrounds.
    let def = super::sdf_widget::sdf_widget_def(&node.widget_type).or_else(|| match node.props.get("background") {
        Some(Value::String(widget)) => super::sdf_widget::sdf_widget_def(widget),
        _ => None,
    })?;
    let mut requests = FeedRequests {
        scopes: Vec::new(),
        spectrograms: Vec::new(),
        sequencer_notes: Vec::new(),
    };
    for array in &def.arrays {
        match node.props.get(&array.name).and_then(|value| Feed::with_len(value, array.len)) {
            Some(Feed::Scope(request)) => requests.scopes.push(request),
            Some(Feed::Spectrum { request, .. } | Feed::Waterfall { request, .. }) => {
                requests.spectrograms.push(request)
            }
            Some(Feed::SequencerNotes { slot_id, window_secs }) => {
                requests.sequencer_notes.push((slot_id, window_secs));
            }
            None => {}
        }
    }
    Some(requests)
}

/// Collect `(slot_id -> max_window_secs)` for every visible `defwidget`
/// instance consuming a `:sequencer-notes` live feed.
pub fn collect_sequencer_note_requests(
    layout: &crate::layout::LayoutNode,
    out: &mut HashMap<u64, f32>,
) {
    if !any_feeds() {
        return;
    }
    fn walk(node: &crate::layout::LayoutNode, out: &mut HashMap<u64, f32>) {
        if node.rect.width > 0.0 && node.rect.height > 0.0 {
            if let Some(feeds) = feed_requests(node) {
                for (slot_id, window_secs) in feeds.sequencer_notes {
                    out.entry(slot_id)
                        .and_modify(|existing| *existing = existing.max(window_secs))
                        .or_insert(window_secs);
                }
            }
        }
        for child in &node.children {
            walk(child, out);
        }
    }
    walk(layout, out);
}

/// Moves whenever the buffer's contents or length do.
pub fn generation() -> u64 {
    STORE.with(|store| store.borrow().generation)
}

/// The buffer's length in floats.
pub fn len() -> usize {
    STORE.with(|store| store.borrow().data.len())
}

/// The whole buffer and the range of it a copy made at generation `held`
/// lacks (all of it for a copy this did not last serve), for upload.
pub fn with_changes<R>(held: u64, read: impl FnOnce(&[f32], std::ops::Range<usize>) -> R) -> R {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        let range = if held == store.dirty_since { store.dirty.clone() } else { 0..store.data.len() };
        store.dirty = 0..0;
        store.dirty_since = store.generation;
        read(&store.data, range)
    })
}

/// Instance `widget_id`'s array `slot` as last packed (CPU reads: hit
/// tests), or None when it has no block.
pub fn instance_array(widget_id: u64, arrays: &[MeshArrayState], slot: usize) -> Option<Vec<f32>> {
    let array = arrays.get(slot)?;
    let offset = mesh_array_offsets(arrays)[slot];
    STORE.with(|store| {
        let store = store.borrow();
        let block = store.blocks.get(&widget_id)?;
        let start = block.base + SDF_ARRAY_HEADER_FLOATS + offset;
        let given = (*store.data.get(block.base + slot)? as usize).min(array.len);
        store.data.get(start..start + given).map(<[f32]>::to_vec)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn list(values: &[f64]) -> Value {
        Value::List(values.iter().map(|value| Rc::new(RefCell::new(Value::Number(*value)))).collect())
    }

    fn arrays() -> Vec<MeshArrayState> {
        vec![
            MeshArrayState { name: "levels".into(), len: 4 },
            MeshArrayState { name: "marks".into(), len: 2 },
        ]
    }

    #[test]
    fn an_instance_keeps_its_base_and_its_revision_follows_its_data() {
        let props = |levels: &[f64]| HashMap::from([("levels".to_string(), list(levels))]);
        let (base, first) = pack_instance(9001, &arrays(), &props(&[1.0, 2.0]));
        assert!(base as usize >= ZERO_BLOCK_FLOATS, "the zero block is no instance's");
        let before = generation();
        // The same data: nothing moves.
        assert_eq!(pack_instance(9001, &arrays(), &props(&[1.0, 2.0])), (base, first));
        assert_eq!(generation(), before);
        // New data: the same block, a new revision, a new upload.
        let (same_base, second) = pack_instance(9001, &arrays(), &props(&[1.0, 3.0, 5.0, 7.0, 9.0]));
        assert_eq!(same_base, base);
        assert_ne!(second, first);
        assert!(generation() > before);
        with_changes(u64::MAX, |data, _| {
            let block = &data[base as usize..base as usize + SDF_ARRAY_HEADER_FLOATS + 6];
            // Lengths given (the fifth number is dropped), then levels, then marks.
            assert_eq!(&block[..2], &[4.0, 0.0]);
            assert_eq!(&block[SDF_ARRAY_HEADER_FLOATS..], &[1.0, 3.0, 5.0, 7.0, 0.0, 0.0]);
            assert!(data[..ZERO_BLOCK_FLOATS].iter().all(|value| *value == 0.0));
        });
        assert_eq!(instance_array(9001, &arrays(), 0), Some(vec![1.0, 3.0, 5.0, 7.0]));
        assert_eq!(instance_array(9001, &arrays(), 1), Some(vec![]));
        assert_eq!(instance_array(424242, &arrays(), 0), None);
    }

    #[test]
    fn two_instances_do_not_share_a_block_and_a_resized_one_moves() {
        let props = HashMap::from([("levels".to_string(), list(&[0.5]))]);
        let (a, _) = pack_instance(9101, &arrays(), &props);
        let (b, _) = pack_instance(9102, &arrays(), &props);
        assert_ne!(a, b);
        let wider = vec![MeshArrayState { name: "levels".into(), len: 64 }];
        let (moved, _) = pack_instance(9101, &wider, &props);
        assert_ne!(moved, a);
        // The freed block is reused by an instance of that size.
        let (reused, _) = pack_instance(9103, &arrays(), &props);
        assert_eq!(reused, a);
    }

    fn test_viewport() -> crate::widget_render::WidgetViewport {
        crate::widget_render::WidgetViewport {
            vp_w: 400.0, vp_h: 200.0, cell_w: 10.0, cell_h: 20.0, scroll_top: 0.0,
            focused_widget_id: None, focused_branch: false, overlay_viewport_bottom: 10.0,
            inherited_hover: false, time_seconds: 0.0, scroll_left: 0.0,
        }
    }

    /// The instance's (base, revision) as its state uniforms carry them.
    fn instance_block(
        runtime: &crate::runtime::Runtime,
        widget: &str,
    ) -> (crate::layout::LayoutNode, f32, f32) {
        use crate::widget_render::GpuPrimitive;
        let node = (**runtime.current_layout.as_ref().expect("layout")).clone();
        let def = super::super::sdf_widget::sdf_widget_def(widget).expect("registered");
        let primitives = super::super::sdf_widget::sdf_widget_primitives(widget, &node, test_viewport());
        let [GpuPrimitive::WidgetInstance { instance, .. }] = primitives.as_slice() else {
            panic!("expected one widget instance");
        };
        let uniforms = [instance.uniform_a, instance.uniform_b, instance.uniform_c, instance.uniform_d];
        let slot = |name: &str| {
            let index = def.state_uniforms.iter().position(|uniform| uniform == name).expect(name);
            uniforms[index / 4][index % 4]
        };
        (
            node,
            slot(crate::lang::sdf_codegen::SDF_ARRAY_BASE_UNIFORM),
            slot(crate::lang::sdf_codegen::SDF_ARRAY_REV_UNIFORM),
        )
    }

    #[test]
    fn a_2d_defwidget_instance_packs_its_list_and_carries_its_block_in_its_uniforms() {
        let mut runtime = crate::runtime::Runtime::new();
        runtime.set_layout_viewport(40, 10);
        runtime
            .eval_str(
                "(defwidget test-bars-face :width 10 :height 5 :state (gain (levels :floats 8))
                   :shader (rgba (* gain (levels (floor (* (size levels) (* 0.5 (+ x 1)))))) 0 0 1))",
            )
            .expect("an array state needs no :vertex body");
        let def = super::super::sdf_widget::sdf_widget_def("test-bars-face").expect("registered");
        assert_eq!(def.arrays, [MeshArrayState { name: "levels".into(), len: 8 }]);
        assert_eq!(def.state_uniforms, ["gain", "sdf-array-base", "sdf-array-rev"]);
        assert!(def.shader_source.contains("sdf_arrays["), "{}", def.shader_source);
        assert!(super::super::mesh_widget::mesh_widget_def("test-bars-face").is_none());

        runtime.eval_str("(effect (test-bars-face :gain 0.5 :levels (list 1 2 3)))").expect("render");
        let (node, base, revision) = instance_block(&runtime, "test-bars-face");
        assert!(base as usize >= ZERO_BLOCK_FLOATS);
        with_changes(u64::MAX, |data, _| {
            let block = &data[base as usize..base as usize + SDF_ARRAY_HEADER_FLOATS + 8];
            assert_eq!(block[0], 3.0, "the given length");
            assert_eq!(&block[SDF_ARRAY_HEADER_FLOATS..], &[1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        });
        assert_eq!(instance_array(node.widget_id, &def.arrays, 0), Some(vec![1.0, 2.0, 3.0]));

        // Other data, the same instance: its block stays, its revision moves.
        runtime.eval_str("(effect (test-bars-face :gain 0.5 :levels (list 4 5)))").expect("render");
        let (again, same_base, next_revision) = instance_block(&runtime, "test-bars-face");
        if again.widget_id == node.widget_id {
            assert_eq!(same_base, base);
            assert_ne!(next_revision, revision);
        }
        assert_eq!(instance_array(again.widget_id, &def.arrays, 0), Some(vec![4.0, 5.0]));

        // As a box's :background the box is the instance: its props give
        // the arrays and its id owns the block.
        let props = HashMap::from([("levels".to_string(), list(&[7.0, 8.0, 9.0, 10.0]))]);
        let rect = crate::layout::Rect { row: 0.0, col: 0.0, width: 10.0, height: 5.0 };
        let primitives = super::super::sdf_widget::sdf_widget_background_primitives(
            "test-bars-face", 424_242, rect, test_viewport(), &props);
        assert_eq!(instance_array(424_242, &def.arrays, 0), Some(vec![7.0, 8.0, 9.0, 10.0]));
        let crate::widget_render::GpuPrimitive::WidgetInstance { instance, .. } = &primitives[0] else {
            panic!("a widget instance");
        };
        assert!(instance.uniform_a[1] as usize >= ZERO_BLOCK_FLOATS, "the block's base rides in the uniforms");

        // Scalars plus the two array uniforms must fit the 16-float budget.
        let error = runtime
            .eval_str(
                "(defwidget test-too-many
                   :state (s0 s1 s2 s3 s4 s5 s6 s7 s8 s9 s10 s11 s12 s13 s14 (levels :floats 4))
                   :shader (rgba (+ s0 s1 s2 s3 s4 s5 s6 s7 s8 s9 s10 s11 s12 s13 s14 (levels 0)) 0 0 1))",
            )
            .expect_err("15 scalars and an array state");
        assert!(format!("{error:?}").contains("over the budget of 14"), "{error:?}");
    }

    #[test]
    fn a_scope_feed_fills_the_array_from_the_published_frame_and_asks_for_its_tap() {
        use crate::live_audio::{ScopeFrame, publish_scope_frame};
        let mut runtime = crate::runtime::Runtime::new();
        runtime.set_layout_viewport(40, 10);
        runtime
            .eval_str(
                "(defwidget test-wave-face :width 10 :height 5 :state ((wave :floats 4))
                   :shader (rgba (wave 0) 0 0 1))",
            )
            .expect("defwidget");
        runtime
            .eval_str(
                "(effect (test-wave-face :wave (dict :feed :scope :frames 64
                                                     :source (dict :kind :track :index 2))))",
            )
            .expect("render");
        let def = super::super::sdf_widget::sdf_widget_def("test-wave-face").unwrap();
        // No frame yet: the array is empty, and the instance asks for its tap.
        let (node, _, first) = instance_block(&runtime, "test-wave-face");
        assert_eq!(instance_array(node.widget_id, &def.arrays, 0), Some(vec![]));
        let requests = super::super::scope::collect_scope_requests(&node);
        let [request] = requests.as_slice() else { panic!("one scope request, got {requests:?}") };
        assert_eq!(request.frame_count, 64);
        assert_eq!(request.source, super::super::live_audio::LiveAudioSourceSelector::Track { index: 2 });

        // The host publishes under that request's key: the next paint reads
        // it, resampled to the array's 4 floats (first to last sample).
        let samples: Vec<f32> = (0..64).map(|index| index as f32 / 63.0).collect();
        publish_scope_frame(
            request.data_key.clone(),
            ScopeFrame { revision: 1, sample_rate: 48_000.0, samples: std::sync::Arc::new(samples) },
        );
        let (_, _, second) = instance_block(&runtime, "test-wave-face");
        assert_ne!(second, first);
        assert_eq!(instance_array(node.widget_id, &def.arrays, 0), Some(vec![0.0, 21.0 / 63.0, 42.0 / 63.0, 1.0]));
    }

    #[test]
    fn a_spectrum_is_resampled_by_peak_onto_a_log_or_linear_axis() {
        // 8 linear bins up to 400 Hz (800 Hz sample rate): 50 Hz per bin.
        let spectrum = [0.0, 0.1, 0.2, 0.9, 0.3, 0.0, 0.0, 0.5];
        let mut linear = Vec::new();
        let range = FreqRange { log: false, min_hz: None, max_hz: None };
        resample_spectrum(&spectrum, 800.0, range, 4, &mut linear);
        // Two bins per output: the larger of each pair.
        assert_eq!(linear, [0.1, 0.9, 0.3, 0.5]);
        let mut log = Vec::new();
        let range = FreqRange { log: true, min_hz: Some(50.0), max_hz: Some(400.0) };
        resample_spectrum(&spectrum, 800.0, range, 3, &mut log);
        // Octaves 50-100, 100-200, 200-400 Hz: bins 1, 2-3, 4-7.
        assert_eq!(log.len(), 3);
        assert!((log[1] - 0.9).abs() < 1e-6 && (log[2] - 0.5).abs() < 1e-6, "{log:?}");
    }

    #[test]
    fn a_sequencer_notes_feed_packs_live_notes_into_a_defwidget_array() {
        use crate::live_audio::{
            SequencerNoteEvent, SequencerNoteRollFrame, publish_sequencer_note_roll,
        };
        let mut runtime = crate::runtime::Runtime::new();
        runtime.set_layout_viewport(40, 10);
        runtime
            .eval_str(
                "(defwidget test-seq-notes-face :width 10 :height 5 :state ((notes :floats 16))
                   :shader (rgba (if (> (size notes) 0) (/ (notes 2) 127.0) 0.0) 0 0 1))",
            )
            .expect("defwidget");
        runtime
            .eval_str(
                "(effect (test-seq-notes-face :notes (dict :feed :sequencer-notes :slot-id 77 :window 4.0)))",
            )
            .expect("render");
        let def = super::super::sdf_widget::sdf_widget_def("test-seq-notes-face").unwrap();
        let (node, _, first) = instance_block(&runtime, "test-seq-notes-face");
        assert_eq!(instance_array(node.widget_id, &def.arrays, 0), Some(vec![]));

        let mut reqs = HashMap::new();
        collect_sequencer_note_requests(&node, &mut reqs);
        assert_eq!(reqs.get(&77), Some(&4.0));

        publish_sequencer_note_roll(
            77,
            SequencerNoteRollFrame {
                window_secs: 4.0,
                notes: vec![
                    SequencerNoteEvent { age_secs: 2.0, duration_secs: 0.4, midi_note: 60.0, velocity: 0.5 },
                    SequencerNoteEvent { age_secs: 0.2, duration_secs: 0.8, midi_note: 67.0, velocity: 0.9 },
                ],
                latest_midi: Some(67.0),
            },
        );
        let (_, _, second) = instance_block(&runtime, "test-seq-notes-face");
        assert_ne!(second, first);
        // Newest first: [age_norm, dur_norm, midi_note, velocity].
        assert_eq!(
            instance_array(node.widget_id, &def.arrays, 0),
            Some(vec![0.05, 0.2, 67.0, 0.9, 0.5, 0.1, 60.0, 0.5])
        );
    }
}
