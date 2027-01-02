//! The slice voice pool and its combos (docs/voice-pool-spec.md).
//!
//! A pool is a fixed set of hidden audio tracks handed out like synth
//! voices. A **combo** is a set of chops that play together through one
//! submix bus; each chop is named by a **voice key** ("vocals", "drums", 3).
//! A slice emitted into a combo (`seq-emit-slice :combo c :voice k`) claims
//! a pool track for `(combo, key)` and plays there, so every chop has its own
//! mixer strip and the App routes that track into the combo's bus.
//!
//! This is the shared table: the scheduler claims voices when it resolves a
//! slice, the Lisp natives hold, release and set strips, and the App reads
//! the assignments on its control pass to route each voice track and drive
//! its strip (`App::sync_voice_pool`). Nothing here runs on the audio
//! thread; the audio thread only reports each track's slice activity, which
//! the claim reads to tell a finished one-shot from a sounding one.

use std::sync::{Arc, Mutex};

use crate::combo_values::{source_identity, ComboLibrary, StoredChop};

/// The most tracks a pool holds.
pub const MAX_POOL_VOICES: usize = 16;

/// Which one-shot gives way when every voice is busy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StealPolicy {
    /// The voice claimed longest ago.
    #[default]
    Oldest,
    /// The voice whose track was quietest in the last rendered block (the
    /// oldest among equals).
    Quietest,
}

impl StealPolicy {
    pub fn name(self) -> &'static str {
        match self {
            Self::Oldest => "oldest",
            Self::Quietest => "quietest",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim_start_matches(':') {
            "oldest" => Some(Self::Oldest),
            "quietest" => Some(Self::Quietest),
            _ => None,
        }
    }
}

/// One pool track as the App publishes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolVoiceConfig {
    /// Project track index (changes when tracks move; the App republishes).
    pub track: usize,
    /// Stable track id: a voice keeps its assignment across republishes.
    pub track_id: u64,
}

/// One combo as the App publishes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComboConfig {
    pub id: u64,
    pub name: String,
    /// The submix bus every voice of the combo feeds.
    pub bus: u64,
    /// The saved value the combo was last recalled from or saved as: a
    /// reference (docs/combo-values-spec.md).
    pub value: Option<String>,
}

/// What a slice of a chop played: the span of the clip it read, and the
/// slice's own rate and gain (before the clip's transpose and gain).
#[derive(Clone, Debug, PartialEq)]
pub struct PlayedChop {
    /// The track that holds the clip.
    pub track: usize,
    pub clip: u64,
    pub source: String,
    /// The source frame the slice started on.
    pub start_frame: f64,
    /// Source frames to its end; 0 while that is not known.
    pub frames: f64,
    pub rate: f32,
    pub gain: f32,
}

/// The last slices of one chop of a combo. The scheduler claims ahead of
/// the audio, so the newest slice may not have started yet: `current` is
/// the one before it.
#[derive(Clone, Debug)]
struct Played {
    key: String,
    current: Option<(u64, PlayedChop)>,
    next: (u64, PlayedChop),
}

impl Played {
    fn at(&self, rendered: u64) -> &PlayedChop {
        match &self.current {
            Some((_, current)) if self.next.0 > rendered => current,
            _ => &self.next.1,
        }
    }
}

/// A strip change made by hand (`combo-voice-set!` in the UI), waiting for
/// the App to save it with the project as an undo step.
#[derive(Clone, Debug, PartialEq)]
pub struct StripEdit {
    pub combo: u64,
    pub key: String,
    pub mute: Option<bool>,
    pub level: Option<f32>,
}

/// The most strip edits kept for an App that is not draining them.
const MAX_PENDING_STRIP_EDITS: usize = 1024;

/// A saved chop as the project can play it now: a span of a clip one of its
/// tracks holds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedChop {
    pub track: usize,
    pub clip: u64,
    /// Source frames from the clip's start.
    pub offset: f64,
    pub len: f64,
}

/// Find a clip that plays `chop`: one of its source that starts at or
/// before the chop and has not ended by its start. The clip the chop was
/// saved from first, then one that holds the whole span, then any.
pub fn resolve_chop(board: &super::session::AudioClipBoard, chop: &StoredChop) -> Option<ResolvedChop> {
    let identity = source_identity(&chop.chop.source);
    let (start, len) = (chop.chop.start, chop.chop.len);
    board.with_index(|entries| {
        entries
            .iter()
            .filter(|entry| {
                let clip_start = entry.clip.start_frame as f64;
                let end = entry.clip.loop_end as f64;
                clip_start <= start && (end <= 0.0 || start < end) && source_identity(&entry.source) == identity
            })
            .min_by_key(|entry| {
                let end = entry.clip.loop_end as f64;
                let whole = end <= 0.0 || start + len <= end;
                (chop.clip != Some(entry.id), !whole, entry.track, entry.id)
            })
            .map(|entry| ResolvedChop { track: entry.track, clip: entry.id, offset: start - entry.clip.start_frame as f64, len })
    })
}

/// The mixer strip of one of a combo's voices: it belongs to the
/// `(combo, key)`, and whichever pool track carries that voice takes it on.
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceStrip {
    pub key: String,
    pub mute: bool,
    /// Fader position 0..1, the unit of a track's volume.
    pub level: f32,
    /// How long the last level change takes, in milliseconds.
    pub fade_ms: f32,
    /// Bumped by every level change, so the App starts each fade once
    /// without a mute toggle disturbing an active ramp.
    pub level_revision: u64,
}

