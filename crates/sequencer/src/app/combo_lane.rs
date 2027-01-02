/*!
Recording combos into the arrangement, App side
(docs/combo-recording-spec.md).

An arrangement pass records what is played through saved combo values: a
combo launched (`combo_launch_recorded`) or recalled by hand, noted here,
and every slice a sequencer fires, noted by the scheduler. At Stop the pass
becomes regions on the arrangement's combo lane, one per combo or track
played into, whose events name saved values by hash: the chops the slices
played are saved as chop values on the way. One undo step.

Playing the lane back is shared with the scheduler, which fires the
recorded launches and slices on their samples. This side publishes the lane
to it (`sync_combo_lane`) and applies the recorded recalls as the song
passes them (`drive_combo_lane`): playback state, never a project edit.
*/

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use crate::audio_track::combo_lane::{LaneRegion, LaneTarget, Recorded, RecordedKind};
use crate::combo_values::ValueRef;
use crate::generator::{ComboRef, SliceVoiceTarget};
use crate::sequencer::{ClipId, ComboEvent, ComboEventKind, ComboLaneTarget, ComboRegion, TrackId};

use super::App;

/// How `combo-launch` fires a saved combo's chops.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ComboLaunch {
    /// The longest each chop sounds, in beats (`None`: its whole span).
    pub dur: Option<f64>,
    /// Edge fades in seconds.
    pub fade_in: f32,
    pub fade_out: f32,
}

impl Default for ComboLaunch {
    fn default() -> Self {
        let fade = crate::audio_track::slices::DEFAULT_SLICE_FADE_SECONDS;
        Self { dur: None, fade_in: fade, fade_out: fade }
    }
}

/// What the App keeps of the lane between control passes.
#[derive(Default)]
pub(crate) struct ComboLaneDriver {
    /// `ProjectInstances::generation` this was built for: another project
    /// starts from nothing.
    generation: Option<u64>,
    /// The song revision and track order the lane was published for.
    published: Option<(u64, u64)>,
    /// Every recall and launch on the lane: `(song beat, combo, value
    /// hash)`, by beat.
    recalls: Vec<(f64, u64, String)>,
    /// The value each combo has from the lane now. A recall made by hand
    /// while the song plays stands until this changes.
    in_force: HashMap<u64, String>,
    /// The voices whose strips the lane set, by combo.
    strips: HashMap<u64, Vec<String>>,
    /// The value each combo referred to when the open recording began
    /// (its hash): what a region recorded into it starts from.
    initial: HashMap<u64, String>,
}

impl App {
    fn lane_target(&self, target: LaneTarget) -> Option<ComboLaneTarget> {
        match target {
            LaneTarget::Combo(id) => Some(ComboLaneTarget::Combo(id)),
            LaneTarget::Track(track) => self.track_registry.id_at(track).map(|id| ComboLaneTarget::Track(id.0)),
        }
    }

    /// Give the scheduler the committed lane when it, or the tracks its
    /// regions name, changed. Every control pass.
    pub fn sync_combo_lane(&mut self) {
        if self.combo_lane.generation != Some(self.instances.generation) {
            // Another project: nothing of the last one's lane is in force.
            self.state.audio_player_slots().lane.reset();
            self.combo_lane = ComboLaneDriver { generation: Some(self.instances.generation), ..Default::default() };
        }
        let key = (self.state.committed_song_revision(), self.track_registry.generation());
        if self.combo_lane.published == Some(key) {
            return;
        }
        self.combo_lane.published = Some(key);
        let registry = &self.track_registry;
        let (regions, mut recalls) = self.state.with_committed_arrangement(|arrangement| {
            let mut regions = Vec::new();
            let mut recalls = Vec::new();
            for region in arrangement.map_or(&[][..], |arrangement| &arrangement.combo_lane) {
                let target = match region.target {
                    ComboLaneTarget::Combo(id) => LaneTarget::Combo(id),
                    // A track that is gone takes its region's slices along.
                    ComboLaneTarget::Track(id) => match registry.index_of(TrackId(id)) {
                        Some(track) => LaneTarget::Track(track),
                        None => continue,
                    },
                };
                if let LaneTarget::Combo(combo) = target {
                    recalls.extend(region.events.iter().filter_map(|event| {
                        Some((region.start_beat + event.beat, combo, event.kind.recalled()?.to_string()))
                    }));
                }
                regions.push(LaneRegion {
                    id: region.id.0,
                    target,
                    start_beat: region.start_beat,
                    end_beat: region.end_beat,
                    events: region.events.clone(),
                });
            }
            (regions, recalls)
        });
        recalls.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.combo_lane.recalls = recalls;
        self.state.audio_player_slots().lane.publish(regions);
    }