impl VoiceStrip {
    pub fn new(key: &str) -> Self {
        Self {
            key: key.to_string(),
            mute: false,
            level: crate::mixer_volume::default_fader(),
            fade_ms: 0.0,
            level_revision: 0,
        }
    }
}

/// What the audio thread last reported for a track's slice voices.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VoiceActivity {
    /// Slice voices sounding or waiting for their sample.
    pub sounding: u32,
    /// Peak of the slices' output in the last block.
    pub level: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimError {
    /// The project has no pool tracks.
    NoPool,
    UnknownCombo(u64),
    /// Every voice is held by a combo: nothing may be stolen.
    Exhausted,
}

impl std::fmt::Display for ClaimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPool => write!(f, "the project has no voice pool (voice-pool-ensure)"),
            Self::UnknownCombo(id) => write!(f, "there is no combo {id} (combo-ensure)"),
            Self::Exhausted => write!(f, "every pool voice is held by a combo"),
        }
    }
}

/// A claimed voice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceClaim {
    /// Index in the pool.
    pub voice: usize,
    /// The project track that plays it.
    pub track: usize,
    /// The voice was taken from another chop: what still sounds on its
    /// track is cut as this slice starts.
    pub cut: bool,
}

#[derive(Clone, Debug)]
struct Voice {
    config: PoolVoiceConfig,
    /// The chop it plays, or last played (a free voice stays routed to its
    /// last combo and goes back to the same chop first).
    owner: Option<(u64, String)>,
    /// Claimed until released: never stolen.
    held: bool,
    /// The latest sample a slice was scheduled to start on.
    start_sample: u64,
    /// When everything scheduled on it is over, if every length is known.
    end_sample: Option<u64>,
    /// Claim order, 0 for never claimed.
    serial: u64,
    /// Stolen since its last slice: that slice cuts the track.
    cut_pending: bool,
    /// The chop it played before this one, and the sample its strip gives
    /// way on. A claim is made ahead of the slice's time (the scheduler's
    /// lookahead); the track keeps its former chop's strip until then.
    handover: Option<((u64, String), u64)>,
}

impl Voice {
    fn new(config: PoolVoiceConfig) -> Self {
        Self { config, owner: None, held: false, start_sample: 0, end_sample: None, serial: 0, cut_pending: false, handover: None }
    }

    /// Whether the voice still belongs to its chop for a slice starting at
    /// `at`, with `rendered` samples played so far.
    fn busy(&self, at: u64, rendered: u64, activity: VoiceActivity) -> bool {
        if self.owner.is_none() || self.serial == 0 {
            return false;
        }
        if self.held {
            return true;
        }
        // Its last slice was handed over and nothing sounds any more.
        if rendered > self.start_sample && activity.sounding == 0 {
            return false;
        }
        match self.end_sample {
            Some(end) => at < end,
            None => true,
        }
    }

    /// The chop whose strip and bus the track has with `rendered` samples
    /// played.
    fn owner_at(&self, rendered: u64) -> Option<&(u64, String)> {
        match &self.handover {
            Some((previous, until)) if rendered < *until => Some(previous),
            _ => self.owner.as_ref(),
        }
    }

    fn owned_by(&self, combo: u64, key: &str) -> bool {
        self.owner.as_ref().is_some_and(|(owner, owner_key)| *owner == combo && owner_key == key)
    }
}

#[derive(Clone, Debug)]
struct Combo {
    config: ComboConfig,
    strips: Vec<VoiceStrip>,
    /// What each chop last played, for "save what's playing".
    played: Vec<Played>,
    /// The value a recall recorded in the arrangement gave the combo for
    /// as long as it plays (`#hash`): it stands in for `config.value`
    /// without touching the project (docs/combo-recording-spec.md §4).
    lane_value: Option<String>,
}

#[derive(Default)]
struct PoolState {
    voices: Vec<Voice>,
    combos: Vec<Combo>,
    steal: StealPolicy,
    next_serial: u64,
    strip_revision: u64,
    stolen: u64,
    refused: u64,
    strip_edits: Vec<StripEdit>,
    library: Arc<ComboLibrary>,
}

/// One voice in a [`PoolSnapshot`].
#[derive(Clone, Debug, PartialEq)]
pub struct VoiceStatus {
    pub track: usize,
    pub track_id: u64,
    /// The chop it plays or last played: the one whose bus and strip its
    /// track has now.
    pub owner: Option<(u64, String)>,
    pub held: bool,
    pub busy: bool,
}

/// One combo in a [`PoolSnapshot`].
#[derive(Clone, Debug, PartialEq)]
pub struct ComboStatus {
    pub id: u64,
    pub name: String,
    pub bus: u64,
    pub strips: Vec<VoiceStrip>,
    /// The saved value it refers to.
    pub value: Option<String>,
}

/// The pool as of one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoolSnapshot {
    pub voices: Vec<VoiceStatus>,
    pub combos: Vec<ComboStatus>,
    pub steal: StealPolicy,
    /// Voices taken from a sounding one-shot so far.
    pub stolen: u64,
    /// Claims refused because every voice was held.
    pub refused: u64,
}

impl PoolSnapshot {
    pub fn combo(&self, id: u64) -> Option<&ComboStatus> {
        self.combos.iter().find(|combo| combo.id == id)
    }

    /// The voice playing `(combo, key)` now.
    pub fn voice_of(&self, combo: u64, key: &str) -> Option<&VoiceStatus> {
        self.voices.iter().find(|voice| {
            (voice.held || voice.busy)
                && voice.owner.as_ref().is_some_and(|(owner, owner_key)| *owner == combo && owner_key == key)
        })
    }
}

/// The shared pool table (see the module docs).
#[derive(Default)]
pub struct VoicePool {
    state: Mutex<PoolState>,
}

impl VoicePool {
    /// The App's view of the project: the pool tracks in order, the combos
    /// and the steal policy. Voices and strips that still exist keep their
    /// state. Returns whether anything changed.
    pub fn configure(&self, voices: &[PoolVoiceConfig], combos: &[ComboConfig], steal: StealPolicy) -> bool {
        let mut state = self.state.lock().unwrap();
        let same_voices =
            state.voices.len() == voices.len() && state.voices.iter().zip(voices).all(|(old, new)| old.config == *new);
        let same_combos =
            state.combos.len() == combos.len() && state.combos.iter().zip(combos).all(|(old, new)| old.config == *new);
        if same_voices && same_combos && state.steal == steal {
            return false;
        }
        state.steal = steal;
        if !same_combos {
            let mut old = std::mem::take(&mut state.combos);
            state.combos = combos
                .iter()
                .map(|config| {
                    let (strips, played, lane_value) = old
                        .iter_mut()
                        .find(|combo| combo.config.id == config.id)
                        .map(|combo| {
                            (std::mem::take(&mut combo.strips), std::mem::take(&mut combo.played), combo.lane_value.take())
                        })
                        .unwrap_or_default();
                    Combo { config: config.clone(), strips, played, lane_value }
                })
                .collect();
        }
        if !same_voices || !same_combos {
            let old = std::mem::take(&mut state.voices);
            let live: Vec<u64> = state.combos.iter().map(|combo| combo.config.id).collect();
            state.voices = voices
                .iter()
                .take(MAX_POOL_VOICES)
                .map(|config| {
                    let mut voice = old
                        .iter()
                        .find(|voice| voice.config.track_id == config.track_id)
                        .cloned()
                        .unwrap_or_else(|| Voice::new(*config));
                    voice.config = *config;
                    // A voice of a combo that is gone is free again; any pending
                    // handover from a deleted combo also ends immediately.
                    if voice.handover.as_ref().is_some_and(|((combo, _), _)| !live.contains(combo)) {
                        voice.handover = None;
                    }
                    if voice.owner.as_ref().is_some_and(|(combo, _)| !live.contains(combo)) {
                        voice.owner = None;
                        voice.held = false;
                        voice.start_sample = 0;
                        voice.end_sample = None;
                        voice.cut_pending = false;
                        voice.handover = None;
                    }
                    voice
                })
                .collect();
        }
        true
    }

    /// Forget every assignment and strip (a project was opened).
    pub fn reset(&self) {
        *self.state.lock().unwrap() = PoolState::default();
    }

    /// A voice for a slice of `(combo, key)` starting on sample `at` and
    /// over by `end` (`None`: unknown). The chop's own voice first, then a
    /// free one (one already routed to the combo before any other), then
    /// the one-shot the steal policy names.
    pub fn claim(
        &self,
        combo: u64,
        key: &str,
        at: u64,
        end: Option<u64>,
        rendered: u64,
        activity: impl Fn(usize) -> VoiceActivity,
    ) -> Result<VoiceClaim, ClaimError> {
        self.claim_as(combo, key, at, end, rendered, false, activity)
    }

    /// Hold a voice for `(combo, key)` until [`VoicePool::release`]: a held
    /// voice is never stolen (a looping chop keeps its strip).
    pub fn hold(
        &self,
        combo: u64,
        key: &str,
        rendered: u64,
        activity: impl Fn(usize) -> VoiceActivity,
    ) -> Result<VoiceClaim, ClaimError> {
        self.claim_as(combo, key, rendered, None, rendered, true, activity)
    }

    #[allow(clippy::too_many_arguments)]
    fn claim_as(
        &self,
        combo: u64,
        key: &str,
        at: u64,
        end: Option<u64>,
        rendered: u64,
        hold: bool,
        activity: impl Fn(usize) -> VoiceActivity,
    ) -> Result<VoiceClaim, ClaimError> {
        let mut state = self.state.lock().unwrap();
        if state.voices.is_empty() {
            return Err(ClaimError::NoPool);
        }
        if !state.combos.iter().any(|existing| existing.config.id == combo) {
            return Err(ClaimError::UnknownCombo(combo));
        }
        let busy: Vec<bool> =
            state.voices.iter().map(|voice| voice.busy(at, rendered, activity(voice.config.track))).collect();
        // The chop already has a voice: more of it plays there.
        if let Some(index) = (0..state.voices.len()).find(|&index| busy[index] && state.voices[index].owned_by(combo, key))
        {
            let voice = &mut state.voices[index];
            voice.held |= hold;
            if !hold {
                voice.start_sample = voice.start_sample.max(at);
                voice.end_sample = match (voice.end_sample, end) {
                    (Some(old), Some(new)) => Some(old.max(new)),
                    _ => None,
                };
            }
            let cut = !hold && std::mem::take(&mut voice.cut_pending);
            return Ok(VoiceClaim { voice: index, track: voice.config.track, cut });
        }
        // A free voice: the chop's last one (its strip is already there),
        // then one never used, so each chop of a combo gets a strip of its
        // own while the pool lasts, then one of the combo's (it already
        // feeds the bus), then the one idle longest, so tails ring out.
        let free = (0..state.voices.len()).filter(|&index| !busy[index]).min_by_key(|&index| {
            let voice = &state.voices[index];
            let rank = match &voice.owner {
                Some((owner, owner_key)) if *owner == combo && owner_key == key => 0,
                None => 1,
                Some((owner, _)) if *owner == combo => 2,
                Some(_) => 3,
            };
            (rank, voice.serial)
        });
        let (index, stolen) = match free {
            Some(index) => (index, false),
            None => {
                let policy = state.steal;
                let candidate = (0..state.voices.len()).filter(|&index| !state.voices[index].held).min_by(|&a, &b| {
                    let (va, vb) = (&state.voices[a], &state.voices[b]);
                    let by_age = va.serial.cmp(&vb.serial);
                    match policy {
                        StealPolicy::Oldest => by_age,
                        StealPolicy::Quietest => activity(va.config.track)
                            .level
                            .partial_cmp(&activity(vb.config.track).level)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then(by_age),
                    }
                });
                match candidate {
                    Some(index) => (index, true),
                    None => {
                        state.refused += 1;
                        return Err(ClaimError::Exhausted);
                    }
                }
            }
        };
        state.next_serial += 1;
        let serial = state.next_serial;
        if stolen {
            state.stolen += 1;
        }
        let voice = &mut state.voices[index];
        if !voice.owned_by(combo, key) {
            // The former chop's strip stays until its sound is over, or
            // until this slice starts when it is cut.
            let until = voice.end_sample.filter(|end| *end <= at).unwrap_or(at);
            voice.handover = voice.owner.take().filter(|_| rendered < until).map(|previous| (previous, until));
        }
        voice.owner = Some((combo, key.to_string()));
        voice.held = hold;
        voice.start_sample = at;
        voice.end_sample = if hold { None } else { end };
        voice.serial = serial;
        voice.cut_pending |= stolen;
        let cut = !hold && std::mem::take(&mut voice.cut_pending);
        Ok(VoiceClaim { voice: index, track: voice.config.track, cut })
    }