    /// Apply the lane's recalls at song beat `beat` (`None`: the
    /// arrangement is not playing, so every combo is the project's again).
    /// A combo has the strips, and refers to the value, of the last recall
    /// or launch recorded at or before `beat`, as playback state: the
    /// project's own strips and reference are not edited and come back
    /// when the song stops. Every control pass, before `sync_voice_pool`
    /// moves the faders.
    pub fn drive_combo_lane(&mut self, beat: Option<f64>) {
        if self.combo_lane.recalls.is_empty() && self.combo_lane.in_force.is_empty() {
            return;
        }
        let state = Arc::clone(&self.state);
        let slots = state.audio_player_slots();
        let mut wanted: HashMap<u64, &str> = HashMap::new();
        if let Some(beat) = beat {
            for (at, combo, hash) in &self.combo_lane.recalls {
                if *at > beat {
                    break;
                }
                wanted.insert(*combo, hash.as_str());
            }
        }
        let default = crate::mixer_volume::default_fader();
        let mut next = self.combo_lane.in_force.clone();
        for combo in &self.instances.voice_pool.combos {
            // A pass that has played into the combo has it.
            if slots.lane.recording_touched(LaneTarget::Combo(combo.id)) {
                continue;
            }
            let want = wanted.get(&combo.id).copied();
            if self.combo_lane.in_force.get(&combo.id).map(String::as_str) == want {
                continue;
            }
            let set_before = self.combo_lane.strips.remove(&combo.id).unwrap_or_default();
            // The strips to stand now, and the voices to put back at the
            // default: the ones the lane or the project had set that the
            // new state does not list.
            let (strips, lane_value): (Vec<(String, bool, f32)>, Option<String>) = match want {
                Some(hash) => {
                    let Some((_, value)) = self.instances.voice_pool.values.combo(&ValueRef::Hash(hash.to_string())) else {
                        // The value was forgotten: the combo stays as it is.
                        self.combo_lane.strips.insert(combo.id, set_before);
                        continue;
                    };
                    (
                        value.chops.iter().map(|chop| (chop.voice.clone(), chop.mute, chop.level)).collect(),
                        Some(format!("#{hash}")),
                    )
                }
                None => (combo.strips.iter().map(|strip| (strip.voice.clone(), strip.mute, strip.level)).collect(), None),
            };
            let cleared: Vec<String> = set_before
                .into_iter()
                .chain(combo.strips.iter().map(|strip| strip.voice.clone()))
                .filter(|voice| !strips.iter().any(|(key, ..)| key == voice))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            // Listed in full, a default strip included, so a strip the
            // lane set before goes where this state has it.
            let set: Vec<(String, bool, f32)> =
                strips.iter().map(|(key, mute, level)| (key.clone(), *mute, if level.is_finite() { *level } else { default })).collect();
            slots.pool.publish_strips(combo.id, &set, &cleared);
            slots.pool.set_lane_value(combo.id, lane_value);
            match want {
                Some(hash) => {
                    self.combo_lane.strips.insert(combo.id, set.into_iter().map(|(key, ..)| key).collect());
                    next.insert(combo.id, hash.to_string());
                }
                None => {
                    next.remove(&combo.id);
                }
            }
        }
        // A combo that is gone has nothing in force.
        next.retain(|id, _| self.instances.voice_pool.combos.iter().any(|combo| combo.id == *id));
        self.combo_lane.in_force = next;
    }

    /// The song beat that plays at rendered sample `sample`, while the
    /// arrangement plays.
    fn song_beat_at_sample(&self, sample: u64) -> Option<f64> {
        self.state.song_playback().shared().position_beats(sample)
    }

    /// Note a recall made by hand in the open recording.
    pub(super) fn note_combo_recall(&mut self, combo: u64, hash: &str) {
        let lane = &self.state.audio_player_slots().lane;
        if !lane.is_recording() {
            return;
        }
        if let Some(beat) = self.song_beat_at_sample(self.state.audio_rendered_sample()) {
            lane.record(Recorded { target: LaneTarget::Combo(combo), beat, kind: RecordedKind::Recall { value: hash.to_string() } });
        }
    }