    /// Let go of the held voice of `(combo, key)`, or of every held voice
    /// of `combo` for no key. What sounds rings out; the voice is free once
    /// it is silent. Returns how many were released.
    pub fn release(&self, combo: u64, key: Option<&str>) -> usize {
        let mut state = self.state.lock().unwrap();
        let mut released = 0;
        for voice in &mut state.voices {
            let matches = voice
                .owner
                .as_ref()
                .is_some_and(|(owner, owner_key)| *owner == combo && key.is_none_or(|key| key == owner_key));
            if matches && voice.held {
                voice.held = false;
                // Free as soon as its track is silent.
                voice.end_sample = None;
                released += 1;
            }
        }
        released
    }

    /// Set the strip of `(combo, key)`: `None` keeps a value. `fade_ms` is
    /// how long a level change takes (ignored when `level` is `None`, so
    /// muting does not cancel an active fade).
    pub fn set_strip(
        &self,
        combo: u64,
        key: &str,
        mute: Option<bool>,
        level: Option<f32>,
        fade_ms: f32,
    ) -> Result<VoiceStrip, ClaimError> {
        let mut state = self.state.lock().unwrap();
        let next_revision = state.strip_revision + 1;
        let combo = state
            .combos
            .iter_mut()
            .find(|existing| existing.config.id == combo)
            .ok_or(ClaimError::UnknownCombo(combo))?;
        let index = match combo.strips.iter().position(|strip| strip.key == key) {
            Some(index) => index,
            None => {
                combo.strips.push(VoiceStrip::new(key));
                combo.strips.len() - 1
            }
        };
        let strip = &mut combo.strips[index];
        if let Some(mute) = mute {
            strip.mute = mute;
        }
        let mut level_changed = false;
        if let Some(level) = level.filter(|level| level.is_finite()) {
            strip.level = level.clamp(0.0, 1.0);
            strip.fade_ms = if fade_ms.is_finite() { fade_ms.max(0.0) } else { 0.0 };
            strip.level_revision = next_revision;
            level_changed = true;
        }
        let out = strip.clone();
        if level_changed {
            state.strip_revision = next_revision;
        }
        Ok(out)
    }

    /// The project's saved strips of `combo` changed (an undo, a recall, a
    /// load): `set` take their saved mute and level at once, `cleared` go
    /// back to the default strip. Strips the project says nothing new
    /// about keep what a `:tick` gave them.
    pub fn publish_strips(&self, combo: u64, set: &[(String, bool, f32)], cleared: &[String]) {
        let mut state = self.state.lock().unwrap();
        let mut revision = state.strip_revision;
        let Some(combo) = state.combos.iter_mut().find(|existing| existing.config.id == combo) else {
            return;
        };
        let default = crate::mixer_volume::default_fader();
        let targets = set
            .iter()
            .map(|(key, mute, level)| (key.as_str(), *mute, level.clamp(0.0, 1.0)))
            .chain(cleared.iter().map(|key| (key.as_str(), false, default)));
        for (key, mute, level) in targets {
            let index = match combo.strips.iter().position(|strip| strip.key == key) {
                Some(index) => index,
                None => {
                    combo.strips.push(VoiceStrip::new(key));
                    combo.strips.len() - 1
                }
            };
            let strip = &mut combo.strips[index];
            strip.mute = mute;
            if (strip.level - level).abs() > 1e-6 {
                revision += 1;
                strip.level = level;
                strip.fade_ms = 0.0;
                strip.level_revision = revision;
            }
        }
        state.strip_revision = revision;
    }

    /// The value combo `combo` refers to while a recall recorded in the
    /// arrangement is in force (`None`: the project's own reference again).
    pub fn set_lane_value(&self, combo: u64, value: Option<String>) {
        let mut state = self.state.lock().unwrap();
        if let Some(combo) = state.combos.iter_mut().find(|existing| existing.config.id == combo) {
            combo.lane_value = value;
        }
    }

    /// Queue a strip change for the App to save with the project.
    pub fn queue_strip_edit(&self, edit: StripEdit) {
        let mut state = self.state.lock().unwrap();
        if state.strip_edits.len() < MAX_PENDING_STRIP_EDITS {
            state.strip_edits.push(edit);
        }
    }

    /// The strip changes queued since the last call, oldest first.
    pub fn take_strip_edits(&self) -> Vec<StripEdit> {
        std::mem::take(&mut self.state.lock().unwrap().strip_edits)
    }

    /// The scheduler scheduled a slice of `(combo, key)` to start on
    /// `sample`, with `rendered` samples played so far.
    pub fn note_played(&self, combo: u64, key: &str, sample: u64, rendered: u64, chop: PlayedChop) {
        let mut state = self.state.lock().unwrap();
        let Some(combo) = state.combos.iter_mut().find(|existing| existing.config.id == combo) else {
            return;
        };
        match combo.played.iter_mut().find(|played| played.key == key) {
            Some(played) => {
                // The slice it replaces has started: that is what sounds
                // until this one does.
                if played.next.0 <= rendered || played.current.is_none() {
                    played.current = Some(played.next.clone());
                }
                played.next = (sample, chop);
            }
            None => combo.played.push(Played { key: key.to_string(), current: None, next: (sample, chop) }),
        }
    }

    /// What each chop of `combo` last played as of `rendered`, in the
    /// order the chops first played.
    pub fn played(&self, combo: u64, rendered: u64) -> Vec<(String, PlayedChop)> {
        let state = self.state.lock().unwrap();
        state
            .combos
            .iter()
            .find(|existing| existing.config.id == combo)
            .map(|combo| combo.played.iter().map(|played| (played.key.clone(), played.at(rendered).clone())).collect())
            .unwrap_or_default()
    }

    /// Publish the project's saved chops and combos for the Lisp natives.
    pub fn set_library(&self, library: Arc<ComboLibrary>) {
        self.state.lock().unwrap().library = library;
    }

    /// The project's saved chops and combos.
    pub fn library(&self) -> Arc<ComboLibrary> {
        Arc::clone(&self.state.lock().unwrap().library)
    }

    /// The strip of `(combo, key)`: its default when never set.
    pub fn strip(&self, combo: u64, key: &str) -> VoiceStrip {
        let state = self.state.lock().unwrap();
        state
            .combos
            .iter()
            .find(|existing| existing.config.id == combo)
            .and_then(|combo| combo.strips.iter().find(|strip| strip.key == key))
            .cloned()
            .unwrap_or_else(|| VoiceStrip::new(key))
    }

    /// Whether the project has pool tracks.
    pub fn is_empty(&self) -> bool {
        self.state.lock().unwrap().voices.is_empty()
    }

    /// Neither tracks nor combos: nothing was ever published.
    pub fn is_unconfigured(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.voices.is_empty() && state.combos.is_empty()
    }

    /// Whether `track` is one of the pool's hidden voice tracks.
    pub fn is_voice_track(&self, track: usize) -> bool {
        self.state.lock().unwrap().voices.iter().any(|voice| voice.config.track == track)
    }

    /// The combo named `name`.
    pub fn combo_named(&self, name: &str) -> Option<u64> {
        let state = self.state.lock().unwrap();
        state.combos.iter().find(|combo| combo.config.name == name).map(|combo| combo.config.id)
    }

    /// Whether combo `id` exists.
    pub fn has_combo(&self, id: u64) -> bool {
        self.state.lock().unwrap().combos.iter().any(|combo| combo.config.id == id)
    }