    /// Launch a saved combo into combo `id`: recall it (the combo takes the
    /// value's strips and refers to it, one undo step) and fire every one
    /// of its chops once, each on its own voice, now. With the transport
    /// stopped the chops still sound. While an arrangement pass records,
    /// the launch is noted on the beat it sounds. Returns the value's hash
    /// and how many chops fired (one whose audio the project no longer
    /// holds, or that found no voice, does not).
    pub fn combo_launch_recorded(
        &mut self,
        id: u64,
        reference: &ValueRef,
        options: ComboLaunch,
    ) -> Result<(String, usize), String> {
        if options.dur.is_some_and(|dur| !dur.is_finite() || dur <= 0.0) {
            return Err("a launch's :dur is a number of beats above 0".to_string());
        }
        let hash = self.combo_recall_apply(id, reference)?;
        // The strips change now, the chops sound two blocks on: the pass
        // notes both.
        self.note_combo_recall(id, &hash);
        let state = Arc::clone(&self.state);
        let slots = state.audio_player_slots();
        let rendered = state.audio_rendered_sample();
        // The table must hold the pool and this value before a chop claims.
        self.sync_voice_pool(rendered);
        let value = self
            .instances
            .voice_pool
            .values
            .combo(&ValueRef::Hash(hash.clone()))
            .map(|(_, value)| value.clone())
            .ok_or_else(|| format!("There is no combo value #{hash}"))?;
        let sources: Vec<String> = value
            .chops
            .iter()
            .filter_map(|chop| Some(self.instances.voice_pool.values.chop_by_hash(&chop.chop)?.chop.source.clone()))
            .collect();
        for source in sources {
            if slots.board.source_info(&source).is_none() {
                self.audio_clip_preload(&source);
            }
        }
        let playing = state.is_playing();
        let host_rate = f64::from(self.graph.sample_rate.max(1));
        let samples_per_quarter = host_rate * self.seconds_per_beat();
        // Playing, two blocks ahead, so the voices' routing and strips are
        // in place when the chops start; stopped, on the next block.
        let sample_time = if playing {
            rendered + 2 * crate::audio::engine::ENGINE_BLOCK_FRAMES as u64
        } else {
            rendered
        };
        let max_host_frames = options.dur.map_or(0, |beats| (beats * samples_per_quarter).round().max(1.0) as u64);
        let mut fired = 0;
        for chop in &value.chops {
            let voice = SliceVoiceTarget { combo: ComboRef::Id(id), key: chop.voice.clone() };
            let resolved = crate::scheduler::resolve_saved_chop(
                &state,
                &self.instances.voice_pool.values,
                &chop.chop,
                Some(voice),
                sample_time,
                max_host_frames,
                (options.fade_in, options.fade_out),
                host_rate,
            );
            let Some((track, mut slice)) = resolved else {
                continue;
            };
            if !playing {
                // The slice voices start nothing while stopped but an
                // audition, which plays on the next block.
                slice.audition = true;
                slice.sample_time = 0;
            }
            if slots.push_slice(track, slice) {
                fired += 1;
            }
        }
        // Route the claimed voices into the combo's bus and set their
        // strips on this pass.
        self.sync_voice_pool(rendered);
        if playing && slots.lane.is_recording() {
            if let Some(beat) = self.song_beat_at_sample(sample_time) {
                slots.lane.record(Recorded {
                    target: LaneTarget::Combo(id),
                    beat,
                    kind: RecordedKind::Launch {
                        value: hash.clone(),
                        dur: options.dur,
                        fade_in: options.fade_in,
                        fade_out: options.fade_out,
                    },
                });
            }
        }
        Ok((hash, fired))
    }

    /// The arrangement pass begins: from here every launch, recall and
    /// sequencer slice is noted.
    pub(crate) fn begin_combo_capture(&mut self) {
        self.sync_combo_lane();
        self.save_pending_strip_edits();
        let values = &self.instances.voice_pool.values;
        self.combo_lane.initial = self
            .instances
            .voice_pool
            .combos
            .iter()
            .filter_map(|combo| {
                let reference = ValueRef::parse(combo.value.as_deref()?).ok()?;
                let (hash, value) = values.combo(&reference)?;
                // Strips moved since the recall are not that value's.
                let strips = super::combo_values::canonical_strips(
                    value
                        .chops
                        .iter()
                        .map(|chop| crate::project::ProjectComboStrip { voice: chop.voice.clone(), mute: chop.mute, level: chop.level })
                        .collect(),
                );
                (strips == combo.strips).then(|| (combo.id, hash.to_string()))
            })
            .collect();
        self.state.audio_player_slots().lane.begin_recording();
    }

    pub(crate) fn discard_combo_capture(&mut self) {
        self.combo_lane.initial.clear();
        let _ = self.state.audio_player_slots().lane.finish_recording();
    }

    /// The pass ends at song beat `end_beat`: what was played into each
    /// combo and track becomes a region of the combo lane from its first
    /// event to the pass's end, replacing what the lane had there, and the
    /// chops the slices played are saved as chop values (one undo step).
    /// `None` when nothing was played.
    pub(crate) fn finish_combo_capture(&mut self, end_beat: f64) -> Result<Option<String>, String> {
        let initial = std::mem::take(&mut self.combo_lane.initial);
        let Some(recording) = self.state.audio_player_slots().lane.finish_recording() else {
            return Ok(None);
        };
        // What the scheduler had scheduled past the Stop never sounded.
        let mut by_target: BTreeMap<ComboLaneTarget, Vec<Recorded>> = BTreeMap::new();
        for event in recording.events {
            if !(event.beat >= 0.0 && event.beat < end_beat) {
                continue;
            }
            if let Some(target) = self.lane_target(event.target) {
                by_target.entry(target).or_default().push(event);
            }
        }
        if by_target.is_empty() {
            return Ok(None);
        }
        let mut count = 0;
        let mut regions = by_target.len();
        self.compose_recorded("Record combos", |app| {
            // The chops first: an event names its chop by hash.
            let mut chops: Vec<(crate::combo_values::ChopValue, u64)> = Vec::new();
            for event in by_target.values().flatten() {
                if let RecordedKind::Slice { chop, clip, .. } = &event.kind {
                    chops.push((chop.clone(), *clip));
                }
            }
            app.edit_voice_pool_recorded("Save chops", |pool| {
                for (chop, clip) in &chops {
                    pool.values.put_chop(chop, (*clip != 0).then_some(*clip));
                }
                Ok(())
            })?;
            let mut planned = Vec::new();
            for (target, mut events) in by_target {
                events.sort_by(|a, b| a.beat.total_cmp(&b.beat));
                let start_beat = events[0].beat;
                if !(end_beat > start_beat) {
                    regions -= 1;
                    continue;
                }
                // The region starts from the value the combo had when the
                // pass began, unless the pass opens it with one.
                let opens = matches!(
                    events[0].kind,
                    RecordedKind::Recall { .. } | RecordedKind::Launch { .. }
                );
                let from = match target {
                    ComboLaneTarget::Combo(id) if !opens => initial.get(&id).cloned(),
                    _ => None,
                };
                let events: Vec<ComboEvent> = from
                    .into_iter()
                    .map(|value| ComboEvent { beat: 0.0, kind: ComboEventKind::Recall { value } })
                    .chain(events.into_iter().map(|event| ComboEvent {
                        beat: event.beat - start_beat,
                        kind: match event.kind {
                            RecordedKind::Recall { value } => ComboEventKind::Recall { value },
                            RecordedKind::Launch { value, dur, fade_in, fade_out } => {
                                ComboEventKind::Launch { value, dur, fade_in, fade_out }
                            }
                            RecordedKind::Slice { voice, chop, dur, fade_in, fade_out, .. } => {
                                ComboEventKind::Slice { voice, chop: chop.hash(), dur, fade_in, fade_out }
                            }
                        },
                    }))
                    .collect();
                count += events.len();
                planned.push(ComboRegion { id: ClipId(0), target, start_beat, end_beat, events });
            }
            app.edit_arrangement("Record combos", |arrangement, _scenes| {
                // A pass that ran past the arrangement's end extends it,
                // as its launches would have.
                arrangement.end_beat = arrangement.end_beat.max(end_beat);
                for region in planned {
                    arrangement.insert_combo_region(region)?;
                }
                Ok(())
            })
        })?;
        self.sync_combo_lane();
        if count == 0 {
            return Ok(None);
        }
        let mut message = format!(
            "Recorded {count} combo event{} into the arrangement ({regions} region{})",
            if count == 1 { "" } else { "s" },
            if regions == 1 { "" } else { "s" },
        );
        if recording.overflowed > 0 {
            message.push_str(&format!("; {} more did not fit", recording.overflowed));
        }
        Ok(Some(message))
    }

    /// Delete combo regions `ids` (one undo step).
    pub fn combo_regions_delete(&mut self, ids: &[ClipId]) -> Result<(), String> {
        let known = self.state.with_committed_arrangement(|arrangement| {
            arrangement.is_some_and(|arrangement| ids.iter().all(|id| arrangement.combo_lane.iter().any(|region| region.id == *id)))
        });
        if !known {
            return Err("There is no such combo region".to_string());
        }
        self.edit_arrangement("Delete combo regions", |arrangement, _scenes| {
            arrangement.combo_lane.retain(|region| !ids.contains(&region.id));
            Ok(())
        })?;
        self.sync_combo_lane();
        Ok(())
    }

    /// Clear `[start, end)` of the combo lane, for `target` or for every
    /// combo and track (one undo step).
    pub fn combo_lane_clear(&mut self, target: Option<ComboLaneTarget>, start: f64, end: f64) -> Result<(), String> {
        if !(start.is_finite() && end.is_finite() && end > start && start >= 0.0) {
            return Err("expected a span of beats, its end after its start".to_string());
        }
        self.edit_arrangement("Clear combo lane", |arrangement, _scenes| {
            let targets: BTreeSet<ComboLaneTarget> = match target {
                Some(target) => [target].into(),
                None => arrangement.combo_lane.iter().map(|region| region.target).collect(),
            };
            for target in targets {
                arrangement.occlude_combo_span(target, start, end)?;
            }
            Ok(())
        })?;
        self.sync_combo_lane();
        Ok(())
    }
}