    pub fn snapshot(&self, rendered: u64, activity: impl Fn(usize) -> VoiceActivity) -> PoolSnapshot {
        let state = self.state.lock().unwrap();
        PoolSnapshot {
            voices: state
                .voices
                .iter()
                .map(|voice| VoiceStatus {
                    track: voice.config.track,
                    track_id: voice.config.track_id,
                    owner: voice.owner_at(rendered).cloned(),
                    held: voice.held,
                    busy: voice.busy(rendered, rendered, activity(voice.config.track)),
                })
                .collect(),
            combos: state
                .combos
                .iter()
                .map(|combo| ComboStatus {
                    id: combo.config.id,
                    name: combo.config.name.clone(),
                    bus: combo.config.bus,
                    strips: combo.strips.clone(),
                    value: combo.lane_value.clone().or_else(|| combo.config.value.clone()),
                })
                .collect(),
            steal: state.steal,
            stolen: state.stolen,
            refused: state.refused,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;

    /// A pool of `voices` tracks (10, 11, …) and combos 1 ("a", bus 5) and
    /// 2 ("b", bus 6), with the tracks' reported activity.
    struct Rig {
        pool: VoicePool,
        activity: RefCell<HashMap<usize, VoiceActivity>>,
    }

    impl Rig {
        fn new(voices: usize, steal: StealPolicy) -> Self {
            let pool = VoicePool::default();
            let tracks: Vec<PoolVoiceConfig> =
                (0..voices).map(|index| PoolVoiceConfig { track: 10 + index, track_id: 100 + index as u64 }).collect();
            pool.configure(&tracks, &combos(), steal);
            Self { pool, activity: RefCell::new(HashMap::new()) }
        }

        fn sound(&self, track: usize, sounding: u32, level: f32) {
            self.activity.borrow_mut().insert(track, VoiceActivity { sounding, level });
        }

        fn activity(&self) -> impl Fn(usize) -> VoiceActivity + '_ {
            |track| self.activity.borrow().get(&track).copied().unwrap_or_default()
        }

        fn claim(&self, combo: u64, key: &str, at: u64, end: Option<u64>, rendered: u64) -> Result<VoiceClaim, ClaimError> {
            self.pool.claim(combo, key, at, end, rendered, self.activity())
        }
    }

    fn combos() -> Vec<ComboConfig> {
        vec![
            ComboConfig { id: 1, name: "a".to_string(), bus: 5, value: None },
            ComboConfig { id: 2, name: "b".to_string(), bus: 6, value: None },
        ]
    }

    #[test]
    fn each_chop_of_a_combo_gets_its_own_voice_and_keeps_it_while_it_sounds() {
        let rig = Rig::new(4, StealPolicy::Oldest);
        let drums = rig.claim(1, "drums", 1000, None, 0).unwrap();
        let vocals = rig.claim(1, "vocals", 1000, None, 0).unwrap();
        let other = rig.claim(2, "drums", 1000, None, 0).unwrap();
        assert_eq!((drums.track, vocals.track, other.track), (10, 11, 12));
        assert!(!drums.cut && !vocals.cut && !other.cut);
        // More of a chop plays on the voice it already has.
        assert_eq!(rig.claim(1, "drums", 2000, None, 0).unwrap().track, 10);
        let snapshot = rig.pool.snapshot(0, rig.activity());
        assert_eq!(snapshot.voice_of(1, "vocals").map(|voice| voice.track), Some(11));
        assert_eq!(snapshot.voice_of(2, "drums").map(|voice| voice.track), Some(12));
        assert_eq!(snapshot.voices.iter().filter(|voice| voice.busy).count(), 3);
    }

    #[test]
    fn a_one_shot_returns_its_voice_when_it_ends() {
        let rig = Rig::new(1, StealPolicy::Oldest);
        // Unknown length: busy until the audio thread reports it silent
        // after its sample.
        assert_eq!(rig.claim(1, "hit", 1000, None, 0).unwrap().track, 10);
        rig.sound(10, 1, 0.5);
        assert!(rig.pool.snapshot(1500, rig.activity()).voices[0].busy);
        rig.sound(10, 0, 0.0);
        assert!(!rig.pool.snapshot(1500, rig.activity()).voices[0].busy);
        // Not yet handed over: silence before its sample is not its end.
        assert_eq!(rig.claim(1, "hit", 5000, None, 1500).unwrap().track, 10);
        assert!(rig.pool.snapshot(4000, rig.activity()).voices[0].busy);
        let other = rig.claim(2, "x", 4500, None, 4000).unwrap();
        assert!(other.cut, "the only voice was still waiting for its slice: stolen");

        // A known end frees the voice for anything starting after it, even
        // when it was scheduled before the first slice sounded.
        let rig = Rig::new(1, StealPolicy::Oldest);
        rig.claim(1, "hit", 1000, Some(3000), 0).unwrap();
        let next = rig.claim(2, "hit", 3000, Some(4000), 0).unwrap();
        assert!(!next.cut, "the first one-shot is over by then");
        assert_eq!(rig.pool.snapshot(0, rig.activity()).stolen, 0);
        let overlapping = rig.claim(1, "hit", 3500, Some(5000), 0).unwrap();
        assert!(overlapping.cut);
    }

    #[test]
    fn a_free_voice_goes_back_to_its_chop_then_its_combo_before_any_other() {
        let rig = Rig::new(3, StealPolicy::Oldest);
        rig.claim(1, "drums", 0, Some(100), 0).unwrap(); // track 10
        rig.claim(2, "bass", 0, Some(100), 0).unwrap(); // track 11
        // All over by sample 200. Combo 2 takes its own voice back; a new
        // chop of combo 1 takes the unused voice, so drums find theirs.
        assert_eq!(rig.claim(2, "bass", 200, Some(300), 200).unwrap().track, 11);
        assert_eq!(rig.claim(1, "vocals", 200, Some(300), 200).unwrap().track, 12);
        assert_eq!(rig.claim(1, "drums", 200, Some(300), 200).unwrap().track, 10);
        // With none unused, a third chop of combo 1 takes one of combo 1's
        // (the one idle longest), not combo 2's.
        assert_eq!(rig.claim(1, "keys", 400, Some(500), 400).unwrap().track, 12);
    }

    #[test]
    fn a_voice_handed_to_another_chop_keeps_its_strip_until_the_new_slice() {
        // Claims run ahead of the audio: the drums' one-shot is over at
        // 3000, the vocals take the only voice for a slice at 5000.
        let rig = Rig::new(1, StealPolicy::Oldest);
        rig.claim(1, "drums", 1000, Some(3000), 0).unwrap();
        assert!(!rig.claim(1, "vocals", 5000, Some(6000), 0).unwrap().cut);
        let owner = |rendered| rig.pool.snapshot(rendered, rig.activity()).voices[0].owner.clone().unwrap().1;
        assert_eq!(owner(0), "drums");
        assert_eq!(owner(2999), "drums");
        assert_eq!(owner(3000), "vocals", "the drums are over: the vocals' strip is in place before their slice");
        // A stolen voice changes hands as the cutting slice starts.
        let rig = Rig::new(1, StealPolicy::Oldest);
        rig.claim(1, "drums", 1000, None, 0).unwrap();
        assert!(rig.claim(1, "vocals", 5000, None, 0).unwrap().cut);
        let owner = |rendered| rig.pool.snapshot(rendered, rig.activity()).voices[0].owner.clone().unwrap().1;
        assert_eq!((owner(4999).as_str(), owner(5000).as_str()), ("drums", "vocals"));
    }

    #[test]
    fn with_every_voice_busy_the_oldest_one_shot_is_stolen_and_cut() {
        let rig = Rig::new(2, StealPolicy::Oldest);
        rig.claim(1, "a", 0, None, 0).unwrap();
        rig.claim(1, "b", 10, None, 0).unwrap();
        rig.sound(10, 1, 0.1);
        rig.sound(11, 1, 0.9);
        let stolen = rig.claim(2, "c", 500, None, 400).unwrap();
        assert_eq!((stolen.track, stolen.cut), (10, true));
        // The cut is carried once: the next slice of the chop adds to it.
        assert!(!rig.claim(2, "c", 600, None, 400).unwrap().cut);
        // The chop that lost its voice takes the next oldest.
        assert_eq!(rig.claim(1, "a", 700, None, 400).unwrap().track, 11);
        assert_eq!(rig.pool.snapshot(400, rig.activity()).stolen, 2);
    }

    #[test]
    fn the_quietest_policy_steals_the_quietest_track() {
        let rig = Rig::new(3, StealPolicy::Quietest);
        for (index, key) in ["a", "b", "c"].iter().enumerate() {
            rig.claim(1, key, index as u64, None, 0).unwrap();
        }
        rig.sound(10, 1, 0.8);
        rig.sound(11, 2, 0.05);
        rig.sound(12, 1, 0.4);
        assert_eq!(rig.claim(2, "d", 500, None, 400).unwrap().track, 11);
    }

    #[test]
    fn a_held_voice_is_never_stolen_and_frees_after_its_release() {
        let rig = Rig::new(2, StealPolicy::Oldest);
        let held = rig.pool.hold(1, "loop", 0, rig.activity()).unwrap();
        assert_eq!(held.track, 10);
        rig.claim(1, "hit", 0, None, 0).unwrap();
        rig.sound(11, 1, 0.5);
        // Only the one-shot can give way, however old the held voice is.
        assert_eq!(rig.claim(2, "x", 100, None, 50).unwrap().track, 11);
        // Slices of the held chop play on its voice without ending the hold.
        assert_eq!(rig.claim(1, "loop", 100, Some(200), 50).unwrap().track, 10);
        assert!(rig.pool.snapshot(10_000, rig.activity()).voices[0].held);

        // Both held: a third chop is refused, not stolen for.
        rig.pool.hold(2, "x", 50, rig.activity()).unwrap();
        assert_eq!(rig.claim(2, "y", 100, None, 50), Err(ClaimError::Exhausted));
        assert_eq!(rig.pool.snapshot(50, rig.activity()).refused, 1);

        assert_eq!(rig.pool.release(1, None), 1);
        rig.sound(10, 0, 0.0);
        assert_eq!(rig.claim(2, "y", 300, None, 250).unwrap().track, 10);
    }

    #[test]
    fn claims_need_a_pool_and_a_known_combo() {
        let empty = VoicePool::default();
        assert_eq!(empty.claim(1, "a", 0, None, 0, |_| VoiceActivity::default()), Err(ClaimError::NoPool));
        let rig = Rig::new(1, StealPolicy::Oldest);
        assert_eq!(rig.claim(9, "a", 0, None, 0), Err(ClaimError::UnknownCombo(9)));
    }

    #[test]
    fn strips_belong_to_the_chop_and_survive_a_republish() {
        let rig = Rig::new(2, StealPolicy::Oldest);
        let default = rig.pool.strip(1, "vocals");
        assert!(!default.mute);
        assert_eq!(default.level, crate::mixer_volume::default_fader());
        let muted = rig.pool.set_strip(1, "vocals", Some(true), None, 0.0).unwrap();
        assert!(muted.mute);
        assert_eq!(muted.level_revision, 0, "muting alone does not bump the level revision");
        let faded = rig.pool.set_strip(1, "vocals", None, Some(0.25), 400.0).unwrap();
        assert!(faded.mute && faded.level == 0.25 && faded.fade_ms == 400.0);
        assert!(faded.level_revision > muted.level_revision);
        let unmuted = rig.pool.set_strip(1, "vocals", Some(false), None, 0.0).unwrap();
        assert!(!unmuted.mute && unmuted.fade_ms == 400.0 && unmuted.level_revision == faded.level_revision);
        rig.pool.set_strip(1, "vocals", Some(true), None, 0.0).unwrap();
        assert!(rig.pool.set_strip(7, "vocals", Some(true), None, 0.0).is_err());

        // Tracks moved (a track was inserted above the pool): assignments
        // and strips follow the stable ids.
        rig.claim(1, "vocals", 0, None, 0).unwrap();
        let moved = [PoolVoiceConfig { track: 20, track_id: 100 }, PoolVoiceConfig { track: 21, track_id: 101 }];
        assert!(rig.pool.configure(&moved, &combos(), StealPolicy::Oldest));
        assert!(!rig.pool.configure(&moved, &combos(), StealPolicy::Oldest), "unchanged");
        let snapshot = rig.pool.snapshot(0, rig.activity());
        assert_eq!(snapshot.voice_of(1, "vocals").map(|voice| voice.track), Some(20));
        assert!(snapshot.combo(1).unwrap().strips[0].mute);

        // A combo that is gone frees its voices and drops its strips.
        rig.pool.configure(&moved, &combos()[1..], StealPolicy::Oldest);
        let snapshot = rig.pool.snapshot(0, rig.activity());
        assert!(snapshot.voices.iter().all(|voice| voice.owner.is_none()));
        assert!(snapshot.combo(1).is_none());
    }

    #[test]
    fn removing_a_combo_clears_pending_handover_and_cut_state() {
        let rig = Rig::new(1, StealPolicy::Oldest);
        let tracks = [PoolVoiceConfig { track: 10, track_id: 100 }];
        // Combo 1 plays, then combo 2 claims the voice for a future sample,
        // leaving a handover pointing at combo 1. Removing combo 1 must clear
        // that handover immediately so combo 2 takes ownership at once.
        rig.claim(1, "drums", 1000, Some(3000), 0).unwrap();
        rig.claim(2, "vocals", 5000, Some(6000), 0).unwrap();
        assert_eq!(rig.pool.snapshot(0, rig.activity()).voices[0].owner, Some((1, "drums".to_string())));
        rig.pool.configure(&tracks, &combos()[1..], StealPolicy::Oldest);
        assert_eq!(rig.pool.snapshot(0, rig.activity()).voices[0].owner, Some((2, "vocals".to_string())));

        // Combo 1 steals and holds a voice (leaving cut_pending = true) and is
        // then removed before emitting a slice: combo 2's next claim must not
        // inherit a spurious cut.
        let rig = Rig::new(1, StealPolicy::Oldest);
        rig.claim(2, "bass", 0, None, 0).unwrap();
        rig.pool.hold(1, "pad", 100, rig.activity()).unwrap();
        rig.pool.configure(&tracks, &combos()[1..], StealPolicy::Oldest);
        let next = rig.claim(2, "lead", 200, Some(400), 200).unwrap();
        assert!(!next.cut, "removed combo's pending cut must not carry over");
    }

    fn played_chop(start_frame: f64) -> PlayedChop {
        PlayedChop { track: 1, clip: 5, source: "samples/stem.wav".to_string(), start_frame, frames: 4800.0, rate: 1.0, gain: 1.0 }
    }

    /// docs/combo-values-spec.md §4: the scheduler notes slices ahead of
    /// the audio, so what a chop plays "now" is the last slice that has
    /// started, not the last one scheduled.
    #[test]
    fn what_a_chop_plays_is_its_last_slice_that_has_started() {
        let rig = Rig::new(2, StealPolicy::Oldest);
        assert!(rig.pool.played(1, 0).is_empty());
        rig.pool.note_played(1, "drums", 0, 0, played_chop(0.0));
        rig.pool.note_played(1, "vocals", 0, 0, played_chop(100.0));
        // Scheduled for sample 24 000 while sample 0 plays.
        rig.pool.note_played(1, "drums", 24_000, 0, played_chop(4800.0));
        let at = |rendered: u64| -> Vec<(String, f64)> {
            rig.pool.played(1, rendered).into_iter().map(|(key, chop)| (key, chop.start_frame)).collect()
        };
        assert_eq!(at(1000), vec![("drums".to_string(), 0.0), ("vocals".to_string(), 100.0)]);
        assert_eq!(at(24_000)[0], ("drums".to_string(), 4800.0));
        // The next one replaces a slice that has started: that one is
        // what sounds until the new one does.
        rig.pool.note_played(1, "drums", 48_000, 30_000, played_chop(9600.0));
        assert_eq!(at(30_000)[0].1, 4800.0);
        assert_eq!(at(48_000)[0].1, 9600.0);
        // Another combo's chops are its own; a combo that goes takes its.
        assert!(rig.pool.played(2, 0).is_empty());
        let tracks = [PoolVoiceConfig { track: 10, track_id: 100 }, PoolVoiceConfig { track: 11, track_id: 101 }];
        rig.pool.configure(&tracks, &combos()[1..], StealPolicy::Oldest);
        assert!(rig.pool.played(1, 48_000).is_empty());
    }

    /// The project's saved strips reach the table as a difference: what it
    /// set, and what it no longer says anything about. A strip only a
    /// `:tick` set is left alone, and a level that did not change keeps
    /// its fade.
    #[test]
    fn published_strips_set_and_clear_only_what_the_project_changed() {
        let rig = Rig::new(2, StealPolicy::Oldest);
        let unity = crate::mixer_volume::default_fader();
        rig.pool.set_strip(1, "bass", Some(true), None, 0.0).unwrap();
        let faded = rig.pool.set_strip(1, "drums", None, Some(0.25), 2000.0).unwrap();
        rig.pool.publish_strips(1, &[("drums".to_string(), false, 0.25), ("vocals".to_string(), true, 0.5)], &[]);
        let drums = rig.pool.strip(1, "drums");
        assert_eq!((drums.fade_ms, drums.level_revision), (2000.0, faded.level_revision), "the same level: its fade goes on");
        let vocals = rig.pool.strip(1, "vocals");
        assert_eq!((vocals.mute, vocals.level, vocals.fade_ms), (true, 0.5, 0.0));
        assert!(vocals.level_revision > faded.level_revision);
        // An undo: the vocals' strip is gone from the project.
        rig.pool.publish_strips(1, &[], &["vocals".to_string()]);
        let vocals = rig.pool.strip(1, "vocals");
        assert_eq!((vocals.mute, vocals.level), (false, unity));
        assert!(rig.pool.strip(1, "bass").mute, "a tick's strip is not the project's to clear");

        // Strip edits made by hand queue for the App, once.
        rig.pool.queue_strip_edit(StripEdit { combo: 1, key: "drums".to_string(), mute: Some(true), level: None });
        assert_eq!(rig.pool.take_strip_edits().len(), 1);
        assert!(rig.pool.take_strip_edits().is_empty());
    }
}
