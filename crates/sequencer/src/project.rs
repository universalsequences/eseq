use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::effects::{EffectDescriptor, EffectSlotSnapshot, StepLockRows, TensorParamSnapshot};
use crate::graph::ProjectGraphOverrides;
use crate::macro_engine::{
    normalize_macro_key, Macro, MacroCurve, MacroEngineError, MacroKind, MacroMapping,
    SceneMacroConfig, StealQuantize,
};
use crate::neural::{ParamNodeId, ProjectNeuralNetwork};
use crate::plock_variants::PlockVariantRegistry;
use crate::sequencer::{
    BusId, ChordSnapshot, CustomInstrumentRunMode, InstrumentType, MidiFxPosition, ModConnection,
    ModDestination, PatternSnapshot, ProjectArrangement, RackSlotParamPlocks,
    RackSlotSnapshot, RackTrackSnapshot, SerializedSongContext, SwingResolution, Timebase,
    TrackId, TrackOutput, TrackParamsSnapshot,
    TrackRegistry, TrackSendSnapshot, TrackSoundState, DRUM_RACK_FIRST_PAD_NOTE,
    DRUM_RACK_LAST_PAD_NOTE, MAX_STEPS, NUM_PARAMS, TRACK_PATTERN_WORDS,
};
use crate::track_color::TrackColor;

// Grooves are project data (docs/rack-groove-spec.md): the project groove
// pool plus each rack's selection. They live in `crate::groove` beside their
// extraction and are re-exported with the rest of the project wire types.
pub use crate::pad_role::PadRole;
pub use crate::groove::{
    GrooveId, GroovePadRow, GrooveRow, GrooveSlot, GrooveSlotSource, KitGroove, KitGrooveField,
    ProjectGroove, RackGrooveSettings,
};

// Version history:
//   1 — original format; dgenlisp node-state header was 6 slots, so saved
//       `param_node_indices` for dgen slots are `6 + cell_id`.
//   2 — dgenlisp header grew to 10 slots (node-owned process identity);
//       dgen `param_node_indices` are `10 + cell_id`. Version-1 files are
//       migrated on load (see `migrate_legacy_dgen_param_node_indices`).
//   3 — tracks gained stable ids and shared metadata around a kind enum.
//   4 — effect, MIDI-FX, bus-FX, and rack-slot-FX chains gained authoritative
//       stable instance records; dense pattern slots remain value snapshots.
//   5 — arrangements are stored as lanes (`arrangement`, docs/arrangement-
//       lane-model-spec.md 10). The row-model `song` field is gone: files
//       carrying one still parse, but its content is discarded, so projects
//       saved before this version open with no arrangement.
//   6 — the scene "backdrop" is gone (lane spec 6.2): a lane gap is silence,
//       not the governing scene's cell. Version-5 arrangements are migrated
//       on load (`migrate_legacy_backdrops`, applied in `finish_project_load`
//       against the live scenes) so a v5 project keeps sounding exactly as it
//       did, and are then saved as version 6.
//   7 — the Sounds model (takes spec 17/18.1): device state is pooled as
//       per-track Patch/Mix entities referenced by pool patterns, scene
//       cells, and takes. The dense pattern bank still carries the composed
//       content; `track_sounds` additionally serializes the REF STRUCTURE
//       (which referents share which entity), so post-S1 sharing survives a
//       round trip. Entities referenced only by bare cells (no pattern to
//       carry their content) ride along as `orphan_sounds` carriers — an
//       empty-sequence pattern per entity pair, reusing the take-chunk wire
//       format. Version-<=6 files load through the §17.7 migration: a
//       private Patch+Mix per pattern, take-chunk duplicates collapsed onto
//       one entity pair, cells adopting their pattern's refs. `solo` left
//       the persisted model (live-only); the field is still written (false)
//       for wire-shape stability and ignored on load.
//   8 — empty arrangements by default (docs/empty-arrangement-spec.md): the
//       arrangement always exists and is always written; the scene lane may
//       be empty and its first event may start off beat 0 (the prefix is
//       unscened). Files of any version with no `arrangement` load the empty
//       one. Older builds reject v8 files (they demand a scene event at 0).
//   9 — pattern-scoped `defscene` slot overrides. Older files load with an
//       empty store, so every declaration resolves to its authored default.
//  10 — per-step `Retrig` / `RetrigRate` params appended to every step row.
//       Narrower rows load with those two at their defaults (see
//       `step_values_from_vec`), so v9 files are read unchanged.
//  11 — per-track process lane rosters (eseq-53y7): the scene-independent
//       list of user-added process slots on each track. Older files have no
//       roster, load with an empty one, and behave exactly as before — every
//       track slot they carry stays the per-pattern slot it already was.
//  12 — per-bar transpose (Cirklon P3 bar XPOSE, eseq-m14x): one semitone
//       value per 16-step page, per track, per pattern. Older files have no
//       bar transposes and load with every bar at 0, which plays exactly as
//       they did.
//  13 - rack clips (docs/rack-clips-and-break-kits-spec.md 2-4): per-rack clip
//       banks (`ProjectRackConfig::clips`) and the per-scene pointers into
//       them (`ProjectFile::scene_rack_clips`). Older files have neither, so
//       every rack loads as a LEGACY rack (empty bank) whose members resolve
//       through the project scenes exactly as before.
//  14 - instances of package kinds (docs/instance-kinds-spec.md 5, 10):
//       `ProjectFile::instances`. Older files load with none; on open, a
//       rack's recorded `(import m)` of a kind module and (below 14 only) a
//       project scratch `(import m)` of one migrate to instances that keep
//       the legacy sequencer id (`app::migrate_legacy_kind_sources`).
//  15 - grooves (docs/rack-groove-spec.md, rev 2 / eseq-groove.9): the
//       project groove pool (`ProjectFile::grooves`) and each rack's groove
//       selection/amounts (`ProjectRackConfig::groove`, `active` = a pool
//       id). Both default, so older files load with an empty pool and every
//       rack ungrooved, which plays exactly as before. (Rev-1 rack-owned
//       groove lists never shipped and are not read.)
//  16 - arrangement rack lanes (docs/arrangement-rack-lanes-spec.md):
//       `ProjectArrangement::rack_lanes`, one lane of rack-clip spans per
//       clip-bearing rack. Older files have none and play exactly as before.
//  17 - compact files (eseq-a9rf): rack clips, orphan sounds and take chunks
//       carry only their own tracks' lanes (`ProjectPattern::lane_tracks`),
//       and large per-track lane values are stored once in a top-level
//       `lane_table` that pattern columns index (`project::lane_table`).
//       Both expand on load; older files carry neither and load unchanged.
//       Older builds must refuse these files: they would read the indexed
//       columns as missing.
//  18 - scene-owned swap state (docs/rig-spec.md 3, eseq-ka5t.12): every rack
//       slot carries a stable id (`ProjectRackSlotPattern::id`, shared by
//       the slot in every pattern of its track), and each scene records the
//       slot ids it plays per track (`ProjectFile::scene_slot_enable`).
//       Older files have neither: the loader assigns ids by position (one
//       row is one slot; a sampler's per-pattern sample is pattern content),
//       fills shorter racks with disabled copies, and writes every scene's
//       enabled set from the flags its pattern stored, so every scene plays
//       what it played (`migrate_legacy_rack_slot_scene_state`).
//  19 - kits on/off per bank (docs/rig-spec.md 6, eseq-ka5t.13): each scene
//       records the kits (drum rack group ids) it switches off
//       (`ProjectFile::scene_parked_kits`). Older files have none and load
//       with every kit on, which is what they played. Older builds would
//       drop the field and play parked kits, so they must refuse the file.
//  20 - project-owned sequencers on/off per bank (docs/rig-spec.md 10,
//       eseq-ka5t.1): each scene records the project-owned kind instances it
//       switches off (`ProjectFile::scene_parked_instances`), and process
//       slots may name the instance that owns them
//       (`TrackProcessSlot::owner_instance`). Older files have neither and
//       load with every instance on everywhere, which is what they played.
//       Older builds would drop both and run parked conductors, so they must
//       refuse the file.
//  21 - audio tracks (docs/audio-tracks-spec.md): tracks of kind `audio`,
//       and the arrangement's `audio_lanes`/`audio_sources` naming files in
//       the user-data audio store. Older files have neither. Older builds
//       cannot parse the track kind, so they refuse the file.
//  22 - view-independent active sound (docs/track-sound-binding-spec.md
//       §2.10): `track_sounds` is the sound every lane's mirror loads with,
//       in either view. Older files kept it dormant outside the arrangement
//       view, usually as a stock fork made when the track was added, while
//       Session edits went to the scene cells. The loader points each
//       track's sound at its current scene's resolving pattern
//       (`ProjectScenes::adopt_effective_pattern_sounds`) so those projects
//       open sounding as they did; bare lanes keep their saved track sound.
//       Older builds would read the shared sound as dormant again, so they
//       refuse the file.
//  23 - session audio clips (docs/audio-session-clips-spec.md):
//       `audio_clips` holds each audio track's clips (by stable track id,
//       their scene row by index). Older files have none. Older builds would
//       parse the file and drop every clip on the next save, so they must
//       refuse it.
//  24 - audio clip waveform sculpting stack (docs/audio-clip-sculpting-spec.md):
//       `ProjectAudioClip::edits` holds ordered non-destructive clip edits
//       (Warp, Reverse, Silence, Gain, Fade, PasteMix, PasteOverwrite). Older
//       files default `edits` to empty; older builds would drop them on save.
//  25 - patterns no scene plays (`ProjectFile::loose_patterns`): a clip
//       duplicated or added in the mixer and never given to a scene, which
//       the arrangement may still play. Older files dropped them, or refused
//       to save when the arrangement used one. Older builds would drop them,
//       and cannot resolve the arrangement clips naming them, so they must
//       refuse the file.
//  26 - arrangement automation (docs/arrangement-automation-spec.md):
//       `ProjectArrangement::automation` holds the automated parameters.
//       Older files have none. Older builds would drop it on the next save,
//       so they must refuse the file.
//  27 - automation of a group's bus: a lane names its `track` or its `bus`.
//       Older files only have tracks. Older builds cannot read a bus lane.
const PROJECT_FILE_VERSION: u32 = 27;

/// The first file version whose `track_sounds` is the lane's loaded sound in
/// either view (version history entry 22).
pub const ACTIVE_TRACK_SOUND_VERSION: u32 = 22;

/// The first file version whose rack slots and scenes carry the scene-owned
/// swap state (version history entry 18).
pub const SCENE_SLOT_ENABLE_VERSION: u32 = 18;

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectSoundPreset {
    pub version: u32,
    pub metadata: ProjectSoundMetadata,
    pub track: ProjectTrack,
    pub rack: ProjectRackTrackPattern,
    /// The track's voice settings (gate, envelope, polyphony). Absent in
    /// Sounds saved before they travelled; loading one of those leaves the
    /// target track's settings alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<ProjectSoundVoice>,
    /// Pre-instrument sequencer devices attached to this Sound/Rack
    /// (`docs/sequencer-devices-spec.md`). Absent when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequencers: Vec<ProjectSequencerSlot>,
}

/// The device-shaped track params a Sound carries: how the track voices a
/// note, as opposed to its mix (volume, sends) or its sequence (steps,
/// swing), which stay with the project.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectSoundVoice {
    pub gate: bool,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub polyphonic: bool,
    pub max_polyphony: usize,
    #[serde(default)]
    pub mono_trigger: crate::sequencer::MonoTrigger,
    #[serde(default)]
    pub voice_priority: crate::sequencer::VoicePriority,
}

impl From<&ProjectTrackParams> for ProjectSoundVoice {
    fn from(params: &ProjectTrackParams) -> Self {
        Self {
            gate: params.gate,
            attack_ms: params.attack_ms,
            release_ms: params.release_ms,
            polyphonic: params.polyphonic,
            max_polyphony: params.max_polyphony,
            mono_trigger: params.mono_trigger,
            voice_priority: params.voice_priority,
        }
    }
}

/// A drum-rack **kit** (`docs/drum-rack-v2-spec.md`, "Polish"): the rack's own
/// identity plus one Sound per pad. A kit is deliberately *not* a project
/// fragment — it carries the kit config (name, color, pad notes, choke groups),
/// each pad's instrument + fx chain, and the rack bus's own insert chain, and
/// no patterns: the member tracks a kit rebuilds are born empty, so dropping a
/// kit into a session never overwrites what is already sequenced there.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectKitPreset {
    pub version: u32,
    pub metadata: ProjectSoundMetadata,
    /// The rack group's color, so a loaded kit looks like the saved one.
    #[serde(default)]
    pub color: [f32; 3],
    /// Ordered pads, in the rack's own pad order (the pad grid position).
    pub pads: Vec<ProjectKitPad>,
    /// The rack bus's insert chain (`docs/rack-clips-and-break-kits-spec.md`
    /// §7.1). Group processing is part of a kit, so this is captured
    /// unconditionally on save — `Some(empty)` means "the rack had no bus
    /// effects" and loading it onto an existing rack clears that rack's
    /// chain. `None` only appears in kits saved before the chain travelled
    /// and leaves the target bus alone.
    #[serde(default)]
    pub bus_chain: Option<ProjectKitBusChain>,
    /// Break-kit format generation (`docs/rack-clips-and-break-kits-spec.md`
    /// §7.1), deliberately separate from `version`: `version` stays the
    /// PROJECT file generation because a kit's clip patterns are
    /// `ProjectPattern`s and parse by that generation, while this counts the
    /// kit's own payload. 1 = pads + color + optional bus chain; 2 = also
    /// `sequencers` and `clips`; 3 = also modulator pads and `mod_connections`;
    /// 4 = also `instances`; 5 = also `grooves` and `groove` (rev-1 list +
    /// selection); 6 = `groove` is a copy of the active groove.
    /// Absent (pre-feature `.kit` files) reads as 1.
    #[serde(default = "default_kit_version")]
    pub kit_version: u32,
    /// The LEGACY graph sequencers the rack owned (plain scripts; kinds
    /// travel in `instances`), recorded exactly as
    /// `ProjectRackConfig::sequencers` records them: a `(load \"path\")` for a
    /// plain file, the script text itself otherwise (older kits may also hold
    /// an `(import module)`, migrated on load). The ids are the EXPORTING rack's namespaced ids; the
    /// importer re-derives them for the rack it builds (§7.3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sequencers: Vec<ProjectRackSequencer>,
    /// The instances of package kinds the rack owned, as data
    /// (instance-kinds spec §9): kind, label and overrides, never code. A
    /// loaded kit always gives each one a FRESH instance id and re-keys its
    /// overrides (and the clip overrides below) to it, so two kits, or one
    /// kit loaded twice, never share an instance. Kits written before
    /// instances recorded an `(import m)` in `sequencers` instead; loading
    /// migrates those whose module declares exactly one kind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<ProjectKitInstance>,
    /// The rack's internal modulation cables (§7.5): every current-scene
    /// route from a modulator pad to a member pad or to the rack bus, in pad
    /// space. Cables are scene state in a project; a kit carries ONE set, the
    /// patch, and import installs it into every scene.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mod_connections: Vec<ProjectKitModConnection>,
    /// The kit's clip bank, one clip per exported scene, named after it.
    ///
    /// A kit clip is a [`ProjectRackClip`] in **pad space**: `members` and the
    /// meaningful track lanes of `pattern` are indexed by position in `pads`,
    /// not by member position or track index, because a kit has no project to
    /// index into. Graph-override routes and seed tracks are in pad space too.
    /// The importer maps pad position -> the member track it just built.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<ProjectRackClip>,
    /// The rack's groove (docs/rack-groove-spec.md §Three tiers, "Kit
    /// presets"), so a saved kit brings its pocket. Kit version 6 writes a
    /// copy of the active groove plus the amounts; a version-5 kit holds its
    /// selection into `legacy_grooves` here. Read through
    /// [`ProjectKitPreset::carried_groove`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub groove: Option<KitGrooveField>,
    /// Kit version 5 only (read, never written): the rack's whole groove
    /// list, which the version-5 `groove` selection points into. Loading
    /// imports the selected groove only.
    #[serde(default, rename = "grooves", skip_serializing)]
    pub legacy_grooves: Vec<ProjectGroove>,
}

impl ProjectKitPreset {
    /// Whether this kit's groove field is authoritative: a kit written
    /// before grooves travelled says nothing about them, so loading it onto a
    /// rack must leave the rack's selection alone.
    pub fn carries_grooves(&self) -> bool {
        self.kit_version >= KIT_PRESET_GROOVES_VERSION
    }

    /// The groove this kit brings (with its amounts): the version-6 copy, or
    /// a version-5 kit's SELECTED groove (a rack groove from its list, or a
    /// rev-1 built-in MPC swing). `None` when the kit's rack played no groove
    /// or the kit predates grooves.
    pub fn carried_groove(&self) -> Option<KitGroove> {
        if !self.carries_grooves() {
            return None;
        }
        match self.groove.as_ref()? {
            KitGrooveField::Copy(kit) => Some(kit.clone()),
            KitGrooveField::V5Selection(selection) => {
                crate::groove::resolve_v5_selection(selection, &self.legacy_grooves)
            }
        }
    }
}

fn default_kit_version() -> u32 {
    1
}

/// The break-kit payload generation this build writes (§7.1).
/// 1 = pads + color + optional bus chain; 2 = also sequencers and clips;
/// 3 = also modulator pads and the rack's internal mod cables (§7.5);
/// 4 = also `instances` (instance-kinds spec §9);
/// 5 = also the rack's `grooves` and groove settings (rack-groove spec rev 1);
/// 6 = `groove` is a copy of the rack's active groove plus its amounts, not a
///     list (rack-groove spec rev 2).
pub const KIT_PRESET_VERSION: u32 = 6;

/// The first kit generation whose groove fields mean something.
pub const KIT_PRESET_GROOVES_VERSION: u32 = 5;

/// One rack-owned instance a kit carries (instance-kinds spec §9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectKitInstance {
    /// Kit-local key only: the id the instance had in the EXPORTING project,
    /// which the kit's clip overrides are still keyed by. Loading never
    /// reuses it; it maps it to a fresh id.
    pub id: u64,
    /// `<package name>:<kind name>`.
    pub kind: String,
    #[serde(default)]
    pub label: String,
    /// The instance's graph overrides as the rack played them in the current
    /// scene at export, routes in PAD space. Applied (to every scene, or to
    /// every clip of a clip-bearing target rack) only when the kit carries no
    /// clips: a break kit's clips carry their own per-clip overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<ProjectGraphOverrides>,
    /// The instance's `:document` fields as the current scene stored them at
    /// export (docs/jaki-kind-spec.md §3.1); unset fields read their default.
    /// Loading writes them into every scene under the fresh id. Values are
    /// carried verbatim: a member-relative route stays member-relative.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub document: BTreeMap<String, crate::process::ProcessLiteral>,
}

/// A rack bus insert chain as a kit carries it: one entry per occupied slot in
/// chain order. Effect identities are not carried (a kit is not a project
/// fragment); the loader allocates fresh ones.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProjectKitBusChain {
    pub effects: Vec<ProjectKitBusEffect>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectKitBusEffect {
    /// Project effect name, as `ProjectBusChannel::custom_effects` stores it
    /// (`builtin:<name>` for builtins, the saved effect name otherwise).
    pub name: String,
    /// Parameter values, plocks and host-managed refs (IR, filter table) of
    /// the slot as it was when the kit was saved.
    pub slot: ProjectEffectSlot,
}

/// One kit pad: where it sits on the pad keyboard, what it chokes, and what
/// rebuilds its member track — a Sound, or (kit v3) a modulator's settings.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectKitPad {
    pub pad_note: i32,
    #[serde(default)]
    pub choke_group: Option<u8>,
    /// The rack pad's explicit drum role at save time (`None` = Standard,
    /// inferred from `pad_note`). Older kits have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<PadRole>,
    /// Member track name at save time; the rebuilt track is renamed to it.
    #[serde(default)]
    pub name: String,
    /// The member track captured exactly as the Sounds browser captures one.
    /// Always present for an instrument pad; `None` for a modulator pad.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound: Option<ProjectSoundPreset>,
    /// A modulator member (`docs/rack-clips-and-break-kits-spec.md` §7.5):
    /// its instrument slot as the current scene had it at save time, so a
    /// kit with no clips still brings the modulator back configured. Exactly
    /// one of `sound` / `modulator` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modulator: Option<ProjectEffectSlot>,
    /// The member's variant pads (docs/rack-pad-variants-spec.md): they play
    /// this pad's member track with saved values, so they travel with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<ProjectKitPadVariant>,
}

/// One variant pad a kit pad carries: its note, id, name, role and values,
/// exactly as the rack pad had them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectKitPadVariant {
    pub pad_note: i32,
    pub variant: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<PadRole>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chop: Option<u16>,
}

impl ProjectKitPadVariant {
    pub fn from_pad(pad: &ProjectRackPad) -> Self {
        Self {
            pad_note: pad.pad_note,
            variant: pad.variant,
            name: pad.name.clone(),
            role: pad.role,
            values: pad.values.clone(),
            chop: pad.chop,
        }
    }

    pub fn to_pad(&self, member: usize) -> ProjectRackPad {
        ProjectRackPad {
            pad_note: self.pad_note,
            member,
            role: self.role,
            variant: self.variant,
            name: self.name.clone(),
            values: self.values.clone(),
            chop: self.chop,
        }
    }
}

impl ProjectKitPad {
    pub fn is_modulator(&self) -> bool {
        self.modulator.is_some()
    }

    /// The explicit role, else the standard layout's for `pad_note`.
    pub fn effective_role(&self) -> Option<PadRole> {
        PadRole::effective(self.role, self.pad_note)
    }
}

/// Where a kit modulation cable lands (§7.5), in PAD space: another kit pad's
/// external modulation input, or the rack's own bus. Cables to anything
/// outside the rack do not travel — a kit is a self-contained patch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "pad")]
pub enum ProjectKitModDestination {
    Pad(usize),
    RackBus,
}

/// One modulation cable inside a kit: `source_pad` is a modulator pad, and
/// `dest_input` the external mod input (0..EXT_MOD_INPUT_COUNT) it feeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectKitModConnection {
    pub source_pad: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub source_output: usize,
    pub destination: ProjectKitModDestination,
    #[serde(default)]
    pub dest_input: usize,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProjectSoundMetadata {
    pub name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub author: String,
}

/// Visual clip-slot row and optional custom name for a MIDI/pattern clip in a
/// scene cell (only written when moved off its scene row or renamed).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPatternClipMeta {
    pub track: usize,
    pub scene: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<usize>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

/// A pattern in a track's pool that no scene plays. The scene bank carries
/// every other pattern's content, so this carries its own.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectLoosePattern {
    pub track: usize,
    /// The id the file's arrangement clips name it by: past the scene cells'
    /// `1..=scene count`, unique in the track.
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<usize>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub sound: ProjectSoundRefs,
    /// The owning track's lane alone, as a take chunk's.
    pub data: ProjectPattern,
}

#[derive(Clone, Serialize)]
pub struct ProjectFile {
    pub version: u32,
    pub name: String,
    pub bpm: u32,
    #[serde(default = "default_master_volume")]
    pub master_volume: f32,
    pub current_pattern: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_track: Option<usize>,
    pub reverb: ProjectReverbState,
    #[serde(default = "default_project_buses")]
    pub buses: Vec<ProjectBusChannel>,
    pub tracks: Vec<ProjectTrack>,
    #[serde(skip_serializing)]
    pub custom_effects: Vec<Vec<Option<String>>>,
    #[serde(default)]
    pub device_instances: ProjectDeviceInstances,
    #[serde(default)]
    pub scratch: ProjectScratchState,
    pub patterns: Vec<ProjectPattern>,
    #[serde(default)]
    pub groups: Vec<ProjectTrackGroup>,
    /// Ordered contiguous spans over the flat pattern/scene bank. Additive
    /// metadata: legacy files omit it and load as one unnamed bank.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_banks: Vec<ProjectSceneBank>,
    #[serde(default)]
    pub macros: Vec<ProjectMacro>,
    #[serde(default = "default_next_macro_id")]
    pub next_macro_id: u32,
    /// Committed arrangement (docs/arrangement-lane-model-spec.md 6). Always
    /// written since v8 (the arrangement always exists — the empty one
    /// included); absent only in older files, which load the empty
    /// arrangement (docs/empty-arrangement-spec.md 7). Version-4-and-earlier
    /// files carry a row-model `song` field instead; it is parsed and
    /// discarded on load (spec 10, locked decision "old projects'
    /// arrangements are dropped on load").
    #[serde(default)]
    pub arrangement: Option<ProjectArrangement>,
    /// Vestigial (docs/unified-transport-spec.md 7): the SESSION/SONG mode
    /// is gone — kept on the wire for parse tolerance, never read back.
    #[serde(default)]
    pub use_arrangement: bool,
    /// Per-track record-arm flags (takes spec 8.1), persisted like
    /// mute/solo. Empty (legacy files, or nothing armed) loads as all-off.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub record_armed: Vec<bool>,
    /// Per-scene, per-track cell presence (takes spec 11.1): `false` marks a
    /// scene cell that held no pattern, so bare tracks survive save/reload
    /// (`patterns` is dense and cannot encode absence). Outer index = scene,
    /// inner = track. Empty (legacy files) means every cell is present.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_cell_presence: Vec<Vec<bool>>,
    /// Per-track take pools (takes spec 6.1). Chunk patterns are not in any
    /// scene cell, so they serialize here, inline with their take.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub take_pools: Vec<ProjectTrackTakePool>,
    /// Per-track sound ref structure (takes spec 17.2/18.1): which scene
    /// cells, cell patterns, and takes share which Patch/Mix entity. Empty
    /// for legacy files — the §17.7 migration then derives the canonical
    /// private-entities-per-pattern shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub track_sounds: Vec<ProjectTrackSounds>,
    /// Per-track roster of user-added process slots (eseq-53y7), outer index
    /// = track. Scene-independent by design: the per-pattern chains in
    /// `patterns` still carry each slot's lane values, inlet literals,
    /// bindings and enabled flag. Absent in files below v11, which load with
    /// an empty roster.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub track_lane_rosters: Vec<crate::process::TrackLaneRoster>,
    /// The display order of the tracks by stable id (eseq-ssd6): the order
    /// the grid, mixer and arrangement draw them in. Empty (every file
    /// before it, and a project never reordered) is the legacy order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub track_order: Vec<TrackId>,
    /// What each audio track records from (docs/audio-tracks-spec.md
    /// §12.2), by stable track id. Tracks without an input are absent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_inputs: Vec<crate::audio_input::ProjectAudioInput>,
    /// Session audio clips (docs/audio-session-clips-spec.md §4). Absent
    /// in files below v23, which have none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_clips: Vec<crate::sequencer::ProjectAudioClip>,
    /// Visual clip-slot rows and custom names for pattern clips (omitted when
    /// every clip sits in its scene row with no custom name).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pattern_clip_meta: Vec<ProjectPatternClipMeta>,
    /// The patterns no scene plays. Absent in files below v25, which lost
    /// them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loose_patterns: Vec<ProjectLoosePattern>,
    /// Per scene, the rack clip pointers of `ProjectScene::rack_clips`
    /// (rack-clips spec 3): `(group id, clip id)`. Outer index = scene; a rack
    /// with no entry is silent in that scene. Absent in files below v13, whose
    /// racks are all legacy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_rack_clips: Vec<Vec<(u64, RackClipId)>>,
    /// Per scene, `Scene::slot_enable` (docs/rig-spec.md 3.2): for each track
    /// with an entry, `(track index, enabled rack slot ids)`. Outer index =
    /// scene. Absent in files below v18, which migrate on load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_slot_enable: Vec<Vec<(usize, Vec<u64>)>>,
    /// Per scene, `Scene::parked_kits` (docs/rig-spec.md 3.2, 6): the group
    /// ids of the kits switched off there. Outer index = scene; empty when
    /// no scene parks a kit, and absent in files below v19 (nothing parked).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_parked_kits: Vec<Vec<u64>>,
    /// Per scene, `Scene::parked_instances` (docs/rig-spec.md 10): the ids
    /// of the project-owned kind instances switched off there. Outer index =
    /// scene; empty when no scene parks one, and absent in files below v20
    /// (nothing parked).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scene_parked_instances: Vec<Vec<u64>>,
    /// Host-owned instances of package kinds (instance-kinds spec §5).
    /// Absent in older files, which load with none.
    #[serde(default, skip_serializing_if = "ProjectInstances::is_unused")]
    pub instances: ProjectInstances,
    /// The project groove pool (docs/rack-groove-spec.md §Three tiers): every
    /// groove a rack can play, referenced by `RackGrooveSettings::active`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grooves: Vec<ProjectGroove>,
    /// The views rail's state (`eseq.views/saved-state`): the views made in
    /// this project, what each holds and how it is arranged, as the printed
    /// Lisp list `eseq.views/restore-state` takes back. Opaque to the host.
    /// Empty (older files, or no views made) restores nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub views: String,
}

impl ProjectFile {
    /// Rewrite every serialized custom-instrument reference in place. This
    /// covers both ordinary tracks and the source descriptors inside racks;
    /// pattern slots refer to those descriptors by position and carry no
    /// duplicate instrument id.
    pub(crate) fn map_instrument_ids<E>(
        &mut self,
        mut map: impl FnMut(&str) -> Result<String, E>,
    ) -> Result<(), E> {
        for track in &mut self.tracks {
            match &mut track.kind {
                ProjectTrackKind::Custom { instrument_name } => {
                    *instrument_name = map(instrument_name)?;
                }
                ProjectTrackKind::Rack { slots, .. } => {
                    for slot in slots {
                        if matches!(slot.instrument_type, ProjectInstrumentType::Custom) {
                            if let Some(instrument_name) = &mut slot.instrument_name {
                                *instrument_name = map(instrument_name)?;
                            }
                        }
                    }
                }
                ProjectTrackKind::Empty
                | ProjectTrackKind::Sampler { .. }
                | ProjectTrackKind::Modulator
                | ProjectTrackKind::Audio => {}
            }
        }
        Ok(())
    }
}

/// Serialized scene-bank boundary and optional user label.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSceneBank {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub len: usize,
}

/// One referent's sound refs (takes spec 17.2), as file-local entity ids.
/// Ids are scoped per track and carry identity only — entity CONTENT rides
/// the dense pattern bank / take chunks exactly as before, which stays the
/// single content authority (referents sharing an entity serialize identical
/// content by construction).
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct ProjectSoundRefs {
    pub patch: u64,
    pub mix: u64,
}

/// Per-track sound ref structure (takes spec 18.1 step 5).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProjectTrackSounds {
    /// Per scene: the scene cell's refs (always present — §17.2
    /// always-resolves).
    #[serde(default)]
    pub cells: Vec<ProjectSoundRefs>,
    /// Per scene: the cell PATTERN's refs (`None` where the cell is bare).
    #[serde(default)]
    pub patterns: Vec<Option<ProjectSoundRefs>>,
    /// Per take, parallel to `take_pools[track].takes`. Chunk patterns share
    /// the take's refs by construction and are not listed separately.
    #[serde(default)]
    pub takes: Vec<ProjectSoundRefs>,
    /// Content carriers for entities named above but backed by no pattern or
    /// take chunk (§17.2 bare cells: "no steps ≠ no sound"). The dense bank
    /// only serializes cell-pattern content and take chunks only their own,
    /// so a sound referenced solely by a bare cell would otherwise reload as
    /// defaults. One entry per uncarried `(patch, mix)` pair.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_sounds: Vec<ProjectOrphanSound>,
    /// The TRACK SOUND's refs (track-sound spec §2.1/§2.6): the persistent
    /// per-track Patch/Mix pair a bare lane monitors, edits, and records
    /// with. Additive: absent (older files) means the loader seeds it from
    /// the first resolving cell's refs, else a fresh default Patch. Content
    /// rides an `orphan_sounds` carrier when no pattern or take carries the
    /// pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<ProjectSoundRefs>,
    /// §17.11 display metadata (name + palette color) per Patch entity,
    /// keyed by file-local id — never positional, pool iteration order is
    /// nondeterministic. Empty for files predating the palette UI; the
    /// loader auto-assigns, matching mint behavior.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patch_meta: Vec<ProjectSoundEntityMeta>,
    /// Same, per Mix entity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mix_meta: Vec<ProjectSoundEntityMeta>,
}

/// Display metadata for one sound entity (§17.11).
#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectSoundEntityMeta {
    pub id: u64,
    pub name: String,
    /// Color index into the track's palette set; -1 = name-only display
    /// (the set was exhausted at mint).
    #[serde(default = "default_sound_meta_color")]
    pub color: i32,
}

fn default_sound_meta_color() -> i32 {
    -1
}

/// One carrier: the entity pair's file-local ids plus their content, composed
/// onto an empty sequence and stored as a `ProjectPattern` holding only the
/// owning track's lane (`lane_tracks`; files before version 17 spell out
/// every track) — the same wire format and load-time sample resolution as
/// take chunks.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectOrphanSound {
    pub patch: u64,
    pub mix: u64,
    pub data: ProjectPattern,
}

/// Serialized form of one track's `TrackTakePool` (takes spec 6.1).
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProjectTrackTakePool {
    #[serde(default)]
    pub takes: Vec<ProjectTake>,
    #[serde(default)]
    pub next_take_id: u64,
}

/// Serialized `TrackTake`. Each chunk is stored as a `ProjectPattern` holding
/// only the owning track's lane (`lane_tracks`; files before version 17 spell
/// out every track, the loader widens both) so chunk content reuses the
/// scene-pattern wire format and load-time sample resolution unchanged.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectTake {
    pub id: u64,
    pub name: String,
    pub total_len_steps: u32,
    pub chunks: Vec<ProjectPattern>,
}

#[derive(Deserialize)]
struct ProjectFileWire {
    version: u32,
    name: String,
    bpm: u32,
    #[serde(default = "default_master_volume")]
    master_volume: f32,
    current_pattern: usize,
    #[serde(default)]
    current_track: Option<usize>,
    reverb: ProjectReverbState,
    #[serde(default = "default_project_buses")]
    buses: Vec<ProjectBusChannel>,
    tracks: Vec<ProjectTrackWire>,
    #[serde(default)]
    custom_effects: Vec<Vec<Option<String>>>,
    #[serde(default)]
    device_instances: ProjectDeviceInstances,
    #[serde(default)]
    scratch: ProjectScratchState,
    patterns: Vec<ProjectPattern>,
    #[serde(default)]
    groups: Vec<ProjectTrackGroup>,
    #[serde(default)]
    scene_banks: Vec<ProjectSceneBank>,
    #[serde(default)]
    macros: Vec<ProjectMacro>,
    #[serde(default = "default_next_macro_id")]
    next_macro_id: u32,
    /// Dead field kept only so version <= 4 files still parse. Its content is
    /// never read (spec 10); `IgnoredAny` accepts whatever shape it had,
    /// including shapes newer validation would reject.
    #[serde(default)]
    #[allow(dead_code)]
    song: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    arrangement: Option<ProjectArrangement>,
    #[serde(default)]
    use_arrangement: bool,
    #[serde(default)]
    record_armed: Vec<bool>,
    #[serde(default)]
    scene_cell_presence: Vec<Vec<bool>>,
    #[serde(default)]
    take_pools: Vec<ProjectTrackTakePool>,
    #[serde(default)]
    track_sounds: Vec<ProjectTrackSounds>,
    #[serde(default)]
    track_lane_rosters: Vec<crate::process::TrackLaneRoster>,
    #[serde(default)]
    track_order: Vec<TrackId>,
    #[serde(default)]
    audio_inputs: Vec<crate::audio_input::ProjectAudioInput>,
    #[serde(default)]
    audio_clips: Vec<crate::sequencer::ProjectAudioClip>,
    #[serde(default)]
    pattern_clip_meta: Vec<ProjectPatternClipMeta>,
    #[serde(default)]
    loose_patterns: Vec<ProjectLoosePattern>,
    #[serde(default)]
    scene_rack_clips: Vec<Vec<(u64, RackClipId)>>,
    #[serde(default)]
    scene_slot_enable: Vec<Vec<(usize, Vec<u64>)>>,
    #[serde(default)]
    scene_parked_kits: Vec<Vec<u64>>,
    #[serde(default)]
    scene_parked_instances: Vec<Vec<u64>>,
    #[serde(default)]
    instances: ProjectInstances,
    #[serde(default)]
    grooves: Vec<ProjectGroove>,
    #[serde(default)]
    views: String,
}

impl ProjectFile {
    /// The patterns that carry per-entity content beside the scene bank:
    /// orphan sounds, rack clips, take chunks and loose patterns.
    pub fn carrier_patterns_mut(&mut self) -> impl Iterator<Item = &mut ProjectPattern> {
        let orphans = self
            .track_sounds
            .iter_mut()
            .flat_map(|sounds| sounds.orphan_sounds.iter_mut().map(|orphan| &mut orphan.data));
        let clips = self
            .groups
            .iter_mut()
            .filter_map(|group| group.rack.as_mut())
            .flat_map(|rack| rack.clips.iter_mut().map(|clip| &mut clip.pattern));
        let chunks = self
            .take_pools
            .iter_mut()
            .flat_map(|pool| pool.takes.iter_mut())
            .flat_map(|take| take.chunks.iter_mut());
        let loose = self.loose_patterns.iter_mut().map(|pattern| &mut pattern.data);
        orphans.chain(clips).chain(chunks).chain(loose)
    }

    /// Widen every compact carrier pattern (see [`ProjectPattern::lane_tracks`])
    /// to the project's track count, so everything past loading sees
    /// full-width patterns only.
    pub fn expand_compact_patterns(&mut self) {
        let num_tracks = self.tracks.len();
        for pattern in self.carrier_patterns_mut() {
            pattern.expand_compact(num_tracks);
        }
    }
}

impl<'de> Deserialize<'de> for ProjectFile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ProjectFileWire::deserialize(deserializer)?;
        let tracks = migrate_project_tracks(wire.version, wire.tracks).map_err(D::Error::custom)?;
        let mut scratch = wire.scratch;
        migrate_factory_content_paths(&mut scratch.buffer);
        if let Some(source) = scratch.evaluated_buffer.as_mut() {
            migrate_factory_content_paths(source);
        }
        let mut project = Self {
            version: wire.version,
            name: wire.name,
            bpm: wire.bpm,
            master_volume: wire.master_volume,
            current_pattern: wire.current_pattern,
            current_track: wire.current_track,
            reverb: wire.reverb,
            buses: wire.buses,
            tracks,
            custom_effects: wire.custom_effects,
            device_instances: wire.device_instances,
            scratch,
            patterns: wire.patterns,
            groups: wire.groups,
            scene_banks: wire.scene_banks,
            macros: wire.macros,
            next_macro_id: wire.next_macro_id,
            arrangement: wire.arrangement,
            use_arrangement: wire.use_arrangement,
            record_armed: wire.record_armed,
            scene_cell_presence: wire.scene_cell_presence,
            take_pools: wire.take_pools,
            track_sounds: wire.track_sounds,
            track_lane_rosters: wire.track_lane_rosters,
            track_order: wire.track_order,
            audio_inputs: wire.audio_inputs,
            audio_clips: wire.audio_clips,
            pattern_clip_meta: wire.pattern_clip_meta,
            loose_patterns: wire.loose_patterns,
            scene_rack_clips: wire.scene_rack_clips,
            scene_slot_enable: wire.scene_slot_enable,
            scene_parked_kits: wire.scene_parked_kits,
            scene_parked_instances: wire.scene_parked_instances,
            instances: wire.instances,
            grooves: wire.grooves,
            views: wire.views,
        };
        project.expand_compact_patterns();
        project.normalize_device_instances().map_err(D::Error::custom)?;
        migrate_legacy_chop_to_retrig(&mut project);
        migrate_legacy_process_class_names(&mut project);
        rederive_expr_process_class_names(&mut project);
        // A take with no chunks is structurally impossible (registration
        // rejects empty chunk lists), and the loader would skip it silently
        // — desyncing the positional `track_sounds.takes` alignment so
        // later takes adopt the wrong sound. Reject it with a name instead.
        for (track, pool) in project.take_pools.iter().enumerate() {
            for take in &pool.takes {
                if take.chunks.is_empty() {
                    return Err(D::Error::custom(format!(
                        "invalid project take pools: track {} take '{}' (id {}) \
                         has no chunk patterns",
                        track + 1,
                        take.name,
                        take.id
                    )));
                }
            }
        }
        // Reject malformed arrangement data with an actionable error rather
        // than clamping, reordering, or dropping invalid references (spec
        // 6.1). Pattern pools are rebuilt from scene cells on load, so track
        // pools hold exactly the ids 1..=scene_count and the loose patterns'
        // (`SerializedSongContext`); take pools are rebuilt from the
        // serialized take list, keeping the stable take ids clips reference
        // (takes spec 6.3). This is a *structural* pre-check only — the
        // arrangement is compiled later against the live scenes, which is the
        // only context that can see scene cells and timebases.
        if let Some(arrangement) = &project.arrangement {
            // Version-5 arrangements may carry explicit-empty clips, which
            // this version's validation rejects. They are dropped by the
            // load-time migration (which needs the live scenes, so it cannot
            // run here); the structural pre-check therefore looks past them.
            let checked = if project.version < 6 {
                let mut checked = arrangement.clone();
                for lane in &mut checked.track_lanes {
                    lane.retain(|clip| clip.pattern_id.is_some() || clip.take_id.is_some());
                }
                std::borrow::Cow::Owned(checked)
            } else {
                std::borrow::Cow::Borrowed(arrangement)
            };
            let context = SerializedSongContext {
                scene_count: project.patterns.len().max(1),
                track_count: project.tracks.len(),
                loose_patterns: project
                    .loose_patterns
                    .iter()
                    .map(|pattern| (pattern.track, pattern.id))
                    .collect(),
                takes: project
                    .take_pools
                    .iter()
                    .map(|pool| {
                        pool.takes
                            .iter()
                            .map(|take| (take.id, take.total_len_steps))
                            .collect()
                    })
                    .collect(),
            };
            checked.validate(&context).map_err(|error| {
                D::Error::custom(format!("invalid project arrangement: {error}"))
            })?;
        }
        Ok(project)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDeviceInstances {
    #[serde(default)]
    pub track_effects: Vec<ProjectTrackEffectChain>,
    #[serde(default)]
    pub midi_effects: Vec<ProjectMidiEffectChain>,
    #[serde(default)]
    pub bus_effects: Vec<ProjectBusEffectChain>,
    #[serde(default)]
    pub rack_effects: Vec<ProjectRackEffectChain>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEffectInstance {
    pub id: u64,
    pub source: ProjectEffectSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectEffectSource {
    Builtin { name: String },
    Saved { name: String },
}

impl ProjectEffectSource {
    pub fn project_name(&self) -> String {
        match self {
            Self::Builtin { name } => format!("builtin:{name}"),
            Self::Saved { name } => name.clone(),
        }
    }

    pub fn from_project_name(name: &str) -> Self {
        if let Some(name) = crate::effects::EffectDescriptor::strip_builtin_insert_project_name(name) {
            return Self::Builtin { name: name.to_string() };
        }
        if crate::effects::is_builtin_effect(name) {
            return Self::Builtin { name: name.to_string() };
        }
        Self::Saved { name: name.to_string() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTrackEffectChain {
    pub track_id: u64,
    pub instances: Vec<ProjectEffectInstance>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMidiEffectInstance {
    pub id: u64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMidiEffectChain {
    pub track_id: u64,
    pub instances: Vec<ProjectMidiEffectInstance>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectBusEffectChain {
    pub bus_id: u64,
    pub instances: Vec<ProjectEffectInstance>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRackEffectChain {
    pub track_id: u64,
    pub slot_index: usize,
    pub rack_slot_id: u64,
    pub instances: Vec<ProjectEffectInstance>,
}

impl ProjectFile {
    /// A pattern's rack slot knows its sample only by *name*; the path lives
    /// on the track layout (`ProjectTrackKind::Rack`), which is the only side
    /// that resolves it at save time. Mirror it across so slice edits can be
    /// validated against the sample they were authored for — without it
    /// `discard_slice_edits_for_other_sample` compares against `None` and
    /// discards every saved marker on load. Runs on both capture and
    /// deserialize, so projects written before the mirror existed are repaired
    /// rather than losing their edits once more.
    ///
    /// The layout path belongs to the *live* slot's sample, so it is only
    /// mirrored onto a pattern slot that names that same sample: a scene or
    /// clip holding a different sample in that slot must not inherit it, or
    /// the load plays the live sample in every scene.
    fn mirror_rack_slot_sample_paths(&mut self) {
        let track_slot_sources: Vec<Vec<(Option<String>, Option<String>)>> = self
            .tracks
            .iter()
            .map(|track| match &track.kind {
                ProjectTrackKind::Rack { slots, .. } => slots
                    .iter()
                    .map(|slot| (slot.sample_path.clone(), slot.sample_name.clone()))
                    .collect(),
                ProjectTrackKind::Sampler { sample_path } => vec![(sample_path.clone(), None)],
                ProjectTrackKind::Empty
                | ProjectTrackKind::Custom { .. }
                | ProjectTrackKind::Modulator
                | ProjectTrackKind::Audio => Vec::new(),
            })
            .collect();
        for pattern in &mut self.patterns {
            for (track, rack) in pattern.rack_tracks.iter_mut().enumerate() {
                let (Some(rack), Some(sources)) = (rack.as_mut(), track_slot_sources.get(track)) else {
                    continue;
                };
                for (slot_index, slot) in rack.slots.iter_mut().enumerate() {
                    if slot.sample_path.is_some() {
                        continue;
                    }
                    let Some((path, layout_name)) = sources.get(slot_index) else {
                        continue;
                    };
                    let same_sample = match (&slot.sample_name, layout_name) {
                        (Some(name), Some(layout_name)) => name == layout_name,
                        _ => true,
                    };
                    if same_sample {
                        slot.sample_path = path.clone();
                    }
                }
            }
        }
    }

    pub(crate) fn normalize_device_instances(&mut self) -> Result<(), String> {
        self.mirror_rack_slot_sample_paths();
        let mut next_id = self.device_instances.track_effects.iter()
            .flat_map(|chain| chain.instances.iter().map(|instance| instance.id))
            .chain(self.device_instances.midi_effects.iter()
                .flat_map(|chain| chain.instances.iter().map(|instance| instance.id)))
            .chain(self.device_instances.bus_effects.iter()
                .flat_map(|chain| chain.instances.iter().map(|instance| instance.id)))
            .chain(self.device_instances.rack_effects.iter().flat_map(|chain| {
                std::iter::once(chain.rack_slot_id)
                    .chain(chain.instances.iter().map(|instance| instance.id))
            }))
            .max()
            .unwrap_or(0);
        let rebuild_tracks = self.version < 4 || self.device_instances.track_effects.is_empty();
        let rebuild_midi = self.version < 4 || self.device_instances.midi_effects.is_empty();
        let rebuild_buses = self.version < 4 || self.device_instances.bus_effects.is_empty();
        let rebuild_racks = self.version < 4 || self.device_instances.rack_effects.is_empty();
        let required_ids = (if rebuild_tracks {
            self.custom_effects.iter().flatten().filter_map(|name| name.as_deref())
                .filter(|name| !name.trim().is_empty()).count()
        } else { 0 })
            + (if rebuild_midi {
                self.patterns.first().map(|pattern| pattern.track_params.iter()
                    .map(|params| params.midi_fx_chain.len()).sum()).unwrap_or(0)
            } else { 0 })
            + (if rebuild_buses {
                self.buses.iter().flat_map(|bus| &bus.custom_effects)
                    .filter_map(|name| name.as_deref())
                    .filter(|name| !name.trim().is_empty()).count()
            } else { 0 })
            + (if rebuild_racks {
                self.patterns.first().map(|pattern| pattern.rack_tracks.iter().flatten()
                    .flat_map(|rack| &rack.slots)
                    .map(|slot| 1 + slot.custom_effects.iter()
                        .filter_map(|name| name.as_deref())
                        .filter(|name| !name.trim().is_empty()).count())
                    .sum()).unwrap_or(0)
            } else { 0 });
        next_id.checked_add(required_ids as u64)
            .ok_or_else(|| "project device identity space is exhausted".to_string())?;
        let mut allocate = || {
            next_id += 1;
            next_id
        };

        if rebuild_tracks {
            self.device_instances.track_effects = self.tracks.iter().enumerate()
                .map(|(track, project_track)| ProjectTrackEffectChain {
                    track_id: project_track.id.0,
                    instances: self.custom_effects.get(track).into_iter().flatten()
                        .filter_map(|name| name.as_deref())
                        .filter(|name| !name.trim().is_empty())
                        .map(|name| ProjectEffectInstance {
                            id: allocate(),
                            source: ProjectEffectSource::from_project_name(name),
                        })
                        .collect(),
                })
                .collect();
        }
        if rebuild_midi {
            let first_pattern = self.patterns.first();
            self.device_instances.midi_effects = self.tracks.iter().enumerate()
                .map(|(track, project_track)| ProjectMidiEffectChain {
                    track_id: project_track.id.0,
                    instances: first_pattern
                        .and_then(|pattern| pattern.track_params.get(track))
                        .map(|params| params.midi_fx_chain.iter().map(|name| {
                            ProjectMidiEffectInstance { id: allocate(), name: name.clone() }
                        }).collect())
                        .unwrap_or_default(),
                })
                .collect();
        }
        if rebuild_buses {
            self.device_instances.bus_effects = self.buses.iter().map(|bus| {
                ProjectBusEffectChain {
                    bus_id: bus.id,
                    instances: bus.custom_effects.iter().filter_map(|name| name.as_deref())
                        .filter(|name| !name.trim().is_empty())
                        .map(|name| ProjectEffectInstance {
                            id: allocate(),
                            source: ProjectEffectSource::from_project_name(name),
                        })
                        .collect(),
                }
            }).collect();
        }
        if rebuild_racks {
            self.device_instances.rack_effects.clear();
            if let Some(pattern) = self.patterns.first() {
                for (track, rack) in pattern.rack_tracks.iter().enumerate() {
                    let Some(rack) = rack else { continue };
                    let Some(project_track) = self.tracks.get(track) else { continue };
                    for (slot_index, slot) in rack.slots.iter().enumerate() {
                        self.device_instances.rack_effects.push(ProjectRackEffectChain {
                            track_id: project_track.id.0,
                            slot_index,
                            rack_slot_id: allocate(),
                            instances: slot.custom_effects.iter()
                                .filter_map(|name| name.as_deref())
                                .filter(|name| !name.trim().is_empty())
                                .map(|name| ProjectEffectInstance {
                                    id: allocate(),
                                    source: ProjectEffectSource::from_project_name(name),
                                })
                                .collect(),
                        });
                    }
                }
            }
        }

        // One identity per device across every family: the registry binds
        // each in one family, and the host kinds key a track's devices of
        // every family by it. A persisted id several records share (a
        // hand-edited or damaged file) keeps its first holder, in the order
        // below; each later holder gets a fresh id. Nothing else in the
        // project names these ids (a rack chain's own `rack_slot_id` is
        // rewritten with it), so the record stays consistent.
        let mut seen = std::collections::HashSet::new();
        let instances = &mut self.device_instances;
        let effects = (instances.track_effects.iter_mut()).flat_map(|chain| &mut chain.instances);
        let midi = (instances.midi_effects.iter_mut()).flat_map(|chain| &mut chain.instances);
        let buses = (instances.bus_effects.iter_mut()).flat_map(|chain| &mut chain.instances);
        let racks = instances.rack_effects.iter_mut().flat_map(|chain| {
            std::iter::once(&mut chain.rack_slot_id)
                .chain(chain.instances.iter_mut().map(|instance| &mut instance.id))
        });
        let ids = (effects.map(|instance| &mut instance.id))
            .chain(midi.map(|instance| &mut instance.id))
            .chain(buses.map(|instance| &mut instance.id))
            .chain(racks);
        for id in ids {
            if *id != 0 && !seen.insert(*id) {
                *id = allocate();
            }
        }

        self.custom_effects = self.tracks.iter().map(|track| {
            self.device_instances.track_effects.iter()
                .find(|chain| chain.track_id == track.id.0)
                .map(|chain| chain.instances.iter()
                    .map(|instance| Some(instance.source.project_name()))
                    .collect())
                .unwrap_or_default()
        }).collect();
        for pattern in &mut self.patterns {
            for (track, params) in pattern.track_params.iter_mut().enumerate() {
                let Some(project_track) = self.tracks.get(track) else { continue };
                params.midi_fx_chain = self.device_instances.midi_effects.iter()
                    .find(|chain| chain.track_id == project_track.id.0)
                    .map(|chain| chain.instances.iter().map(|instance| instance.name.clone()).collect())
                    .unwrap_or_default();
            }
            for (track, rack) in pattern.rack_tracks.iter_mut().enumerate() {
                let (Some(project_track), Some(rack)) = (self.tracks.get(track), rack.as_mut()) else {
                    continue;
                };
                for (slot_index, slot) in rack.slots.iter_mut().enumerate() {
                    slot.custom_effects = self.device_instances.rack_effects.iter()
                        .find(|chain| chain.track_id == project_track.id.0 && chain.slot_index == slot_index)
                        .map(|chain| chain.instances.iter()
                            .map(|instance| Some(instance.source.project_name()))
                            .collect())
                        .unwrap_or_default();
                }
            }
        }
        // Rack clip patterns (rack-clips spec 3) carry member lanes in the same
        // wire form as the pattern bank, and `midi_fx_chain` is not serialized
        // there either. A clip-bearing rack's members launch THROUGH the clip
        // cell, so a chain rebuilt only into `patterns` never reaches the live
        // lane: the loader then sees a record no chain matches and drops the
        // member's MIDI effects (the graph-sequenced kit pad that lost its
        // transpose on every reopen).
        for group in &mut self.groups {
            let Some(rack) = group.rack.as_mut() else { continue };
            for clip in &mut rack.clips {
                for (track, params) in clip.pattern.track_params.iter_mut().enumerate() {
                    let Some(project_track) = self.tracks.get(track) else { continue };
                    params.midi_fx_chain = self.device_instances.midi_effects.iter()
                        .find(|chain| chain.track_id == project_track.id.0)
                        .map(|chain| chain.instances.iter().map(|instance| instance.name.clone()).collect())
                        .unwrap_or_default();
                }
            }
        }
        for bus in &mut self.buses {
            bus.custom_effects = self.device_instances.bus_effects.iter()
                .find(|chain| chain.bus_id == bus.id)
                .map(|chain| chain.instances.iter()
                    .map(|instance| Some(instance.source.project_name()))
                    .collect())
                .unwrap_or_default();
        }
        let mut ids = HashSet::new();
        for (id, label) in self.device_instances.track_effects.iter()
            .flat_map(|chain| chain.instances.iter().map(|instance| (instance.id, "track effect")))
            .chain(self.device_instances.midi_effects.iter()
                .flat_map(|chain| chain.instances.iter().map(|instance| (instance.id, "MIDI effect"))))
            .chain(self.device_instances.bus_effects.iter()
                .flat_map(|chain| chain.instances.iter().map(|instance| (instance.id, "bus effect"))))
            .chain(self.device_instances.rack_effects.iter().flat_map(|chain| {
                std::iter::once((chain.rack_slot_id, "rack slot"))
                    .chain(chain.instances.iter().map(|instance| (instance.id, "rack effect")))
            }))
        {
            if id == 0 {
                return Err(format!("{label} has reserved identity 0"));
            }
            if !ids.insert(id) {
                return Err(format!("duplicate project device identity {id}"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectMacro {
    pub id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub name: String,
    pub value: f32,
    #[serde(default)]
    pub kind: ProjectMacroKind,
    #[serde(default)]
    pub mappings: Vec<ProjectMacroMapping>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_instance_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_slot: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum ProjectMacroKind {
    #[default]
    Mapped,
    Scene(ProjectSceneMacroConfig),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSceneMacroConfig {
    pub target_scene: usize,
    pub morph_params: bool,
    pub steal_patterns: bool,
    #[serde(default)]
    pub quantize: ProjectStealQuantize,
    #[serde(default)]
    pub track_mask: Option<Vec<bool>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectStealQuantize {
    Off,
    Sixteenth,
    #[default]
    Bar,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectMacroMapping {
    pub scope: ProjectParamScope,
    pub target: crate::process::ParamTarget,
    pub range_min: f32,
    pub range_max: f32,
    #[serde(default)]
    pub curve: ProjectMacroCurve,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ProjectParamScope {
    Track(usize),
    Bus(u64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProjectMacroCurve {
    #[default]
    Linear,
    Exp,
    Log,
    LogDomain,
}

fn default_next_macro_id() -> u32 {
    1
}

impl From<&Macro> for ProjectMacro {
    fn from(value: &Macro) -> Self {
        Self {
            id: value.id,
            key: value.key.clone(),
            name: value.name.clone(),
            value: value.value,
            kind: match &value.kind {
                MacroKind::Mapped => ProjectMacroKind::Mapped,
                MacroKind::Scene(config) => {
                    ProjectMacroKind::Scene(ProjectSceneMacroConfig::from(config))
                }
            },
            mappings: value
                .mappings
                .iter()
                .filter(|_| matches!(value.kind, MacroKind::Mapped))
                .map(ProjectMacroMapping::from)
                .collect(),
            owner_instance_id: value.owner_instance_id,
            scene_slot: value.scene_slot.clone(),
        }
    }
}

impl TryFrom<ProjectMacro> for Macro {
    type Error = MacroEngineError;

    fn try_from(value: ProjectMacro) -> Result<Self, Self::Error> {
        if !value.value.is_finite() {
            return Err(MacroEngineError::NonFiniteValue);
        }
        let key = value.key.as_deref().map(normalize_macro_key).transpose()?;
        let kind = match value.kind {
            ProjectMacroKind::Mapped => MacroKind::Mapped,
            ProjectMacroKind::Scene(config) => MacroKind::Scene(config.into()),
        };
        let mut macro_definition = Macro::new(value.id, value.name, kind);
        macro_definition.key = key;
        macro_definition.value = value.value.clamp(0.0, 1.0);
        macro_definition.owner_instance_id = value.owner_instance_id;
        macro_definition.scene_slot = value.scene_slot.filter(|slot| !slot.trim().is_empty());
        macro_definition.mappings = value
            .mappings
            .into_iter()
            .map(MacroMapping::try_from)
            .collect::<Result<_, _>>()?;
        Ok(macro_definition)
    }
}

impl From<&MacroMapping> for ProjectMacroMapping {
    fn from(value: &MacroMapping) -> Self {
        Self {
            scope: match value.scope {
                crate::macro_engine::ParamScope::Track(track) => ProjectParamScope::Track(track),
                crate::macro_engine::ParamScope::Bus(bus) => ProjectParamScope::Bus(bus.0),
            },
            target: value.target.clone(),
            range_min: value.range_min,
            range_max: value.range_max,
            curve: value.curve.into(),
        }
    }
}

impl TryFrom<ProjectMacroMapping> for MacroMapping {
    type Error = MacroEngineError;

    fn try_from(value: ProjectMacroMapping) -> Result<Self, Self::Error> {
        MacroMapping::new(
            match value.scope {
                ProjectParamScope::Track(track) => crate::macro_engine::ParamScope::Track(track),
                ProjectParamScope::Bus(bus) => {
                    crate::macro_engine::ParamScope::Bus(crate::sequencer::BusId(bus))
                }
            },
            value.target,
            value.range_min,
            value.range_max,
            value.curve.into(),
        )
    }
}

impl From<MacroCurve> for ProjectMacroCurve {
    fn from(value: MacroCurve) -> Self {
        match value {
            MacroCurve::Linear => Self::Linear,
            MacroCurve::Exp => Self::Exp,
            MacroCurve::Log => Self::Log,
            MacroCurve::LogDomain => Self::LogDomain,
        }
    }
}

impl From<ProjectMacroCurve> for MacroCurve {
    fn from(value: ProjectMacroCurve) -> Self {
        match value {
            ProjectMacroCurve::Linear => Self::Linear,
            ProjectMacroCurve::Exp => Self::Exp,
            ProjectMacroCurve::Log => Self::Log,
            ProjectMacroCurve::LogDomain => Self::LogDomain,
        }
    }
}

impl From<&SceneMacroConfig> for ProjectSceneMacroConfig {
    fn from(value: &SceneMacroConfig) -> Self {
        Self {
            target_scene: value.target_scene,
            morph_params: value.morph_params,
            steal_patterns: value.steal_patterns,
            quantize: value.quantize.into(),
            track_mask: value.track_mask.clone(),
        }
    }
}

impl From<ProjectSceneMacroConfig> for SceneMacroConfig {
    fn from(value: ProjectSceneMacroConfig) -> Self {
        Self {
            target_scene: value.target_scene,
            morph_params: value.morph_params,
            steal_patterns: value.steal_patterns,
            quantize: value.quantize.into(),
            track_mask: value.track_mask,
        }
    }
}

impl From<StealQuantize> for ProjectStealQuantize {
    fn from(value: StealQuantize) -> Self {
        match value {
            StealQuantize::Off => Self::Off,
            StealQuantize::Sixteenth => Self::Sixteenth,
            StealQuantize::Bar => Self::Bar,
        }
    }
}

impl From<ProjectStealQuantize> for StealQuantize {
    fn from(value: ProjectStealQuantize) -> Self {
        match value {
            ProjectStealQuantize::Off => Self::Off,
            ProjectStealQuantize::Sixteenth => Self::Sixteenth,
            ProjectStealQuantize::Bar => Self::Bar,
        }
    }
}

/// A track group: lightweight metadata folding a set of tracks into one mixer
/// unit backed by an auto-created bus. It references tracks by index and owns a
/// backing bus by id; it does not own track data. See
/// `docs/track-groups-spec.md`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectTrackGroup {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub color: [f32; 3],
    #[serde(default)]
    pub collapsed: bool,
    /// Ordered member track indices.
    pub members: Vec<usize>,
    /// Backing `ProjectBusChannel` this group routes to.
    pub bus_id: u64,
    /// `Some(_)` turns this group into a drum rack: a pad-routing map over its
    /// members. See `docs/drum-rack-v2-spec.md`.
    #[serde(default)]
    pub rack: Option<ProjectRackConfig>,
    /// Child racks this (plain) group contains, by stable `GroupId` — the
    /// `GroupMember::Rack` half of group membership
    /// (docs/drum-rack-v2-spec.md, "Racks inside track groups"). Ids rather
    /// than indices, so nesting survives track reindex-on-delete. The nesting
    /// rule keeps this empty on racks: racks contain only member tracks, and
    /// plain groups never contain plain groups.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rack_members: Vec<u64>,
}

/// One entry of a group's ordered membership. Track members live in
/// `ProjectTrackGroup::members` and rack members in
/// `ProjectTrackGroup::rack_members`; `group_members_ordered` interleaves them
/// into the order the mixer draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupMember {
    /// A member track, by index (as `members` stores it).
    Track(usize),
    /// A child rack, by stable `GroupId` (as `rack_members` stores it).
    Rack(u64),
}

/// A group's membership in render order: track members sit at their track
/// index and each child rack sits at its own lowest member track, so a rack
/// occupies exactly one slot in the parent's block. Racks that have claimed no
/// track yet (lazy pads) sort last, mirroring the grid's empty-rack handling.
pub fn group_members_ordered(
    group: &ProjectTrackGroup,
    groups: &[ProjectTrackGroup],
) -> Vec<GroupMember> {
    let mut entries: Vec<(usize, GroupMember)> = group
        .members
        .iter()
        .map(|&track| (track, GroupMember::Track(track)))
        .collect();
    for &rack_id in &group.rack_members {
        let Some(rack) = groups.iter().find(|group| group.id == rack_id) else {
            continue;
        };
        let anchor = rack.members.iter().copied().min().unwrap_or(usize::MAX);
        entries.push((anchor, GroupMember::Rack(rack_id)));
    }
    entries.sort_by_key(|(anchor, _)| *anchor);
    entries.into_iter().map(|(_, member)| member).collect()
}

/// Drops nesting that breaks the rule "plain groups may contain tracks and
/// racks; racks contain only member tracks; plain groups never contain plain
/// groups; a rack belongs to at most one parent group". Returns true when
/// anything had to be repaired. Called on load, where a hand-edited or
/// future-versioned file can carry anything.
pub fn sanitize_group_nesting(groups: &mut [ProjectTrackGroup]) -> bool {
    let rack_ids: Vec<u64> = groups
        .iter()
        .filter(|group| group.is_rack())
        .map(|group| group.id)
        .collect();
    let mut claimed: Vec<u64> = Vec::new();
    let mut repaired = false;
    for index in 0..groups.len() {
        if groups[index].rack_members.is_empty() {
            continue;
        }
        // Racks hold only tracks, so any child on a rack is bogus.
        if groups[index].is_rack() {
            groups[index].rack_members.clear();
            repaired = true;
            continue;
        }
        let own_id = groups[index].id;
        let before = groups[index].rack_members.len();
        let mut kept = Vec::with_capacity(before);
        for child in std::mem::take(&mut groups[index].rack_members) {
            // A child must be a real rack, not this group, and unclaimed.
            if child != own_id && rack_ids.contains(&child) && !claimed.contains(&child) {
                claimed.push(child);
                kept.push(child);
            }
        }
        repaired |= kept.len() != before;
        groups[index].rack_members = kept;
    }
    repaired
}

/// Resets any bus output that dangles, points at itself, or closes a cycle
/// back to `Mix`. The nesting rule already bounds the chain at rack bus →
/// group bus → mix, but a file is not a proof, so load validates anyway
/// (docs/drum-rack-v2-spec.md, "Racks inside track groups"). Returns true when
/// anything had to be repaired.
pub fn sanitize_bus_outputs(buses: &mut [ProjectBusChannel]) -> bool {
    let ids: Vec<u64> = buses.iter().map(|bus| bus.id).collect();
    let mut repaired = false;
    for index in 0..buses.len() {
        let Some(destination) = buses[index].output.destination() else {
            continue;
        };
        let dangling = !ids.contains(&destination);
        if dangling || destination == buses[index].id {
            buses[index].output = BusOutput::Mix;
            repaired = true;
            continue;
        }
        // Walk the chain from this bus; a revisit means the edge closes a loop.
        let mut seen = vec![buses[index].id];
        let mut cursor = destination;
        let cyclic = loop {
            if seen.contains(&cursor) {
                break true;
            }
            seen.push(cursor);
            let Some(next) = buses
                .iter()
                .find(|bus| bus.id == cursor)
                .and_then(|bus| bus.output.destination())
            else {
                break false;
            };
            cursor = next;
        };
        if cyclic {
            buses[index].output = BusOutput::Mix;
            repaired = true;
        }
    }
    repaired
}

impl ProjectTrackGroup {
    /// A rack group is a drum rack; a plain group is an ordinary mixer group.
    pub fn is_rack(&self) -> bool {
        self.rack.is_some()
    }

    /// Track index the pad answering `pad_note` plays, when this group is a
    /// rack with such a pad. This is the whole of live pad routing
    /// (docs/drum-rack-v2-spec.md, "Trigger routing"): a note with no matching
    /// pad — or on a plain group — resolves to nothing and is ignored.
    pub fn rack_pad_track(&self, pad_note: i32) -> Option<usize> {
        let rack = self.rack.as_ref()?;
        let pad = rack.pads.get(rack.pad_index_for_note(pad_note)?)?;
        self.members.get(pad.member).copied()
    }

    /// The index (in the pad map) of the pad member track `track` backs,
    /// when this group is a rack with one: [`Self::rack_pad_track`]'s
    /// inverse.
    pub fn rack_pad_index_of_track(&self, track: usize) -> Option<usize> {
        let rack = self.rack.as_ref()?;
        let member = self.members.iter().position(|member| *member == track)?;
        rack.pads
            .iter()
            .position(|pad| pad.member == member && pad.is_plain())
    }

    /// Track and variant the pad answering `pad_note` plays: the live pad
    /// route with the variant the hit must carry (0 = plain pad).
    pub fn rack_pad_target(&self, pad_note: i32) -> Option<(usize, u32)> {
        let rack = self.rack.as_ref()?;
        let pad = rack.pads.get(rack.pad_index_for_note(pad_note)?)?;
        Some((self.members.get(pad.member).copied()?, pad.variant))
    }
}

/// The position (in `groups`) of the plain group drawing rack `rack_id`
/// inside its block (its `rack_members`), if any.
pub fn rack_parent(groups: &[ProjectTrackGroup], rack_id: u64) -> Option<usize> {
    groups
        .iter()
        .position(|group| group.rack_members.contains(&rack_id))
}

/// The drum-rack layer over a track group: an ordered pad map plus per-pad
/// choke groups. Pads address members by *position in `group.members`*, which
/// is why they survive track reindex-on-delete without carrying track ids.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectRackConfig {
    /// Ordered pads; the pad grid position is the index.
    pub pads: Vec<ProjectRackPad>,
    /// Parallel to `pads`: the choke group each pad belongs to, if any.
    #[serde(default)]
    pub choke_groups: Vec<Option<u8>>,
    /// Graph sequencers this rack owns (`docs/rack-clips-and-break-kits-spec.md`
    /// §5): their routes are member indices and their instances are namespaced
    /// by this rack, so the pair travels together.
    #[serde(default)]
    pub sequencers: Vec<ProjectRackSequencer>,
    /// Ordered clip bank (rack-clips spec 3). Empty = LEGACY rack: the launch
    /// composition step is skipped and its members' data stays in the project
    /// scenes exactly as before v13.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<ProjectRackClip>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub next_clip_id: RackClipId,
    /// Which project pool groove the rack plays through (docs/rack-groove-
    /// spec.md), and how much of it.
    #[serde(default, skip_serializing_if = "RackGrooveSettings::is_default")]
    pub groove: RackGrooveSettings,
    /// Clips that play their OWN groove instead of `groove` (the rack
    /// default), keyed by clip id. A clip with no entry follows the rack.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clip_grooves: Vec<RackClipGroove>,
}

/// One clip's own groove settings (see `ProjectRackConfig::clip_grooves`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RackClipGroove {
    pub clip: RackClipId,
    pub settings: RackGrooveSettings,
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Stable identity of one rack clip within its rack's bank.
pub type RackClipId = u64;

/// One clip in a rack's bank: the rack-scoped slice of what a project scene
/// holds (rack-clips spec 3).
///
/// `members` is positional over `group.members` and its length is the
/// invariant the join/leave funnels maintain; `true` means that member sounds
/// in this clip. The member LANES themselves ride in `pattern`, one
/// `ProjectPattern` holding only the sounding members' lanes (`lane_tracks`;
/// files before version 17 spell out every track) -- the same wire form take
/// chunks use, so clip content reuses the scene pattern conversion and
/// load-time sample resolution unchanged.
#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectRackClip {
    pub id: RackClipId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[f32; 3]>,
    pub members: Vec<bool>,
    pub pattern: ProjectPattern,
    /// The rack-owned sequencer overrides, routes still MEMBER-relative.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graph_overrides: Vec<ProjectGraphOverrides>,
    /// The `:document` slots of the rack's kind instances in this clip
    /// (docs/jaki-kind-spec.md §3), slot name -> value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scene_slots: BTreeMap<String, crate::process::ProcessLiteral>,
    /// Reserved for the per-clip rack bus chain snapshot (spec 10 open
    /// question). Round-trips; nothing applies it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus_chain: Option<ProjectKitBusChain>,
}

// `ProjectPattern` (and the kit bus chain) predate `Debug`/`PartialEq`, and
// deriving them there would cascade through a dozen wire types for no gain.
// A clip's identity for both purposes is its serialized form.
impl std::fmt::Debug for ProjectRackClip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectRackClip")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("members", &self.members)
            .finish_non_exhaustive()
    }
}

impl PartialEq for ProjectRackClip {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.color == other.color
            && self.members == other.members
            && serde_json::to_vec(self).ok() == serde_json::to_vec(other).ok()
    }
}

/// One graph `def-sequencer` instance a drum rack owns. `source` is the Lisp
/// form the host evaluates under the rack owner to bring the instance back on
/// project open: `(load "content/scripts/...")` for a project script,
/// `(import author.package)` for a package module, or the script text itself
/// when neither applies. Empty when the instance was moved into the rack from
/// a project-owned script whose origin was unknown; such an instance does not
/// come back by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRackSequencer {
    pub sequencer_id: u64,
    pub sequencer_name: String,
    #[serde(default)]
    pub source: String,
}

/// Who owns an instance of a kind (instance-kinds spec §5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectInstanceOwner {
    #[default]
    Project,
    /// A drum rack, by stable group id: the instance's routes are member
    /// indices, exactly like a rack-owned graph sequencer.
    Rack(u64),
}

impl ProjectInstanceOwner {
    pub fn rack(self) -> Option<u64> {
        match self {
            Self::Project => None,
            Self::Rack(group_id) => Some(group_id),
        }
    }
}

/// One host-owned instance of a package-defined kind (instance-kinds spec
/// §5). `id` is host-assigned, stable within the project, and IS the id its
/// sequencer publishes under, so graph overrides key on it directly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInstance {
    pub id: u64,
    /// `<package name>:<kind name>`, never a module path.
    pub kind: String,
    #[serde(default)]
    pub owner: ProjectInstanceOwner,
    #[serde(default)]
    pub label: String,
}

/// Every instance in the project, whatever owns it, in creation order, plus
/// the id allocator. One flat list: rack-owned instances carry
/// `ProjectInstanceOwner::Rack` rather than living in the rack config, so
/// create/delete/duplicate/rename/move are one kind of edit.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProjectInstances {
    #[serde(default)]
    pub list: Vec<ProjectInstance>,
    /// Next id to try. Allocation skips ids already in use by an instance, a
    /// published sequencer, or any scene's graph overrides.
    #[serde(default)]
    pub next_id: u64,
    /// Host bookkeeping, never saved: bumped on every change so the UI can
    /// re-sync its instance records.
    #[serde(skip)]
    pub revision: u64,
    /// Host bookkeeping, never saved: bumped when the whole list is replaced
    /// (project open / new project). The UI drops every live record when it
    /// moves, so view state never carries from one project into the next
    /// (spec §2: view state is not saved in v1).
    #[serde(skip)]
    pub generation: u64,
    /// Engine resources an instance owns beyond its `:sequencer` slot
    /// (spores-spec §5.5): tracks and buses deleting the instance removes
    /// with it, in the same undo step. Keyed by instance id; saved.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub owned: BTreeMap<u64, ProjectInstanceResources>,
    /// The slice voice pool and its combos (docs/voice-pool-spec.md):
    /// structure edited, undone and saved with the instances, since an
    /// instance usually owns the pool's tracks and the combos' buses.
    #[serde(default, skip_serializing_if = "ProjectVoicePool::is_empty")]
    pub voice_pool: ProjectVoicePool,
}

/// The project's slice voice pool: hidden audio tracks handed out to the
/// chops of combos, and the combos with their submix buses. Which voice
/// plays what is playback state and not saved. Each combo's strips, and the
/// chops and combos saved as values (docs/combo-values-spec.md), are.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectVoicePool {
    /// The pool's audio tracks (stable `TrackId`s), in voice order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voices: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub combos: Vec<ProjectCombo>,
    /// Next combo id to hand out (ids are never reused).
    #[serde(default)]
    pub next_combo_id: u64,
    /// "quietest" to steal the quietest one-shot; anything else, the oldest.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub steal: String,
    /// The chops and combos saved as values, and their names.
    #[serde(default, skip_serializing_if = "crate::combo_values::ComboLibrary::is_empty")]
    pub values: crate::combo_values::ComboLibrary,
}

impl ProjectVoicePool {
    pub fn is_empty(&self) -> bool {
        self.voices.is_empty()
            && self.combos.is_empty()
            && self.next_combo_id == 0
            && self.steal.is_empty()
            && self.values.is_empty()
    }
}

/// A combo: chops that play together through one submix bus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectCombo {
    pub id: u64,
    pub name: String,
    /// The `BusId` of its submix bus.
    pub bus: u64,
    /// The strips set on its chops (`combo-voice-set!` from the UI, a
    /// recall), by voice key. A chop with none has the default strip.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strips: Vec<ProjectComboStrip>,
    /// The saved value it was last recalled from or saved as: a reference
    /// (a name, or `#hash`), never a copy of the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// The saved strip of one chop of a combo.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectComboStrip {
    pub voice: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mute: bool,
    /// Fader position 0..1.
    pub level: f32,
}

/// Tracks (stable `TrackId`s) and buses (`BusId`s) one instance owns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInstanceResources {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buses: Vec<u64>,
}

impl ProjectInstanceResources {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty() && self.buses.is_empty()
    }
}

impl PartialEq for ProjectInstances {
    fn eq(&self, other: &Self) -> bool {
        self.list == other.list
            && self.next_id == other.next_id
            && self.owned == other.owned
            && self.voice_pool == other.voice_pool
    }
}

impl ProjectInstances {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Nothing to save: no instance, and no id ever handed out. Once an id
    /// was, `next_id` is saved even with an empty list, so a reload never
    /// hands a deleted instance's id out again.
    pub fn is_unused(&self) -> bool {
        self.list.is_empty() && self.next_id <= 1 && self.owned.is_empty() && self.voice_pool.is_empty()
    }

    pub fn get(&self, id: u64) -> Option<&ProjectInstance> {
        self.list.iter().find(|instance| instance.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut ProjectInstance> {
        self.list.iter_mut().find(|instance| instance.id == id)
    }

    pub fn contains(&self, id: u64) -> bool {
        self.get(id).is_some()
    }
}

/// One pad: the MIDI note it answers to and the member track backing it.
/// A member has exactly one *plain* pad (`variant == 0`) and any number of
/// *variant* pads that play it with saved parameter values on top
/// (docs/rack-pad-variants-spec.md).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectRackPad {
    /// MIDI note this pad answers to. Unique within a rack.
    pub pad_note: i32,
    /// Index into `ProjectTrackGroup::members`.
    pub member: usize,
    /// Explicit drum role (docs/rack-groove-spec.md, "Pad roles"); `None`
    /// means "Standard": the role the standard layout infers from `pad_note`.
    /// It travels with the pad, so a note move or swap keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<PadRole>,
    /// 0 = the member's plain pad; 1.. = a variant, unique per member. Steps
    /// reference a variant by this id (`StepParam::Variant`), never by note,
    /// so moving the pad keeps its steps.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub variant: u32,
    /// Display name of a variant ("tight"); `None` shows the pad note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Instrument param name -> value (the param's own units) this pad
    /// layers over the patch. Keyed by name so values survive param
    /// reordering; a name the instrument lacks is kept but ignored.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, f32>,
    /// 1-based ordinal of this pad within its member's chop layout
    /// (docs/rack-pad-variants-spec.md §11): the pad was laid by "Chop to
    /// pads" and a re-chop rewrites its `start`/`end`. `None` on a hand-made
    /// variant and on the plain pad. Unique per member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chop: Option<u16>,
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

impl ProjectRackPad {
    /// A plain pad with no explicit role.
    pub const fn new(pad_note: i32, member: usize) -> Self {
        Self {
            pad_note,
            member,
            role: None,
            variant: 0,
            name: None,
            values: BTreeMap::new(),
            chop: None,
        }
    }

    /// A variant pad of `member` with no values yet.
    pub const fn new_variant(pad_note: i32, member: usize, variant: u32) -> Self {
        Self {
            pad_note,
            member,
            role: None,
            variant,
            name: None,
            values: BTreeMap::new(),
            chop: None,
        }
    }

    /// The member's plain pad (as opposed to a variant).
    pub fn is_plain(&self) -> bool {
        self.variant == 0
    }

    /// The explicit role, else the standard layout's for `pad_note`.
    pub fn effective_role(&self) -> Option<PadRole> {
        PadRole::effective(self.role, self.pad_note)
    }
}

impl ProjectRackConfig {
    /// The groove settings clip `clip` plays: its own, else the rack's.
    /// `None` (no clip, or a legacy rack) is the rack's.
    pub fn groove_for_clip(&self, clip: Option<RackClipId>) -> &RackGrooveSettings {
        clip.and_then(|clip| self.clip_groove(clip))
            .unwrap_or(&self.groove)
    }

    /// Whether the rack plays pool groove `id` anywhere: as its own default
    /// or as one of its clips' own grooves.
    pub fn plays_groove(&self, id: GrooveId) -> bool {
        self.groove.active == Some(id)
            || self
                .clip_grooves
                .iter()
                .any(|own| own.settings.active == Some(id))
    }

    /// Clip `clip`'s own groove, if it has one.
    pub fn clip_groove(&self, clip: RackClipId) -> Option<&RackGrooveSettings> {
        self.clip_grooves
            .iter()
            .find(|entry| entry.clip == clip)
            .map(|entry| &entry.settings)
    }

    /// The settings an edit aimed at clip `clip` changes. Grooves are per
    /// clip: a clip that still follows the rack gets its own groove first
    /// (a copy of the rack's), so editing one clip never changes another.
    /// `None` (a rack without clips) edits the rack's own groove, which
    /// "Apply to All Clips" also sets.
    pub fn groove_target_mut(&mut self, clip: Option<RackClipId>) -> &mut RackGrooveSettings {
        let Some(clip) = clip else {
            return &mut self.groove;
        };
        let index = match self.clip_grooves.iter().position(|entry| entry.clip == clip) {
            Some(index) => index,
            None => {
                let settings = self.groove.clone();
                self.clip_grooves.push(RackClipGroove { clip, settings });
                self.clip_grooves.len() - 1
            }
        };
        &mut self.clip_grooves[index].settings
    }

    /// Every groove setting the rack holds: the rack's, then each clip's.
    pub fn all_groove_settings_mut(&mut self) -> impl Iterator<Item = &mut RackGrooveSettings> {
        std::iter::once(&mut self.groove)
            .chain(self.clip_grooves.iter_mut().map(|entry| &mut entry.settings))
    }

    pub fn pad_index_for_note(&self, pad_note: i32) -> Option<usize> {
        self.pads.iter().position(|pad| pad.pad_note == pad_note)
    }

    /// The member's plain pad (variant 0). Variant pads are not the
    /// member's pad for routing, choke or arming purposes.
    pub fn pad_index_for_member(&self, member: usize) -> Option<usize> {
        self.pad_index_for_variant(member, 0)
    }

    /// The pad playing `member` with variant `variant` (0 = plain pad).
    pub fn pad_index_for_variant(&self, member: usize, variant: u32) -> Option<usize> {
        self.pads
            .iter()
            .position(|pad| pad.member == member && pad.variant == variant)
    }

    /// The member's variant pads (not its plain pad), in pad order.
    pub fn variant_pads_of(&self, member: usize) -> impl Iterator<Item = &ProjectRackPad> {
        self.pads
            .iter()
            .filter(move |pad| pad.member == member && !pad.is_plain())
    }

    /// The member's chop pads (§11), in chop order.
    pub fn chop_pads_of(&self, member: usize) -> Vec<&ProjectRackPad> {
        let mut pads: Vec<&ProjectRackPad> = self
            .pads
            .iter()
            .filter(|pad| pad.member == member && pad.chop.is_some())
            .collect();
        pads.sort_by_key(|pad| pad.chop);
        pads
    }

    /// The id a new variant of `member` gets: one past its highest, so an
    /// id is never handed out while a pad still holds it.
    pub fn next_variant_id(&self, member: usize) -> u32 {
        self.pads
            .iter()
            .filter(|pad| pad.member == member)
            .map(|pad| pad.variant)
            .max()
            .unwrap_or(0)
            + 1
    }

    /// Lowest pad note no pad answers to yet, or `None` once every note in the
    /// pad domain is mapped. This is what a member joining the rack without an explicit note
    /// claims, so members added by mixer drops stay reachable from the grid
    /// (docs/drum-rack-v2-spec.md, "Core model": a member with no pad is
    /// unplayable and invisible).
    pub fn next_free_pad_note(&self) -> Option<i32> {
        (DRUM_RACK_FIRST_PAD_NOTE..=DRUM_RACK_LAST_PAD_NOTE)
            .find(|note| self.pad_index_for_note(*note).is_none())
    }

    /// Repairs a rack whose members outnumber its pads — projects saved before
    /// every attach path mapped a pad — by giving each unmapped member the next
    /// free note, in member order. Returns how many pads it created.
    pub fn map_unmapped_members(&mut self, member_count: usize) -> usize {
        let mut created = 0;
        for member in 0..member_count {
            if self.pad_index_for_member(member).is_some() {
                continue;
            }
            let Some(pad_note) = self.next_free_pad_note() else {
                break;
            };
            self.push_pad(ProjectRackPad::new(pad_note, member));
            created += 1;
        }
        created
    }

    /// Choke group of the pad at `pad_index`, if it has one.
    pub fn choke_group(&self, pad_index: usize) -> Option<u8> {
        self.choke_groups.get(pad_index).copied().flatten()
    }

    /// Sets (or clears) a pad's choke group, growing the parallel vec as needed.
    pub fn set_choke_group(&mut self, pad_index: usize, choke: Option<u8>) {
        if pad_index >= self.pads.len() {
            return;
        }
        if self.choke_groups.len() < self.pads.len() {
            self.choke_groups.resize(self.pads.len(), None);
        }
        self.choke_groups[pad_index] = choke;
    }

    /// Appends a pad. Callers must have checked the invariants first
    /// (`sanitize` is the safety net, not the gate).
    pub fn push_pad(&mut self, pad: ProjectRackPad) {
        self.pads.push(pad);
        self.choke_groups.resize(self.pads.len(), None);
    }

    /// Drops the pad at `pad_index` along with its choke entry and its groove
    /// shares (the rack's and every clip's), so a pad that later takes the
    /// note starts at the full groove instead of inheriting a stale one.
    pub fn remove_pad(&mut self, pad_index: usize) -> Option<ProjectRackPad> {
        if pad_index >= self.pads.len() {
            return None;
        }
        if pad_index < self.choke_groups.len() {
            self.choke_groups.remove(pad_index);
        }
        let pad = self.pads.remove(pad_index);
        let removed_note = pad.pad_note;
        for settings in self.all_groove_settings_mut() {
            settings.retain_pad_notes(|note| note != removed_note);
        }
        Some(pad)
    }

    /// A member left `group.members` at `member_position`: drop its pads (the
    /// plain one and every variant) and shift every later pad's member index
    /// down to match the compacted `members` vec.
    pub fn remap_after_member_removed(&mut self, member_position: usize) {
        while let Some(pad_index) = self
            .pads
            .iter()
            .position(|pad| pad.member == member_position)
        {
            self.remove_pad(pad_index);
        }
        for pad in &mut self.pads {
            if pad.member > member_position {
                pad.member -= 1;
            }
        }
    }

    /// Enforces the rack invariants against a member count: pads point at live
    /// members, `pad_note` is inside the pad domain and unique, and
    /// `(member, variant)` is unique (one plain pad per member, any number of
    /// variants). Choke groups stay parallel to the surviving pads.
    ///
    /// The domain check migrates projects saved when pad notes spanned 0..127
    /// (before eseq-4b5.15 shrank the domain to C1..D#8): a pad at a note no
    /// page can render would be invisible and un-nudgeable forever, so it is
    /// *moved* to the next free in-domain note rather than dropped. Moving it
    /// in place is what keeps the parallel `choke_groups` entry attached to the
    /// pad: dropping it and letting `map_unmapped_members` re-land the member
    /// would silently reset the pad's choke group to `None`, so an open hat
    /// would stop choking its closed hat after a load. A pad only disappears
    /// when the rack has no free note left to move it to.
    pub fn sanitize(&mut self, member_count: usize) {
        self.choke_groups.resize(self.pads.len(), None);
        let mut seen_notes: Vec<i32> = Vec::with_capacity(self.pads.len());
        let mut seen_members: Vec<(usize, u32)> = Vec::with_capacity(self.pads.len());
        let mut keep: Vec<bool> = Vec::with_capacity(self.pads.len());
        // Parallel to the surviving pads: the pad sat outside the current pad
        // domain and needs a fresh in-domain note once the survivors are known.
        let mut needs_note: Vec<bool> = Vec::with_capacity(self.pads.len());
        for pad in &self.pads {
            let in_domain =
                (DRUM_RACK_FIRST_PAD_NOTE..=DRUM_RACK_LAST_PAD_NOTE).contains(&pad.pad_note);
            // Out-of-domain notes are about to be replaced, so they cannot
            // collide with anything; only in-domain notes must be unique.
            let valid = pad.member < member_count
                && !seen_members.contains(&(pad.member, pad.variant))
                && (!in_domain || !seen_notes.contains(&pad.pad_note));
            if valid {
                if in_domain {
                    seen_notes.push(pad.pad_note);
                }
                seen_members.push((pad.member, pad.variant));
            }
            keep.push(valid);
            needs_note.push(valid && !in_domain);
        }
        let mut index = 0;
        self.pads.retain(|_| {
            let keep_this = keep[index];
            index += 1;
            keep_this
        });
        let mut index = 0;
        self.choke_groups.retain(|_| {
            let keep_this = keep[index];
            index += 1;
            keep_this
        });
        let mut index = 0;
        needs_note.retain(|_| {
            let keep_this = keep[index];
            index += 1;
            keep_this
        });

        // Re-land the migrated pads, lowest free note first, carrying their
        // choke groups with them. A pad that finds no free note is dropped —
        // an unreachable note is worse than a missing pad.
        let mut orphans: Vec<usize> = Vec::new();
        for pad_index in 0..self.pads.len() {
            if !needs_note[pad_index] {
                continue;
            }
            match self.next_free_pad_note() {
                Some(pad_note) => self.pads[pad_index].pad_note = pad_note,
                None => orphans.push(pad_index),
            }
        }
        for pad_index in orphans.into_iter().rev() {
            self.remove_pad(pad_index);
        }

        // Chop marks (§11.3): only variants carry one and `(member, chop)`
        // is unique. A pad that breaks either keeps playing as a hand-made
        // variant; only the mark goes.
        let mut seen_chops: Vec<(usize, u16)> = Vec::new();
        for pad in &mut self.pads {
            let Some(chop) = pad.chop else { continue };
            if pad.is_plain() || chop == 0 || seen_chops.contains(&(pad.member, chop)) {
                pad.chop = None;
            } else {
                seen_chops.push((pad.member, chop));
            }
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProjectScratchState {
    #[serde(default)]
    pub buffer: String,
    /// Last source explicitly evaluated by the user. `None` denotes a legacy
    /// project where `buffer` was necessarily the evaluated source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluated_buffer: Option<String>,
    #[serde(default)]
    pub cursor_row: usize,
    #[serde(default)]
    pub cursor_col: usize,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectReverbState {
    pub size: f32,
    pub brightness: f32,
    pub replace: f32,
}

/// Where a bus's post-fader output lands. `Mix` is the historical (and only
/// pre-rack-v2) behaviour: straight to the master mix. `Bus(id)` chains this
/// bus into another one, which is how a drum rack joins a plain track group
/// (docs/drum-rack-v2-spec.md, "Racks inside track groups"). The output graph
/// must stay acyclic; `sanitize_bus_outputs` enforces that on load.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BusOutput {
    #[default]
    Mix,
    Bus(u64),
}

impl BusOutput {
    /// The bus this one feeds, or `None` when it feeds the master mix.
    pub fn destination(&self) -> Option<u64> {
        match self {
            BusOutput::Mix => None,
            BusOutput::Bus(id) => Some(*id),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectBusChannel {
    pub id: u64,
    pub name: String,
    #[serde(default = "default_track_volume")]
    pub volume: f32,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub solo: bool,
    #[serde(default, skip_serializing)]
    pub custom_effects: Vec<Option<String>>,
    #[serde(default)]
    pub effect_slots: Vec<ProjectEffectSlot>,
    /// Output destination. Absent in pre-rack-v2 files, which load as `Mix`
    /// and therefore route exactly as they did before.
    #[serde(default)]
    pub output: BusOutput,
}

pub fn default_project_buses() -> Vec<ProjectBusChannel> {
    vec![
        ProjectBusChannel {
            id: crate::sequencer::MIX_BUS_ID,
            name: "Mix".to_string(),
            volume: crate::mixer_volume::default_fader(),
            mute: false,
            solo: false,
            custom_effects: Vec::new(),
            effect_slots: Vec::new(),
            output: BusOutput::Mix,
        },
        ProjectBusChannel {
            id: crate::sequencer::DEFAULT_BUS_A_ID,
            name: "Bus A".to_string(),
            volume: crate::mixer_volume::default_fader(),
            mute: false,
            solo: false,
            custom_effects: Vec::new(),
            effect_slots: Vec::new(),
            output: BusOutput::Mix,
        },
        ProjectBusChannel {
            id: crate::sequencer::DEFAULT_BUS_B_ID,
            name: "Bus B".to_string(),
            volume: crate::mixer_volume::default_fader(),
            mute: false,
            solo: false,
            custom_effects: Vec::new(),
            effect_slots: Vec::new(),
            output: BusOutput::Mix,
        },
    ]
}

#[derive(Clone, Serialize)]
pub struct ProjectTrack {
    pub id: TrackId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub name_user_authored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<TrackColor>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub collapsed: bool,
    #[serde(flatten)]
    pub kind: ProjectTrackKind,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectTrackKind {
    Empty,
    Sampler {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sample_path: Option<String>,
    },
    Custom {
        instrument_name: String,
    },
    Modulator,
    Rack {
        #[serde(default)]
        routing: ProjectRackRouting,
        #[serde(default)]
        slots: Vec<ProjectRackTrackSlot>,
    },
    /// An audio track (docs/audio-tracks-spec.md). Its regions and sources
    /// are arrangement content (`ProjectArrangement::audio_lanes`).
    Audio,
}

#[derive(Deserialize)]
struct ProjectTrackWire {
    #[serde(default)]
    id: Option<TrackId>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    name_user_authored: bool,
    #[serde(default)]
    color: Option<TrackColor>,
    #[serde(default)]
    collapsed: bool,
    #[serde(flatten)]
    kind: ProjectTrackKind,
}

impl<'de> Deserialize<'de> for ProjectTrack {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ProjectTrackWire::deserialize(deserializer)?;
        let id = wire.id.unwrap_or(TrackId::MIN);
        if id.0 == 0 {
            return Err(D::Error::custom("stable track id 0 is reserved"));
        }
        Ok(Self {
            id,
            name: wire.name,
            name_user_authored: wire.name_user_authored,
            color: wire.color,
            collapsed: wire.collapsed,
            kind: wire.kind,
        })
    }
}

fn migrate_project_tracks(
    version: u32,
    tracks: Vec<ProjectTrackWire>,
) -> Result<Vec<ProjectTrack>, String> {
    if version < 3 {
        let registry = TrackRegistry::for_legacy_track_count(tracks.len())
            .map_err(|error| format!("could not assign legacy track ids: {error:?}"))?;
        return Ok(tracks
            .into_iter()
            .zip(registry.ids().iter().copied())
            .map(|(track, id)| ProjectTrack {
                id,
                name: track.name,
                name_user_authored: track.name_user_authored,
                color: track.color,
                collapsed: track.collapsed,
                kind: track.kind,
            })
            .collect());
    }

    let mut used = HashSet::with_capacity(tracks.len());
    for id in tracks.iter().filter_map(|track| track.id) {
        if id.0 == 0 {
            return Err("stable track id 0 is reserved".to_string());
        }
        if !used.insert(id) {
            return Err(format!("duplicate stable track id {}", id.0));
        }
    }
    let mut next_missing = 1u64;
    let mut migrated = Vec::with_capacity(tracks.len());
    for track in tracks {
        let id = match track.id {
            Some(id) => id,
            None => {
                if next_missing == 0 {
                    return Err("stable track id space is exhausted".to_string());
                }
                while used.contains(&TrackId(next_missing)) {
                    next_missing = next_missing
                        .checked_add(1)
                        .ok_or_else(|| "stable track id space is exhausted".to_string())?;
                }
                let id = TrackId(next_missing);
                used.insert(id);
                next_missing = next_missing.checked_add(1).unwrap_or(0);
                id
            }
        };
        migrated.push(ProjectTrack {
            id,
            name: track.name,
            name_user_authored: track.name_user_authored,
            color: track.color,
            collapsed: track.collapsed,
            kind: track.kind,
        });
    }
    TrackRegistry::from_ids(migrated.iter().map(|track| track.id))
        .map_err(|error| format!("invalid stable track ids: {error:?}"))?;
    Ok(migrated)
}

impl ProjectTrack {
    pub fn color(&self) -> Option<TrackColor> {
        self.color.map(TrackColor::clamped)
    }

    pub fn collapsed(&self) -> bool {
        self.collapsed
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectRackTrackSlot {
    pub instrument_type: ProjectInstrumentType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument_name: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectPattern {
    pub track_bits: Vec<[u64; TRACK_PATTERN_WORDS]>,
    #[serde(default)]
    pub neural_reset_bits: Vec<[u64; TRACK_PATTERN_WORDS]>,
    #[serde(
        serialize_with = "serialize_step_data",
        deserialize_with = "deserialize_step_data"
    )]
    pub step_data: Vec<Vec<[f32; NUM_PARAMS]>>,
    #[serde(serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub track_params: Vec<ProjectTrackParams>,
    #[serde(serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub effect_slots: Vec<Vec<ProjectEffectSlot>>,
    #[serde(default, serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub midi_fx_slots: Vec<Vec<ProjectEffectSlot>>,
    #[serde(
        default,
        skip_serializing_if = "sequencer_slots_are_empty",
        serialize_with = "lane_table::serialize",
        deserialize_with = "lane_table::deserialize"
    )]
    pub sequencer_slots: Vec<Vec<ProjectSequencerSlot>>,
    #[serde(serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub instrument_slots: Vec<ProjectEffectSlot>,
    pub instrument_base_note_offsets: Vec<f32>,
    #[serde(serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub track_sound_states: Vec<ProjectTrackSoundState>,
    #[serde(
        serialize_with = "serialize_chord_snapshots",
        deserialize_with = "deserialize_chord_snapshots"
    )]
    pub chord_snapshots: Vec<Vec<Vec<f32>>>,
    #[serde(
        default,
        serialize_with = "serialize_chord_snapshots",
        deserialize_with = "deserialize_chord_snapshots"
    )]
    pub chord_duration_snapshots: Vec<Vec<Vec<f32>>>,
    #[serde(
        default,
        serialize_with = "serialize_chord_snapshots",
        deserialize_with = "deserialize_chord_snapshots"
    )]
    pub chord_delay_snapshots: Vec<Vec<Vec<f32>>>,
    #[serde(
        serialize_with = "serialize_timebase_plock_snapshots",
        deserialize_with = "deserialize_timebase_plock_snapshots"
    )]
    pub timebase_plock_snapshots: Vec<Vec<Option<u32>>>,
    /// Per-track, per-bar transpose (Cirklon P3 bar XPOSE). Absent in files
    /// older than v12, which then load with every bar at 0. A pattern where
    /// no bar carries a transpose writes no key at all, so projects that
    /// never touch the feature keep the shape they had.
    #[serde(default, skip_serializing_if = "bar_transposes_are_all_zero")]
    pub bar_transpose_snapshots: Vec<Vec<f32>>,
    #[serde(
        default,
        serialize_with = "serialize_timebase_plock_snapshots",
        deserialize_with = "deserialize_timebase_plock_snapshots"
    )]
    pub swing_plock_snapshots: Vec<Vec<Option<u32>>>,
    #[serde(
        default,
        serialize_with = "serialize_timebase_plock_snapshots",
        deserialize_with = "deserialize_timebase_plock_snapshots"
    )]
    pub swing_resolution_plock_snapshots: Vec<Vec<Option<u32>>>,
    #[serde(default, serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub track_send_plock_snapshots: Vec<Vec<Vec<ProjectTrackSend>>>,
    #[serde(default)]
    pub bus_patterns: Vec<ProjectBusPatternSnapshot>,
    #[serde(default)]
    pub mod_connections: Vec<ProjectModConnection>,
    #[serde(default)]
    pub neural_networks: Vec<ProjectNeuralNetwork>,
    #[serde(default)]
    pub graph_overrides: Vec<ProjectGraphOverrides>,
    #[serde(default)]
    pub scene_slots: std::collections::BTreeMap<String, crate::process::ProcessLiteral>,
    pub instrument_types: Vec<ProjectInstrumentType>,
    #[serde(default)]
    pub instrument_run_modes: Vec<ProjectCustomInstrumentRunMode>,
    pub sample_paths: Vec<Option<String>>,
    pub sample_names: Vec<String>,
    #[serde(default, serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub rack_tracks: Vec<Option<ProjectRackTrackPattern>>,
    #[serde(default, serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub process_chains: Vec<crate::process::TrackProcessChain>,
    #[serde(default, serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub project_process_lane_overrides: Vec<crate::process::ProjectLaneOverrides>,
    #[serde(default)]
    pub project_process_chain: crate::process::TrackProcessChain,
    #[serde(default, serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub plock_variant_registries: Vec<PlockVariantRegistry>,
    #[serde(default, serialize_with = "lane_table::serialize", deserialize_with = "lane_table::deserialize")]
    pub key_lock_variant_registries: Vec<PlockVariantRegistry>,
    /// Empty for a full-width pattern. A compact one (a rack clip, orphan
    /// sound or take chunk) holds only these tracks' lanes, lane `i` being
    /// track `lane_tracks[i]`, in every per-track column;
    /// [`ProjectPattern::expand_compact`] widens it back on load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lane_tracks: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectModConnection {
    pub source_track: usize,
    /// Which mod output of the source; omitted for the first.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub source_output: usize,
    #[serde(default)]
    pub destination: Option<ProjectModDestination>,
    #[serde(default)]
    pub dest_track: Option<usize>,
    #[serde(default)]
    pub dest_input: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id")]
pub enum ProjectModDestination {
    Track(usize),
    Bus(u64),
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectTrackParams {
    pub gate: bool,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub swing: f32,
    #[serde(default = "default_swing_resolution")]
    pub swing_resolution: u8,
    pub num_steps: usize,
    /// The pattern's loop start (clip-edit-target spec §5.2); absent = 0.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub loop_start: usize,
    /// The pattern's loop end, separate from its length; absent = 0 (the
    /// loop runs to the length).
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub loop_end: usize,
    #[serde(default = "default_track_volume")]
    pub volume: f32,
    #[serde(default)]
    pub pan: f32,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub solo: bool,
    pub send: f32,
    #[serde(default)]
    pub output: ProjectTrackOutput,
    #[serde(default)]
    pub sends: Vec<ProjectTrackSend>,
    pub polyphonic: bool,
    #[serde(default = "default_max_polyphony")]
    pub max_polyphony: usize,
    pub timebase: u8,
    #[serde(default)]
    pub accumulator_idx: usize,
    #[serde(default)]
    pub script_accumulator_name: Option<String>,
    #[serde(default, skip_serializing)]
    pub midi_fx_chain: Vec<String>,
    #[serde(default = "default_midi_fx_position")]
    pub midi_fx_position: ProjectMidiFxPosition,
    #[serde(default = "default_accum_limit")]
    pub accum_limit: f32,
    #[serde(default)]
    pub accum_mode: u32,
    #[serde(default)]
    pub fts_scale: usize,
    /// Microtonal edits on `fts_scale`; omitted while untouched so projects
    /// that never open the scale editor serialize as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tuning: Option<ProjectTrackTuning>,
    #[serde(default)]
    pub mono_trigger: crate::sequencer::MonoTrigger,
    #[serde(default)]
    pub voice_priority: crate::sequencer::VoicePriority,
    #[serde(default)]
    pub mute_group: u8,
    #[serde(default = "default_true")]
    pub global_transpose: bool,
    /// Mod input roles + steps mode (docs/mod-input-roles-spec.md); omitted
    /// while every input is a plain modulator.
    #[serde(default, skip_serializing_if = "crate::sequencer::ModInputRoles::is_default")]
    pub mod_roles: crate::sequencer::ModInputRoles,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectTrackOutput {
    Mix,
    Bus { id: u64 },
    None,
}

impl Default for ProjectTrackOutput {
    fn default() -> Self {
        Self::Mix
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectTrackSend {
    pub destination: u64,
    pub amount: f32,
}

#[derive(Clone, Default)]
pub struct ProjectEffectSlot {
    pub num_params: u32,
    pub defaults: Vec<f32>,
    pub plocks: StepLockRows<f32>,
    pub plock_param_ids: StepLockRows<ParamNodeId>,
    pub key_locks: std::collections::BTreeMap<u8, Vec<Option<f32>>>,
    pub key_lock_param_ids: std::collections::BTreeMap<u8, Vec<Option<ParamNodeId>>>,
    pub tensor_params: Vec<TensorParamSnapshot>,
    pub param_node_indices: Vec<u32>,
    pub param_node_spans: Vec<u32>,
    /// Host-managed effect source references that are not numeric parameters.
    pub ir: Option<String>,
    pub table: Option<String>,
    pub sampler_slice_edits: Option<crate::analysis::SamplerSliceEdits>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProjectTrackSoundState {
    pub loaded_preset: Option<String>,
    pub dirty: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectInstrumentType {
    Empty,
    Sampler,
    Custom,
    Modulator,
    Rack,
}

/// Serialized rack routing. `ByPitch` was the v1 drum rack, which is now a
/// track group (`docs/drum-rack-v2-spec.md`); the variant is kept only so
/// projects written before the cleanup still deserialize, and it loads as a
/// plain `Broadcast` rack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRackRouting {
    #[default]
    Broadcast,
    ByPitch,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectRackTrackPattern {
    #[serde(default)]
    pub routing: ProjectRackRouting,
    #[serde(default)]
    pub slots: Vec<ProjectRackSlotPattern>,
    #[serde(default = "default_project_rack_macros")]
    pub macros: Vec<ProjectRackMacro>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectRackMacro {
    pub id: u8,
    pub name: String,
    #[serde(default)]
    pub value: f32,
    #[serde(default)]
    pub mappings: Vec<ProjectRackMacroMapping>,
    #[serde(default)]
    pub plocks: Vec<Option<f32>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectRackMacroMapping {
    pub target: ProjectRackMacroTarget,
    pub range_min: f32,
    pub range_max: f32,
    #[serde(default)]
    pub curve: ProjectRackMacroCurve,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProjectRackMacroTarget {
    SlotParam {
        slot: usize,
        param: String,
    },
    SlotInstrumentParam {
        slot: usize,
        param: String,
        param_index: usize,
    },
    SlotEffectParam {
        slot: usize,
        effect_slot: usize,
        param: String,
        param_index: usize,
    },
    SequencerParam {
        seq_slot: usize,
        param: String,
        param_index: usize,
    },
}

fn default_sequencer_slot_enabled() -> bool {
    true
}

fn sequencer_slots_are_empty(lanes: &[Vec<ProjectSequencerSlot>]) -> bool {
    lanes.iter().all(Vec::is_empty)
}

/// Persisted pre-instrument sequencer slot (`docs/sequencer-devices-spec.md`).
#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectSequencerSlot {
    pub kind: crate::sequencer::SequencerDeviceKind,
    #[serde(default)]
    pub mode: crate::sequencer::SequencerChainMode,
    #[serde(default)]
    pub quantize: crate::sequencer::SequencerPitchQuantize,
    #[serde(default)]
    pub reset_mode: crate::sequencer::SequencerResetMode,
    #[serde(default = "default_sequencer_slot_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_routes: Vec<crate::sequencer::SequencerOutputRoute>,
    pub params: ProjectEffectSlot,
}

impl From<&crate::sequencer::SequencerSlotSnapshot> for ProjectSequencerSlot {
    fn from(slot: &crate::sequencer::SequencerSlotSnapshot) -> Self {
        Self {
            kind: slot.kind.clone(),
            mode: slot.mode,
            quantize: slot.quantize,
            reset_mode: slot.reset_mode,
            enabled: slot.enabled,
            output_routes: slot.output_routes.clone(),
            params: ProjectEffectSlot::from(&slot.params),
        }
    }
}

impl ProjectSequencerSlot {
    /// Convert to a runtime slot snapshot before its compiled descriptor is
    /// hydrated by the app loader (preserves persisted routes and params).
    pub fn into_snapshot_placeholder(self) -> crate::sequencer::SequencerSlotSnapshot {
        let descriptor = crate::effects::EffectDescriptor::from_lisp_manifest(
            self.kind.display_name(),
            &[],
            0,
            0,
            None,
        );
        let params = self.params.into_snapshot_with_node_id(0);
        crate::sequencer::SequencerSlotSnapshot {
            id: crate::sequencer::next_sequencer_slot_id(),
            kind: self.kind,
            mode: self.mode,
            quantize: self.quantize,
            reset_mode: self.reset_mode,
            enabled: self.enabled,
            output_routes: self.output_routes,
            params,
            descriptor,
        }
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRackMacroCurve {
    #[default]
    Linear,
    Exp,
    Log,
}

pub(crate) fn default_project_rack_macros() -> Vec<ProjectRackMacro> {
    (0..crate::sequencer::RACK_MACRO_COUNT)
        .map(|id| ProjectRackMacro {
            id: id as u8,
            name: format!("Macro {}", id + 1),
            value: 0.0,
            mappings: Vec::new(),
            plocks: vec![None; crate::sequencer::MAX_STEPS],
        })
        .collect()
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ProjectRackSlotPattern {
    /// Stable slot id (docs/rig-spec.md §3.2), shared by the slot in every
    /// pattern of its track and named by `ProjectFile::scene_slot_enable`.
    /// Absent (0) in files below v18; the loader assigns ids by position.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub id: u64,
    pub instrument_type: ProjectInstrumentType,
    #[serde(default)]
    pub instrument_run_mode: ProjectCustomInstrumentRunMode,
    #[serde(default)]
    pub instrument_base_note_offset: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choke_group: Option<u8>,
    #[serde(default = "default_rack_slot_gain")]
    pub gain: f32,
    #[serde(default)]
    pub pan: f32,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub solo: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_polyphony")]
    pub max_polyphony: usize,
    #[serde(default)]
    pub param_plocks: Vec<Vec<Option<f32>>>,
    #[serde(default)]
    pub instrument_slot: ProjectEffectSlot,
    #[serde(default)]
    pub effect_slots: Vec<ProjectEffectSlot>,
    #[serde(default)]
    pub custom_effects: Vec<Option<String>>,
    #[serde(default)]
    pub track_sound_state: ProjectTrackSoundState,
    #[serde(default)]
    pub sample_path: Option<String>,
    #[serde(default)]
    pub sample_name: Option<String>,
}

fn default_rack_slot_gain() -> f32 {
    1.0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectCustomInstrumentRunMode {
    #[default]
    Instrument,
    FreePatch,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectMidiFxPosition {
    PreAccumulator,
    PostAccumulator,
}

fn default_midi_fx_position() -> ProjectMidiFxPosition {
    ProjectMidiFxPosition::PostAccumulator
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProjectBusPatternSnapshot {
    pub id: u64,
    #[serde(default)]
    pub output: BusOutput,
    #[serde(default)]
    pub effect_slots: Vec<ProjectEffectSlot>,
}

/// The fields of a [`ProjectPattern`] that are not per-track columns.
struct PatternWide {
    bus_patterns: Vec<ProjectBusPatternSnapshot>,
    mod_connections: Vec<ProjectModConnection>,
    neural_networks: Vec<ProjectNeuralNetwork>,
    graph_overrides: Vec<ProjectGraphOverrides>,
    scene_slots: std::collections::BTreeMap<String, crate::process::ProcessLiteral>,
    project_process_chain: crate::process::TrackProcessChain,
}

impl ProjectPattern {
    /// The default pattern `num_tracks` wide.
    pub fn default_width(num_tracks: usize) -> Self {
        Self::from_snapshot(
            &PatternSnapshot::new_default(num_tracks, &[]),
            vec![None; num_tracks],
            vec![String::new(); num_tracks],
            Vec::new(),
        )
    }

    /// Lift a compact pattern into a full-width one: per-track column entry
    /// `lane` lands on track `lane_to_track[lane]` (`None` drops it), every
    /// other track keeps the default lane. Pattern-wide fields are left at
    /// their defaults.
    ///
    /// The base is a full-width default pattern, which is what guarantees
    /// every per-track vector is exactly `num_tracks` long: the loader
    /// consumes several of them verbatim, so a short one would yield a short
    /// snapshot.
    pub fn expand_lanes(self, lane_to_track: &[Option<usize>], num_tracks: usize) -> Self {
        self.widen(lane_to_track, num_tracks).0
    }

    /// [`Self::expand_lanes`] from a borrowed pattern: only the lanes
    /// `lane_to_track` places are cloned (controlled import reads a few
    /// tracks out of a wide source pattern, docs/rig-spec.md §8).
    pub fn lanes_to(&self, lane_to_track: &[Option<usize>], num_tracks: usize) -> Self {
        let Self {
            track_bits,
            neural_reset_bits,
            step_data,
            track_params,
            effect_slots,
            midi_fx_slots,
            sequencer_slots,
            instrument_slots,
            instrument_base_note_offsets,
            track_sound_states,
            chord_snapshots,
            chord_duration_snapshots,
            chord_delay_snapshots,
            timebase_plock_snapshots,
            bar_transpose_snapshots,
            swing_plock_snapshots,
            swing_resolution_plock_snapshots,
            track_send_plock_snapshots,
            bus_patterns: _,
            mod_connections: _,
            neural_networks: _,
            graph_overrides: _,
            scene_slots: _,
            instrument_types,
            instrument_run_modes,
            sample_paths,
            sample_names,
            rack_tracks,
            process_chains,
            project_process_lane_overrides,
            project_process_chain: _,
            plock_variant_registries,
            key_lock_variant_registries,
            lane_tracks: _,
        } = self;
        let mut full = Self::default_width(num_tracks);
        macro_rules! place {
            ($($field:ident),* $(,)?) => {$(
                for (lane, track) in lane_to_track.iter().enumerate() {
                    let (Some(track), Some(value)) = (track, $field.get(lane)) else {
                        continue;
                    };
                    if let Some(slot) = full.$field.get_mut(*track) {
                        *slot = value.clone();
                    }
                }
            )*};
        }
        place!(
            track_bits,
            neural_reset_bits,
            step_data,
            track_params,
            effect_slots,
            midi_fx_slots,
            sequencer_slots,
            instrument_slots,
            instrument_base_note_offsets,
            track_sound_states,
            chord_snapshots,
            chord_duration_snapshots,
            chord_delay_snapshots,
            timebase_plock_snapshots,
            bar_transpose_snapshots,
            swing_plock_snapshots,
            swing_resolution_plock_snapshots,
            track_send_plock_snapshots,
            instrument_types,
            instrument_run_modes,
            sample_paths,
            sample_names,
            rack_tracks,
            process_chains,
            project_process_lane_overrides,
            plock_variant_registries,
            key_lock_variant_registries,
        );
        full
    }

    /// Widen a pattern written with [`Self::lane_tracks`] to `num_tracks`,
    /// keeping its pattern-wide fields; a full-width pattern is unchanged.
    pub fn expand_compact(&mut self, num_tracks: usize) {
        if self.lane_tracks.is_empty() {
            return;
        }
        let lane_to_track: Vec<Option<usize>> =
            std::mem::take(&mut self.lane_tracks).into_iter().map(Some).collect();
        let compact = std::mem::replace(self, Self::default_width(0));
        let (mut full, wide) = compact.widen(&lane_to_track, num_tracks);
        full.bus_patterns = wide.bus_patterns;
        full.mod_connections = wide.mod_connections;
        full.neural_networks = wide.neural_networks;
        full.graph_overrides = wide.graph_overrides;
        full.scene_slots = wide.scene_slots;
        full.project_process_chain = wide.project_process_chain;
        *self = full;
    }

    /// [`Self::expand_lanes`], also handing back the pattern-wide fields.
    /// The destructure is exhaustive so a new per-track column cannot be
    /// left out of the widening silently.
    fn widen(self, lane_to_track: &[Option<usize>], num_tracks: usize) -> (Self, PatternWide) {
        let Self {
            track_bits,
            neural_reset_bits,
            step_data,
            track_params,
            effect_slots,
            midi_fx_slots,
            sequencer_slots,
            instrument_slots,
            instrument_base_note_offsets,
            track_sound_states,
            chord_snapshots,
            chord_duration_snapshots,
            chord_delay_snapshots,
            timebase_plock_snapshots,
            bar_transpose_snapshots,
            swing_plock_snapshots,
            swing_resolution_plock_snapshots,
            track_send_plock_snapshots,
            bus_patterns,
            mod_connections,
            neural_networks,
            graph_overrides,
            scene_slots,
            instrument_types,
            instrument_run_modes,
            sample_paths,
            sample_names,
            rack_tracks,
            process_chains,
            project_process_lane_overrides,
            project_process_chain,
            plock_variant_registries,
            key_lock_variant_registries,
            lane_tracks: _,
        } = self;
        let mut full = Self::default_width(num_tracks);
        macro_rules! place {
            ($($field:ident),* $(,)?) => {$(
                for (lane, value) in $field.into_iter().enumerate() {
                    let Some(Some(track)) = lane_to_track.get(lane) else {
                        continue;
                    };
                    if let Some(slot) = full.$field.get_mut(*track) {
                        *slot = value;
                    }
                }
            )*};
        }
        place!(
            track_bits,
            neural_reset_bits,
            step_data,
            track_params,
            effect_slots,
            midi_fx_slots,
            sequencer_slots,
            instrument_slots,
            instrument_base_note_offsets,
            track_sound_states,
            chord_snapshots,
            chord_duration_snapshots,
            chord_delay_snapshots,
            timebase_plock_snapshots,
            bar_transpose_snapshots,
            swing_plock_snapshots,
            swing_resolution_plock_snapshots,
            track_send_plock_snapshots,
            instrument_types,
            instrument_run_modes,
            sample_paths,
            sample_names,
            rack_tracks,
            process_chains,
            project_process_lane_overrides,
            plock_variant_registries,
            key_lock_variant_registries,
        );
        let wide = PatternWide {
            bus_patterns,
            mod_connections,
            neural_networks,
            graph_overrides,
            scene_slots,
            project_process_chain,
        };
        (full, wide)
    }

    pub fn from_snapshot(
        snapshot: &PatternSnapshot,
        sample_paths: Vec<Option<String>>,
        sample_names: Vec<String>,
        bus_patterns: Vec<ProjectBusPatternSnapshot>,
    ) -> Self {
        Self {
            track_bits: snapshot.track_bits.clone(),
            neural_reset_bits: snapshot.neural_reset_bits.clone(),
            step_data: snapshot.step_data.clone(),
            track_params: snapshot
                .track_params
                .iter()
                .cloned()
                .map(ProjectTrackParams::from)
                .collect(),
            effect_slots: snapshot
                .effect_slots
                .iter()
                .map(|slots| slots.iter().map(ProjectEffectSlot::from).collect())
                .collect(),
            midi_fx_slots: snapshot
                .midi_fx_slots
                .iter()
                .map(|slots| slots.iter().map(ProjectEffectSlot::from).collect())
                .collect(),
            sequencer_slots: snapshot
                .sequencer_slots
                .iter()
                .map(|slots| slots.iter().map(ProjectSequencerSlot::from).collect())
                .collect(),
            instrument_slots: snapshot
                .instrument_slots
                .iter()
                .map(ProjectEffectSlot::from)
                .collect(),
            instrument_base_note_offsets: snapshot.instrument_base_note_offsets.clone(),
            track_sound_states: snapshot
                .track_sound_states
                .iter()
                .cloned()
                .map(ProjectTrackSoundState::from)
                .collect(),
            chord_snapshots: snapshot
                .chord_snapshots
                .iter()
                .map(|snap| snap.steps.clone())
                .collect(),
            chord_duration_snapshots: snapshot
                .chord_snapshots
                .iter()
                .map(|snap| snap.durations.clone())
                .collect(),
            chord_delay_snapshots: snapshot
                .chord_snapshots
                .iter()
                .map(|snap| snap.delays.clone())
                .collect(),
            timebase_plock_snapshots: snapshot
                .timebase_plock_snapshots
                .iter()
                .map(|steps| steps.to_vec())
                .collect(),
            bar_transpose_snapshots: snapshot
                .bar_transpose_snapshots
                .iter()
                .map(|bars| bars.to_vec())
                .collect(),
            swing_plock_snapshots: snapshot
                .swing_plock_snapshots
                .iter()
                .map(|steps| steps.to_vec())
                .collect(),
            swing_resolution_plock_snapshots: snapshot
                .swing_resolution_plock_snapshots
                .iter()
                .map(|steps| steps.to_vec())
                .collect(),
            track_send_plock_snapshots: snapshot.track_send_plock_snapshots
                .iter()
                .map(|steps| steps.iter().map(|sends| {
                    sends.iter().cloned().map(ProjectTrackSend::from).collect()
                }).collect())
                .collect(),
            bus_patterns,
            mod_connections: snapshot
                .mod_connections
                .iter()
                .copied()
                .map(ProjectModConnection::from)
                .collect(),
            neural_networks: snapshot.neural_networks.clone(),
            graph_overrides: snapshot.graph_overrides.clone(),
            scene_slots: snapshot.scene_slots.values().clone(),
            instrument_types: snapshot
                .instrument_types
                .iter()
                .copied()
                .map(ProjectInstrumentType::from)
                .collect(),
            instrument_run_modes: snapshot
                .instrument_run_modes
                .iter()
                .copied()
                .map(ProjectCustomInstrumentRunMode::from)
                .collect(),
            sample_paths,
            sample_names,
            rack_tracks: snapshot
                .rack_tracks
                .iter()
                .cloned()
                .map(|rack| rack.map(ProjectRackTrackPattern::from))
                .collect(),
            process_chains: snapshot.process_chains.clone(),
            project_process_lane_overrides: snapshot.project_process_lane_overrides.clone(),
            project_process_chain: snapshot.project_process_chain.clone(),
            plock_variant_registries: snapshot.plock_variant_registries.clone(),
            key_lock_variant_registries: snapshot.key_lock_variant_registries.clone(),
            lane_tracks: Vec::new(),
        }
    }
}

impl From<TrackParamsSnapshot> for ProjectTrackParams {
    fn from(value: TrackParamsSnapshot) -> Self {
        Self {
            gate: value.gate,
            attack_ms: value.attack_ms,
            release_ms: value.release_ms,
            swing: value.swing,
            swing_resolution: value.swing_resolution as u8,
            num_steps: value.num_steps,
            loop_start: value.loop_start,
            loop_end: value.loop_end,
            volume: value.volume,
            pan: value.pan,
            mute: value.mute,
            // takes spec 17.8: solo is live-only; never persisted again.
            solo: false,
            send: value.send,
            output: ProjectTrackOutput::from(value.output),
            sends: value
                .sends
                .into_iter()
                .map(ProjectTrackSend::from)
                .collect(),
            polyphonic: value.polyphonic,
            max_polyphony: value.max_polyphony,
            timebase: value.timebase as u8,
            accumulator_idx: value.accumulator_idx,
            script_accumulator_name: value.script_accumulator_name,
            midi_fx_chain: value.midi_fx_chain,
            midi_fx_position: ProjectMidiFxPosition::from(value.midi_fx_position),
            accum_limit: value.accum_limit,
            accum_mode: value.accum_mode,
            fts_scale: value.fts_scale,
            tuning: ProjectTrackTuning::from_tuning(&value.tuning),
            mono_trigger: value.mono_trigger,
            voice_priority: value.voice_priority,
            mute_group: value.mute_group.min(8),
            global_transpose: value.global_transpose,
            mod_roles: value.mod_roles,
        }
    }
}

impl From<ProjectTrackParams> for TrackParamsSnapshot {
    fn from(value: ProjectTrackParams) -> Self {
        Self {
            gate: value.gate,
            attack_ms: value.attack_ms,
            release_ms: value.release_ms,
            swing: value.swing,
            swing_resolution: SwingResolution::from_index(value.swing_resolution as u32),
            num_steps: value.num_steps,
            loop_start: value.loop_start,
            loop_end: value.loop_end,
            volume: value.volume,
            pan: value.pan,
            mute: value.mute,
            send: value.send,
            output: TrackOutput::from(value.output),
            sends: value
                .sends
                .into_iter()
                .map(TrackSendSnapshot::from)
                .collect(),
            polyphonic: value.polyphonic,
            max_polyphony: value.max_polyphony.clamp(1, crate::audio::MAX_VOICES),
            timebase: Timebase::from_index(value.timebase as u32),
            accumulator_idx: value.accumulator_idx,
            script_accumulator_name: value.script_accumulator_name,
            midi_fx_chain: value.midi_fx_chain,
            midi_fx_position: MidiFxPosition::from(value.midi_fx_position),
            accum_limit: value.accum_limit,
            accum_mode: value.accum_mode,
            fts_scale: value.fts_scale,
            tuning: value
                .tuning
                .map(ProjectTrackTuning::into_tuning)
                .unwrap_or_default(),
            mono_trigger: value.mono_trigger,
            voice_priority: value.voice_priority,
            mute_group: value.mute_group.min(8),
            global_transpose: value.global_transpose,
            mod_roles: value.mod_roles,
        }
    }
}

/// Persisted [`crate::scale::TrackTuning`]: offsets and disabled degrees are
/// sparse, so a lightly edited scale stays a short line of JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectTrackTuning {
    #[serde(default)]
    pub root: u8,
    #[serde(default = "default_tuning_morph")]
    pub morph: f32,
    #[serde(default)]
    pub mode: ProjectTuningMode,
    /// `[degree, cents]` pairs for every non-zero offset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offsets: Vec<(usize, f32)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<ProjectCustomScale>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectTuningMode {
    #[default]
    Snap,
    Map,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectCustomScale {
    pub name: String,
    pub cents: Vec<f32>,
    pub period: f32,
}

fn default_tuning_morph() -> f32 {
    1.0
}

impl ProjectTrackTuning {
    pub fn from_tuning(tuning: &crate::scale::TrackTuning) -> Option<Self> {
        use crate::scale::TuningMode;
        if tuning.is_default() {
            return None;
        }
        Some(Self {
            root: tuning.root,
            morph: tuning.morph,
            mode: match tuning.mode {
                TuningMode::Snap => ProjectTuningMode::Snap,
                TuningMode::Map => ProjectTuningMode::Map,
            },
            offsets: tuning
                .offsets
                .iter()
                .enumerate()
                .filter(|(_, cents)| **cents != 0.0)
                .map(|(degree, cents)| (degree, *cents))
                .collect(),
            disabled: (0..crate::scale::MAX_SCALE_DEGREES)
                .filter(|degree| !tuning.degree_enabled(*degree))
                .collect(),
            custom: tuning.custom.as_ref().map(|custom| ProjectCustomScale {
                name: custom.name.clone(),
                cents: custom.cents.clone(),
                period: custom.period,
            }),
        })
    }

    /// Out-of-range degrees and non-finite numbers are dropped, and a custom
    /// scale that could not have been imported is ignored, so a hand-edited
    /// file cannot hand the quantizer a broken table.
    pub fn into_tuning(self) -> crate::scale::TrackTuning {
        use crate::scale::{CustomScale, MAX_SCALE_DEGREES, TrackTuning, TuningMode};
        let mut tuning = TrackTuning {
            root: self.root % 12,
            morph: if self.morph.is_finite() {
                self.morph.clamp(0.0, 1.0)
            } else {
                1.0
            },
            mode: match self.mode {
                ProjectTuningMode::Snap => TuningMode::Snap,
                ProjectTuningMode::Map => TuningMode::Map,
            },
            ..TrackTuning::DEFAULT
        };
        for (degree, cents) in self.offsets {
            if degree < MAX_SCALE_DEGREES && cents.is_finite() {
                tuning.offsets[degree] = cents;
            }
        }
        for degree in self.disabled {
            if degree < MAX_SCALE_DEGREES {
                tuning.disabled |= 1 << degree;
            }
        }
        tuning.custom = self
            .custom
            .filter(|custom| {
                !custom.cents.is_empty()
                    && custom.cents.len() <= MAX_SCALE_DEGREES
                    && custom.cents.iter().all(|cents| cents.is_finite())
                    && custom.period.is_finite()
                    && custom.period > 0.0
            })
            .map(|custom| {
                std::sync::Arc::new(CustomScale {
                    name: custom.name,
                    cents: custom.cents,
                    period: custom.period,
                })
            });
        tuning
    }
}

impl From<TrackOutput> for ProjectTrackOutput {
    fn from(value: TrackOutput) -> Self {
        match value {
            TrackOutput::Mix => Self::Mix,
            TrackOutput::Bus(id) => Self::Bus { id: id.0 },
            TrackOutput::None => Self::None,
        }
    }
}

impl From<ProjectTrackOutput> for TrackOutput {
    fn from(value: ProjectTrackOutput) -> Self {
        match value {
            ProjectTrackOutput::Mix => Self::Mix,
            ProjectTrackOutput::Bus { id } => Self::Bus(BusId(id)),
            ProjectTrackOutput::None => Self::None,
        }
    }
}

impl From<TrackSendSnapshot> for ProjectTrackSend {
    fn from(value: TrackSendSnapshot) -> Self {
        Self {
            destination: value.destination.0,
            amount: value.amount,
        }
    }
}

impl From<ProjectTrackSend> for TrackSendSnapshot {
    fn from(value: ProjectTrackSend) -> Self {
        Self {
            destination: BusId(value.destination),
            amount: value.amount.clamp(0.0, 1.0),
        }
    }
}

impl From<MidiFxPosition> for ProjectMidiFxPosition {
    fn from(value: MidiFxPosition) -> Self {
        match value {
            MidiFxPosition::PreAccumulator => Self::PreAccumulator,
            MidiFxPosition::PostAccumulator => Self::PostAccumulator,
        }
    }
}

impl From<ProjectMidiFxPosition> for MidiFxPosition {
    fn from(value: ProjectMidiFxPosition) -> Self {
        match value {
            ProjectMidiFxPosition::PreAccumulator => Self::PreAccumulator,
            ProjectMidiFxPosition::PostAccumulator => Self::PostAccumulator,
        }
    }
}

impl From<&EffectSlotSnapshot> for ProjectEffectSlot {
    fn from(value: &EffectSlotSnapshot) -> Self {
        Self {
            num_params: value.num_params,
            defaults: value.defaults.clone(),
            plocks: value.plocks.clone(),
            plock_param_ids: value.plock_param_ids.clone(),
            key_locks: value.key_locks.clone(),
            key_lock_param_ids: value.key_lock_param_ids.clone(),
            tensor_params: value.tensor_params.clone(),
            param_node_indices: value.param_node_indices.clone(),
            param_node_spans: value.param_node_spans.clone(),
            // Bus-backed effect slots are already snapshots, rather than live
            // EffectSlotState values recaptured during project save. Refresh
            // host-managed references from the live node registries here so
            // their latest IR/table selections reach every persistence path.
            // Keep the snapshot value as a fallback for decoded/offline data.
            ir: crate::effects::converb::ir_ref_for(value.node_id as i32)
                .or_else(|| crate::effects::conv_reverb::ir_ref_for(value.node_id as i32))
                .or_else(|| value.ir.clone()),
            table: crate::effects::filter_table::persisted_table_ref_for(value.node_id as i32)
                .or_else(|| value.table.clone()),
            sampler_slice_edits: value.sampler_slice_edits.clone(),
        }
    }
}

impl ProjectEffectSlot {
    pub fn discard_slice_edits_for_other_sample(&mut self, sample_path: Option<&str>) {
        let expected_hash = sample_path.and_then(crate::analysis::sample_path_hash);
        if self.sampler_slice_edits.as_ref().is_some_and(|edits| {
            Some(edits.sample_hash.as_str()) != expected_hash.as_deref()
        }) {
            self.sampler_slice_edits = None;
        }
    }

    pub fn into_snapshot_with_node_id(self, node_id: u32) -> EffectSlotSnapshot {
        self.into_snapshot_with_node_ids(node_id, 0)
    }

    pub fn into_snapshot_with_node_ids(
        self,
        node_id: u32,
        modulator_node_id: u32,
    ) -> EffectSlotSnapshot {
        EffectSlotSnapshot {
            node_id,
            modulator_node_id,
            num_params: self.num_params,
            defaults: self.defaults,
            plocks: self.plocks,
            plock_param_ids: self.plock_param_ids,
            key_locks: self.key_locks,
            key_lock_param_ids: self.key_lock_param_ids,
            tensor_params: self.tensor_params,
            param_node_indices: self.param_node_indices,
            param_node_spans: self.param_node_spans,
            instrument_voice_controls: None,
            transport_phase_param_idx: crate::effects::NO_TRANSPORT_PHASE_PARAM,
            ir: self.ir,
            table: self.table,
            sampler_slice_edits: self.sampler_slice_edits,
        }
    }
}

impl From<TrackSoundState> for ProjectTrackSoundState {
    fn from(value: TrackSoundState) -> Self {
        Self {
            loaded_preset: value.loaded_preset,
            dirty: value.dirty,
        }
    }
}

impl ProjectTrackSoundState {
    pub fn into_track_sound_state(self, engine_id: Option<usize>) -> TrackSoundState {
        TrackSoundState {
            engine_id,
            loaded_preset: self.loaded_preset,
            dirty: self.dirty,
        }
    }
}

impl From<InstrumentType> for ProjectInstrumentType {
    fn from(value: InstrumentType) -> Self {
        match value {
            InstrumentType::Empty | InstrumentType::Audio => Self::Empty,
            InstrumentType::Sampler => Self::Sampler,
            InstrumentType::Custom => Self::Custom,
            InstrumentType::Modulator => Self::Modulator,
            InstrumentType::Rack => Self::Rack,
        }
    }
}

impl From<ProjectInstrumentType> for InstrumentType {
    fn from(value: ProjectInstrumentType) -> Self {
        match value {
            ProjectInstrumentType::Empty => InstrumentType::Empty,
            ProjectInstrumentType::Sampler => InstrumentType::Sampler,
            ProjectInstrumentType::Custom => InstrumentType::Custom,
            ProjectInstrumentType::Modulator => InstrumentType::Modulator,
            ProjectInstrumentType::Rack => InstrumentType::Rack,
        }
    }
}

impl From<CustomInstrumentRunMode> for ProjectCustomInstrumentRunMode {
    fn from(value: CustomInstrumentRunMode) -> Self {
        match value {
            CustomInstrumentRunMode::Instrument => Self::Instrument,
            CustomInstrumentRunMode::FreePatch => Self::FreePatch,
        }
    }
}

impl From<ProjectCustomInstrumentRunMode> for CustomInstrumentRunMode {
    fn from(value: ProjectCustomInstrumentRunMode) -> Self {
        match value {
            ProjectCustomInstrumentRunMode::Instrument => CustomInstrumentRunMode::Instrument,
            ProjectCustomInstrumentRunMode::FreePatch => CustomInstrumentRunMode::FreePatch,
        }
    }
}

impl From<RackTrackSnapshot> for ProjectRackTrackPattern {
    fn from(value: RackTrackSnapshot) -> Self {
        Self {
            routing: ProjectRackRouting::Broadcast,
            slots: value
                .slots
                .into_iter()
                .map(ProjectRackSlotPattern::from)
                .collect(),
            macros: value
                .macros
                .into_iter()
                .map(ProjectRackMacro::from)
                .collect(),
        }
    }
}

impl From<ProjectRackTrackPattern> for RackTrackSnapshot {
    fn from(value: ProjectRackTrackPattern) -> Self {
        // A legacy `by_pitch` rack loads as a plain layering rack: its slots
        // stay audible instead of being silently dropped, and nothing routes
        // by transpose any more.
        let mut rack = Self {
            slots: value
                .slots
                .into_iter()
                .map(RackSlotSnapshot::from)
                .collect(),
            macros: value
                .macros
                .into_iter()
                .filter_map(|value| value.try_into().ok())
                .collect(),
            runtime_macro_values: None,
            runtime_macro_track: 0,
        };
        rack.normalize_macros();
        rack
    }
}

impl From<crate::sequencer::RackMacro> for ProjectRackMacro {
    fn from(value: crate::sequencer::RackMacro) -> Self {
        Self {
            id: value.id.index() as u8,
            name: value.name,
            value: value.value,
            mappings: value
                .mappings
                .into_iter()
                .map(ProjectRackMacroMapping::from)
                .collect(),
            plocks: value.plocks,
        }
    }
}

impl TryFrom<ProjectRackMacro> for crate::sequencer::RackMacro {
    type Error = ();
    fn try_from(value: ProjectRackMacro) -> Result<Self, Self::Error> {
        let id = crate::sequencer::RackMacroId::from_index(value.id as usize).ok_or(())?;
        Ok(Self {
            id,
            name: value.name,
            value: value.value.clamp(0.0, 1.0),
            mappings: value.mappings.into_iter().map(Into::into).collect(),
            plocks: value.plocks,
        })
    }
}

impl From<crate::sequencer::RackMacroMapping> for ProjectRackMacroMapping {
    fn from(value: crate::sequencer::RackMacroMapping) -> Self {
        Self {
            target: value.target.into(),
            range_min: value.range_min,
            range_max: value.range_max,
            curve: match value.curve {
                crate::sequencer::RackMacroCurve::Linear => ProjectRackMacroCurve::Linear,
                crate::sequencer::RackMacroCurve::Exp => ProjectRackMacroCurve::Exp,
                crate::sequencer::RackMacroCurve::Log => ProjectRackMacroCurve::Log,
            },
        }
    }
}
impl From<ProjectRackMacroMapping> for crate::sequencer::RackMacroMapping {
    fn from(value: ProjectRackMacroMapping) -> Self {
        Self {
            target: value.target.into(),
            range_min: value.range_min,
            range_max: value.range_max,
            curve: match value.curve {
                ProjectRackMacroCurve::Linear => crate::sequencer::RackMacroCurve::Linear,
                ProjectRackMacroCurve::Exp => crate::sequencer::RackMacroCurve::Exp,
                ProjectRackMacroCurve::Log => crate::sequencer::RackMacroCurve::Log,
            },
        }
    }
}
impl From<crate::sequencer::RackMacroTarget> for ProjectRackMacroTarget {
    fn from(value: crate::sequencer::RackMacroTarget) -> Self {
        match value {
            crate::sequencer::RackMacroTarget::SlotParam { slot, param } => {
                Self::SlotParam { slot, param }
            }
            crate::sequencer::RackMacroTarget::SlotInstrumentParam {
                slot,
                param,
                param_index,
            } => Self::SlotInstrumentParam {
                slot,
                param,
                param_index,
            },
            crate::sequencer::RackMacroTarget::SlotEffectParam {
                slot,
                effect_slot,
                param,
                param_index,
            } => Self::SlotEffectParam {
                slot,
                effect_slot,
                param,
                param_index,
            },
            crate::sequencer::RackMacroTarget::SequencerParam {
                seq_slot,
                param,
                param_index,
            } => Self::SequencerParam {
                seq_slot,
                param,
                param_index,
            },
        }
    }
}
impl From<ProjectRackMacroTarget> for crate::sequencer::RackMacroTarget {
    fn from(value: ProjectRackMacroTarget) -> Self {
        match value {
            ProjectRackMacroTarget::SlotParam { slot, param } => Self::SlotParam { slot, param },
            ProjectRackMacroTarget::SlotInstrumentParam {
                slot,
                param,
                param_index,
            } => Self::SlotInstrumentParam {
                slot,
                param,
                param_index,
            },
            ProjectRackMacroTarget::SlotEffectParam {
                slot,
                effect_slot,
                param,
                param_index,
            } => Self::SlotEffectParam {
                slot,
                effect_slot,
                param,
                param_index,
            },
            ProjectRackMacroTarget::SequencerParam {
                seq_slot,
                param,
                param_index,
            } => Self::SequencerParam {
                seq_slot,
                param,
                param_index,
            },
        }
    }
}

impl From<RackSlotSnapshot> for ProjectRackSlotPattern {
    fn from(value: RackSlotSnapshot) -> Self {
        let (sample_path, sample_name) = value
            .sample_id
            .map(|(_, name, _)| (None, Some(name)))
            .unwrap_or((None, None));
        Self {
            id: value.id,
            instrument_type: ProjectInstrumentType::from(value.instrument_type),
            instrument_run_mode: ProjectCustomInstrumentRunMode::from(value.instrument_run_mode),
            instrument_base_note_offset: value.instrument_base_note_offset,
            choke_group: value.choke_group,
            gain: value.gain,
            pan: value.pan,
            mute: value.mute,
            solo: value.solo,
            enabled: value.enabled,
            max_polyphony: value.max_polyphony,
            param_plocks: value.param_plocks.rows.to_vec(),
            instrument_slot: ProjectEffectSlot::from(&value.instrument_slot),
            effect_slots: value
                .effect_slots
                .iter()
                .map(ProjectEffectSlot::from)
                .collect(),
            // Rack-slot chains are the one FX host whose live names reach the
            // file verbatim (tracks and buses re-derive theirs at capture), and
            // several live writers store a built-in under its bare descriptor
            // name. Qualify them here so a saved slot is never mistaken for a
            // custom effect on load — eseq-zck.
            custom_effects: value
                .custom_effect_names
                .into_iter()
                .map(|name| {
                    name.map(|name| {
                        crate::effects::builtin_effect_project_name(&name).unwrap_or(name)
                    })
                })
                .collect(),
            track_sound_state: ProjectTrackSoundState::from(value.track_sound_state),
            sample_path,
            sample_name,
        }
    }
}

impl From<ProjectRackSlotPattern> for RackSlotSnapshot {
    fn from(mut value: ProjectRackSlotPattern) -> Self {
        value
            .instrument_slot
            .discard_slice_edits_for_other_sample(value.sample_path.as_deref());
        let sample_id = value
            .sample_name
            .filter(|name| !name.trim().is_empty())
            .map(|name| (-1, name, 44_100));
        let mut slot = Self {
            id: value.id,
            instrument_type: InstrumentType::from(value.instrument_type),
            instrument_run_mode: CustomInstrumentRunMode::from(value.instrument_run_mode),
            instrument_base_note_offset: value.instrument_base_note_offset,
            choke_group: value.choke_group,
            gain: value.gain,
            pan: value.pan.clamp(-1.0, 1.0),
            mute: value.mute,
            solo: value.solo,
            enabled: value.enabled,
            max_polyphony: value.max_polyphony.clamp(1, crate::audio::MAX_VOICES),
            param_plocks: RackSlotParamPlocks::from_rows(value.param_plocks),
            instrument_slot: value.instrument_slot.into_snapshot_with_node_ids(0, 0),
            effect_slots: value
                .effect_slots
                .into_iter()
                .map(|slot| slot.into_snapshot_with_node_ids(0, 0))
                .collect(),
            effect_descriptors: EffectDescriptor::default_full_chain(),
            custom_effect_names: value.custom_effects,
            track_sound_state: value.track_sound_state.into_track_sound_state(None),
            sample_id,
        };
        slot.normalize_effect_chain();
        slot
    }
}

impl From<ModConnection> for ProjectModConnection {
    fn from(value: ModConnection) -> Self {
        let destination = match value.destination {
            ModDestination::Track(track) => ProjectModDestination::Track(track),
            ModDestination::Bus(bus) => ProjectModDestination::Bus(bus.0),
        };
        Self {
            source_track: value.source_track,
            source_output: value.source_output,
            destination: Some(destination),
            dest_track: None,
            dest_input: value.dest_input,
        }
    }
}

impl From<ProjectModConnection> for ModConnection {
    fn from(value: ProjectModConnection) -> Self {
        let destination = match value.destination {
            Some(ProjectModDestination::Track(track)) => ModDestination::Track(track),
            Some(ProjectModDestination::Bus(bus)) => ModDestination::Bus(BusId(bus)),
            None => ModDestination::Track(value.dest_track.unwrap_or(0)),
        };
        Self {
            source_track: value.source_track,
            source_output: value.source_output.min(crate::sequencer::MAX_TRACK_MOD_OUTPUTS - 1),
            destination,
            dest_input: value.dest_input,
        }
    }
}

pub fn ensure_projects_dir() -> std::io::Result<()> {
    std::fs::create_dir_all(projects_dir())
}

pub fn list_project_names() -> std::io::Result<Vec<String>> {
    let mut items: Vec<String> = list_project_entries()?
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    items.sort();
    Ok(items)
}

#[derive(Clone, Debug)]
pub struct ProjectListEntry {
    pub name: String,
    pub modified_at: Option<SystemTime>,
}

pub fn list_project_entries() -> std::io::Result<Vec<ProjectListEntry>> {
    let dir = projects_dir();
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            let modified_at = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok();
            items.push(ProjectListEntry {
                name: stem.to_string(),
                modified_at,
            });
        }
    }
    items.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(items)
}

pub fn save_project(name: &str, project: &ProjectFile) -> std::io::Result<PathBuf> {
    ensure_projects_dir()?;
    let file_name = sanitize_project_name(name);
    let dir = projects_dir();
    let path = dir.join(format!("{file_name}.json"));
    // Write beside the target and rename over it, so a crash or quit
    // mid-write leaves the previous save intact instead of a truncated file.
    let partial = dir.join(format!(".{file_name}.json.partial"));
    let written = (|| {
        let mut writer = std::io::BufWriter::new(std::fs::File::create(&partial)?);
        lane_table::write_project(&mut writer, project).map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("Failed to serialize project '{}': {error}", path.display()),
            )
        })?;
        writer.into_inner().map_err(|error| error.into_error())?.sync_all()?;
        std::fs::rename(&partial, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written.map(|()| path)
}

/// Where the saved project `name` lives (the user projects directory).
pub fn project_file_path(name: &str) -> PathBuf {
    projects_dir().join(format!("{}.json", sanitize_project_name(name)))
}

pub fn load_project(name: &str) -> std::io::Result<ProjectFile> {
    load_project_from_path(&project_file_path(name))
}

pub fn load_project_from_path(path: &Path) -> std::io::Result<ProjectFile> {
    let src = std::fs::read_to_string(path)?;
    lane_table::read_project(&src).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Failed to parse project '{}': {error}", path.display()),
        )
    })
}

pub fn save_sound_preset(name: &str, sound: &ProjectSoundPreset) -> std::io::Result<PathBuf> {
    save_container_preset(
        &crate::app_paths::app_paths().sounds_dir(),
        "sound",
        "Sound",
        name,
        sound,
    )
}

pub fn save_rack_preset(name: &str, preset: &ProjectSoundPreset) -> std::io::Result<PathBuf> {
    save_container_preset(
        &crate::app_paths::app_paths().user_rack_presets_dir(),
        "rackpreset",
        "rack preset",
        name,
        preset,
    )
}

fn save_container_preset(
    directory: &Path,
    extension: &str,
    kind: &str,
    name: &str,
    preset: &ProjectSoundPreset,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(directory)?;
    let path = directory.join(format!("{}.{}", sanitize_project_name(name), extension));
    let json = serde_json::to_string(preset).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("Failed to serialize {kind} '{}': {error}", path.display()),
        )
    })?;
    std::fs::write(&path, json)?;
    Ok(path)
}

pub fn load_sound_preset(path: &Path) -> std::io::Result<ProjectSoundPreset> {
    load_container_preset(path, "Sound")
}

pub fn load_rack_preset(name: &str) -> std::io::Result<ProjectSoundPreset> {
    let file_name = format!("{}.rackpreset", sanitize_project_name(name));
    let paths = crate::app_paths::app_paths();
    let path = [paths.rack_presets_dir(), paths.user_rack_presets_dir()]
        .into_iter()
        .map(|dir| dir.join(&file_name))
        .find(|path| path.exists())
        .unwrap_or_else(|| paths.rack_presets_dir().join(file_name));
    load_container_preset(&path, "rack preset")
}

pub fn rack_preset_path(name: &str) -> PathBuf {
    crate::app_paths::app_paths()
        .user_rack_presets_dir()
        .join(format!("{}.rackpreset", sanitize_project_name(name)))
}

fn load_container_preset(path: &Path, kind: &str) -> std::io::Result<ProjectSoundPreset> {
    let src = std::fs::read_to_string(path)?;
    let sound: ProjectSoundPreset = serde_json::from_str(&src).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Failed to parse {kind} '{}': {error}", path.display()),
        )
    })?;
    if !matches!(sound.track.kind, ProjectTrackKind::Rack { .. }) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{kind} '{}' does not contain a rack track", path.display()),
        ));
    }
    Ok(sound)
}

mod lane_table;
mod rack_preset_catalog;

fn rack_preset_catalog() -> std::sync::MutexGuard<'static, rack_preset_catalog::RackPresetCatalog> {
    static CATALOG: std::sync::OnceLock<std::sync::Mutex<rack_preset_catalog::RackPresetCatalog>> =
        std::sync::OnceLock::new();
    CATALOG.get_or_init(Default::default).lock().unwrap()
}

pub fn list_rack_presets() -> std::io::Result<Vec<String>> {
    let paths = crate::app_paths::app_paths();
    std::fs::create_dir_all(paths.user_rack_presets_dir())?;
    Ok(rack_preset_catalog().names(&[paths.rack_presets_dir(), paths.user_rack_presets_dir()]))
}

/// Rack preset names split into (factory, user). A user preset sharing a
/// factory preset's name is listed only as factory, like instrument presets.
pub fn list_rack_presets_by_tier() -> std::io::Result<(Vec<String>, Vec<String>)> {
    let paths = crate::app_paths::app_paths();
    std::fs::create_dir_all(paths.user_rack_presets_dir())?;
    let mut tiers = rack_preset_catalog()
        .names_by_directory(&[paths.rack_presets_dir(), paths.user_rack_presets_dir()])
        .into_iter();
    let factory = tiers.next().unwrap_or_default();
    let user = tiers
        .next()
        .unwrap_or_default()
        .into_iter()
        .filter(|name| !factory.contains(name))
        .collect();
    Ok((factory, user))
}

pub fn kit_preset_path(name: &str) -> PathBuf {
    crate::app_paths::app_paths()
        .user_kits_dir()
        .join(format!("{}.kit", sanitize_project_name(name)))
}

pub fn save_kit_preset(name: &str, kit: &ProjectKitPreset) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(crate::app_paths::app_paths().user_kits_dir())?;
    let path = kit_preset_path(name);
    let json = serde_json::to_string(kit).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::Other,
            format!("Failed to serialize kit '{}': {error}", path.display()),
        )
    })?;
    std::fs::write(&path, json)?;
    Ok(path)
}

/// Whether `a` and `b` name the same filesystem entry (handles symlinks and
/// case-insensitive filesystems such as macOS APFS where `Bass.sound` and
/// `bass.sound` resolve to the same inode).
fn same_filesystem_entry(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let (Ok(meta_a), Ok(meta_b)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return meta_a.dev() == meta_b.dev() && meta_a.ino() == meta_b.ino();
        }
        false
    }
    #[cfg(not(unix))]
    {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(canon_a), Ok(canon_b)) => canon_a == canon_b,
            _ => false,
        }
    }
}

/// Renames a saved Sound or kit of the user's own: its file and the name
/// inside it. Factory files, and a name another file already has, are
/// refused. Returns the new path.
pub fn rename_user_preset(path: &Path, name: &str) -> std::io::Result<PathBuf> {
    let refuse = |kind, message: String| Err(std::io::Error::new(kind, message));
    let name = name.trim();
    if name.is_empty() {
        return refuse(std::io::ErrorKind::InvalidInput, "A name is needed".to_string());
    }
    let paths = crate::app_paths::app_paths();
    let parent = path.parent().unwrap_or(Path::new(""));
    if !same_filesystem_entry(parent, &paths.sounds_dir())
        && !same_filesystem_entry(parent, &paths.user_kits_dir())
    {
        return refuse(
            std::io::ErrorKind::PermissionDenied,
            "Factory Sounds and kits cannot be renamed".to_string(),
        );
    }
    rename_preset_file(path, name)
}

/// [`rename_user_preset`] without the check that the file is the user's.
fn rename_preset_file(path: &Path, name: &str) -> std::io::Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let refuse = |kind, message: String| Err(std::io::Error::new(kind, message));
    let name = name.trim();
    if name.is_empty() {
        return refuse(std::io::ErrorKind::InvalidInput, "A name is needed".to_string());
    }
    let stem = sanitize_project_name(name);
    if stem.is_empty() {
        return refuse(
            std::io::ErrorKind::InvalidInput,
            "Name must contain a letter or number".to_string(),
        );
    }
    let parent = path.parent().unwrap_or(Path::new(""));
    let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or("sound");
    let target = parent.join(format!("{stem}.{extension}"));
    let same_file = same_filesystem_entry(path, &target);
    if !same_file && target.exists() {
        return refuse(std::io::ErrorKind::AlreadyExists, format!("'{name}' already exists"));
    }
    let mut json: serde_json::Value = read_kit_json(path)?;
    match json.get_mut("metadata").and_then(|metadata| metadata.as_object_mut()) {
        Some(metadata) => {
            metadata.insert("name".to_string(), serde_json::Value::String(name.to_string()));
        }
        None => {
            return refuse(std::io::ErrorKind::InvalidData, format!("{} has no metadata", path.display()));
        }
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{stem}.rename-{}-{seq}.tmp", std::process::id()));
    std::fs::write(&tmp, json.to_string())?;
    let commit = if target == path {
        std::fs::rename(&tmp, path)
    } else if same_file {
        // Case-only rename on a case-insensitive filesystem (e.g. macOS APFS):
        // atomically swap the file's contents first, then rename the directory
        // entry to the new casing without unlinking the shared inode.
        std::fs::rename(&tmp, path).and_then(|()| std::fs::rename(path, &target))
    } else {
        std::fs::rename(&tmp, &target).and_then(|()| std::fs::remove_file(path))
    };
    if let Err(error) = commit {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(target)
}

pub fn load_kit_preset(path: &Path) -> std::io::Result<ProjectKitPreset> {
    read_kit_json(path)
}

fn read_kit_json<T: serde::de::DeserializeOwned>(path: &Path) -> std::io::Result<T> {
    let src = std::fs::read_to_string(path)?;
    serde_json::from_str(&src).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Failed to parse kit '{}': {error}", path.display()),
        )
    })
}

/// What the browser lists for a kit, read without building its pads: kits
/// embed their pads' full state and run to megabytes each.
pub struct KitPresetSummary {
    pub metadata: ProjectSoundMetadata,
    pub pad_count: usize,
}

pub fn load_kit_preset_summary(path: &Path) -> std::io::Result<KitPresetSummary> {
    #[derive(Deserialize)]
    #[allow(dead_code)] // Required, as the full load requires it.
    struct Summary {
        version: u32,
        metadata: ProjectSoundMetadata,
        pads: Vec<serde::de::IgnoredAny>,
    }
    let summary: Summary = read_kit_json(path)?;
    Ok(KitPresetSummary { metadata: summary.metadata, pad_count: summary.pads.len() })
}

pub fn list_kit_presets() -> std::io::Result<Vec<PathBuf>> {
    let app_paths = crate::app_paths::app_paths();
    list_factory_and_user_presets(app_paths.kits_dir(), app_paths.user_kits_dir(), "kit")
}

/// Sounds the browser's Sounds tab lists: the read-only factory tree shipped
/// in the bundle first, then the user's own saves. Saving always writes to the
/// user dir (`save_sound_preset`), so factory entries can never be overwritten
/// or deleted from the app.
pub fn list_sound_presets() -> std::io::Result<Vec<PathBuf>> {
    let app_paths = crate::app_paths::app_paths();
    list_factory_and_user_presets(
        app_paths.factory_sounds_dir(),
        app_paths.sounds_dir(),
        "sound",
    )
}

/// Shared listing for browser objects with a factory tier and a user tier.
/// The user dir is created on demand; a missing factory dir is simply empty.
/// Factory entries sort before user entries so shipped content leads the list.
fn list_factory_and_user_presets(
    factory_dir: PathBuf,
    user_dir: PathBuf,
    extension: &str,
) -> std::io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(&user_dir)?;
    let mut presets = Vec::new();
    for dir in [factory_dir, user_dir] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut tier = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some(extension))
            .collect::<Vec<_>>();
        tier.sort();
        presets.extend(tier);
    }
    presets.dedup();
    Ok(presets)
}

pub fn sanitize_project_name(name: &str) -> String {
    let sanitized: String = name
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    sanitized.trim_matches('-').to_string()
}

fn migrate_factory_content_paths(source: &mut String) {
    if source.contains("crates/sequencer/scripts/") {
        *source = source.replace("crates/sequencer/scripts/", "content/scripts/");
    }
}

fn projects_dir() -> PathBuf {
    crate::app_paths::app_paths().projects_dir()
}

pub fn project_file_version() -> u32 {
    PROJECT_FILE_VERSION
}

fn deserialize_step_data<'de, D>(deserializer: D) -> Result<Vec<Vec<[f32; NUM_PARAMS]>>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = StepDataRepr::deserialize(deserializer)?;
    match raw {
        StepDataRepr::Dense(raw) => {
            let mut tracks = Vec::with_capacity(raw.len());
            for track in raw {
                let mut steps = Vec::with_capacity(track.len());
                for values in track {
                    steps.push(step_values_from_vec(values));
                }
                tracks.push(steps);
            }
            Ok(tracks)
        }
        StepDataRepr::Sparse(raw) => {
            let mut tracks = Vec::with_capacity(raw.len());
            for track in raw {
                let mut steps = vec![default_step_values(); MAX_STEPS];
                for entry in track.entries {
                    if entry.step < steps.len() {
                        steps[entry.step] = step_values_from_vec(entry.values);
                    }
                }
                tracks.push(steps);
            }
            Ok(tracks)
        }
    }
}

fn serialize_step_data<S>(
    step_data: &[Vec<[f32; NUM_PARAMS]>],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let default = default_step_values();
    let sparse = step_data
        .iter()
        .map(|track| SparseStepTrack {
            entries: track
                .iter()
                .enumerate()
                .filter_map(|(step, values)| {
                    (values != &default).then(|| SparseStepDataEntry {
                        step,
                        values: values.to_vec(),
                    })
                })
                .collect::<Vec<_>>(),
        })
        .collect::<Vec<_>>();
    sparse.serialize(serializer)
}

fn serialize_chord_snapshots<S>(
    chord_snapshots: &[Vec<Vec<f32>>],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let sparse = chord_snapshots
        .iter()
        .map(|track| SparseChordTrack {
            entries: track
                .iter()
                .enumerate()
                .filter_map(|(step, notes)| {
                    (!notes.is_empty()).then(|| SparseChordEntry {
                        step,
                        notes: notes.clone(),
                    })
                })
                .collect::<Vec<_>>(),
        })
        .collect::<Vec<_>>();
    sparse.serialize(serializer)
}

fn deserialize_chord_snapshots<'de, D>(deserializer: D) -> Result<Vec<Vec<Vec<f32>>>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = ChordSnapshotsRepr::deserialize(deserializer)?;
    match raw {
        ChordSnapshotsRepr::Dense(raw) => Ok(raw),
        ChordSnapshotsRepr::Sparse(raw) => {
            let mut tracks = Vec::with_capacity(raw.len());
            for track in raw {
                let mut steps = vec![Vec::new(); MAX_STEPS];
                for entry in track.entries {
                    if entry.step < steps.len() {
                        steps[entry.step] = entry.notes;
                    }
                }
                tracks.push(steps);
            }
            Ok(tracks)
        }
    }
}

fn bar_transposes_are_all_zero(snapshots: &[Vec<f32>]) -> bool {
    snapshots
        .iter()
        .all(|bars| bars.iter().all(|value| *value == 0.0))
}

fn serialize_timebase_plock_snapshots<S>(
    snapshots: &[Vec<Option<u32>>],
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let sparse = snapshots
        .iter()
        .map(|track| SparseTimebaseTrack {
            entries: track
                .iter()
                .enumerate()
                .filter_map(|(step, value)| value.map(|value| SparseTimebaseEntry { step, value }))
                .collect::<Vec<_>>(),
        })
        .collect::<Vec<_>>();
    sparse.serialize(serializer)
}

fn deserialize_timebase_plock_snapshots<'de, D>(
    deserializer: D,
) -> Result<Vec<Vec<Option<u32>>>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = TimebaseSnapshotsRepr::deserialize(deserializer)?;
    match raw {
        TimebaseSnapshotsRepr::Dense(raw) => Ok(raw),
        TimebaseSnapshotsRepr::Sparse(raw) => {
            let mut tracks = Vec::with_capacity(raw.len());
            for track in raw {
                let mut steps = vec![None; MAX_STEPS];
                for entry in track.entries {
                    if entry.step < steps.len() {
                        steps[entry.step] = Some(entry.value);
                    }
                }
                tracks.push(steps);
            }
            Ok(tracks)
        }
    }
}

fn default_accum_limit() -> f32 {
    48.0
}

fn default_max_polyphony() -> usize {
    crate::audio::DEFAULT_RACK_SLOT_MAX_POLYPHONY
}

fn default_true() -> bool {
    true
}

fn default_track_volume() -> f32 {
    crate::mixer_volume::default_fader()
}

fn default_num_steps() -> usize {
    16
}

fn default_timebase() -> u8 {
    Timebase::Sixteenth as u8
}

fn default_swing() -> f32 {
    50.0
}

fn default_swing_resolution() -> u8 {
    SwingResolution::Sixteenth as u8
}

fn default_master_volume() -> f32 {
    1.0
}

/// One-time migration of the retired `Chop` step param onto `Retrig` /
/// `RetrigRate` (docs/step-retrig-spec.md). `Chop` was a hidden, sampler-only
/// 1..8 subdivision of the step's gate; retrig subsumes it for every
/// instrument type, and `fire_resolved` no longer consults `Chop` at all — so
/// a project that stored a non-default chop would silently lose its rolls.
///
/// `Chop = N` played N hits inside one step, i.e. `N - 1` repeats at
/// `N / step_beats` retrigs per beat. Index 7 stays in the enum so the stored
/// value keeps round-tripping; this only fills the two new columns, and only
/// where they are still at their defaults (a project already carrying retrig
/// data was written by a build that had it, so its retrig columns win).
/// Process classes renamed since the project was saved
/// (`process::LEGACY_PROCESS_CLASS_RENAMES`): every chain the file holds,
/// including graph node patches and rack clips, plus the lane rosters.
fn migrate_legacy_process_class_names(project: &mut ProjectFile) {
    use crate::process::{migrate_legacy_process_class_name, migrate_legacy_process_class_names_in_chain};
    fn overrides(list: &mut [ProjectGraphOverrides]) {
        for graph in list {
            for node in &mut graph.node_intrinsics {
                if let Some(chain) = node.process_chain.as_mut() {
                    migrate_legacy_process_class_names_in_chain(chain);
                }
            }
        }
    }
    for pattern in &mut project.patterns {
        for chain in &mut pattern.process_chains {
            migrate_legacy_process_class_names_in_chain(chain);
        }
        migrate_legacy_process_class_names_in_chain(&mut pattern.project_process_chain);
        overrides(&mut pattern.graph_overrides);
    }
    for roster in &mut project.track_lane_rosters {
        for slot in roster {
            migrate_legacy_process_class_name(&mut slot.class_name);
        }
    }
    for group in &mut project.groups {
        if let Some(rack) = group.rack.as_mut() {
            for clip in &mut rack.clips {
                overrides(&mut clip.graph_overrides);
            }
        }
    }
}

/// Expr cards store their body, not the hash (docs/expr-process-spec.md
/// §2.1): re-derive every expr slot's `expr#<hash>` class from its stored
/// body so the class name can never drift from the source. Compiling and
/// registering the classes happens after load
/// (`lisp_host::sync_expr_process_classes`).
fn rederive_expr_process_class_names(project: &mut ProjectFile) {
    use crate::lisp_host::rederive_expr_class_names_in_chain;
    fn overrides(list: &mut [ProjectGraphOverrides]) {
        for graph in list {
            for node in &mut graph.node_intrinsics {
                if let Some(chain) = node.process_chain.as_mut() {
                    rederive_expr_class_names_in_chain(chain);
                }
            }
        }
    }
    for pattern in &mut project.patterns {
        for chain in &mut pattern.process_chains {
            rederive_expr_class_names_in_chain(chain);
        }
        rederive_expr_class_names_in_chain(&mut pattern.project_process_chain);
        overrides(&mut pattern.graph_overrides);
    }
    for group in &mut project.groups {
        if let Some(rack) = group.rack.as_mut() {
            for clip in &mut rack.clips {
                overrides(&mut clip.graph_overrides);
            }
        }
    }
}

#[cfg(test)]
mod legacy_process_class_tests {
    #[test]
    fn renamed_classes_migrate_in_chains_wires_rosters_and_node_patches() {
        let mut chain = crate::process::TrackProcessChain::default();
        let mut slot = crate::process::TrackProcessSlot {
            instance_id: crate::process::ProcessInstanceId(7),
            instance_name: None,
            class_name: "lane-xpose".to_string(),
            enabled: true,
            project_layer: false,
            inlets: Default::default(),
            lanes: Default::default(),
            fanout: Default::default(),
            unbound_ports: Default::default(),
            expr_source: None,
            owner_instance: None,
            bindings: Default::default(),
        };
        slot.bindings.insert(
            "wire".to_string(),
            Some(crate::process::ParamTarget::ProcessInlet {
                process: "lane-xpose-b".to_string(),
                inlet: "gate".to_string(),
                instance_id: None,
            }),
        );
        chain.slots.push(slot);
        assert!(crate::process::migrate_legacy_process_class_names_in_chain(&mut chain));
        assert_eq!(chain.slots[0].class_name, "xpose-by-track");
        let Some(Some(crate::process::ParamTarget::ProcessInlet { process, .. })) =
            chain.slots[0].bindings.get("wire")
        else {
            panic!("wire target kept");
        };
        assert_eq!(process, "xpose-by-track-b");
        assert!(!crate::process::migrate_legacy_process_class_names_in_chain(&mut chain), "idempotent");
        let mut name = "lane-prob".to_string();
        assert!(!crate::process::migrate_legacy_process_class_name(&mut name));
        assert_eq!(name, "lane-prob");
    }
}

fn migrate_legacy_chop_to_retrig(project: &mut ProjectFile) {
    use crate::sequencer::StepParam;
    let chop_idx = StepParam::Chop.index();
    let retrig_idx = StepParam::Retrig.index();
    let rate_idx = StepParam::RetrigRate.index();
    let default_chop = StepParam::Chop.default_value();
    let default_retrig = StepParam::Retrig.default_value();
    let default_rate = StepParam::RetrigRate.default_value();

    for pattern in &mut project.patterns {
        for (track, steps) in pattern.step_data.iter_mut().enumerate() {
            let Some(params) = pattern.track_params.get(track) else {
                continue;
            };
            let step_beats = Timebase::from_index(params.timebase as u32)
                .step_beats(params.num_steps.max(1));
            if !(step_beats > 0.0) {
                continue;
            }
            for row in steps.iter_mut() {
                let chop = row[chop_idx];
                if chop <= default_chop
                    || row[retrig_idx] != default_retrig
                    || row[rate_idx] != default_rate
                {
                    continue;
                }
                let hits = chop.round().clamp(1.0, StepParam::Chop.max());
                row[retrig_idx] =
                    (hits - 1.0).clamp(StepParam::Retrig.min(), StepParam::Retrig.max());
                row[rate_idx] = ((hits as f64 / step_beats) as f32)
                    .clamp(StepParam::RetrigRate.min(), StepParam::RetrigRate.max());
            }
        }
    }
}

fn default_step_values() -> [f32; NUM_PARAMS] {
    let mut params = [0.0; NUM_PARAMS];
    for (idx, param) in crate::sequencer::StepParam::ALL.into_iter().enumerate() {
        params[idx] = param.default_value();
    }
    params
}

fn step_values_from_vec(values: Vec<f32>) -> [f32; NUM_PARAMS] {
    let mut params = default_step_values();
    // These two literals are the *historical* row widths, not `NUM_PARAMS`
    // offsets: 9 = pre-`Delay` rows, 8 = pre-`Chop` rows (where everything from
    // `Pan` onward shifts by one). They must stay pinned to those numbers as
    // `NUM_PARAMS` grows, otherwise a wider current row falls into the legacy
    // shift branch and is silently corrupted. Any other length (including the
    // current width) takes the generic prefix copy below, which is correct
    // because every param appended since then lives at the end of the row.
    if values.len() == 9 {
        for (idx, value) in values.into_iter().enumerate() {
            params[idx] = value;
        }
    } else if values.len() == 8 {
        for (idx, value) in values.into_iter().enumerate() {
            let target_idx = if idx >= crate::sequencer::StepParam::Pan.index() {
                idx + 1
            } else {
                idx
            };
            params[target_idx] = value;
        }
    } else {
        for (idx, value) in values.into_iter().enumerate().take(NUM_PARAMS) {
            params[idx] = value;
        }
    }
    params
}

#[derive(Clone, Serialize, Deserialize)]
struct SparseStepDataEntry {
    step: usize,
    values: Vec<f32>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SparseStepTrack {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    entries: Vec<SparseStepDataEntry>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StepDataRepr {
    Dense(Vec<Vec<Vec<f32>>>),
    Sparse(Vec<SparseStepTrack>),
}

#[derive(Clone, Serialize, Deserialize)]
struct SparseChordEntry {
    step: usize,
    notes: Vec<f32>,
}

#[derive(Clone, Serialize, Deserialize)]
struct SparseChordTrack {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    entries: Vec<SparseChordEntry>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ChordSnapshotsRepr {
    Dense(Vec<Vec<Vec<f32>>>),
    Sparse(Vec<SparseChordTrack>),
}

#[derive(Clone, Serialize, Deserialize)]
struct SparseTimebaseEntry {
    step: usize,
    value: u32,
}

#[derive(Clone, Serialize, Deserialize)]
struct SparseTimebaseTrack {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    entries: Vec<SparseTimebaseEntry>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TimebaseSnapshotsRepr {
    Dense(Vec<Vec<Option<u32>>>),
    Sparse(Vec<SparseTimebaseTrack>),
}

#[derive(Serialize, Deserialize)]
struct SparseEffectSlotPlock {
    step: usize,
    param: usize,
    value: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    param_id: Option<ParamNodeId>,
}

#[derive(Serialize, Deserialize)]
struct SparseEffectSlotKeyLock {
    note: u8,
    param: usize,
    value: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    param_id: Option<ParamNodeId>,
}

#[derive(Serialize, Deserialize)]
struct SparseTensorParamPlock {
    step: usize,
    value: Vec<f32>,
}

#[derive(Serialize, Deserialize)]
struct SparseProjectTensorParam {
    name: String,
    shape: Vec<usize>,
    cell_offset: usize,
    default: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plocks_sparse: Vec<SparseTensorParamPlock>,
}

#[derive(Serialize, Deserialize)]
struct SparseProjectEffectSlot {
    num_params: u32,
    defaults: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plocks_sparse: Vec<SparseEffectSlotPlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    key_locks_sparse: Vec<SparseEffectSlotKeyLock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tensor_params: Vec<SparseProjectTensorParam>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    param_node_indices: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    param_node_spans: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    table: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sampler_slice_edits: Option<crate::analysis::SamplerSliceEdits>,
}

#[derive(Deserialize)]
struct DenseProjectEffectSlot {
    num_params: u32,
    defaults: Vec<f32>,
    plocks: Vec<Vec<Option<f32>>>,
    #[serde(default)]
    plock_param_ids: Vec<Vec<Option<ParamNodeId>>>,
    #[serde(default)]
    key_locks: std::collections::BTreeMap<u8, Vec<Option<f32>>>,
    #[serde(default)]
    key_lock_param_ids: std::collections::BTreeMap<u8, Vec<Option<ParamNodeId>>>,
    #[serde(default)]
    tensor_params: Vec<SparseProjectTensorParam>,
    param_node_indices: Vec<u32>,
    #[serde(default)]
    param_node_spans: Vec<u32>,
    #[serde(default)]
    ir: Option<String>,
    #[serde(default)]
    table: Option<String>,
    #[serde(default)]
    sampler_slice_edits: Option<crate::analysis::SamplerSliceEdits>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ProjectEffectSlotRepr {
    // Dense has required legacy fields; try it before the sparse form whose
    // optional fields would otherwise accept and silently discard dense locks.
    Dense(DenseProjectEffectSlot),
    Sparse(SparseProjectEffectSlot),
    Empty(()),
}

fn sparse_tensor_param_from_snapshot(tensor: &TensorParamSnapshot) -> SparseProjectTensorParam {
    let plocks_sparse = tensor
        .plocks
        .iter()
        .enumerate()
        .filter_map(|(step, value)| {
            value.as_ref().map(|value| SparseTensorParamPlock {
                step,
                value: value.clone(),
            })
        })
        .collect();
    SparseProjectTensorParam {
        name: tensor.name.clone(),
        shape: tensor.shape.clone(),
        cell_offset: tensor.cell_offset,
        default: tensor.default.clone(),
        plocks_sparse,
    }
}

fn tensor_snapshot_from_sparse(tensor: SparseProjectTensorParam) -> TensorParamSnapshot {
    let mut plocks = vec![None; MAX_STEPS];
    for entry in tensor.plocks_sparse {
        if entry.step < MAX_STEPS {
            plocks[entry.step] = Some(entry.value);
        }
    }
    TensorParamSnapshot {
        name: tensor.name,
        shape: tensor.shape,
        cell_offset: tensor.cell_offset,
        default: tensor.default,
        plocks,
    }
}

impl Serialize for ProjectEffectSlot {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let plocks_sparse = self
            .plocks
            .iter()
            .enumerate()
            .flat_map(|(step, row)| {
                row.iter().enumerate().filter_map(move |(param, value)| {
                    value.map(|value| SparseEffectSlotPlock {
                        step,
                        param,
                        value,
                        param_id: self
                            .plock_param_ids
                            .get(step)
                            .and_then(|ids| ids.get(param))
                            .copied()
                            .flatten(),
                    })
                })
            })
            .collect::<Vec<_>>();
        let tensor_params = self
            .tensor_params
            .iter()
            .map(sparse_tensor_param_from_snapshot)
            .collect::<Vec<_>>();
        let key_locks_sparse = self
            .key_locks
            .iter()
            .flat_map(|(&note, row)| {
                row.iter().enumerate().filter_map(move |(param, value)| {
                    value.map(|value| SparseEffectSlotKeyLock {
                        note,
                        param,
                        value,
                        param_id: self
                            .key_lock_param_ids
                            .get(&note)
                            .and_then(|ids| ids.get(param))
                            .copied()
                            .flatten(),
                    })
                })
            })
            .collect::<Vec<_>>();

        if self.num_params == 0
            && self.defaults.is_empty()
            && self.param_node_indices.is_empty()
            && plocks_sparse.is_empty()
            && key_locks_sparse.is_empty()
            && tensor_params.is_empty()
            && self.ir.is_none()
            && self.table.is_none()
            && self.sampler_slice_edits.is_none()
        {
            return Option::<()>::None.serialize(serializer);
        }

        SparseProjectEffectSlot {
            num_params: self.num_params,
            defaults: self.defaults.clone(),
            plocks_sparse,
            key_locks_sparse,
            tensor_params,
            param_node_indices: self.param_node_indices.clone(),
            param_node_spans: self.param_node_spans.clone(),
            ir: self.ir.clone(),
            table: self.table.clone(),
            sampler_slice_edits: self.sampler_slice_edits.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ProjectEffectSlot {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let repr = ProjectEffectSlotRepr::deserialize(deserializer)?;
        Ok(match repr {
            ProjectEffectSlotRepr::Sparse(slot) => {
                let mut plocks = StepLockRows::default();
                let mut plock_param_ids = StepLockRows::default();
                for entry in slot.plocks_sparse {
                    if entry.step < MAX_STEPS && entry.param < slot.defaults.len() {
                        plocks.set(entry.step, entry.param, Some(entry.value));
                        plock_param_ids.set(entry.step, entry.param, entry.param_id);
                    }
                }
                let mut key_locks = std::collections::BTreeMap::new();
                let mut key_lock_param_ids = std::collections::BTreeMap::new();
                for entry in slot.key_locks_sparse {
                    if entry.param >= slot.defaults.len() {
                        continue;
                    }
                    let row = key_locks
                        .entry(entry.note)
                        .or_insert_with(|| vec![None; slot.defaults.len()]);
                    row[entry.param] = Some(entry.value);
                    let id_row = key_lock_param_ids
                        .entry(entry.note)
                        .or_insert_with(|| vec![None; slot.defaults.len()]);
                    id_row[entry.param] = entry.param_id;
                }
                Self {
                    num_params: slot.num_params,
                    defaults: slot.defaults,
                    plocks,
                    plock_param_ids,
                    key_locks,
                    key_lock_param_ids,
                    tensor_params: slot
                        .tensor_params
                        .into_iter()
                        .map(tensor_snapshot_from_sparse)
                        .collect(),
                    param_node_indices: slot.param_node_indices,
                    param_node_spans: slot.param_node_spans,
                    ir: slot.ir,
                    table: slot.table,
                    sampler_slice_edits: slot.sampler_slice_edits,
                }
            }
            ProjectEffectSlotRepr::Dense(slot) => {
                let plocks: StepLockRows<f32> = slot.plocks.into();
                // Old dense files may stamp an identity on every absent cell.
                // Preserve metadata only where there is an authored value.
                let plock_param_ids = plocks.iter().enumerate().map(|(step, row)| {
                    row.iter().enumerate().map(|(param, value)| {
                        value.and_then(|_| slot.plock_param_ids.get(step)?.get(param).copied().flatten())
                    }).collect()
                }).collect();
                Self {
                    num_params: slot.num_params,
                    defaults: slot.defaults,
                    plocks,
                    plock_param_ids,
                    key_locks: slot.key_locks,
                    key_lock_param_ids: slot.key_lock_param_ids,
                    tensor_params: slot
                        .tensor_params
                        .into_iter()
                        .map(tensor_snapshot_from_sparse)
                        .collect(),
                    param_node_indices: slot.param_node_indices,
                    param_node_spans: slot.param_node_spans,
                    ir: slot.ir,
                    table: slot.table,
                    sampler_slice_edits: slot.sampler_slice_edits,
                }
            },
            ProjectEffectSlotRepr::Empty(_) => Self {
                num_params: 0,
                defaults: Vec::new(),
                plocks: StepLockRows::default(),
                plock_param_ids: StepLockRows::default(),
                key_locks: std::collections::BTreeMap::new(),
                key_lock_param_ids: std::collections::BTreeMap::new(),
                tensor_params: Vec::new(),
                param_node_indices: Vec::new(),
                param_node_spans: Vec::new(),
                ir: None,
                table: None,
                sampler_slice_edits: None,
            },
        })
    }
}

/// Note ids are not saved: each loaded note gets a fresh one.
pub fn chord_snapshot_from_steps(steps: Vec<Vec<f32>>) -> ChordSnapshot {
    let durations = steps.iter().map(|notes| vec![0.0; notes.len()]).collect();
    let delays = steps.iter().map(|notes| vec![0.0; notes.len()]).collect();
    ChordSnapshot::from_lanes(steps, durations, delays, Vec::new())
    .with_fresh_ids()
}

pub fn chord_snapshot_from_steps_durations_and_delays(
    steps: Vec<Vec<f32>>,
    mut durations: Vec<Vec<f32>>,
    mut delays: Vec<Vec<f32>>,
) -> ChordSnapshot {
    durations.resize_with(steps.len(), Vec::new);
    delays.resize_with(steps.len(), Vec::new);
    for (idx, notes) in steps.iter().enumerate() {
        durations[idx].resize(notes.len(), 0.0);
        delays[idx].resize(notes.len(), 0.0);
        for delay in &mut delays[idx] {
            *delay = delay.clamp(
                crate::sequencer::StepParam::Delay.min(),
                crate::sequencer::StepParam::Delay.max(),
            );
        }
    }
    ChordSnapshot::from_lanes(steps, durations, delays, Vec::new())
    .with_fresh_ids()
}

pub fn chord_snapshot_from_steps_and_durations(
    steps: Vec<Vec<f32>>,
    durations: Vec<Vec<f32>>,
) -> ChordSnapshot {
    let delays = steps.iter().map(|notes| vec![0.0; notes.len()]).collect();
    chord_snapshot_from_steps_durations_and_delays(steps, durations, delays)
}

#[cfg(test)]
mod tests {

    /// eseq-2k9p.25.1: Sounds (like kits) merge a read-only factory tree with
    /// the user tier. Factory entries lead, a missing factory dir is empty,
    /// the user dir is created, and foreign extensions are ignored.
    #[test]
    fn renaming_a_preset_moves_the_file_and_the_name_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("Bass.sound");
        std::fs::write(&old, r#"{"version":1,"metadata":{"name":"Bass","tags":["x"]},"track":{}}"#).unwrap();
        std::fs::write(dir.path().join("Taken.sound"), "{}").unwrap();

        let taken = rename_preset_file(&old, "Taken").unwrap_err();
        assert_eq!(taken.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(old.exists(), "a refused rename leaves the file");

        let new = rename_preset_file(&old, "Sub Bass").unwrap();
        assert_eq!(new, dir.path().join(format!("{}.sound", sanitize_project_name("Sub Bass"))));
        assert!(!old.exists());
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&new).unwrap()).unwrap();
        assert_eq!(json["metadata"]["name"], "Sub Bass");
        assert_eq!(json["metadata"]["tags"][0], "x", "the rest of the file is kept");

        // Case-only rename (e.g. "Sub Bass" -> "SUB BASS") must succeed even on
        // case-insensitive filesystems (macOS APFS), updating both metadata.name
        // and the directory entry's casing without unlinking the file.
        let recased = rename_preset_file(&new, "SUB BASS").unwrap();
        assert_eq!(recased, dir.path().join("SUB-BASS.sound"));
        assert!(recased.exists(), "case-only rename must keep the file on disk");
        let entries: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            entries.iter().any(|name| name == "SUB-BASS.sound"),
            "directory entry should reflect new casing, got {entries:?}"
        );
        let recased_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&recased).unwrap()).unwrap();
        assert_eq!(recased_json["metadata"]["name"], "SUB BASS");
        assert_eq!(recased_json["metadata"]["tags"][0], "x");

        // Punctuation-only rename (same sanitized stem) updates metadata.name in place.
        let same_stem = rename_preset_file(&recased, "SUB-BASS").unwrap();
        assert_eq!(same_stem, recased);
        let same_stem_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&same_stem).unwrap()).unwrap();
        assert_eq!(same_stem_json["metadata"]["name"], "SUB-BASS");

        // A name that sanitizes to an empty stem is refused without touching the file.
        let bad = rename_preset_file(&same_stem, "!!!").unwrap_err();
        assert_eq!(bad.kind(), std::io::ErrorKind::InvalidInput);
        assert!(same_stem.exists());
    }

    #[test]
    fn factory_and_user_presets_merge_factory_first() {
        let root = tempfile::tempdir().expect("tempdir");
        let factory = root.path().join("factory-sounds");
        let user = root.path().join("user-sounds");
        std::fs::create_dir_all(&factory).unwrap();
        std::fs::write(factory.join("Zed-Pad.sound"), "{}").unwrap();
        std::fs::write(factory.join("Acid-Bass.sound"), "{}").unwrap();
        std::fs::write(factory.join("notes.txt"), "").unwrap();

        let listed = list_factory_and_user_presets(factory.clone(), user.clone(), "sound")
            .expect("list with absent user dir");
        assert!(user.is_dir(), "user dir is created on demand");
        assert_eq!(
            listed,
            vec![factory.join("Acid-Bass.sound"), factory.join("Zed-Pad.sound")]
        );

        std::fs::write(user.join("Aaa-Mine.sound"), "{}").unwrap();
        let listed = list_factory_and_user_presets(factory.clone(), user.clone(), "sound")
            .unwrap();
        assert_eq!(
            listed,
            vec![
                factory.join("Acid-Bass.sound"),
                factory.join("Zed-Pad.sound"),
                user.join("Aaa-Mine.sound"),
            ],
            "factory entries lead even when a user name sorts earlier"
        );

        let missing_factory = root.path().join("nope");
        let listed =
            list_factory_and_user_presets(missing_factory, user.clone(), "sound").unwrap();
        assert_eq!(listed, vec![user.join("Aaa-Mine.sound")]);
    }

    #[test]
    fn voice_priority_roundtrips_in_project_and_runtime_snapshots() {
        use crate::sequencer::{VoicePriority, TrackParamsSnapshot};
        for priority in [VoicePriority::Last, VoicePriority::High, VoicePriority::Low] {
            let snapshot = TrackParamsSnapshot { voice_priority: priority, ..TrackParamsSnapshot::default() };
            let value = serde_json::to_value(super::ProjectTrackParams::from(snapshot)).unwrap();
            let restored: super::ProjectTrackParams = serde_json::from_value(value).unwrap();
            assert_eq!(TrackParamsSnapshot::from(restored).voice_priority, priority);
        }
    }

    #[test]
    fn mod_roles_roundtrip_with_project_and_are_omitted_while_default() {
        use crate::sequencer::{ModInputRole, ModInputRoles, ModSteps, TrackParamsSnapshot};
        let plain = serde_json::to_value(super::ProjectTrackParams::from(TrackParamsSnapshot::default())).unwrap();
        assert!(plain.get("mod_roles").is_none(), "untouched tracks serialize as before");
        let restored: super::ProjectTrackParams = serde_json::from_value(plain).unwrap();
        assert!(TrackParamsSnapshot::from(restored).mod_roles.is_default());

        let roles = ModInputRoles {
            roles: [ModInputRole::Trigger, ModInputRole::Note, ModInputRole::Modulator, ModInputRole::Duration],
            steps: ModSteps::Latch,
        };
        let snapshot = TrackParamsSnapshot { mod_roles: roles, ..TrackParamsSnapshot::default() };
        let value = serde_json::to_value(super::ProjectTrackParams::from(snapshot)).unwrap();
        assert_eq!(value["mod_roles"]["roles"][0], "trigger");
        assert_eq!(value["mod_roles"]["steps"], "latch");
        let restored: super::ProjectTrackParams = serde_json::from_value(value).unwrap();
        assert_eq!(TrackParamsSnapshot::from(restored).mod_roles, roles);
    }

    #[test]
    fn mono_trigger_roundtrips_with_project_and_defaults_when_absent() {
        use crate::sequencer::{MonoTrigger, TrackParamsSnapshot};
        let snapshot = TrackParamsSnapshot {
            mono_trigger: MonoTrigger::Legato,
            ..TrackParamsSnapshot::default()
        };
        let mut value = serde_json::to_value(super::ProjectTrackParams::from(snapshot)).unwrap();
        let restored: super::ProjectTrackParams = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(TrackParamsSnapshot::from(restored).mono_trigger, MonoTrigger::Legato);
        value.as_object_mut().unwrap().remove("mono_trigger");
        let restored: super::ProjectTrackParams = serde_json::from_value(value).unwrap();
        assert_eq!(TrackParamsSnapshot::from(restored).mono_trigger, MonoTrigger::Retrig);
    }

    /// The pattern loop start (clip-edit-target spec §5.2) saves and loads,
    /// is omitted while 0, and older files without it load 0 (play from 1).
    #[test]
    fn loop_start_roundtrips_and_is_omitted_while_zero() {
        use crate::sequencer::TrackParamsSnapshot;
        let snapshot = TrackParamsSnapshot {
            num_steps: 32,
            loop_start: 8,
            loop_end: 24,
            ..TrackParamsSnapshot::default()
        };
        let value = serde_json::to_value(super::ProjectTrackParams::from(snapshot)).unwrap();
        assert_eq!(value["loop_start"], serde_json::json!(8));
        assert_eq!(value["loop_end"], serde_json::json!(24));
        let restored: super::ProjectTrackParams = serde_json::from_value(value).unwrap();
        let restored = TrackParamsSnapshot::from(restored);
        assert_eq!((restored.loop_start, restored.loop_end, restored.num_steps), (8, 24, 32));

        let value =
            serde_json::to_value(super::ProjectTrackParams::from(TrackParamsSnapshot::default()))
                .unwrap();
        assert!(value.get("loop_start").is_none(), "omitted while 0");
        assert!(value.get("loop_end").is_none(), "omitted while 0");
        let restored: super::ProjectTrackParams = serde_json::from_value(value).unwrap();
        assert_eq!(TrackParamsSnapshot::from(restored).loop_start, 0);
    }

    use super::*;

    #[test]
    fn step_values_from_vec_preserves_legacy_row_widths_across_param_growth() {
        use crate::sequencer::StepParam;

        // Rows are stored positionally, so widening `NUM_PARAMS` must not move
        // any historical value. The 9-wide and 8-wide widths are the only two
        // legacy shapes; everything else is a straight prefix copy.

        // Current-width row: every value lands on its own index.
        let current: Vec<f32> = (0..NUM_PARAMS).map(|i| i as f32).collect();
        let row = step_values_from_vec(current);
        for (idx, value) in row.iter().enumerate() {
            assert_eq!(*value, idx as f32, "current-width row shifted at {idx}");
        }

        // 10-wide row (the width shipped before Retrig/RetrigRate): Pan, Chop,
        // Sync and Delay must stay where they were, and the two new params take
        // their defaults.
        let ten = vec![
            0.5, // Duration
            0.6, // Velocity
            0.7, // Speed
            1.0, // AuxA
            0.25, // AuxB
            7.0, // Transpose
            -0.5, // Pan
            4.0, // Chop
            2.0, // Sync
            0.75, // Delay
        ];
        let row = step_values_from_vec(ten);
        assert_eq!(row[StepParam::Duration.index()], 0.5);
        assert_eq!(row[StepParam::Transpose.index()], 7.0);
        assert_eq!(row[StepParam::Pan.index()], -0.5);
        assert_eq!(row[StepParam::Chop.index()], 4.0);
        assert_eq!(row[StepParam::Sync.index()], 2.0);
        assert_eq!(row[StepParam::Delay.index()], 0.75);
        assert_eq!(
            row[StepParam::Retrig.index()],
            StepParam::Retrig.default_value()
        );
        assert_eq!(
            row[StepParam::RetrigRate.index()],
            StepParam::RetrigRate.default_value()
        );

        // 9-wide row (pre-Delay): straight prefix, Delay defaults.
        let nine = vec![0.5, 0.6, 0.7, 1.0, 0.25, 7.0, -0.5, 4.0, 2.0];
        let row = step_values_from_vec(nine);
        assert_eq!(row[StepParam::Pan.index()], -0.5);
        assert_eq!(row[StepParam::Chop.index()], 4.0);
        assert_eq!(row[StepParam::Sync.index()], 2.0);
        assert_eq!(
            row[StepParam::Delay.index()],
            StepParam::Delay.default_value()
        );
        assert_eq!(
            row[StepParam::RetrigRate.index()],
            StepParam::RetrigRate.default_value()
        );

        // 8-wide row (pre-Pan): everything from Pan onward shifts up by one.
        let eight = vec![0.5, 0.6, 0.7, 1.0, 0.25, 7.0, 4.0, 2.0];
        let row = step_values_from_vec(eight);
        assert_eq!(row[StepParam::Transpose.index()], 7.0);
        assert_eq!(row[StepParam::Pan.index()], StepParam::Pan.default_value());
        assert_eq!(row[StepParam::Chop.index()], 4.0);
        assert_eq!(row[StepParam::Sync.index()], 2.0);
        assert_eq!(
            row[StepParam::Retrig.index()],
            StepParam::Retrig.default_value()
        );
    }

    fn test_bus(id: u64, output: BusOutput) -> ProjectBusChannel {
        ProjectBusChannel {
            id,
            name: format!("Bus {id}"),
            volume: crate::mixer_volume::default_fader(),
            mute: false,
            solo: false,
            custom_effects: Vec::new(),
            effect_slots: Vec::new(),
            output,
        }
    }

    fn test_group(id: u64, members: Vec<usize>, rack: bool, rack_members: Vec<u64>) -> ProjectTrackGroup {
        ProjectTrackGroup {
            id,
            name: format!("Group {id}"),
            color: [0.5, 0.5, 0.5],
            collapsed: false,
            members,
            bus_id: 100 + id,
            rack: rack.then(ProjectRackConfig::default),
            rack_members,
        }
    }

    #[test]
    fn bus_output_defaults_to_mix_for_files_written_before_bus_chaining() {
        let legacy = r#"{"id":7,"name":"Bus A","volume":0.8}"#;
        let bus: ProjectBusChannel =
            serde_json::from_str(legacy).expect("legacy bus channels still parse");
        assert_eq!(bus.output, BusOutput::Mix);
        assert_eq!(bus.output.destination(), None);

        let chained = test_bus(7, BusOutput::Bus(9));
        let round_trip: ProjectBusChannel =
            serde_json::from_str(&serde_json::to_string(&chained).expect("serialize"))
                .expect("deserialize");
        assert_eq!(round_trip.output, BusOutput::Bus(9));
    }

    #[test]
    fn bus_gate_sequence_from_older_files_is_dropped_without_failing_the_load() {
        // The bus gate step sequencer is gone; files written while it existed
        // still carry its `gate_sequence` blob on every bus and bus pattern.
        // Both must deserialize as plain unknown fields.
        let legacy = r#"{"id":7,"name":"Bus A","volume":0.8,
            "gate_sequence":{"steps":[true,false],"velocities":[1.0,0.5],
            "num_steps":2,"timebase":3,"swing":62.5}}"#;
        let bus: ProjectBusChannel =
            serde_json::from_str(legacy).expect("bus channels with gate data still parse");
        assert_eq!(bus.id, 7);
        assert_eq!(bus.output, BusOutput::Mix);

        let legacy_pattern = r#"{"id":7,"gate_sequence":{"num_steps":4},"effect_slots":[]}"#;
        let pattern: ProjectBusPatternSnapshot = serde_json::from_str(legacy_pattern)
            .expect("bus pattern snapshots with gate data still parse");
        assert_eq!(pattern.id, 7);
        assert!(pattern.effect_slots.is_empty());
    }

    #[test]
    fn sanitize_bus_outputs_resets_dangling_self_and_cyclic_chains() {
        let mut buses = vec![
            test_bus(1, BusOutput::Bus(404)),
            test_bus(2, BusOutput::Bus(2)),
            test_bus(3, BusOutput::Bus(4)),
            test_bus(4, BusOutput::Bus(3)),
            test_bus(5, BusOutput::Bus(6)),
            test_bus(6, BusOutput::Mix),
        ];
        assert!(sanitize_bus_outputs(&mut buses));
        assert_eq!(buses[0].output, BusOutput::Mix, "dangling destination");
        assert_eq!(buses[1].output, BusOutput::Mix, "self reference");
        // One of the two edges in the 3<->4 loop is enough to break it.
        assert!(
            buses[2].output == BusOutput::Mix || buses[3].output == BusOutput::Mix,
            "a cycle must be broken",
        );
        assert_eq!(buses[4].output, BusOutput::Bus(6), "a legal chain survives");
        assert!(!sanitize_bus_outputs(&mut buses), "sanitizing is idempotent");
    }

    #[test]
    fn sanitize_group_nesting_enforces_the_rack_nesting_rule() {
        let mut groups = vec![
            // A plain group holding a real rack, a plain group, an unknown id,
            // and itself.
            test_group(1, vec![0], false, vec![2, 3, 404, 1]),
            test_group(2, vec![1], true, Vec::new()),
            test_group(3, vec![2], false, Vec::new()),
            // A rack may not contain anything but tracks.
            test_group(4, vec![3], true, vec![2]),
            // A rack belongs to at most one parent.
            test_group(5, vec![4], false, vec![2]),
        ];
        assert!(sanitize_group_nesting(&mut groups));
        assert_eq!(groups[0].rack_members, vec![2], "only the real rack survives");
        assert!(groups[3].rack_members.is_empty(), "racks contain no racks");
        assert!(groups[4].rack_members.is_empty(), "a rack has one parent");
        assert!(!sanitize_group_nesting(&mut groups), "sanitizing is idempotent");
    }

    #[test]
    fn group_members_ordered_seats_a_rack_at_its_lowest_member_track() {
        let groups = vec![
            test_group(1, vec![0, 5], false, vec![2, 3]),
            test_group(2, vec![2, 3], true, Vec::new()),
            // An empty rack has claimed no track yet, so it sorts last.
            test_group(3, Vec::new(), true, Vec::new()),
        ];
        assert_eq!(
            group_members_ordered(&groups[0], &groups),
            vec![
                GroupMember::Track(0),
                GroupMember::Rack(2),
                GroupMember::Track(5),
                GroupMember::Rack(3),
            ],
        );
        assert_eq!(
            group_members_ordered(&groups[1], &groups),
            vec![GroupMember::Track(2), GroupMember::Track(3)],
        );
    }

    fn sample_project() -> ProjectFile {
        ProjectFile {
            scene_rack_clips: Vec::new(),
            scene_slot_enable: Vec::new(),
            scene_parked_kits: Vec::new(),
            scene_parked_instances: Vec::new(),
            grooves: Vec::new(),
            views: String::new(),
            instances: ProjectInstances::default(),
            version: project_file_version(),
            name: "roundtrip".to_string(),
            bpm: 120,
            master_volume: 1.0,
            current_pattern: 0,
            current_track: Some(1),
            reverb: ProjectReverbState {
                size: 0.2,
                brightness: 0.8,
                replace: 0.3,
            },
            buses: default_project_buses(),
            groups: Vec::new(),
            scene_banks: Vec::new(),
            tracks: vec![
                ProjectTrack {
                    id: TrackId(1),
                    name: Some("Warm Prophet".to_string()),
                    name_user_authored: false,
                    color: Some(TrackColor::new(0.96, 0.28, 0.52)),
                    collapsed: true,
                    kind: ProjectTrackKind::Custom {
                        instrument_name: "prophet-5".to_string(),
                    },
                },
                ProjectTrack {
                    id: TrackId(2),
                    name: Some("Studio Kick".to_string()),
                    name_user_authored: false,
                    color: Some(TrackColor::new(0.98, 0.56, 0.20)),
                    collapsed: false,
                    kind: ProjectTrackKind::Sampler {
                        sample_path: Some("samples/drums/kick.wav".to_string()),
                    },
                },
            ],
            custom_effects: vec![vec![Some("widener".to_string()), None], vec![None, None]],
            device_instances: ProjectDeviceInstances::default(),
            scratch: ProjectScratchState {
                buffer: "(+ 1 2)".to_string(),
                evaluated_buffer: Some("(+ 1 1)".to_string()),
                cursor_row: 3,
                cursor_col: 7,
            },
            patterns: vec![ProjectPattern {
                track_bits: vec![[0b1011, 0, 0, 0], [0b0101, 1, 0, 0]],
                neural_reset_bits: vec![[0b0010, 0, 0, 0], [0, 0, 0, 0]],
                step_data: vec![vec![default_step_values(); 256]; 2],
                track_params: vec![
                    ProjectTrackParams {
                        gate: true,
                        attack_ms: 0.0,
                        release_ms: 10.0,
                        swing: 50.0,
                        swing_resolution: SwingResolution::Sixteenth as u8,
                        num_steps: 64,
                        loop_start: 0, loop_end: 0,
                        volume: 0.8,
                        pan: -0.25,
                        mute: false,
                        solo: true,
                        send: 0.25,
                        output: ProjectTrackOutput::Bus {
                            id: crate::sequencer::DEFAULT_BUS_A_ID,
                        },
                        sends: vec![ProjectTrackSend {
                            destination: crate::sequencer::DEFAULT_BUS_B_ID,
                            amount: 0.4,
                        }],
                        polyphonic: true,
                        max_polyphony: 6,
                        timebase: Timebase::Sixteenth as u8,
                        accumulator_idx: 1,
                        script_accumulator_name: None,
                        midi_fx_chain: Vec::new(),
                        midi_fx_position: ProjectMidiFxPosition::PostAccumulator,
                        accum_limit: 24.0,
                        accum_mode: 2,
                        fts_scale: 0,
                        tuning: None,
                        mono_trigger: crate::sequencer::MonoTrigger::Retrig,
                        voice_priority: crate::sequencer::VoicePriority::Last,
                        mute_group: 3,
                        global_transpose: true,
                        mod_roles: Default::default(),
                    },
                    ProjectTrackParams {
                        gate: false,
                        attack_ms: 5.0,
                        release_ms: 25.0,
                        swing: 55.0,
                        swing_resolution: SwingResolution::Quarter as u8,
                        num_steps: 128,
                        loop_start: 0, loop_end: 0,
                        volume: 1.1,
                        pan: 0.4,
                        mute: true,
                        solo: false,
                        send: 0.5,
                        output: ProjectTrackOutput::Mix,
                        sends: Vec::new(),
                        polyphonic: false,
                        max_polyphony: 6,
                        timebase: Timebase::Eighth as u8,
                        accumulator_idx: 0,
                        script_accumulator_name: None,
                        midi_fx_chain: Vec::new(),
                        midi_fx_position: ProjectMidiFxPosition::PostAccumulator,
                        accum_limit: 48.0,
                        accum_mode: 0,
                        fts_scale: 0,
                        tuning: None,
                        mono_trigger: crate::sequencer::MonoTrigger::Retrig,
                        voice_priority: crate::sequencer::VoicePriority::Last,
                        mute_group: 0,
                        global_transpose: true,
                        mod_roles: Default::default(),
                    },
                ],
                effect_slots: vec![vec![], vec![]],
                midi_fx_slots: vec![vec![], vec![]],
                sequencer_slots: vec![vec![], vec![]],
                instrument_slots: vec![
                    ProjectEffectSlot {
                        num_params: 2,
                        defaults: vec![0.1, 0.2],
                        plocks: vec![vec![None, Some(0.8)]; 256].into(),
                        plock_param_ids: vec![vec![None, None]; 256].into(),
                        key_locks: std::collections::BTreeMap::new(),
                        key_lock_param_ids: std::collections::BTreeMap::new(),
                        param_node_indices: vec![0, 1],
                        param_node_spans: vec![1, 1],
                        tensor_params: Vec::new(),
                        ir: None,
                        table: None,
                        sampler_slice_edits: None,
                    },
                    ProjectEffectSlot {
                        num_params: 0,
                        defaults: vec![],
                        plocks: vec![vec![]; 256].into(),
                        plock_param_ids: vec![vec![]; 256].into(),
                        key_locks: std::collections::BTreeMap::new(),
                        key_lock_param_ids: std::collections::BTreeMap::new(),
                        param_node_indices: vec![],
                        param_node_spans: vec![],
                        tensor_params: Vec::new(),
                        ir: None,
                        table: None,
                        sampler_slice_edits: None,
                    },
                ],
                instrument_base_note_offsets: vec![0.0, 12.0],
                track_sound_states: vec![
                    ProjectTrackSoundState {
                        loaded_preset: Some("lead".to_string()),
                        dirty: false,
                    },
                    ProjectTrackSoundState {
                        loaded_preset: None,
                        dirty: true,
                    },
                ],
                chord_snapshots: {
                    let mut snapshots = vec![vec![Vec::new(); 256], vec![Vec::new(); 256]];
                    snapshots[1][3] = vec![60.0, 64.0, 67.0];
                    snapshots
                },
                chord_duration_snapshots: {
                    let mut snapshots = vec![vec![Vec::new(); 256], vec![Vec::new(); 256]];
                    snapshots[1][3] = vec![1.0, 0.75, 0.5];
                    snapshots
                },
                chord_delay_snapshots: {
                    let mut snapshots = vec![vec![Vec::new(); 256], vec![Vec::new(); 256]];
                    snapshots[1][3] = vec![0.0, 0.25, 0.5];
                    snapshots
                },
                timebase_plock_snapshots: vec![vec![None; 256], vec![None; 256]],
                bar_transpose_snapshots: vec![vec![0.0; 16], vec![0.0; 16]],
                swing_plock_snapshots: vec![vec![None; 256], vec![None; 256]],
                swing_resolution_plock_snapshots: vec![vec![None; 256], vec![None; 256]],
                track_send_plock_snapshots: Vec::new(),
                bus_patterns: Vec::new(),
                instrument_types: vec![
                    ProjectInstrumentType::Custom,
                    ProjectInstrumentType::Sampler,
                ],
                instrument_run_modes: vec![
                    ProjectCustomInstrumentRunMode::FreePatch,
                    ProjectCustomInstrumentRunMode::Instrument,
                ],
                mod_connections: vec![ProjectModConnection {
                    source_output: 0,
                    source_track: 0,
                    destination: Some(ProjectModDestination::Track(1)),
                    dest_track: None,
                    dest_input: 2,
                }],
                neural_networks: {
                    let mut network = ProjectNeuralNetwork::default();
                    network.id = 42;
                    network.name = "drum-net".to_string();
                    network.enabled = true;
                    network.num_neurons = 6;
                    network.neurons[0].route = Some(1);
                    network.neurons[0].output_overrides.instrument =
                        vec![crate::neural::ProjectParamOverride {
                            target_track: 1,
                            param_id: crate::neural::ParamNodeId {
                                logical_id: 7,
                                node_param_idx: 3,
                            },
                            param_index: 2,
                            value: 0.75,
                        }];
                    network.neurons[0].output_overrides.effects =
                        vec![crate::neural::ProjectEffectParamOverride {
                            target_track: 1,
                            slot_index: 0,
                            param_id: crate::neural::ParamNodeId {
                                logical_id: 11,
                                node_param_idx: 5,
                            },
                            param_index: 4,
                            value: 0.33,
                        }];
                    vec![network]
                },
                graph_overrides: vec![ProjectGraphOverrides {
                    sequencer_id: 99,
                    sequencer_name: "neural".to_string(),
                    owner_rack: None,
                    node_intrinsics: vec![crate::graph::ProjectGraphNodeIntrinsicOverride {
                        group: "nrn".to_string(),
                        instance: 1,
                        resolution: Some(vec![Timebase::Eighth as u8]),
                        delay_steps: Some(3),
                        quantize: Some(crate::graph::ProjectGraphQuantizeOverride::Off),
                        route: Some(crate::graph::ProjectGraphRouteOverride::Track(1)),
                        route_variant: None,
                        seed_from: Some(crate::graph::ProjectGraphSeedFrom::Tracks(vec![0])),
                        seed_on_reset: None,
                        duration: None,
                        swing: None,
                        neural_group: None,
                        process_chain: None,
                    }],
                    node_params: vec![crate::graph::ProjectGraphNodeParamOverride {
                        group: "nrn".to_string(),
                        instance: 1,
                        param: "threshold".to_string(),
                        value: 0.75,
                    }],
                    edge_params: vec![crate::graph::ProjectGraphEdgeParamOverride {
                        group: "nrn->nrn".to_string(),
                        from: 0,
                        to: 1,
                        param: "weight".to_string(),
                        value: 0.5,
                    }],
                    reset_every_beats: None,
                    max_poly: None,
                    max_poly_selection: None,
                    node_count: Some(12),
                    group_gain: None,
                    group_coupling: None,
                    group_trace_decay: None,
                    group_coupling_scale: None,
                    group_excite_floor: None,
                }],
                scene_slots: std::collections::BTreeMap::new(),
                sample_paths: vec![None, Some("samples/drums/kick.wav".to_string())],
                sample_names: vec!["prophet-5".to_string(), "kick".to_string()],
                rack_tracks: vec![None, None],
                process_chains: vec![
                    crate::process::TrackProcessChain {
                        slots: vec![crate::process::TrackProcessSlot {
                            instance_id: crate::process::ProcessInstanceId(42),
                            instance_name: Some("json-sparse-h".to_string()),
                            class_name: "json-sparse".to_string(),
                            enabled: true,
                            project_layer: false,
                            inlets: std::collections::BTreeMap::new(),
                            lanes: std::collections::BTreeMap::from([(
                                "amount".to_string(),
                                crate::process::ProcessLane {
                                    values: vec![0.0, 1.0, 0.0, 2.0],
                                },
                            )]),
                            fanout: Default::default(),
                            unbound_ports: Default::default(),
                            expr_source: None,
                            owner_instance: None,
                            bindings: std::collections::BTreeMap::from([(
                                "shape".to_string(),
                                Some(crate::process::ParamTarget::InstrumentParam {
                                    param: "release".to_string(),
                                    param_id: None,
                                }),
                            )]),
                        }],
                    },
                    crate::process::TrackProcessChain::default(),
                ],
                project_process_lane_overrides: Vec::new(),
                project_process_chain: crate::process::TrackProcessChain {
                    slots: vec![crate::process::TrackProcessSlot {
                        instance_id: crate::process::ProcessInstanceId(77),
                        instance_name: Some("json-project-mask-h".to_string()),
                        class_name: "json-project-mask".to_string(),
                        enabled: true,
                        project_layer: true,
                        inlets: std::collections::BTreeMap::new(),
                        lanes: std::collections::BTreeMap::from([(
                            "prob".to_string(),
                            crate::process::ProcessLane {
                                values: vec![1.0, 0.5],
                            },
                        )]),
                        fanout: Default::default(),
                        unbound_ports: Default::default(),
                        expr_source: None,
                        owner_instance: None,
                        bindings: std::collections::BTreeMap::new(),
                    }],
                },
                plock_variant_registries: Vec::new(),
                key_lock_variant_registries: Vec::new(),
                lane_tracks: Vec::new(),
            }],
            macros: Vec::new(),
            next_macro_id: 1,
            arrangement: None,
            use_arrangement: false,
            record_armed: Vec::new(),
            scene_cell_presence: Vec::new(),
            take_pools: Vec::new(),
            track_sounds: Vec::new(),
            track_lane_rosters: Vec::new(),
            track_order: Vec::new(),
            audio_inputs: Vec::new(),
            audio_clips: Vec::new(),
            pattern_clip_meta: Vec::new(),
            loose_patterns: Vec::new(),
        }
    }

    fn scenes_from_project_banks(project: &ProjectFile) -> crate::sequencer::ProjectScenes {
        let snapshots = vec![
            PatternSnapshot::new_default(0, &[]);
            project.patterns.len().max(1)
        ];
        let mut scenes = crate::sequencer::ProjectScenes::from_pattern_snapshots(&snapshots, 0);
        scenes.install_scene_banks(
            project
                .scene_banks
                .iter()
                .map(|bank| crate::sequencer::SceneBank {
                    id: crate::sequencer::SceneBankId(bank.id),
                    name: bank.name.clone(),
                    len: bank.len,
                })
                .collect(),
        );
        scenes
    }

    #[test]
    fn scene_banks_round_trip_boundaries_names_and_ids_without_a_version_bump() {
        let mut project = sample_project();
        project.patterns.push(project.patterns[0].clone());
        project.scene_banks = vec![
            ProjectSceneBank {
                id: 7,
                name: None,
                len: 1,
            },
            ProjectSceneBank {
                id: 19,
                name: Some("Peak".to_string()),
                len: 1,
            },
        ];
        let version = project.version;

        let json = serde_json::to_string(&project).expect("serialize project");
        let loaded: ProjectFile = serde_json::from_str(&json).expect("deserialize project");

        assert_eq!(loaded.version, version);
        assert_eq!(loaded.scene_banks, project.scene_banks);
        let scenes = scenes_from_project_banks(&loaded);
        assert_eq!(
            scenes.banks,
            vec![
                crate::sequencer::SceneBank {
                    id: crate::sequencer::SceneBankId(7),
                    name: None,
                    len: 1,
                },
                crate::sequencer::SceneBank {
                    id: crate::sequencer::SceneBankId(19),
                    name: Some("Peak".to_string()),
                    len: 1,
                },
            ]
        );
        assert_eq!(scenes.next_scene_bank_id(), crate::sequencer::SceneBankId(20));
        assert!(scenes.validate_scene_bank_model().is_ok());
    }

    #[test]
    fn legacy_project_without_scene_banks_loads_as_one_unnamed_bank() {
        let project = sample_project();
        let mut json = serde_json::to_value(&project).expect("serialize project");
        json.as_object_mut()
            .expect("project object")
            .remove("scene_banks");

        let loaded: ProjectFile = serde_json::from_value(json).expect("deserialize legacy project");
        assert!(loaded.scene_banks.is_empty());
        let scenes = scenes_from_project_banks(&loaded);
        assert_eq!(
            scenes.banks,
            vec![crate::sequencer::SceneBank {
                id: crate::sequencer::SceneBankId(1),
                name: None,
                len: 1,
            }]
        );
        assert_eq!(scenes.next_scene_bank_id(), crate::sequencer::SceneBankId(2));
        assert!(scenes.validate_scene_bank_model().is_ok());
    }

    #[test]
    fn inconsistent_serialized_scene_banks_fall_back_instead_of_failing_load() {
        let mut project = sample_project();
        project.patterns.push(project.patterns[0].clone());
        let invalid_banks = [
            vec![ProjectSceneBank { id: 3, name: None, len: 1 }],
            vec![ProjectSceneBank { id: 3, name: None, len: 25 }],
            vec![
                ProjectSceneBank { id: 3, name: None, len: 1 },
                ProjectSceneBank { id: 3, name: None, len: 1 },
            ],
        ];

        for banks in invalid_banks {
            project.scene_banks = banks;
            let json = serde_json::to_string(&project).expect("serialize invalid metadata");
            let loaded: ProjectFile =
                serde_json::from_str(&json).expect("bank metadata must not reject project");
            let scenes = scenes_from_project_banks(&loaded);
            assert_eq!(
                scenes.banks,
                vec![crate::sequencer::SceneBank {
                    id: crate::sequencer::SceneBankId(1),
                    name: None,
                    len: 2,
                }]
            );
            assert!(scenes.validate_scene_bank_model().is_ok());
        }
    }

    fn sample_arrangement() -> ProjectArrangement {
        use crate::sequencer::{ArrClip, ClipId, SceneEvent};
        ProjectArrangement {
            scene_lane: vec![SceneEvent {
                start_beat: 0.0,
                scene: 0,
            }],
            track_lanes: vec![
                Vec::new(),
                vec![ArrClip::new(ClipId(0), 4.0, 8.0, Some(1))],
            ],
            rack_lanes: std::collections::BTreeMap::new(),
            end_beat: 33.25,
            loop_enabled: true,
            loop_range: None,
            next_clip_id: 1,
            audio_lanes: Vec::new(),
            audio_sources: std::collections::BTreeMap::new(),
            next_audio_source_id: 0,
            push_lane: Vec::new(),
            combo_lane: Vec::new(),
            automation: Vec::new(),
        }
    }

    #[test]
    fn project_arrangement_round_trips_through_serialization() {
        let mut project = sample_project();
        project.arrangement = Some(sample_arrangement());
        let json = serde_json::to_string(&project).expect("serialize project with arrangement");
        let restored: ProjectFile =
            serde_json::from_str(&json).expect("deserialize arrangement project");
        assert_eq!(restored.arrangement, Some(sample_arrangement()));
    }

    #[test]
    fn track_send_plocks_round_trip_through_project_serialization() {
        let mut project = sample_project();
        project.patterns[0].track_send_plock_snapshots =
            vec![vec![Vec::new(); MAX_STEPS]; project.tracks.len()];
        project.patterns[0].track_send_plock_snapshots[0][7] = vec![ProjectTrackSend {
            destination: crate::sequencer::DEFAULT_BUS_A_ID,
            amount: 0.73,
        }];

        let json = serde_json::to_string(&project).expect("serialize send p-lock");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize send p-lock");
        let send = &restored.patterns[0].track_send_plock_snapshots[0][7][0];
        assert_eq!(send.destination, crate::sequencer::DEFAULT_BUS_A_ID);
        assert_eq!(send.amount, 0.73);
    }

    #[test]
    fn project_without_arrangement_field_deserializes_with_no_arrangement() {
        let project = sample_project();
        let json = serde_json::to_string(&project).expect("serialize project");
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value
            .as_object_mut()
            .expect("project is a json object")
            .remove("arrangement");
        let restored: ProjectFile =
            serde_json::from_value(value).expect("deserialize pre-arrangement project");
        assert!(restored.arrangement.is_none());
    }

    /// Spec 10: a version <= 4 file carrying the row-model `song` field still
    /// loads — the field is parsed and discarded, so the project opens with
    /// no arrangement instead of failing or migrating.
    #[test]
    fn legacy_song_field_loads_with_no_arrangement_and_is_never_written() {
        let project = sample_project();
        let json = serde_json::to_string(&project).expect("serialize project");
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        let object = value.as_object_mut().expect("project is a json object");
        object.insert("version".to_string(), serde_json::json!(4));
        object.insert(
            "song".to_string(),
            serde_json::json!({
                "rows": [{
                    "id": 0,
                    "start_beat": 0.0,
                    "scene": 0,
                    "overrides": [{"track": 1, "pattern_id": 1, "offset_steps": 0.0}]
                }],
                "end_beat": 33.25,
                "loop_enabled": true,
                "next_row_id": 1
            }),
        );
        let restored: ProjectFile =
            serde_json::from_value(value).expect("a legacy song field must still parse");
        assert!(
            restored.arrangement.is_none(),
            "the legacy song is discarded, not migrated"
        );

        // Even a *structurally invalid* legacy song is tolerated: nothing
        // reads it, so nothing may reject it.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value
            .as_object_mut()
            .expect("project is a json object")
            .insert("song".to_string(), serde_json::json!("not a song at all"));
        let restored: ProjectFile =
            serde_json::from_value(value).expect("a junk song field must still parse");
        assert!(restored.arrangement.is_none());

        // Save never writes it.
        let json = serde_json::to_string(&sample_project()).expect("serialize project");
        assert!(!json.contains("\"song\""), "{json}");
    }

    /// The capture half: a pattern snapshot's bar transposes reach the
    /// serialized pattern.
    #[test]
    fn project_pattern_carries_bar_transposes_from_a_snapshot() {
        use crate::sequencer::{PatternSnapshot, BARS_PER_PATTERN};
        let mut snapshot = PatternSnapshot::new_default(2, &[]);
        snapshot.bar_transpose_snapshots[1][2] = 12.0;
        let pattern = ProjectPattern::from_snapshot(
            &snapshot,
            vec![None; 2],
            vec![String::new(); 2],
            Vec::new(),
        );
        assert_eq!(pattern.bar_transpose_snapshots.len(), 2);
        assert_eq!(pattern.bar_transpose_snapshots[1].len(), BARS_PER_PATTERN);
        assert_eq!(pattern.bar_transpose_snapshots[1][2], 12.0);
        assert!(pattern.bar_transpose_snapshots[0].iter().all(|v| *v == 0.0));
    }

    /// eseq-m14x: per-bar transposes round-trip, a project saved before them
    /// (v11) loads with every bar at 0, and a project that never uses them
    /// writes no key.
    #[test]
    fn bar_transposes_round_trip_and_older_files_load_zeros() {
        let mut project = sample_project();
        project.patterns[0].bar_transpose_snapshots[0][1] = 7.0;
        project.patterns[0].bar_transpose_snapshots[1][3] = -5.0;
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("parse project");
        assert_eq!(restored.patterns[0].bar_transpose_snapshots[0][1], 7.0);
        assert_eq!(restored.patterns[0].bar_transpose_snapshots[1][3], -5.0);
        assert_eq!(restored.patterns[0].bar_transpose_snapshots[0][0], 0.0);

        // A v11 file has no `bar_transpose_snapshots` key at all.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        let object = value.as_object_mut().expect("project is a json object");
        object.insert("version".to_string(), serde_json::json!(11));
        for pattern in object
            .get_mut("patterns")
            .and_then(|patterns| patterns.as_array_mut())
            .expect("patterns array")
        {
            pattern
                .as_object_mut()
                .expect("pattern is a json object")
                .remove("bar_transpose_snapshots");
        }
        let legacy: ProjectFile =
            serde_json::from_value(value).expect("a pre-bar-transpose project must still parse");
        assert!(legacy.patterns[0].bar_transpose_snapshots.is_empty());

        // Untouched projects keep the shape they had.
        let empty = serde_json::to_string(&sample_project()).expect("serialize project");
        assert!(!empty.contains("bar_transpose_snapshots"), "{empty}");
    }

    /// eseq-53y7: the per-track lane roster round-trips, and a project saved
    /// before it (v10) loads with an empty roster — unchanged behavior.
    #[test]
    fn track_lane_rosters_round_trip_and_older_files_load_empty() {
        let mut project = sample_project();
        project.track_lane_rosters = vec![
            vec![crate::process::TrackLaneRosterSlot {
                instance_id: crate::process::ProcessInstanceId(
                    crate::process::TRACK_ROSTER_INSTANCE_ID_BASE,
                ),
                instance_name: "grab 2".to_string(),
                class_name: "lane-grab".to_string(),
            }],
            Vec::new(),
        ];
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("parse project");
        assert_eq!(restored.track_lane_rosters, project.track_lane_rosters);

        // A v10 file has no `track_lane_rosters` key at all.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        let object = value.as_object_mut().expect("project is a json object");
        object.remove("track_lane_rosters");
        object.insert("version".to_string(), serde_json::json!(10));
        let legacy: ProjectFile =
            serde_json::from_value(value).expect("a pre-roster project must still parse");
        assert!(legacy.track_lane_rosters.is_empty());

        // An empty roster is never written, so unaffected projects keep the
        // byte-for-byte shape they had.
        let empty = serde_json::to_string(&sample_project()).expect("serialize project");
        assert!(!empty.contains("track_lane_rosters"), "{empty}");
    }

    #[test]
    fn track_order_round_trips_and_older_files_load_empty() {
        let mut project = sample_project();
        project.track_order = vec![TrackId(2), TrackId(1)];
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("parse project");
        assert_eq!(restored.track_order, vec![TrackId(2), TrackId(1)]);

        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value.as_object_mut().expect("object").remove("track_order");
        let legacy: ProjectFile = serde_json::from_value(value).expect("legacy parses");
        assert!(legacy.track_order.is_empty());

        // A never-reordered project writes no key.
        let empty = serde_json::to_string(&sample_project()).expect("serialize project");
        assert!(!empty.contains("track_order"), "{empty}");
    }

    /// Spec 10, v5 -> v6: a version-5 arrangement may carry explicit-empty
    /// clips, which this version's validation rejects. The file must still
    /// LOAD — the load-time migration drops them, and a project the user
    /// already saved may not become unopenable — while the same content at
    /// version 6 is rejected, since nothing may write one any more.
    #[test]
    fn version_five_arrangements_tolerate_explicit_empty_clips_and_version_six_does_not() {
        use crate::sequencer::{ArrClip, ClipId};

        let mut arrangement = sample_arrangement();
        // A deliberate silence written under the backdrop rule, plus a gap.
        arrangement.track_lanes[1].push(ArrClip::new(ClipId(1), 12.0, 16.0, None));
        arrangement.next_clip_id = 2;
        let mut project = sample_project();
        project.arrangement = Some(arrangement);
        let json = serde_json::to_string(&project).expect("serialize project");

        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value
            .as_object_mut()
            .expect("project is a json object")
            .insert("version".to_string(), serde_json::json!(5));
        let restored: ProjectFile =
            serde_json::from_value(value).expect("a version-5 project must still load");
        let lanes = restored.arrangement.expect("arrangement survives").track_lanes;
        assert_eq!(
            lanes[1].len(),
            2,
            "the raw clips reach the load path, which migrates them"
        );

        // The same file claiming version 6 is refused: silence is a gap now.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value
            .as_object_mut()
            .expect("project is a json object")
            .insert("version".to_string(), serde_json::json!(6));
        let error = match serde_json::from_value::<ProjectFile>(value) {
            Ok(_) => panic!("a version-6 file may not carry a sourceless clip"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("carries no source"), "{error}");
    }

    /// The migration itself, on a fixture shaped like a real v5 project: a
    /// lane GAP that used to play the governing scene's cell must load into
    /// clips that compile to the *same* song, phase offsets included.
    #[test]
    fn version_five_arrangement_migrates_to_an_audibly_identical_song() {
        use crate::sequencer::{
            compile_arrangement, migrate_legacy_backdrops, ArrClip, ClipId, PatternSnapshot,
            ProjectArrangement, ProjectScenes, SceneEvent,
        };

        // The rebuilt-on-load shape: scene j's cell is PatternId(j + 1), two
        // tracks, default 16-step sixteenth patterns (4 beats per cycle).
        let scenes = ProjectScenes::from_pattern_snapshots(
            &[
                PatternSnapshot::new_default(2, &[]),
                PatternSnapshot::new_default(2, &[]),
            ],
            0,
        );
        // Scene 1 launches at beat 6 — deliberately off the 4-beat pattern
        // grid, so the gap after the clip carries a nonzero phase.
        let v5 = ProjectArrangement {
            scene_lane: vec![
                SceneEvent { start_beat: 0.0, scene: 0 },
                SceneEvent { start_beat: 6.0, scene: 1 },
            ],
            track_lanes: vec![
                vec![ArrClip::new(ClipId(0), 3.0, 9.0, Some(2))],
                Vec::new(),
            ],
            rack_lanes: std::collections::BTreeMap::new(),
            end_beat: 16.0,
            loop_enabled: false,
            loop_range: None,
            next_clip_id: 1,
        audio_lanes: Vec::new(),
        audio_sources: std::collections::BTreeMap::new(),
        next_audio_source_id: 0,
        push_lane: Vec::new(),
        combo_lane: Vec::new(),
        automation: Vec::new(),
        };

        let migrated = migrate_legacy_backdrops(&v5, &scenes).expect("migrates");
        migrated.validate(&scenes).expect("valid under the new rules");
        let song = compile_arrangement(&migrated, &scenes).expect("compiles");

        // Track 1 rode the backdrop end to end: scene 0's cell for [0, 6),
        // then scene 1's from beat 6. Track 0's gaps are [0, 3) under scene 0
        // and [9, 16) under scene 1 — the latter 3 beats (12 steps) into the
        // scene, which is exactly the phase the retired `backdrop_override`
        // materialized.
        let at = |beat: f64, track: usize| {
            let row = song
                .rows
                .iter()
                .rev()
                .find(|row| row.start_beat <= beat)
                .expect("a row governs every beat");
            row.overrides
                .iter()
                .find(|over| over.track == track)
                .map(|over| (over.pattern_id, over.offset_steps))
                .expect("every lane states its resolution")
        };
        assert_eq!(at(0.0, 1), (Some(1), 0.0));
        assert_eq!(at(6.0, 1), (Some(2), 0.0));
        assert_eq!(at(0.0, 0), (Some(1), 0.0));
        assert_eq!(at(3.0, 0), (Some(2), 0.0), "the clip itself");
        assert_eq!(at(9.0, 0), (Some(2), 12.0), "the gap keeps the scene phase");
        // And nothing is silent, because nothing was silent under v5.
        for row in &song.rows {
            for over in &row.overrides {
                assert!(over.pattern_id.is_some(), "beat {}", row.start_beat);
            }
        }
    }

    /// `use_arrangement` is vestigial (docs/unified-transport-spec.md 7):
    /// the wire field still parses in both directions so files written by
    /// older builds and by this one stay mutually tolerant.
    #[test]
    fn use_arrangement_preference_round_trips_and_defaults_off() {
        let mut project = sample_project();
        project.use_arrangement = true;
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        assert!(restored.use_arrangement);

        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value
            .as_object_mut()
            .expect("project is a json object")
            .remove("use_arrangement");
        let restored: ProjectFile =
            serde_json::from_value(value).expect("deserialize pre-song-mode project");
        assert!(!restored.use_arrangement);
    }

    #[test]
    fn take_pools_and_scene_cell_presence_round_trip_and_default_empty() {
        let mut project = sample_project();
        project.scene_cell_presence = vec![vec![true, false]];
        project.take_pools = vec![
            ProjectTrackTakePool {
                takes: vec![ProjectTake {
                    id: 3,
                    name: "Take 4".to_string(),
                    total_len_steps: 300,
                    chunks: vec![project.patterns[0].clone(), project.patterns[0].clone()],
                }],
                next_take_id: 4,
            },
            ProjectTrackTakePool::default(),
        ];
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        assert_eq!(restored.scene_cell_presence, vec![vec![true, false]]);
        assert_eq!(restored.take_pools.len(), 2);
        let take = &restored.take_pools[0].takes[0];
        assert_eq!((take.id, take.total_len_steps), (3, 300));
        assert_eq!(take.name, "Take 4");
        assert_eq!(take.chunks.len(), 2);
        assert_eq!(restored.take_pools[0].next_take_id, 4);
        assert!(restored.take_pools[1].takes.is_empty());

        // Legacy files (no fields) load with empty defaults, and a project
        // without takes/bare lanes writes neither field.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        let object = value.as_object_mut().expect("project is a json object");
        object.remove("take_pools");
        object.remove("scene_cell_presence");
        let restored: ProjectFile =
            serde_json::from_value(value).expect("deserialize pre-takes project");
        assert!(restored.take_pools.is_empty());
        assert!(restored.scene_cell_presence.is_empty());
        let bare = sample_project();
        let json = serde_json::to_string(&bare).expect("serialize project");
        assert!(!json.contains("take_pools"), "empty take pools are skipped");
        assert!(!json.contains("scene_cell_presence"), "full presence is skipped");
    }

    /// File version 17 (eseq-a9rf): a compact carrier (one track's lanes)
    /// and the shared lane table both come back as the full-width patterns
    /// older files spelled out.
    #[test]
    fn compact_carriers_and_lane_table_round_trip_to_full_width() {
        let mut project = sample_project();
        let full = project.patterns[0].clone();
        // Track 1's lanes alone, as save writes a carrier for track 1 ...
        let mut compact = full.clone().expand_lanes(&[None, Some(0)], 1);
        compact.lane_tracks = vec![1];
        // ... and what the loader must rebuild: track 1 kept, track 0 default.
        let expected = serde_json::to_value(full.clone().expand_lanes(&[None, Some(1)], 2))
            .expect("encode expected");
        project.take_pools = vec![
            ProjectTrackTakePool::default(),
            ProjectTrackTakePool {
                takes: vec![ProjectTake {
                    id: 1,
                    name: "Take 1".to_string(),
                    total_len_steps: 16,
                    chunks: vec![compact.clone()],
                }],
                next_take_id: 2,
            },
        ];
        project.track_sounds = vec![
            ProjectTrackSounds::default(),
            ProjectTrackSounds {
                orphan_sounds: vec![ProjectOrphanSound { patch: 1, mix: 1, data: compact }],
                ..ProjectTrackSounds::default()
            },
        ];
        // Many identical scenes, as a real set has: their large lanes share.
        project.patterns = vec![full.clone(); 8];

        let mut bytes = Vec::new();
        lane_table::write_project(&mut bytes, &project).expect("write project");
        let json = String::from_utf8(bytes).expect("utf-8");
        assert!(json.contains("\"lane_table\"") && json.contains("\"lane_tracks\""));
        assert!(
            json.len() < serde_json::to_string(&project).unwrap().len(),
            "shared lanes make the file smaller"
        );

        let restored = lane_table::read_project(&json).expect("read project");
        let encode = |pattern: &ProjectPattern| serde_json::to_value(pattern).unwrap();
        assert_eq!(encode(&restored.take_pools[1].takes[0].chunks[0]), expected);
        assert_eq!(encode(&restored.track_sounds[1].orphan_sounds[0].data), expected);
        assert_eq!(restored.patterns.len(), 8);
        for pattern in &restored.patterns {
            assert_eq!(encode(pattern), encode(&full));
        }
    }

    #[test]
    fn takes_with_no_chunks_are_rejected_on_load() {
        let mut project = sample_project();
        project.take_pools = vec![ProjectTrackTakePool {
            takes: vec![ProjectTake {
                id: 1,
                name: "Ghost".to_string(),
                total_len_steps: 16,
                chunks: Vec::new(),
            }],
            next_take_id: 2,
        }];
        let json = serde_json::to_string(&project).expect("serialize project");
        let error = match serde_json::from_str::<ProjectFile>(&json) {
            Ok(_) => panic!("a take with no chunk patterns must be rejected"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("has no chunk patterns"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn orphan_sound_carriers_round_trip_and_default_empty() {
        let mut project = sample_project();
        project.track_sounds = vec![ProjectTrackSounds {
            cells: vec![ProjectSoundRefs { patch: 5, mix: 6 }],
            patterns: vec![None],
            takes: Vec::new(),
            track: None,
            orphan_sounds: vec![ProjectOrphanSound {
                patch: 5,
                mix: 6,
                data: project.patterns[0].clone(),
            }],
            patch_meta: Vec::new(),
            mix_meta: Vec::new(),
        }];
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        let sounds = &restored.track_sounds[0];
        assert_eq!(sounds.orphan_sounds.len(), 1);
        assert_eq!(
            (sounds.orphan_sounds[0].patch, sounds.orphan_sounds[0].mix),
            (5, 6)
        );

        // Files written before carriers existed load with the empty default,
        // and a track with no bare-cell-only entities writes no field.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        let sounds = value
            .as_object_mut()
            .and_then(|object| object.get_mut("track_sounds"))
            .and_then(|sounds| sounds.as_array_mut())
            .and_then(|sounds| sounds[0].as_object_mut())
            .expect("track sounds entry is a json object");
        sounds.remove("orphan_sounds");
        let restored: ProjectFile =
            serde_json::from_value(value).expect("deserialize pre-carrier project");
        assert!(restored.track_sounds[0].orphan_sounds.is_empty());
        let mut bare = sample_project();
        bare.track_sounds = vec![ProjectTrackSounds::default()];
        let json = serde_json::to_string(&bare).expect("serialize project");
        assert!(!json.contains("orphan_sounds"), "empty carriers are skipped");
    }

    /// §17.11 display metadata rides `track_sounds` additively: it round
    /// trips, older v7 files without the keys still load (auto-assignment is
    /// the loader's job), and empty metadata writes no field.
    #[test]
    fn sound_entity_meta_round_trips_and_defaults_empty() {
        let mut project = sample_project();
        project.track_sounds = vec![ProjectTrackSounds {
            cells: vec![ProjectSoundRefs { patch: 5, mix: 6 }],
            patterns: vec![None],
            takes: Vec::new(),
            track: None,
            orphan_sounds: Vec::new(),
            patch_meta: vec![ProjectSoundEntityMeta {
                id: 5,
                name: "Warm Keys".to_string(),
                color: 2,
            }],
            mix_meta: vec![ProjectSoundEntityMeta {
                id: 6,
                name: "Mix 7".to_string(),
                color: -1,
            }],
        }];
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        let sounds = &restored.track_sounds[0];
        assert_eq!(sounds.patch_meta.len(), 1);
        assert_eq!(sounds.patch_meta[0].id, 5);
        assert_eq!(sounds.patch_meta[0].name, "Warm Keys");
        assert_eq!(sounds.patch_meta[0].color, 2);
        assert_eq!(sounds.mix_meta[0].color, -1, "name-only survives");

        // Older v7 files without the metadata keys still load.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        let sounds = value
            .as_object_mut()
            .and_then(|object| object.get_mut("track_sounds"))
            .and_then(|sounds| sounds.as_array_mut())
            .and_then(|sounds| sounds[0].as_object_mut())
            .expect("track sounds entry is a json object");
        sounds.remove("patch_meta");
        sounds.remove("mix_meta");
        let restored: ProjectFile =
            serde_json::from_value(value).expect("deserialize pre-metadata project");
        assert!(restored.track_sounds[0].patch_meta.is_empty());
        assert!(restored.track_sounds[0].mix_meta.is_empty());

        // A color-less entry defaults to -1 (name-only) rather than failing.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value["track_sounds"][0]["patch_meta"][0]
            .as_object_mut()
            .expect("meta entry is an object")
            .remove("color");
        let restored: ProjectFile =
            serde_json::from_value(value).expect("deserialize color-less metadata");
        assert_eq!(restored.track_sounds[0].patch_meta[0].color, -1);

        // Empty metadata writes no field.
        let mut bare = sample_project();
        bare.track_sounds = vec![ProjectTrackSounds::default()];
        let json = serde_json::to_string(&bare).expect("serialize project");
        assert!(!json.contains("patch_meta"), "empty metadata is skipped");
    }

    #[test]
    fn rack_config_round_trips_and_defaults_none() {
        let mut project = sample_project();
        project.groups = vec![ProjectTrackGroup {
            id: 3,
            name: "Kit".to_string(),
            color: [0.4, 0.2, 0.6],
            collapsed: false,
            members: vec![0, 1],
            bus_id: 7,
            rack: Some(ProjectRackConfig {
                clips: Vec::new(),
                next_clip_id: 0,
                groove: Default::default(),
                sequencers: Vec::new(),
                pads: vec![
                    ProjectRackPad::new(36, 0),
                    ProjectRackPad::new(38, 1),
                ],
                choke_groups: vec![None, Some(1)],
                clip_grooves: Vec::new(),
            }),
            rack_members: Vec::new(),
        }];
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        let rack = restored.groups[0].rack.as_ref().expect("rack survives the round trip");
        assert_eq!(rack.pads[0], ProjectRackPad::new(36, 0));
        assert_eq!(rack.pads[1], ProjectRackPad::new(38, 1));
        assert_eq!(rack.choke_groups, vec![None, Some(1)]);

        // A project written before drum rack v2 has no `rack` key at all.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value["groups"][0]
            .as_object_mut()
            .expect("group is a json object")
            .remove("rack");
        let restored: ProjectFile =
            serde_json::from_value(value).expect("deserialize pre-rack project");
        assert!(restored.groups[0].rack.is_none());
        assert!(!restored.groups[0].is_rack());
    }

    /// Pad roles (eseq-groove.10): an explicit role round-trips on its pad, a
    /// Standard pad writes no `role` key, and a project saved before roles
    /// loads with every pad Standard (its role inferred from its note).
    #[test]
    fn rack_pad_variants_round_trip_and_plain_pads_serialize_unchanged() {
        let mut project = sample_project();
        let mut tight = ProjectRackPad::new_variant(DRUM_RACK_FIRST_PAD_NOTE + 2, 0, 1);
        tight.name = Some("tight".to_string());
        tight.values.insert("decay".to_string(), 0.1);
        project.groups = vec![ProjectTrackGroup {
            id: 3,
            name: "Kit".to_string(),
            color: [0.4, 0.2, 0.6],
            collapsed: false,
            members: vec![0],
            bus_id: 7,
            rack: Some(ProjectRackConfig {
                pads: vec![ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE, 0), tight.clone()],
                choke_groups: vec![None, None],
                ..Default::default()
            }),
            rack_members: Vec::new(),
        }];
        let json = serde_json::to_string(&project).expect("serialize project");
        assert_eq!(json.matches("\"variant\"").count(), 1, "plain pads omit it: {json}");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        let rack = restored.groups[0].rack.as_ref().expect("rack");
        assert!(rack.pads[0].is_plain());
        assert_eq!(rack.pads[1], tight);
        assert_eq!(rack.pad_index_for_member(0), Some(0), "the plain pad is the member's pad");
        assert_eq!(rack.pad_index_for_variant(0, 1), Some(1));
        assert_eq!(rack.variant_pads_of(0).count(), 1);
        assert_eq!(rack.next_variant_id(0), 2);
    }

    #[test]
    fn rack_sanitize_keeps_variants_and_dedups_member_variant_pairs() {
        let mut rack = ProjectRackConfig::default();
        rack.push_pad(ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE, 0));
        rack.push_pad(ProjectRackPad::new_variant(DRUM_RACK_FIRST_PAD_NOTE + 1, 0, 1));
        rack.push_pad(ProjectRackPad::new_variant(DRUM_RACK_FIRST_PAD_NOTE + 2, 0, 2));
        // Duplicate (member, variant): dropped.
        rack.push_pad(ProjectRackPad::new_variant(DRUM_RACK_FIRST_PAD_NOTE + 3, 0, 1));
        // A second plain pad for member 0: dropped.
        rack.push_pad(ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE + 4, 0));
        rack.sanitize(1);
        let notes: Vec<i32> = rack.pads.iter().map(|pad| pad.pad_note).collect();
        assert_eq!(
            notes,
            vec![
                DRUM_RACK_FIRST_PAD_NOTE,
                DRUM_RACK_FIRST_PAD_NOTE + 1,
                DRUM_RACK_FIRST_PAD_NOTE + 2
            ]
        );
        assert_eq!(rack.choke_groups.len(), rack.pads.len());
    }

    #[test]
    fn rack_sanitize_clears_chop_marks_on_plain_pads_and_duplicates() {
        let mut rack = ProjectRackConfig::default();
        let chop = |note: i32, variant: u32, chop: u16| ProjectRackPad {
            chop: Some(chop),
            ..ProjectRackPad::new_variant(DRUM_RACK_FIRST_PAD_NOTE + note, 0, variant)
        };
        rack.push_pad(chop(0, 0, 1));
        rack.push_pad(chop(1, 1, 1));
        rack.push_pad(chop(2, 2, 1));
        rack.push_pad(chop(3, 3, 2));
        rack.sanitize(1);
        let marks: Vec<Option<u16>> = rack.pads.iter().map(|pad| pad.chop).collect();
        assert_eq!(marks, vec![None, Some(1), None, Some(2)]);
        assert_eq!(rack.pads.len(), 4, "a bad mark never drops the pad");
        let order: Vec<u32> = rack.chop_pads_of(0).iter().map(|pad| pad.variant).collect();
        assert_eq!(order, vec![1, 3]);
    }

    #[test]
    fn rack_member_removal_drops_its_variants_and_shifts_later_members() {
        let mut rack = ProjectRackConfig::default();
        rack.push_pad(ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE, 0));
        rack.push_pad(ProjectRackPad::new_variant(DRUM_RACK_FIRST_PAD_NOTE + 1, 0, 1));
        rack.push_pad(ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE + 2, 1));
        rack.push_pad(ProjectRackPad::new_variant(DRUM_RACK_FIRST_PAD_NOTE + 3, 1, 1));
        rack.remap_after_member_removed(0);
        assert_eq!(rack.pads.len(), 2);
        assert!(rack.pads.iter().all(|pad| pad.member == 0));
        assert_eq!(rack.pad_index_for_variant(0, 1), Some(1));
    }

    #[test]
    fn rack_with_only_a_variant_for_a_member_regains_a_plain_pad_on_repair() {
        let mut rack = ProjectRackConfig::default();
        rack.push_pad(ProjectRackPad::new_variant(DRUM_RACK_FIRST_PAD_NOTE, 0, 3));
        assert_eq!(rack.map_unmapped_members(1), 1);
        assert!(rack.pad_index_for_member(0).is_some());
        assert!(rack.pad_index_for_variant(0, 3).is_some());
    }

    #[test]
    fn rack_pad_roles_round_trip_and_old_projects_load_without_roles() {
        let mut project = sample_project();
        // F1 (the layout's low tom), tagged Snare.
        let mut snare = ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE + 5, 1);
        snare.role = Some(PadRole::Snare);
        project.groups = vec![ProjectTrackGroup {
            id: 3,
            name: "Kit".to_string(),
            color: [0.4, 0.2, 0.6],
            collapsed: false,
            members: vec![0, 1],
            bus_id: 7,
            rack: Some(ProjectRackConfig {
                // C1: the layout's kick.
                pads: vec![ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE, 0), snare],
                choke_groups: vec![None, None],
                ..Default::default()
            }),
            rack_members: Vec::new(),
        }];
        let json = serde_json::to_string(&project).expect("serialize project");
        assert_eq!(json.matches("\"role\"").count(), 1, "only the tagged pad: {json}");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        let rack = restored.groups[0].rack.as_ref().expect("rack");
        assert_eq!(rack.pads[0].role, None);
        assert_eq!(rack.pads[0].effective_role(), Some(PadRole::Kick), "standard layout");
        assert_eq!(rack.pads[1].role, Some(PadRole::Snare));
        assert_eq!(
            rack.pads[1].effective_role(),
            Some(PadRole::Snare),
            "explicit beats the layout's low tom on F1"
        );

        let old = json.replace(",\"role\":\"snare\"", "");
        assert!(!old.contains("\"role\""));
        let restored: ProjectFile = serde_json::from_str(&old).expect("pre-role project loads");
        let rack = restored.groups[0].rack.as_ref().expect("rack");
        assert!(rack.pads.iter().all(|pad| pad.role.is_none()));
        assert_eq!(rack.pads[1].effective_role(), Some(PadRole::TomLow));
    }

    /// Rack clips (rack-clips spec 3): the bank, the per-scene pointers and the
    /// rack-owned overrides survive a round trip, and a pre-feature file loads
    /// as a legacy rack with an empty bank.
    #[test]
    fn rack_clips_round_trip_and_default_to_a_legacy_rack() {
        let mut project = sample_project();
        let clip_pattern = project.patterns[0].clone();
        project.groups = vec![ProjectTrackGroup {
            id: 3,
            name: "Break".to_string(),
            color: [0.4, 0.2, 0.6],
            collapsed: true,
            members: vec![0, 1],
            bus_id: 7,
            rack: Some(ProjectRackConfig {
                sequencers: Vec::new(),
                pads: vec![
                    ProjectRackPad::new(36, 0),
                    ProjectRackPad::new(38, 1),
                ],
                choke_groups: vec![None, None],
                clips: vec![ProjectRackClip {
                    id: 4,
                    name: "Jungle".to_string(),
                    color: Some([0.1, 0.2, 0.3]),
                    members: vec![true, false],
                    pattern: clip_pattern,
                    graph_overrides: vec![ProjectGraphOverrides {
                        sequencer_id: 11,
                        sequencer_name: "gvr".to_string(),
                        owner_rack: Some(3),
                        ..Default::default()
                    }],
                    scene_slots: Default::default(),
                    bus_chain: None,
                }],
                next_clip_id: 5,
                groove: Default::default(),
                clip_grooves: Vec::new(),
            }),
            rack_members: Vec::new(),
        }];
        project.scene_rack_clips = vec![vec![(3, 4)]];

        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        let rack = restored.groups[0].rack.as_ref().expect("rack survives");
        assert_eq!(rack.next_clip_id, 5);
        assert_eq!(rack.clips.len(), 1);
        assert_eq!(rack.clips[0].id, 4);
        assert_eq!(rack.clips[0].name, "Jungle");
        assert_eq!(rack.clips[0].members, vec![true, false]);
        assert_eq!(rack.clips[0].graph_overrides[0].owner_rack, Some(3));
        assert_eq!(restored.scene_rack_clips, vec![vec![(3, 4)]]);

        // A pre-v13 file carries neither key; every rack loads as legacy.
        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value.as_object_mut().expect("object").remove("scene_rack_clips");
        let group = value["groups"][0]["rack"].as_object_mut().expect("rack object");
        group.remove("clips");
        group.remove("next_clip_id");
        let restored: ProjectFile =
            serde_json::from_value(value).expect("deserialize pre-clip project");
        let rack = restored.groups[0].rack.as_ref().expect("rack");
        assert!(rack.clips.is_empty(), "no bank means a legacy rack");
        assert_eq!(rack.next_clip_id, 0);
        assert!(restored.scene_rack_clips.is_empty());
    }

    fn test_groove(id: GrooveId, name: &str) -> ProjectGroove {
        let slot = |offset: f32, source: GrooveSlotSource| GrooveSlot {
            offset,
            velocity_scale: 1.25,
            spread: 0.05,
            source,
        };
        let row = |offset: f32| GrooveRow {
            slots: (0..16)
                .map(|index| {
                    if index % 4 == 0 {
                        slot(offset, GrooveSlotSource::Measured)
                    } else {
                        slot(offset * 0.5, GrooveSlotSource::FilledFromNeighbors)
                    }
                })
                .collect(),
        };
        ProjectGroove {
            id,
            name: name.to_string(),
            period_beats: 4.0,
            resolution_beats: 0.25,
            pad_rows: vec![GroovePadRow { pad_note: 42, role: None, row: row(0.2) }],
            shared_row: row(0.1),
        }
    }

    /// The project groove pool (docs/rack-groove-spec.md rev 2,
    /// eseq-groove.9): the pool and each rack's pool reference survive a
    /// round trip; a pre-v15 file (no pool, no rack `groove` key) loads with
    /// an empty pool and ungrooved racks and writes nothing groove-related
    /// back out; a rev-1 rack reference (`{"rack": id}`, never shipped) reads
    /// as no groove instead of failing the load.
    #[test]
    fn groove_pool_round_trips_and_older_projects_load_unchanged() {
        let mut project = sample_project();
        let mut rack = ProjectRackConfig {
            pads: vec![
                ProjectRackPad::new(36, 0),
                ProjectRackPad::new(42, 1),
            ],
            choke_groups: vec![None, None],
            ..Default::default()
        };
        let plain_rack = rack.clone();
        rack.groove = RackGrooveSettings {
            active: Some(2),
            timing_amount: 0.8,
            velocity_amount: 0.5,
            random_amount: 0.25,
            ..Default::default()
        };
        project.grooves = vec![test_groove(1, "Dilla"), test_groove(2, "Madlib")];
        project.groups = vec![ProjectTrackGroup {
            id: 3,
            name: "Kit".to_string(),
            color: [0.4, 0.2, 0.6],
            collapsed: false,
            members: vec![0, 1],
            bus_id: 7,
            rack: Some(rack.clone()),
            rack_members: Vec::new(),
        }];
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        assert_eq!(restored.grooves, project.grooves, "the pool round-trips exactly");
        let restored_rack = restored.groups[0].rack.as_ref().expect("rack");
        assert_eq!(restored_rack, &rack, "the rack's pool reference round-trips");
        assert_eq!(
            restored_rack.active_groove(&restored.grooves).map(|g| g.name.as_str()),
            Some("Madlib")
        );
        let dilla = crate::groove::pool_groove(&restored.grooves, 1).unwrap();
        assert_eq!(dilla.row_for_pad(42, None).slots[0].offset, 0.2);
        assert_eq!(dilla.row_for_pad(36, None).slots[0].offset, 0.1, "no row: the shared row");
        assert_eq!(crate::groove::next_pool_groove_id(&restored.grooves), 3);
        let value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        assert_eq!(value["groups"][0]["rack"]["groove"]["active"], 2, "a plain pool id");
        assert!(value["groups"][0]["rack"].get("grooves").is_none(), "no rack-owned list");

        // A pre-v15 file has no pool and no rack groove key.
        let mut value = value;
        value.as_object_mut().unwrap().remove("grooves");
        value["groups"][0]["rack"].as_object_mut().unwrap().remove("groove");
        let restored: ProjectFile =
            serde_json::from_value(value.clone()).expect("deserialize pre-groove project");
        assert!(restored.grooves.is_empty());
        let old_rack = restored.groups[0].rack.as_ref().expect("rack");
        assert_eq!(old_rack, &plain_rack, "an old rack loads ungrooved");
        assert!(old_rack.active_groove(&restored.grooves).is_none());
        let rewritten = serde_json::to_value(&restored).expect("serialize old project");
        assert!(rewritten.get("grooves").is_none(), "an empty pool writes no key");
        assert!(rewritten["groups"][0]["rack"].get("groove").is_none());
        assert_eq!(
            serde_json::to_value(&plain_rack).expect("plain rack"),
            rewritten["groups"][0]["rack"],
            "a groove-less rack serializes exactly as before the feature"
        );

        // A rev-1 rack reference reads as no groove; the rest of the rack
        // settings still load.
        value["groups"][0]["rack"]["groove"] =
            serde_json::json!({"active": {"rack": 2}, "timing_amount": 0.5});
        value["groups"][0]["rack"]["grooves"] = serde_json::json!([]);
        let restored: ProjectFile =
            serde_json::from_value(value).expect("a rev-1 rack reference still loads");
        let rack = restored.groups[0].rack.as_ref().unwrap();
        assert_eq!(rack.groove.active, None);
        assert_eq!(rack.groove.timing_amount, 0.5);
        assert!(project_file_version() >= 15);
    }

    #[test]
    fn groove_pool_repair_drops_malformed_grooves_and_racks_drop_dangling_selection() {
        let mut short = test_groove(2, "Short");
        short.shared_row.slots.pop();
        let mut bad_grid = test_groove(3, "Bad grid");
        bad_grid.resolution_beats = 0.3;
        let mut duplicate_pad = test_groove(4, "Duplicate pad");
        duplicate_pad.pad_rows.push(duplicate_pad.pad_rows[0].clone());
        let mut pool = vec![
            test_groove(1, "Good"),
            short,
            bad_grid,
            duplicate_pad,
            test_groove(1, "Same id"),
            test_groove(0, "Zero id"),
        ];
        assert!(crate::groove::repair_groove_pool(&mut pool));
        assert_eq!(pool.len(), 1);
        assert_eq!(pool[0].name, "Good");
        assert!(!crate::groove::repair_groove_pool(&mut pool), "a repaired pool is stable");

        let mut rack = ProjectRackConfig {
            groove: RackGrooveSettings {
                active: Some(2),
                timing_amount: 7.0,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(rack.repair_groove_selection(&pool));
        assert_eq!(rack.groove.active, None, "the selected groove was dropped");
        assert_eq!(rack.groove.timing_amount, 1.5);
        assert!(!rack.repair_groove_selection(&pool), "a repaired rack is stable");
        rack.groove.active = Some(1);
        assert!(!rack.repair_groove_selection(&pool), "a live reference stays");

        // A clip's own groove is repaired the same way: its dangling id would
        // otherwise pick up the next groove the pool hands out as id 2.
        rack.clip_grooves.push(RackClipGroove {
            clip: 7,
            settings: RackGrooveSettings {
                active: Some(2),
                timing_amount: 7.0,
                ..Default::default()
            },
        });
        assert!(rack.repair_groove_selection(&pool));
        assert_eq!(rack.clip_grooves[0].settings.active, None);
        assert_eq!(rack.clip_grooves[0].settings.timing_amount, 1.5);
        assert_eq!(rack.groove.active, Some(1), "the rack's live reference stays");
        assert!(!rack.repair_groove_selection(&pool), "a repaired clip is stable");
    }

    #[test]
    fn rack_sanitize_enforces_pad_invariants() {
        let mut rack = ProjectRackConfig {
            clips: Vec::new(),
            next_clip_id: 0,
            groove: Default::default(),
            sequencers: Vec::new(),
            pads: vec![
                ProjectRackPad::new(36, 0),
                // Duplicate pad note.
                ProjectRackPad::new(36, 1),
                // Member already backs pad 0.
                ProjectRackPad::new(40, 0),
                // Member is out of range.
                ProjectRackPad::new(42, 9),
                ProjectRackPad::new(44, 2),
            ],
            choke_groups: vec![Some(1), Some(2), Some(3), Some(4), Some(5)],
            clip_grooves: Vec::new(),
        };
        rack.sanitize(3);
        assert_eq!(
            rack.pads,
            vec![
                ProjectRackPad::new(36, 0),
                ProjectRackPad::new(44, 2),
            ],
        );
        assert_eq!(rack.choke_groups, vec![Some(1), Some(5)]);
    }

    /// eseq-4b5.15 shrank the pad-note domain from 0..127 to C1..D#8. A pad
    /// saved outside it would be invisible to every grid page and un-nudgeable,
    /// so sanitize moves it onto the next free in-domain note.
    #[test]
    fn rack_sanitize_migrates_out_of_domain_pad_notes() {
        let mut rack = ProjectRackConfig {
            clips: Vec::new(),
            next_clip_id: 0,
            groove: Default::default(),
            sequencers: Vec::new(),
            pads: vec![
                ProjectRackPad::new(36, 0),
                // Legal before eseq-4b5.15, above D#8 now.
                ProjectRackPad::new(96, 1),
            ],
            choke_groups: vec![Some(1), Some(2)],
            clip_grooves: Vec::new(),
        };
        rack.sanitize(2);
        assert_eq!(
            rack.pads,
            vec![
                ProjectRackPad::new(36, 0),
                ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE, 1),
            ],
            "the out-of-domain pad lands on the next free in-domain note"
        );
        assert_eq!(rack.choke_groups, vec![Some(1), Some(2)]);
        assert_eq!(rack.map_unmapped_members(2), 0, "no member is left padless");
    }

    /// Regression: the migration used to drop the out-of-domain pad and let
    /// `map_unmapped_members` re-land its member, which appended `None` to the
    /// parallel `choke_groups` vec. A pre-eseq-4b5.15 kit with a closed hat at
    /// 90 and an open hat at 91 in choke group 1 then loaded with both pads
    /// remapped but no choke at all — the open hat silently stopped cutting the
    /// closed one.
    #[test]
    fn rack_sanitize_preserves_choke_groups_across_the_pad_note_migration() {
        let mut rack = ProjectRackConfig {
            clips: Vec::new(),
            next_clip_id: 0,
            groove: Default::default(),
            sequencers: Vec::new(),
            pads: vec![
                ProjectRackPad::new(90, 0),
                ProjectRackPad::new(91, 1),
            ],
            choke_groups: vec![Some(1), Some(1)],
            clip_grooves: Vec::new(),
        };
        rack.sanitize(2);
        assert_eq!(rack.map_unmapped_members(2), 0);

        for pad in &rack.pads {
            assert!(
                (DRUM_RACK_FIRST_PAD_NOTE..=DRUM_RACK_LAST_PAD_NOTE).contains(&pad.pad_note),
                "pad {pad:?} should be migrated into the pad-note domain",
            );
        }
        let closed = rack.pad_index_for_member(0).expect("closed hat keeps a pad");
        let open = rack.pad_index_for_member(1).expect("open hat keeps a pad");
        assert_eq!(rack.choke_group(closed), Some(1));
        assert_eq!(
            rack.choke_group(open),
            rack.choke_group(closed),
            "both hats stay in their original choke group",
        );
        assert_eq!(rack.choke_groups.len(), rack.pads.len(), "arrays stay parallel");
    }

    /// A rack with no free in-domain note left cannot re-land a migrated pad,
    /// so that pad is dropped — with its choke entry, keeping the arrays
    /// parallel.
    #[test]
    fn rack_sanitize_drops_a_migrated_pad_when_no_free_note_remains() {
        let mut rack = ProjectRackConfig::default();
        for (member, pad_note) in (DRUM_RACK_FIRST_PAD_NOTE..=DRUM_RACK_LAST_PAD_NOTE).enumerate() {
            rack.push_pad(ProjectRackPad::new(pad_note, member));
        }
        let full = rack.pads.len();
        rack.push_pad(ProjectRackPad::new(120, full));
        rack.set_choke_group(full, Some(3));

        rack.sanitize(full + 1);

        assert_eq!(rack.pads.len(), full);
        assert_eq!(rack.choke_groups.len(), full);
        assert_eq!(rack.pad_index_for_member(full), None);
    }

    /// eseq-4b5.8: projects saved before every attach path mapped a pad hold
    /// rack members with no pad — invisible in the grid and unplayable. Load
    /// repairs them onto free notes in member order.
    #[test]
    fn rack_maps_unmapped_members_onto_free_pad_notes() {
        let mut rack = ProjectRackConfig::default();
        rack.push_pad(ProjectRackPad::new(36, 1));
        rack.set_choke_group(0, Some(2));

        // Members 0, 2 and 3 arrived through a mixer drop and got no pad.
        assert_eq!(rack.map_unmapped_members(4), 3);
        assert_eq!(
            rack.pads,
            vec![
                ProjectRackPad::new(36, 1),
                ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE, 0),
                ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE + 1, 2),
                ProjectRackPad::new(DRUM_RACK_FIRST_PAD_NOTE + 2, 3),
            ],
            "free notes are claimed lowest-first, skipping the taken one",
        );
        assert_eq!(
            rack.choke_groups,
            vec![Some(2), None, None, None],
            "repair never disturbs an existing pad's choke group",
        );

        // A rack that already maps every member is left alone.
        assert_eq!(rack.map_unmapped_members(4), 0);
        assert_eq!(rack.pads.len(), 4);
    }

    /// The pad map is finite: a rack with every note taken cannot map more
    /// members, and says so instead of looping or panicking.
    #[test]
    fn rack_with_every_pad_note_taken_has_no_free_note() {
        let mut rack = ProjectRackConfig::default();
        for (member, pad_note) in (DRUM_RACK_FIRST_PAD_NOTE..=DRUM_RACK_LAST_PAD_NOTE).enumerate() {
            rack.push_pad(ProjectRackPad::new(pad_note, member));
        }
        assert_eq!(rack.next_free_pad_note(), None);
        let members = rack.pads.len();
        assert_eq!(rack.map_unmapped_members(members + 4), 0);
        assert_eq!(rack.pads.len(), members);
    }

    #[test]
    fn track_tuning_round_trips_sparsely_and_is_omitted_when_untouched() {
        use crate::scale::{CustomScale, TrackTuning, TuningMode};
        assert_eq!(ProjectTrackTuning::from_tuning(&TrackTuning::DEFAULT), None);

        let mut tuning = TrackTuning::DEFAULT;
        tuning.root = 7;
        tuning.morph = 0.4;
        tuning.mode = TuningMode::Map;
        tuning.offsets[2] = -13.7;
        tuning.disabled = 1 << 5;
        tuning.custom = Some(std::sync::Arc::new(CustomScale {
            name: "tri".to_string(),
            cents: vec![0.0, 400.0, 800.0],
            period: 1200.0,
        }));
        let stored = ProjectTrackTuning::from_tuning(&tuning).expect("edited tuning persists");
        assert_eq!(stored.offsets, vec![(2, -13.7)]);
        assert_eq!(stored.disabled, vec![5]);
        let json = serde_json::to_string(&stored).unwrap();
        let loaded: ProjectTrackTuning = serde_json::from_str(&json).unwrap();
        assert_eq!(loaded.into_tuning(), tuning);

        // A hand-edited file cannot smuggle in a broken table.
        let hostile: ProjectTrackTuning = serde_json::from_str(
            r#"{"root":30,"morph":7,"offsets":[[99,5.0]],"disabled":[70],
                "custom":{"name":"x","cents":[],"period":0}}"#,
        )
        .unwrap();
        let sanitized = hostile.into_tuning();
        assert_eq!(sanitized.root, 6);
        assert_eq!(sanitized.morph, 1.0);
        assert!(!sanitized.has_degree_edits());
        assert!(sanitized.custom.is_none());
    }

    #[test]
    fn rack_remap_after_member_removed_drops_its_pad_and_shifts_the_rest() {
        let mut rack = ProjectRackConfig::default();
        rack.push_pad(ProjectRackPad::new(36, 0));
        rack.push_pad(ProjectRackPad::new(38, 1));
        rack.push_pad(ProjectRackPad::new(40, 2));
        rack.set_choke_group(2, Some(4));

        rack.remap_after_member_removed(1);

        assert_eq!(
            rack.pads,
            vec![
                ProjectRackPad::new(36, 0),
                ProjectRackPad::new(40, 1),
            ],
        );
        assert_eq!(rack.choke_groups, vec![None, Some(4)]);
        assert_eq!(rack.pad_index_for_note(38), None);
        assert_eq!(rack.pad_index_for_member(1), Some(1));
        assert_eq!(rack.choke_group(1), Some(4));
    }

    #[test]
    fn record_armed_round_trips_and_defaults_off() {
        let mut project = sample_project();
        project.record_armed = vec![true, false];
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        assert_eq!(restored.record_armed, vec![true, false]);

        let mut value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        value
            .as_object_mut()
            .expect("project is a json object")
            .remove("record_armed");
        let restored: ProjectFile =
            serde_json::from_value(value).expect("deserialize pre-arm project");
        assert!(restored.record_armed.is_empty());

        // Nothing armed writes no field at all.
        let bare = sample_project();
        let json = serde_json::to_string(&bare).expect("serialize project");
        assert!(!json.contains("record_armed"), "all-off arm flags are skipped");
    }

    #[test]
    fn clip_take_references_validate_against_serialized_take_pools() {
        use crate::sequencer::{ArrClip, ClipId};
        let mut project = sample_project();
        project.take_pools = vec![
            ProjectTrackTakePool {
                takes: vec![ProjectTake {
                    id: 3,
                    name: "Take 4".to_string(),
                    total_len_steps: 300,
                    chunks: vec![project.patterns[0].clone()],
                }],
                next_take_id: 4,
            },
            ProjectTrackTakePool::default(),
        ];
        let mut arrangement = sample_arrangement();
        arrangement.track_lanes[0] = vec![ArrClip::new_take(ClipId(1), 0.0, 4.0, 3, 10.0)];
        arrangement.next_clip_id = 2;
        project.arrangement = Some(arrangement.clone());
        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("take reference loads");
        assert_eq!(
            restored.arrangement.unwrap().track_lanes[0][0].take_id,
            Some(3)
        );

        // A clip referencing a take absent from the serialized pools is
        // rejected at deserialize time.
        arrangement.track_lanes[0] = vec![ArrClip::new_take(ClipId(1), 0.0, 4.0, 9, 0.0)];
        project.arrangement = Some(arrangement);
        let json = serde_json::to_string(&project).expect("serialize project");
        let error = match serde_json::from_str::<ProjectFile>(&json) {
            Ok(_) => panic!("dangling take reference must be rejected"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("take 9"), "{error}");
    }

    #[test]
    fn project_with_invalid_arrangement_is_rejected_on_load() {
        use crate::sequencer::{ArrClip, ClipId, SceneEvent};
        // The sample project has one scene and two tracks; each case below
        // violates one spec 6.1 rule and must fail deserialization with an
        // actionable error instead of being clamped or dropped.
        let cases: Vec<(&str, Box<dyn Fn(&mut ProjectArrangement)>)> = vec![
            (
                "scene",
                Box::new(|arrangement| {
                    arrangement.scene_lane.push(SceneEvent {
                        start_beat: 4.0,
                        scene: 7,
                    })
                }),
            ),
            (
                "pattern",
                Box::new(|arrangement| arrangement.track_lanes[1][0].pattern_id = Some(9)),
            ),
            (
                "track lane",
                Box::new(|arrangement| {
                    arrangement.track_lanes.pop();
                }),
            ),
            (
                "ordered",
                Box::new(|arrangement| {
                    arrangement.scene_lane.push(SceneEvent {
                        start_beat: 0.0,
                        scene: 0,
                    })
                }),
            ),
            ("end beat", Box::new(|arrangement| arrangement.end_beat = 1.0)),
            (
                "overlap",
                Box::new(|arrangement| {
                    arrangement.track_lanes[1].push(ArrClip::new(ClipId(1), 6.0, 12.0, Some(1)));
                    arrangement.next_clip_id = 2;
                }),
            ),
        ];
        for (needle, corrupt) in cases {
            let mut project = sample_project();
            let mut arrangement = sample_arrangement();
            corrupt(&mut arrangement);
            project.arrangement = Some(arrangement);
            let json = serde_json::to_string(&project).expect("serialize project");
            let error = match serde_json::from_str::<ProjectFile>(&json) {
                Ok(_) => panic!("case {needle}: invalid arrangement must be rejected"),
                Err(error) => error.to_string(),
            };
            assert!(
                error.contains("invalid project arrangement") && error.contains(needle),
                "case {needle}: {error}"
            );
        }
    }

    #[test]
    fn project_tracks_without_saved_names_remain_backward_compatible() {
        let project = sample_project();
        let mut json = serde_json::to_value(project).expect("serialize project");
        for track in json["tracks"]
            .as_array_mut()
            .expect("serialized project tracks")
        {
            track
                .as_object_mut()
                .expect("serialized project track")
                .remove("name");
        }

        let restored: ProjectFile =
            serde_json::from_value(json).expect("deserialize project without track names");

        assert!(restored.tracks.iter().all(|track| track.name.is_none()));
    }

    #[test]
    fn current_project_format_roundtrips() {
        let mut project = sample_project();
        let identity = crate::process::project_slot_identity_id(
            &project.patterns[0].project_process_chain.slots[0],
        );
        project.patterns[0].project_process_lane_overrides =
            vec![std::collections::BTreeMap::from([(
                identity,
                crate::process::ProjectSlotOverride {
                    lanes: std::collections::BTreeMap::from([(
                        "prob".to_string(),
                        crate::process::ProcessLane {
                            values: vec![0.25, 0.75],
                        },
                    )]),
                    inlets: std::collections::BTreeMap::from([(
                        "lo".to_string(),
                        crate::process::ProcessLiteral::Number(3.0),
                    )]),
                    bindings: std::collections::BTreeMap::from([(
                        "out".to_string(),
                        Some(crate::process::ParamTarget::StepParam {
                            param: "rate".to_string(),
                        }),
                    )]),
                    fanout: std::collections::BTreeMap::new(),
                    unbound_ports: Default::default(),
                    enabled: Some(false),
                },
            )])];
        let json = serde_json::to_string(&project).expect("serialize current project");
        let restored: ProjectFile =
            serde_json::from_str(&json).expect("deserialize current project");

        assert_eq!(restored.name, project.name);
        assert_eq!(restored.current_pattern, project.current_pattern);
        assert_eq!(restored.current_track, project.current_track);
        assert_eq!(restored.tracks[0].name.as_deref(), Some("Warm Prophet"));
        assert_eq!(restored.tracks[1].name.as_deref(), Some("Studio Kick"));
        assert_eq!(
            restored.patterns[0].project_process_lane_overrides,
            project.patterns[0].project_process_lane_overrides
        );
        assert_eq!(restored.scratch.buffer, project.scratch.buffer);
        assert_eq!(
            restored.scratch.evaluated_buffer,
            project.scratch.evaluated_buffer
        );
        assert_eq!(restored.scratch.cursor_row, project.scratch.cursor_row);
        assert_eq!(restored.scratch.cursor_col, project.scratch.cursor_col);
        assert_eq!(
            restored.tracks[0].color(),
            Some(TrackColor::new(0.96, 0.28, 0.52))
        );
        assert_eq!(
            restored.tracks[1].color(),
            Some(TrackColor::new(0.98, 0.56, 0.20))
        );
        assert!(restored.tracks[0].collapsed());
        assert!(!restored.tracks[1].collapsed());
        assert_eq!(restored.tracks[0].id, TrackId(1));
        assert_eq!(restored.tracks[1].id, TrackId(2));
        assert_eq!(restored.patterns.len(), 1);
        assert_eq!(restored.patterns[0].track_bits[0], [0b1011, 0, 0, 0]);
        assert_eq!(restored.patterns[0].track_bits[1], [0b0101, 1, 0, 0]);
        assert_eq!(restored.patterns[0].neural_reset_bits[0], [0b0010, 0, 0, 0]);
        assert_eq!(restored.patterns[0].step_data[0].len(), 256);
        assert_eq!(
            restored.patterns[0].chord_snapshots[1][3],
            vec![60.0, 64.0, 67.0]
        );
        assert_eq!(
            restored.patterns[0].chord_duration_snapshots[1][3],
            vec![1.0, 0.75, 0.5]
        );
        assert_eq!(
            restored.patterns[0].chord_delay_snapshots[1][3],
            vec![0.0, 0.25, 0.5]
        );
        assert_eq!(restored.patterns[0].timebase_plock_snapshots[0].len(), 256);
        assert_eq!(
            restored.patterns[0].process_chains[0].slots[0].instance_id,
            crate::process::ProcessInstanceId(42)
        );
        assert_eq!(
            restored.patterns[0].process_chains[0].slots[0]
                .instance_name
                .as_deref(),
            Some("json-sparse-h")
        );
        assert_eq!(
            restored.patterns[0].process_chains[0].slots[0].class_name,
            "json-sparse"
        );
        assert_eq!(
            restored.patterns[0].process_chains[0].slots[0].lanes["amount"].values,
            vec![0.0, 1.0, 0.0, 2.0]
        );
        assert_eq!(
            restored.patterns[0].process_chains[0].slots[0].bindings["shape"],
            Some(crate::process::ParamTarget::InstrumentParam {
                param: "release".to_string(),
                param_id: None,
            })
        );
        let project_slot = &restored.patterns[0].project_process_chain.slots[0];
        assert_eq!(
            project_slot.instance_id,
            crate::process::ProcessInstanceId(77)
        );
        assert_eq!(project_slot.class_name, "json-project-mask");
        assert!(project_slot.project_layer);
        assert_eq!(project_slot.lanes["prob"].values, vec![1.0, 0.5]);
        assert_eq!(restored.patterns[0].track_params[0].accumulator_idx, 1);
        assert_eq!(restored.patterns[0].track_params[0].accum_limit, 24.0);
        assert_eq!(restored.patterns[0].track_params[0].accum_mode, 2);
        assert_eq!(restored.patterns[0].track_params[0].mute_group, 3);
        assert_eq!(
            restored.patterns[0].mod_connections,
            vec![ProjectModConnection {
                source_output: 0,
                source_track: 0,
                destination: Some(ProjectModDestination::Track(1)),
                dest_track: None,
                dest_input: 2,
            }]
        );
        assert_eq!(
            restored.patterns[0].instrument_run_modes,
            vec![
                ProjectCustomInstrumentRunMode::FreePatch,
                ProjectCustomInstrumentRunMode::Instrument,
            ]
        );
        assert_eq!(restored.patterns[0].neural_networks.len(), 1);
        let network = &restored.patterns[0].neural_networks[0];
        assert_eq!(network.id, 42);
        assert_eq!(network.name, "drum-net");
        assert_eq!(network.num_neurons, 6);
        assert_eq!(network.neurons[0].route, Some(1));
        assert_eq!(
            network.neurons[0].output_overrides.instrument[0].target_track,
            1
        );
        assert_eq!(
            network.neurons[0].output_overrides.instrument[0].param_id,
            crate::neural::ParamNodeId {
                logical_id: 7,
                node_param_idx: 3,
            }
        );
        assert_eq!(
            network.neurons[0].output_overrides.effects[0].target_track,
            1
        );
        assert_eq!(
            network.neurons[0].output_overrides.effects[0].param_id,
            crate::neural::ParamNodeId {
                logical_id: 11,
                node_param_idx: 5,
            }
        );
        assert_eq!(restored.patterns[0].graph_overrides.len(), 1);
        let graph = &restored.patterns[0].graph_overrides[0];
        assert_eq!(graph.sequencer_name, "neural");
        assert_eq!(graph.node_intrinsics[0].delay_steps, Some(3));
        assert_eq!(graph.node_params[0].param, "threshold");
        assert_eq!(graph.node_params[0].value, 0.75);
        assert_eq!(graph.edge_params[0].group, "nrn->nrn");
        assert_eq!(graph.edge_params[0].value, 0.5);
        assert_eq!(graph.node_count, Some(12));
        assert!(restored.patterns[0].track_params[0].solo);
        assert!(restored.patterns[0].track_params[1].mute);
        assert_eq!(restored.buses.len(), 3);
        assert_eq!(restored.buses[0].id, crate::sequencer::MIX_BUS_ID);
        assert!(matches!(
            restored.patterns[0].track_params[0].output,
            ProjectTrackOutput::Bus { id } if id == crate::sequencer::DEFAULT_BUS_A_ID
        ));
        assert_eq!(
            restored.patterns[0].track_params[0].sends[0].destination,
            crate::sequencer::DEFAULT_BUS_B_ID
        );
    }

    #[test]
    fn project_track_id_migration_is_deterministic_and_validates_current_ids() {
        let mut legacy = serde_json::to_value(sample_project()).expect("serialize legacy fixture");
        legacy["version"] = serde_json::json!(2);
        for track in legacy["tracks"]
            .as_array_mut()
            .expect("project tracks array")
        {
            track.as_object_mut().expect("project track object").remove("id");
        }
        let migrated: ProjectFile =
            serde_json::from_value(legacy).expect("migrate tracks without stable ids");
        assert_eq!(migrated.tracks[0].id, TrackId(1));
        assert_eq!(migrated.tracks[1].id, TrackId(2));

        let mut missing = serde_json::to_value(sample_project()).expect("serialize v3 fixture");
        missing["tracks"][0]["id"] = serde_json::json!(42);
        missing["tracks"][1]
            .as_object_mut()
            .expect("second track object")
            .remove("id");
        let filled: ProjectFile =
            serde_json::from_value(missing).expect("fill one missing current track id");
        assert_eq!(filled.tracks[0].id, TrackId(42));
        assert_eq!(filled.tracks[1].id, TrackId(1));

        let mut duplicate = serde_json::to_value(sample_project()).expect("serialize v3 fixture");
        duplicate["tracks"][1]["id"] = duplicate["tracks"][0]["id"].clone();
        let error = match serde_json::from_value::<ProjectFile>(duplicate) {
            Ok(_) => panic!("duplicate current track ids must be rejected"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("duplicate stable track id"));
    }

    #[test]
    fn project_macros_roundtrip_stable_ids_ranges_curves_and_identity() {
        let mut project = sample_project();
        project.next_macro_id = 9;
        project.macros = vec![ProjectMacro {
            id: 7,
            key: Some("player/delay-push".to_string()),
            name: "Push".to_string(),
            value: 0.75,
            kind: ProjectMacroKind::Mapped,
            owner_instance_id: None,
            scene_slot: None,
            mappings: vec![
                ProjectMacroMapping {
                    scope: ProjectParamScope::Track(1),
                    target: crate::process::ParamTarget::EffectParam {
                        slot: 2,
                        effect: "delay".to_string(),
                        param: "feedback".to_string(),
                        param_id: Some(ParamNodeId {
                            logical_id: 91,
                            node_param_idx: 4,
                        }),
                    },
                    range_min: 0.2,
                    range_max: 0.93,
                    curve: ProjectMacroCurve::Exp,
                },
                ProjectMacroMapping {
                    scope: ProjectParamScope::Bus(crate::sequencer::DEFAULT_BUS_A_ID),
                    target: crate::process::ParamTarget::EffectParam {
                        slot: 0,
                        effect: "reverb".to_string(),
                        param: "mix".to_string(),
                        param_id: None,
                    },
                    range_min: 0.0,
                    range_max: 0.7,
                    curve: ProjectMacroCurve::Linear,
                },
            ],
        }];

        let json = serde_json::to_string(&project).expect("serialize macros");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize macros");
        assert_eq!(restored.next_macro_id, 9);
        assert_eq!(restored.macros, project.macros);
        assert_eq!(restored.macros[0].key.as_deref(), Some("player/delay-push"));

        let macro_definition = Macro::try_from(restored.macros[0].clone()).expect("valid macro");
        assert_eq!(macro_definition.id, 7);
        assert_eq!(macro_definition.mappings[0].curve, MacroCurve::Exp);
        assert_eq!(
            macro_definition.mappings[1].scope,
            crate::macro_engine::ParamScope::Bus(crate::sequencer::BusId::DEFAULT_A)
        );
    }

    #[test]
    fn scene_macro_persistence_excludes_transient_diff_mappings() {
        let mut definition = Macro::new(
            9,
            "Scene Push",
            MacroKind::Scene(SceneMacroConfig {
                target_scene: 2,
                morph_params: true,
                steal_patterns: true,
                quantize: StealQuantize::Bar,
                track_mask: Some(vec![true, false]),
            }),
        );
        definition.mappings.push(
            MacroMapping::new(
                0,
                crate::process::ParamTarget::EffectParam {
                    slot: 0,
                    effect: "filter".to_string(),
                    param: "cutoff".to_string(),
                    param_id: None,
                },
                100.0,
                1_000.0,
                MacroCurve::LogDomain,
            )
            .unwrap(),
        );
        let persisted = ProjectMacro::from(&definition);
        assert!(persisted.mappings.is_empty());
        assert!(matches!(persisted.kind, ProjectMacroKind::Scene(_)));
    }

    #[test]
    fn project_macro_without_script_key_loads_as_interactive_macro() {
        let json = r#"{
            "id": 4,
            "name": "Interactive",
            "value": 0.0,
            "kind": "Mapped",
            "mappings": []
        }"#;
        let restored: ProjectMacro = serde_json::from_str(json).expect("load unkeyed macro");

        assert_eq!(restored.id, 4);
        assert_eq!(restored.key, None);
    }

    #[test]
    fn script_key_survives_user_rename_and_project_conversion() {
        let mut engine = crate::macro_engine::MacroEngine::default();
        let id = engine
            .ensure_macro(":Player/Filter", "Filter")
            .expect("ensure");
        engine.rename_macro(id, "Opening Filter").expect("rename");

        let persisted = ProjectMacro::from(engine.macro_definition(id).unwrap());
        let restored = Macro::try_from(persisted).expect("restore macro");
        assert_eq!(restored.key.as_deref(), Some("player/filter"));
        assert_eq!(restored.name, "Opening Filter");
    }

    #[test]
    fn projects_without_macro_fields_load_empty_with_initial_id_cursor() {
        let project = sample_project();
        let mut json = serde_json::to_value(project).expect("serialize project");
        let object = json.as_object_mut().expect("project object");
        object.remove("macros");
        object.remove("next_macro_id");

        let restored: ProjectFile = serde_json::from_value(json).expect("load old project");
        assert!(restored.macros.is_empty());
        assert_eq!(restored.next_macro_id, 1);
    }

    #[test]
    fn legacy_factory_script_paths_migrate_to_content_root() {
        let mut source = concat!(
            "(load \"crates/sequencer/scripts/sequencers/graph-neural.lisp\")\n",
            "(load \"/tmp/user-script.lisp\")",
        )
        .to_string();

        migrate_factory_content_paths(&mut source);

        assert_eq!(
            source,
            concat!(
                "(load \"content/scripts/sequencers/graph-neural.lisp\")\n",
                "(load \"/tmp/user-script.lisp\")",
            )
        );
    }

    #[test]
    fn graph_overrides_missing_node_count_loads_as_manifest_default() {
        let json = r#"{
            "sequencer_id": 7,
            "sequencer_name": "legacy",
            "node_intrinsics": [],
            "node_params": [],
            "edge_params": []
        }"#;
        let overrides: ProjectGraphOverrides =
            serde_json::from_str(json).expect("deserialize legacy graph overrides");
        assert_eq!(overrides.node_count, None);
    }

    /// A legacy-migrated instance kept its full-width sequencer id, which
    /// the UI VM reserves; opening re-keys it below that range and carries
    /// its overrides and document slots along, leaving other ids alone.
    #[test]
    fn reserved_instance_ids_rekey_with_their_overrides_and_slots() {
        let legacy = 2_873_872_815_981_259;
        let mut project = sample_project();
        project.instances = serde_json::from_value(serde_json::json!({
            "list": [
                {"id": 1, "kind": "alez/jaki:jaki", "owner": "project", "label": "jaki 1"},
                {"id": legacy, "kind": "alez/neural:neural", "owner": {"rack": 1}, "label": "neural 1"}
            ],
            "next_id": 2
        }))
        .unwrap();
        project.patterns[0].graph_overrides[0].sequencer_id = legacy;
        let slot = crate::lisp_host::instance_document_slot(legacy, "figures");
        project.patterns[0]
            .scene_slots
            .insert(slot.clone(), crate::process::ProcessLiteral::Number(1.0));

        let notes = crate::app::rekey_reserved_instance_ids(&mut project);
        assert_eq!(notes.len(), 1, "{notes:?}");
        let ids: Vec<u64> = project.instances.list.iter().map(|instance| instance.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(project.instances.next_id, 3);
        assert_eq!(project.patterns[0].graph_overrides[0].sequencer_id, 2);
        assert!(!project.patterns[0].scene_slots.contains_key(&slot));
        assert_eq!(
            project.patterns[0]
                .scene_slots
                .get(&crate::lisp_host::instance_document_slot(2, "figures")),
            Some(&crate::process::ProcessLiteral::Number(1.0))
        );
        assert!(crate::app::rekey_reserved_instance_ids(&mut project).is_empty(), "idempotent");
    }

    #[test]
    fn scene_slots_roundtrip_and_default_empty_for_older_projects() {
        let mut project = sample_project();
        let value = crate::process::ProcessLiteral::Map(std::collections::BTreeMap::from([
            (
                "shape".to_string(),
                crate::process::ProcessLiteral::List(vec![
                    crate::process::ProcessLiteral::Keyword("hit".to_string()),
                    crate::process::ProcessLiteral::Number(0.75),
                ]),
            ),
        ]));
        project.patterns[0]
            .scene_slots
            .insert("figures".to_string(), value.clone());

        project.patterns[0].scene_slots.insert(
            crate::sequencer::SCENE_TRANSPOSE_SLOT.to_string(),
            crate::process::ProcessLiteral::Number(-9.0),
        );
        let json = serde_json::to_value(&project).expect("serialize scene slots");
        let restored: ProjectFile =
            serde_json::from_value(json.clone()).expect("deserialize scene slots");
        assert_eq!(restored.patterns[0].scene_slots.get("figures"), Some(&value));
        let slots = crate::sequencer::SceneSlotStore::from_values(
            restored.patterns[0].scene_slots.clone()).unwrap();
        assert_eq!(slots.transpose_semitones(), -9.0);

        let mut legacy = json;
        legacy["version"] = serde_json::json!(8);
        legacy["patterns"][0]
            .as_object_mut()
            .unwrap()
            .remove("scene_slots");
        let restored: ProjectFile =
            serde_json::from_value(legacy).expect("load project without scene slots");
        assert!(restored.patterns[0].scene_slots.is_empty());
    }

    #[test]
    fn legacy_chop_values_migrate_to_retrig_and_rate_on_load() {
        use crate::sequencer::StepParam;

        let mut project = sample_project();
        // Track 0 is a 16th-note track: chop 4 becomes 3 repeats at
        // 4 / 0.25 = 16 retrigs per beat.
        project.patterns[0].step_data[0][0][StepParam::Chop.index()] = 4.0;
        // A step that already carries retrig data must be left alone.
        project.patterns[0].step_data[0][1][StepParam::Chop.index()] = 8.0;
        project.patterns[0].step_data[0][1][StepParam::Retrig.index()] = 1.0;
        // Default chop stays a non-rolling step.
        let untouched = project.patterns[0].step_data[0][2];

        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        let steps = &restored.patterns[0].step_data[0];

        assert_eq!(steps[0][StepParam::Retrig.index()], 3.0);
        assert_eq!(steps[0][StepParam::RetrigRate.index()], 16.0);
        assert_eq!(
            steps[0][StepParam::Chop.index()],
            4.0,
            "the enum slot keeps round-tripping; only the new columns are filled"
        );

        assert_eq!(
            steps[1][StepParam::Retrig.index()],
            1.0,
            "a step that already has retrig data must not be overwritten"
        );
        assert_eq!(
            steps[1][StepParam::RetrigRate.index()],
            StepParam::RetrigRate.default_value()
        );

        assert_eq!(
            steps[2][StepParam::Retrig.index()],
            untouched[StepParam::Retrig.index()]
        );
        assert_eq!(
            steps[2][StepParam::RetrigRate.index()],
            untouched[StepParam::RetrigRate.index()]
        );
    }

    #[test]
    fn current_pattern_current_track_and_note_delays_roundtrip() {
        let mut project = sample_project();
        let current_pattern = project.patterns[0].clone();
        let mut previous_pattern = current_pattern.clone();
        previous_pattern.track_bits =
            vec![[0; TRACK_PATTERN_WORDS]; previous_pattern.track_bits.len()];
        previous_pattern.chord_snapshots =
            vec![vec![Vec::new(); MAX_STEPS]; previous_pattern.chord_snapshots.len()];
        previous_pattern.chord_duration_snapshots =
            vec![vec![Vec::new(); MAX_STEPS]; previous_pattern.chord_duration_snapshots.len()];
        previous_pattern.chord_delay_snapshots =
            vec![vec![Vec::new(); MAX_STEPS]; previous_pattern.chord_delay_snapshots.len()];

        project.patterns = vec![previous_pattern, current_pattern];
        project.current_pattern = 1;
        project.current_track = Some(1);

        let json = serde_json::to_string(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&json).expect("deserialize project");
        let current = &restored.patterns[restored.current_pattern];

        assert_eq!(restored.current_track, Some(1));
        assert_eq!(current.track_bits[1], [0b0101, 1, 0, 0]);
        assert_eq!(current.chord_snapshots[1][3], vec![60.0, 64.0, 67.0]);
        assert_eq!(current.chord_delay_snapshots[1][3], vec![0.0, 0.25, 0.5]);
    }

    #[test]
    fn legacy_step_data_without_pan_deserializes() {
        let json = r#"{
            "version": 1,
            "name": "legacy",
            "bpm": 120,
            "master_volume": 1.0,
            "current_pattern": 0,
            "reverb": {"size": 0.2, "brightness": 0.8, "replace": 0.3},
            "tracks": [{"kind": "sampler", "sample_path": "samples/kick.wav"}],
            "custom_effects": [[]],
            "scratch": {"buffer": "", "cursor_row": 0, "cursor_col": 0},
            "patterns": [{
                "track_bits": [[0,0,0,0]],
                "step_data": [[[1.0, 0.5, 1.0, 0.0, 0.0, 7.0, 1.0, 0.0]]],
                "track_params": [{
                    "gate": true,
                    "attack_ms": 0.0,
                    "release_ms": 0.0,
                    "swing": 50.0,
                    "swing_resolution": 4,
                    "num_steps": 16,
                    "volume": 1.0,
                    "send": 0.0,
                    "polyphonic": true,
                    "timebase": 4,
                    "accumulator_idx": 0,
                    "accum_limit": 48.0,
                    "accum_mode": 0,
                    "fts_scale": 0
                }],
                "effect_slots": [[]],
                "instrument_slots": [{"num_params":0,"defaults":[],"plocks":[],"param_node_indices":[]}],
                "instrument_base_note_offsets": [0.0],
                "track_sound_states": [{"loaded_preset": null, "dirty": false}],
                "chord_snapshots": [[[]]],
                "timebase_plock_snapshots": [[null]],
                "instrument_types": ["sampler"],
                "sample_paths": ["samples/kick.wav"],
                "sample_names": ["kick"]
            }]
        }"#;

        let project: ProjectFile = serde_json::from_str(json).expect("deserialize legacy project");
        let step = project.patterns[0].step_data[0][0];
        assert_eq!(project.current_track, None);
        assert_eq!(step[crate::sequencer::StepParam::Transpose.index()], 7.0);
        assert_eq!(step[crate::sequencer::StepParam::Pan.index()], 0.0);
        assert_eq!(step[crate::sequencer::StepParam::Chop.index()], 1.0);
        assert_eq!(step[crate::sequencer::StepParam::Delay.index()], 0.0);
        assert!(project.patterns[0].graph_overrides.is_empty());
    }

    #[test]
    fn legacy_project_tracks_without_colors_deserialize() {
        let sampler: ProjectTrack =
            serde_json::from_str(r#"{"kind":"sampler","sample_path":"samples/kick.wav"}"#)
                .expect("deserialize legacy sampler track");
        let custom: ProjectTrack =
            serde_json::from_str(r#"{"kind":"custom","instrument_name":"prophet-5"}"#)
                .expect("deserialize legacy custom track");

        assert_eq!(sampler.color(), None);
        assert_eq!(custom.color(), None);
    }

    #[test]
    fn legacy_project_defaults_missing_instrument_run_modes() {
        let json = r#"{
            "version": 1,
            "name": "legacy",
            "bpm": 120,
            "current_pattern": 0,
            "reverb": {"size": 0.2, "brightness": 0.8, "replace": 0.3},
            "tracks": [{"kind":"custom","instrument_name":"lead"}],
            "custom_effects": [[]],
            "patterns": [{
                "track_bits": [[0,0,0,0]],
                "step_data": [[[1.0,0.5,1.0,0.0,0.0,0.0,1.0,0.0]]],
                "track_params": [{
                    "gate": true,
                    "attack_ms": 0.0,
                    "release_ms": 0.0,
                    "swing": 50.0,
                    "num_steps": 16,
                    "send": 0.0,
                    "polyphonic": true,
                    "timebase": 4
                }],
                "effect_slots": [[]],
                "instrument_slots": [{"num_params":0,"defaults":[],"plocks":[],"param_node_indices":[]}],
                "instrument_base_note_offsets": [0.0],
                "track_sound_states": [{"loaded_preset": null, "dirty": false}],
                "chord_snapshots": [[[]]],
                "timebase_plock_snapshots": [[null]],
                "instrument_types": ["custom"],
                "sample_paths": [null],
                "sample_names": ["lead"]
            }]
        }"#;

        let project: ProjectFile = serde_json::from_str(json).expect("deserialize legacy project");

        assert_eq!(project.patterns[0].track_params[0].mute_group, 0);
        assert!(project.patterns[0].instrument_run_modes.is_empty());
    }

    #[test]
    fn project_instrument_id_migration_covers_custom_tracks_and_rack_slots() {
        let mut project = sample_project();
        project.tracks.push(ProjectTrack {
            id: TrackId(3),
            name: Some("Rack".to_string()),
            name_user_authored: false,
            color: None,
            collapsed: false,
            kind: ProjectTrackKind::Rack {
                routing: ProjectRackRouting::Broadcast,
                slots: vec![
                    ProjectRackTrackSlot {
                        instrument_type: ProjectInstrumentType::Custom,
                        sample_path: None,
                        sample_name: None,
                        instrument_name: Some("user-lead".to_string()),
                    },
                    ProjectRackTrackSlot {
                        instrument_type: ProjectInstrumentType::Sampler,
                        sample_path: Some("samples/kick.wav".to_string()),
                        sample_name: Some("kick".to_string()),
                        instrument_name: None,
                    },
                ],
            },
        });

        project
            .map_instrument_ids(|name| Ok::<_, ()>(format!("qualified:{name}")))
            .unwrap();

        assert!(matches!(
            &project.tracks[0].kind,
            ProjectTrackKind::Custom { instrument_name }
                if instrument_name == "qualified:prophet-5"
        ));
        assert!(matches!(
            &project.tracks[2].kind,
            ProjectTrackKind::Rack { slots, .. }
                if slots[0].instrument_name.as_deref() == Some("qualified:user-lead")
                    && slots[1].instrument_name.is_none()
        ));
    }

    #[test]
    fn project_serializes_sparse_step_and_plock_data() {
        let project = sample_project();
        let json = serde_json::to_string(&project).expect("serialize sparse project");

        assert!(json.contains("\"plocks_sparse\""));
        assert!(json.contains("\"step\":0"));
        assert!(!json.contains("\"plocks\":[[null"));
    }

    #[test]
    fn project_mod_connection_roundtrip_preserves_bus_destination() {
        let connection = ModConnection {
            source_output: 0,
            source_track: 2,
            destination: ModDestination::Bus(BusId(77)),
            dest_input: 3,
        };

        let saved = ProjectModConnection::from(connection);
        assert_eq!(
            saved.destination,
            Some(ProjectModDestination::Bus(77)),
            "project route should store an explicit bus destination"
        );
        assert_eq!(ModConnection::from(saved), connection);
    }

    #[test]
    fn dense_effect_slot_load_keeps_values_and_discards_unused_identity_cells() {
        let id = ParamNodeId { logical_id: 42, node_param_idx: 1 };
        let mut locks = vec![vec![None; 2]; MAX_STEPS];
        locks[255][1] = Some(0.75);
        let json = serde_json::json!({
            "num_params": 2, "defaults": [0.1, 0.2], "param_node_indices": [0, 1],
            "plocks": locks, "plock_param_ids": vec![vec![Some(id); 2]; MAX_STEPS],
        });
        let slot: ProjectEffectSlot = serde_json::from_value(json).unwrap();
        assert_eq!(slot.plocks.cell(255, 1), Some(&0.75));
        assert_eq!(slot.plock_param_ids.cell(255, 1), Some(&id));
        assert_eq!(slot.plock_param_ids.iter().flatten().flatten().count(), 1);
        assert_eq!(slot.plock_param_ids.cell(0, 0), None);
        let saved = serde_json::to_value(&slot).unwrap();
        assert!(saved.get("plocks").is_none());
        assert_eq!(saved["plocks_sparse"].as_array().unwrap().len(), 1);
        let roundtrip: ProjectEffectSlot = serde_json::from_value(saved).unwrap();
        assert_eq!(roundtrip.plocks, slot.plocks);
        assert_eq!(roundtrip.plock_param_ids, slot.plock_param_ids);
        let empty: ProjectEffectSlot = serde_json::from_str("null").unwrap();
        assert_eq!(empty.plocks.retained_bytes() + empty.plock_param_ids.retained_bytes(), 0);
    }

    #[test]
    fn sparse_effect_slot_deserializes() {
        let json = r#"{
            "num_params": 2,
            "defaults": [0.1, 0.2],
            "plocks_sparse": [{"step": 3, "param": 1, "value": 0.8}],
            "key_locks_sparse": [{"note": 69, "param": 0, "value": 0.45, "param_id": {"logical_id": 42, "node_param_idx": 0}}],
            "param_node_indices": [0, 1]
        }"#;

        let slot: ProjectEffectSlot = serde_json::from_str(json).expect("deserialize sparse slot");
        assert_eq!(slot.num_params, 2);
        assert_eq!(slot.defaults, vec![0.1, 0.2]);
        assert_eq!(slot.plocks.cell(3, 1).copied(), Some(0.8));
        assert_eq!(slot.plocks.cell(0, 1).copied(), None);
        assert_eq!(slot.key_locks[&69][0], Some(0.45));
        assert_eq!(
            slot.key_lock_param_ids[&69][0],
            Some(ParamNodeId {
                logical_id: 42,
                node_param_idx: 0,
            })
        );
        // Slots saved before the IR field deserialize with ir = None.
        assert_eq!(slot.ir, None);
    }

    #[test]
    fn rack_slot_slice_edits_survive_a_load_by_borrowing_the_track_layout_path() {
        // The pattern-level rack slot only saves its sample *name*; the path
        // lives on the track layout. Without the mirror, the load-time
        // validation compares the edits' hash against `None` and throws every
        // saved marker away.
        let hash = crate::analysis::sample_path_hash("samples/kick.wav")
            .expect("path hash for an ordinary sample");
        let json = format!(
            r#"
        {{
            "version": 1,
            "name": "rack",
            "bpm": 120,
            "current_pattern": 0,
            "reverb": {{"size":0.5,"brightness":0.5,"replace":0.0}},
            "tracks": [{{
                "kind": "rack",
                "routing": "broadcast",
                "slots": [
                    {{"instrument_type":"sampler","sample_path":"samples/kick.wav","sample_name":"kick"}}
                ]
            }}],
            "custom_effects": [[]],
            "patterns": [{{
                "track_bits": [[0,0,0,0]],
                "step_data": [[[0,0,0,0,0,0,0,0,0,0]]],
                "track_params": [{{
                    "gate": true,
                    "attack_ms": 0.0,
                    "release_ms": 0.0,
                    "swing": 50.0,
                    "num_steps": 16,
                    "volume": 1.0,
                    "send": 0.0,
                    "polyphonic": true,
                    "max_polyphony": 4,
                    "timebase": 2
                }}],
                "effect_slots": [[]],
                "instrument_slots": [{{"num_params":0,"defaults":[],"plocks":[],"param_node_indices":[]}}],
                "instrument_base_note_offsets": [0.0],
                "track_sound_states": [{{"loaded_preset":null,"dirty":false}}],
                "chord_snapshots": [[]],
                "timebase_plock_snapshots": [[]],
                "instrument_types": ["sampler"],
                "sample_paths": ["samples/kick.wav"],
                "sample_names": ["kick"],
                "rack_tracks": [{{
                    "routing": "broadcast",
                    "slots": [{{
                        "instrument_type": "sampler",
                        "instrument_run_mode": "instrument",
                        "instrument_base_note_offset": 0.0,
                        "gain": 1.0,
                        "pan": 0.0,
                        "max_polyphony": 4,
                        "sample_name": "kick",
                        "instrument_slot": {{
                            "num_params":0,
                            "defaults":[],
                            "plocks":[],
                            "param_node_indices":[],
                            "sampler_slice_edits": {{
                                "sample_hash": "{hash}",
                                "user_added": [4410],
                                "user_deleted": [],
                                "user_moved": []
                            }}
                        }},
                        "effect_slots": [],
                        "custom_effects": [],
                        "track_sound_state": {{"loaded_preset":null,"dirty":false}}
                    }}]
                }}]
            }}]
        }}
        "#
        );

        let project: ProjectFile = serde_json::from_str(&json).expect("deserialize rack project");
        let saved_slot = &project.patterns[0].rack_tracks[0].as_ref().unwrap().slots[0];
        assert_eq!(
            saved_slot.sample_path.as_deref(),
            Some("samples/kick.wav"),
            "the mirror fills the pattern slot from the track layout"
        );

        let runtime = RackSlotSnapshot::from(saved_slot.clone());
        let edits = runtime
            .instrument_slot
            .sampler_slice_edits
            .expect("saved slice edits must survive the load-time validation");
        assert_eq!(edits.user_added, vec![4410]);
        assert_eq!(edits.sample_hash, hash);
    }

    #[test]
    fn rack_track_serializes_and_deserializes_broadcast_slots() {
        let json = r#"
        {
            "version": 1,
            "name": "rack",
            "bpm": 120,
            "current_pattern": 0,
            "reverb": {"size":0.5,"brightness":0.5,"replace":0.0},
            "tracks": [{
                "kind": "rack",
                "routing": "broadcast",
                "slots": [
                    {"instrument_type":"custom","instrument_name":"emulations/prophet-5"},
                    {"instrument_type":"sampler","sample_path":"samples/kick.wav","sample_name":"kick"}
                ]
            }],
            "custom_effects": [[]],
            "patterns": [{
                "track_bits": [[0,0,0,0]],
                "step_data": [[[0,0,0,0,0,0,0,0,0,0]]],
                "track_params": [{
                    "gate": true,
                    "attack_ms": 0.0,
                    "release_ms": 0.0,
                    "swing": 50.0,
                    "num_steps": 16,
                    "volume": 1.0,
                    "send": 0.0,
                    "polyphonic": true,
                    "max_polyphony": 4,
                    "timebase": 2
                }],
                "effect_slots": [[]],
                "instrument_slots": [{"num_params":0,"defaults":[],"plocks":[],"param_node_indices":[]}],
                "instrument_base_note_offsets": [0.0],
                "track_sound_states": [{"loaded_preset":null,"dirty":false}],
                "chord_snapshots": [[]],
                "timebase_plock_snapshots": [[]],
                "instrument_types": ["custom"],
                "sample_paths": [null],
                "sample_names": [""],
                "rack_tracks": [{
                    "routing": "broadcast",
                    "slots": [{
                        "instrument_type": "custom",
                        "instrument_run_mode": "instrument",
                        "instrument_base_note_offset": 12.0,
                        "gain": 0.75,
                        "pan": -0.25,
                        "max_polyphony": 3,
                        "instrument_slot": {"num_params":0,"defaults":[],"plocks":[],"param_node_indices":[]},
                        "effect_slots": [{"num_params":1,"defaults":[0.75],"plocks":[],"param_node_indices":[4]}],
                        "custom_effects": ["builtin:OTT"],
                        "track_sound_state": {"loaded_preset":"wide","dirty":true}
                    }]
                }]
            }]
        }
        "#;

        let project: ProjectFile = serde_json::from_str(json).unwrap();
        match &project.tracks[0].kind {
            ProjectTrackKind::Rack { routing, slots } => {
                assert_eq!(*routing, ProjectRackRouting::Broadcast);
                assert_eq!(slots.len(), 2);
                assert_eq!(
                    slots[0].instrument_name.as_deref(),
                    Some("emulations/prophet-5")
                );
                assert_eq!(slots[1].sample_name.as_deref(), Some("kick"));
            }
            _ => panic!("expected rack track"),
        }
        let rack = project.patterns[0].rack_tracks[0].as_ref().unwrap();
        assert_eq!(rack.routing, ProjectRackRouting::Broadcast);
        assert_eq!(rack.slots[0].instrument_base_note_offset, 12.0);
        assert_eq!(rack.slots[0].gain, 0.75);
        assert_eq!(rack.slots[0].pan, -0.25);
        assert_eq!(rack.slots[0].max_polyphony, 3);
        assert_eq!(
            rack.slots[0].track_sound_state.loaded_preset.as_deref(),
            Some("wide")
        );
        assert!(rack.slots[0].track_sound_state.dirty);
        assert_eq!(rack.slots[0].effect_slots.len(), 1);
        assert_eq!(rack.slots[0].effect_slots[0].defaults, vec![0.75]);
        assert_eq!(
            rack.slots[0].custom_effects,
            vec![Some("builtin:OTT".to_string())]
        );
        let runtime_slot = RackSlotSnapshot::from(rack.slots[0].clone());
        assert_eq!(
            runtime_slot.effect_slots.len(),
            crate::lisp_host::MAX_CUSTOM_FX
        );
        assert_eq!(runtime_slot.effect_slots[0].defaults, vec![0.75]);
        assert_eq!(
            runtime_slot.custom_effect_names[0].as_deref(),
            Some("builtin:OTT")
        );
    }

    #[test]
    /// Projects written before the v1 drum rack was deleted still carry
    /// `"routing":"by_pitch"`; they must parse rather than fail the load
    /// (docs/drum-rack-v2-spec.md, "What survives from rack v1").
    fn legacy_by_pitch_rack_project_still_deserializes_and_drops_its_pad_map() {
        let json = r#"
        {
            "version": 1,
            "name": "drum-rack",
            "bpm": 120,
            "current_pattern": 0,
            "reverb": {"size":0.5,"brightness":0.5,"replace":0.0},
            "tracks": [{
                "kind": "rack",
                "routing": "by_pitch",
                "slots": [
                    {"instrument_type":"sampler","sample_path":"samples/kick.wav","sample_name":"kick"},
                    {"instrument_type":"custom","instrument_name":"emulations/digitone"}
                ]
            }],
            "custom_effects": [[]],
            "patterns": [{
                "track_bits": [[0,0,0,0]],
                "step_data": [[[0,0,0,0,0,0,0,0,0,0]]],
                "track_params": [{
                    "gate": true,
                    "attack_ms": 0.0,
                    "release_ms": 0.0,
                    "swing": 50.0,
                    "num_steps": 16,
                    "volume": 1.0,
                    "send": 0.0,
                    "polyphonic": true,
                    "max_polyphony": 4,
                    "timebase": 2
                }],
                "effect_slots": [[]],
                "instrument_slots": [{"num_params":0,"defaults":[],"plocks":[],"param_node_indices":[]}],
                "instrument_base_note_offsets": [0.0],
                "track_sound_states": [{"loaded_preset":null,"dirty":false}],
                "chord_snapshots": [[]],
                "timebase_plock_snapshots": [[]],
                "instrument_types": ["rack"],
                "sample_paths": [null],
                "sample_names": [""],
                "rack_tracks": [{
                    "routing": "by_pitch",
                    "slots": [{
                        "instrument_type": "sampler",
                        "instrument_run_mode": "instrument",
                        "instrument_base_note_offset": 0.0,
                        "pad_note": 0,
                        "choke_group": 1,
                        "gain": 0.9,
                        "pan": 0.1,
                        "max_polyphony": 1,
                        "instrument_slot": {"num_params":0,"defaults":[],"plocks":[],"param_node_indices":[]},
                        "sample_name": "kick"
                    }, {
                        "instrument_type": "custom",
                        "instrument_run_mode": "instrument",
                        "instrument_base_note_offset": 7.0,
                        "pad_note": 2,
                        "choke_group": 1,
                        "gain": 0.75,
                        "pan": -0.25,
                        "max_polyphony": 2,
                        "instrument_slot": {"num_params":0,"defaults":[],"plocks":[],"param_node_indices":[]},
                        "track_sound_state": {"loaded_preset":"digitone","dirty":true}
                    }]
                }]
            }]
        }
        "#;

        let project: ProjectFile = serde_json::from_str(json).unwrap();
        match &project.tracks[0].kind {
            ProjectTrackKind::Rack { routing, slots } => {
                assert_eq!(*routing, ProjectRackRouting::ByPitch);
                assert_eq!(slots.len(), 2);
                assert_eq!(slots[0].sample_name.as_deref(), Some("kick"));
                assert_eq!(
                    slots[1].instrument_name.as_deref(),
                    Some("emulations/digitone")
                );
            }
            _ => panic!("expected rack track"),
        }
        let rack = project.patterns[0].rack_tracks[0].as_ref().unwrap();
        assert_eq!(rack.routing, ProjectRackRouting::ByPitch);
        assert_eq!(rack.slots[0].choke_group, Some(1));
        assert_eq!(rack.slots[0].max_polyphony, 1);
        assert_eq!(rack.slots[1].choke_group, Some(1));
        assert_eq!(rack.slots[1].instrument_base_note_offset, 7.0);

        // Per-slot pad notes were the v1 pad selector and no longer round-trip;
        // everything else about the rack survives the load.
        let serialized = serde_json::to_string(&project).unwrap();
        assert!(serialized.contains("\"routing\":\"by_pitch\""));
        assert!(!serialized.contains("\"pad_note\""));
        assert!(serialized.contains("\"choke_group\":1"));

        let restored: ProjectFile = serde_json::from_str(&serialized).unwrap();
        let restored_rack = restored.patterns[0].rack_tracks[0].as_ref().unwrap();
        assert_eq!(restored_rack.routing, ProjectRackRouting::ByPitch);
        assert_eq!(restored_rack.slots[0].choke_group, Some(1));
    }

    /// eseq-bw9v: files written before the slot enable toggle load with every
    /// slot enabled, and a disabled slot survives a save/load.
    #[test]
    fn rack_slot_enabled_defaults_on_and_round_trips() {
        let slot = ProjectRackSlotPattern {
            id: 0,
            instrument_type: ProjectInstrumentType::Sampler,
            instrument_run_mode: ProjectCustomInstrumentRunMode::Instrument,
            instrument_base_note_offset: 0.0,
            choke_group: None,
            gain: 1.0,
            pan: 0.0,
            mute: false,
            solo: false,
            enabled: false,
            max_polyphony: 4,
            param_plocks: Vec::new(),
            instrument_slot: ProjectEffectSlot::default(),
            effect_slots: Vec::new(),
            custom_effects: Vec::new(),
            track_sound_state: ProjectTrackSoundState::default(),
            sample_path: None,
            sample_name: None,
        };
        let mut value = serde_json::to_value(&slot).unwrap();
        let restored: ProjectRackSlotPattern = serde_json::from_value(value.clone()).unwrap();
        assert!(!restored.enabled, "a disabled slot round-trips");
        value.as_object_mut().unwrap().remove("enabled");
        let legacy: ProjectRackSlotPattern = serde_json::from_value(value).unwrap();
        assert!(legacy.enabled, "legacy files load every slot enabled");
        let mut snapshot = RackSlotSnapshot::from(restored);
        assert!(!snapshot.enabled);
        snapshot.param_plocks.set(255, crate::sequencer::RackSlotParam::Gain, 0.75);
        let encoded = serde_json::to_string(&ProjectRackSlotPattern::from(snapshot.clone())).unwrap();
        let decoded: ProjectRackSlotPattern = serde_json::from_str(&encoded).unwrap();
        let round_trip = RackSlotSnapshot::from(decoded);
        assert_eq!(round_trip.param_plocks.get(255, crate::sequencer::RackSlotParam::Gain), Some(0.75));
        assert_eq!(round_trip.param_plocks.get(254, crate::sequencer::RackSlotParam::Gain), None);

        let from = snapshot.authoring_values();
        let mut base = from.clone();
        let mut to = from.clone();
        base.param_plocks.set(4, crate::sequencer::RackSlotParam::Pan, -0.25);
        to.param_plocks.clear_step(255);
        to.param_plocks.set(3, crate::sequencer::RackSlotParam::Mute, 1.0);
        let rebased = crate::sequencer::RackSlotValuesSnapshot::rebase_edit(&base, &from, &to).unwrap();
        assert_eq!(rebased.param_plocks.get(4, crate::sequencer::RackSlotParam::Pan), Some(-0.25));
        assert_eq!(rebased.param_plocks.get(3, crate::sequencer::RackSlotParam::Mute), Some(1.0));
        assert_eq!(rebased.param_plocks.get(255, crate::sequencer::RackSlotParam::Gain), None);
    }

    #[test]
    fn legacy_by_pitch_rack_loads_as_a_plain_layering_rack() {
        let pattern = ProjectRackTrackPattern {
            routing: ProjectRackRouting::ByPitch,
            slots: vec![ProjectRackSlotPattern {
                id: 0,
                instrument_type: ProjectInstrumentType::Sampler,
                instrument_run_mode: ProjectCustomInstrumentRunMode::Instrument,
                instrument_base_note_offset: 0.0,
                choke_group: None,
                gain: 1.0,
                pan: 0.0,
                mute: false,
                solo: false,
                enabled: true,
                max_polyphony: 4,
                param_plocks: Vec::new(),
                instrument_slot: ProjectEffectSlot::default(),
                effect_slots: Vec::new(),
                custom_effects: Vec::new(),
                track_sound_state: ProjectTrackSoundState::default(),
                sample_path: Some("samples/kick.wav".to_string()),
                sample_name: Some("kick".to_string()),
            }],
            macros: default_project_rack_macros(),
        };

        let snapshot = RackTrackSnapshot::from(pattern);

        assert_eq!(
            snapshot.slots.len(),
            1,
            "the pitch-routed drum rack is gone; legacy racks degrade to plain \
             layering with every slot still audible"
        );
    }

    #[test]
    fn rack_macro_bank_roundtrips_stable_ids_names_plocks_and_relative_targets() {
        let mut macros = default_project_rack_macros();
        macros[0].name = "Wonky".to_string();
        macros[0].value = 0.4;
        macros[0].plocks[3] = Some(0.8);
        macros[0].mappings.push(ProjectRackMacroMapping {
            target: ProjectRackMacroTarget::SlotEffectParam {
                slot: 1,
                effect_slot: 2,
                param: "feedback".to_string(),
                param_index: 4,
            },
            range_min: 0.1,
            range_max: 0.9,
            curve: ProjectRackMacroCurve::Exp,
        });
        let rack = ProjectRackTrackPattern {
            routing: ProjectRackRouting::Broadcast,
            slots: Vec::new(),
            macros,
        };
        let json = serde_json::to_string(&rack).unwrap();
        let restored: ProjectRackTrackPattern = serde_json::from_str(&json).unwrap();
        let runtime = RackTrackSnapshot::from(restored);
        assert_eq!(runtime.macros.len(), crate::sequencer::RACK_MACRO_COUNT);
        assert_eq!(runtime.macros[0].id.stable_key(), "macro_1");
        assert_eq!(runtime.macros[0].name, "Wonky");
        assert_eq!(runtime.macros[0].plocks[3], Some(0.8));
        assert!(matches!(
            runtime.macros[0].mappings[0].target,
            crate::sequencer::RackMacroTarget::SlotEffectParam {
                slot: 1,
                effect_slot: 2,
                param_index: 4,
                ..
            }
        ));
    }

    #[test]
    fn sound_preset_roundtrips_rack_sources_metadata_and_slot_fx() {
        let sound = ProjectSoundPreset {
            version: project_file_version(),
            metadata: ProjectSoundMetadata {
                name: "Wide Plate".to_string(),
                tags: vec!["pad".to_string(), "wide".to_string()],
                author: "Test".to_string(),
            },
            track: ProjectTrack {
                id: TrackId(1),
                name: None,
                name_user_authored: false,
                color: None,
                collapsed: false,
                kind: ProjectTrackKind::Rack {
                    routing: ProjectRackRouting::Broadcast,
                    slots: vec![ProjectRackTrackSlot {
                        instrument_type: ProjectInstrumentType::Sampler,
                        sample_path: Some("samples/pad.wav".to_string()),
                        sample_name: Some("pad".to_string()),
                        instrument_name: None,
                    }],
                },
            },
            rack: ProjectRackTrackPattern {
                macros: default_project_rack_macros(),
                routing: ProjectRackRouting::Broadcast,
                slots: vec![ProjectRackSlotPattern {
                    id: 0,
                    instrument_type: ProjectInstrumentType::Sampler,
                    instrument_run_mode: ProjectCustomInstrumentRunMode::Instrument,
                    instrument_base_note_offset: 0.0,
                    choke_group: None,
                    gain: 1.0,
                    pan: 0.0,
                    mute: false,
                    solo: false,
                    enabled: true,
                    max_polyphony: 4,
                    param_plocks: Vec::new(),
                    instrument_slot: ProjectEffectSlot::default(),
                    effect_slots: vec![ProjectEffectSlot {
                        num_params: 1,
                        defaults: vec![0.42],
                        ..ProjectEffectSlot::default()
                    }],
                    custom_effects: vec![Some("builtin:OTT".to_string())],
                    track_sound_state: ProjectTrackSoundState::default(),
                    sample_path: Some("samples/pad.wav".to_string()),
                    sample_name: Some("pad".to_string()),
                }],
            },
            voice: None,
            sequencers: Vec::new(),
        };
        let json = serde_json::to_string(&sound).expect("serialize Sound preset");
        let restored: ProjectSoundPreset =
            serde_json::from_str(&json).expect("deserialize Sound preset");
        assert_eq!(restored.metadata.tags, vec!["pad", "wide"]);
        assert_eq!(restored.rack.slots[0].effect_slots[0].defaults, vec![0.42]);
        assert_eq!(
            restored.rack.slots[0].custom_effects[0].as_deref(),
            Some("builtin:OTT")
        );
    }

    #[test]
    fn kit_preset_roundtrips_pad_map_choke_groups_and_per_pad_sounds() {
        let pad_sound = |name: &str, sample: &str| ProjectSoundPreset {
            version: project_file_version(),
            metadata: ProjectSoundMetadata {
                name: name.to_string(),
                tags: Vec::new(),
                author: String::new(),
            },
            track: ProjectTrack {
                id: TrackId(1),
                name: None,
                name_user_authored: false,
                color: None,
                collapsed: false,
                kind: ProjectTrackKind::Rack {
                    routing: ProjectRackRouting::Broadcast,
                    slots: vec![ProjectRackTrackSlot {
                        instrument_type: ProjectInstrumentType::Sampler,
                        sample_path: Some(sample.to_string()),
                        sample_name: Some(name.to_string()),
                        instrument_name: None,
                    }],
                },
            },
            rack: ProjectRackTrackPattern {
                macros: default_project_rack_macros(),
                routing: ProjectRackRouting::Broadcast,
                slots: Vec::new(),
            },
            voice: None,
            sequencers: Vec::new(),
        };
        let kit = ProjectKitPreset {
            version: project_file_version(),
            metadata: ProjectSoundMetadata {
                name: "House Kit".to_string(),
                tags: vec!["house".to_string()],
                author: "Test".to_string(),
            },
            color: [0.9, 0.45, 0.15],
            pads: vec![
                ProjectKitPad {
                    pad_note: 36,
                    choke_group: None,
                    role: None,
                    name: "Kick".to_string(),
                    sound: Some(pad_sound("Kick", "samples/kick.wav")),
                    modulator: None,
                    variants: Vec::new(),
                },
                ProjectKitPad {
                    pad_note: 42,
                    choke_group: Some(1),
                    role: Some(PadRole::OpenHat),
                    name: "Hat".to_string(),
                    sound: Some(pad_sound("Hat", "samples/hat.wav")),
                    modulator: None,
                    variants: Vec::new(),
                },
            ],
            bus_chain: Some(ProjectKitBusChain {
                effects: vec![ProjectKitBusEffect {
                    name: "builtin:Filter".to_string(),
                    slot: ProjectEffectSlot::from(&EffectSlotSnapshot::new_empty()),
                }],
            }),
            kit_version: KIT_PRESET_VERSION,
            mod_connections: vec![ProjectKitModConnection {
                source_output: 0,
                source_pad: 1,
                destination: ProjectKitModDestination::RackBus,
                dest_input: 2,
            }],
            // A break kit (spec 7.1): the rack's own sequencers, and one clip
            // per exported scene in PAD space.
            sequencers: vec![ProjectRackSequencer {
                sequencer_id: 4242,
                sequencer_name: "break".to_string(),
                source: "(import demos.break)".to_string(),
            }],
            instances: vec![ProjectKitInstance {
                id: 7,
                kind: "alez/neural:neural".to_string(),
                label: "neural 1".to_string(),
                overrides: None,
                document: Default::default(),
            }],
            clips: vec![ProjectRackClip {
                id: 1,
                name: "Verse".to_string(),
                color: None,
                members: vec![true, false],
                pattern: ProjectPattern::from_snapshot(
                    &crate::sequencer::PatternSnapshot::new_default(2, &[]),
                    vec![None, None],
                    vec![String::new(), String::new()],
                    Vec::new(),
                ),
                graph_overrides: Vec::new(),
                scene_slots: Default::default(),
                bus_chain: None,
            }],
            // Kit version 6: a copy of the rack's active groove and amounts.
            groove: Some(KitGrooveField::Copy(KitGroove {
                groove: test_groove(4, "Madlib"),
                timing_amount: 1.25,
                velocity_amount: 0.5,
                random_amount: 0.1,
                enabled: true,
                pads: Vec::new(),
                scale: 1.0,
            })),
            legacy_grooves: Vec::new(),
        };

        let json = serde_json::to_string(&kit).expect("serialize kit");
        let restored: ProjectKitPreset = serde_json::from_str(&json).expect("deserialize kit");
        assert_eq!(restored.metadata.name, "House Kit");
        assert_eq!(restored.color, [0.9, 0.45, 0.15]);
        assert_eq!(restored.pads.len(), 2);
        assert_eq!(restored.pads[1].pad_note, 42);
        assert_eq!(restored.pads[1].choke_group, Some(1));
        assert_eq!(restored.pads[1].name, "Hat");
        // Pad roles (eseq-groove.10): an explicit role round-trips; a
        // Standard pad writes no key and infers from its note.
        assert_eq!(restored.pads[1].role, Some(PadRole::OpenHat));
        assert_eq!(restored.pads[1].effective_role(), Some(PadRole::OpenHat));
        assert_eq!(restored.pads[0].role, None);
        assert_eq!(json.matches("\"role\"").count(), 1, "only the tagged pad: {json}");
        let chain = restored.bus_chain.as_ref().expect("kits carry the rack bus chain");
        assert_eq!(chain.effects.len(), 1);
        assert_eq!(chain.effects[0].name, "builtin:Filter");
        let legacy: ProjectKitPreset = serde_json::from_str(
            &json.replace(",\"bus_chain\":{", ",\"bus_chain_unused\":{"),
        )
        .expect("a kit saved before the bus chain travelled still loads");
        assert!(legacy.bus_chain.is_none(), "missing bus_chain leaves the target bus alone");
        assert_eq!(restored.kit_version, KIT_PRESET_VERSION);
        assert_eq!(restored.mod_connections.len(), 1);
        assert_eq!(restored.mod_connections[0].destination, ProjectKitModDestination::RackBus);
        assert_eq!(restored.sequencers.len(), 1);
        assert_eq!(restored.sequencers[0].source, "(import demos.break)");
        assert_eq!(restored.instances.len(), 1);
        assert_eq!(restored.instances[0].kind, "alez/neural:neural");
        assert_eq!(restored.clips.len(), 1);
        assert_eq!(restored.clips[0].name, "Verse");
        assert_eq!(restored.clips[0].members, vec![true, false]);
        assert_eq!(restored.groove, kit.groove, "the groove copy round-trips exactly");
        assert!(restored.carries_grooves());
        let carried = restored.carried_groove().expect("a v6 kit carries its groove");
        assert_eq!(carried.groove, test_groove(4, "Madlib"));
        assert_eq!(carried.timing_amount, 1.25);
        assert!(!json.contains("\"grooves\""), "v6 writes no groove list: {json}");
        // A pre-feature `.kit` file is a kit with no break: version 1, no
        // sequencers, no clips, and every other field unchanged.
        let pre_feature: ProjectKitPreset = serde_json::from_str(
            &json
                .replace(&format!(",\"kit_version\":{KIT_PRESET_VERSION}"), "")
                .replace(",\"instances\":[", ",\"instances_unused\":[")
                .replace(",\"mod_connections\":[", ",\"mod_connections_unused\":[")
                .replace(",\"sequencers\":[", ",\"sequencers_unused\":[")
                .replace(",\"clips\":[", ",\"clips_unused\":[")
                .replace(",\"grooves\":[", ",\"grooves_unused\":[")
                .replace(",\"groove\":{", ",\"groove_unused\":{")
                .replace(",\"role\":\"open-hat\"", ""),
        )
        .expect("a kit saved before break kits still loads");
        assert!(pre_feature.pads.iter().all(|pad| pad.role.is_none()), "old kits have no roles");
        assert_eq!(pre_feature.kit_version, 1);
        assert_eq!(pre_feature.groove, None);
        assert!(!pre_feature.carries_grooves(), "an old kit says nothing about grooves");
        assert!(pre_feature.carried_groove().is_none());
        let rewritten = serde_json::to_string(&pre_feature).expect("serialize groove-less kit");
        assert!(!rewritten.contains("\"groove"), "a groove-less kit writes no groove keys: {rewritten}");
        assert!(pre_feature.sequencers.is_empty());
        assert!(pre_feature.instances.is_empty());
        assert!(pre_feature.clips.is_empty());
        assert_eq!(pre_feature.pads.len(), 2);
        match &restored.pads[1].sound.as_ref().expect("instrument pad").track.kind {
            ProjectTrackKind::Rack { slots, .. } => {
                assert_eq!(slots[0].sample_path.as_deref(), Some("samples/hat.wav"));
            }
            _ => panic!("kit pads carry container Sounds"),
        }
        // Kits are files in their own browser directory, named like every
        // other saved object.
        assert_eq!(
            kit_preset_path("House Kit")
                .file_name()
                .and_then(|name| name.to_str()),
            Some("House-Kit.kit"),
        );
    }

    /// Kit version 5 (rev 1, never shipped) carried the rack's whole groove
    /// list plus a selection into it or at a built-in MPC swing. Such a kit
    /// imports its SELECTED groove only (eseq-groove.9); a v5 kit whose rack
    /// played no groove carries none.
    #[test]
    fn v5_kit_carries_only_its_selected_groove() {
        let base = serde_json::json!({
            "version": project_file_version(),
            "kit_version": 5,
            "metadata": {"name": "Old Kit", "tags": [], "author": ""},
            "pads": [],
        });
        let mut v5 = base.clone();
        v5["grooves"] =
            serde_json::to_value(vec![test_groove(1, "Dilla"), test_groove(4, "Madlib")]).unwrap();
        v5["groove"] = serde_json::json!({
            "active": {"rack": 4},
            "timing_amount": 1.25,
            "velocity_amount": 0.5,
        });
        let kit: ProjectKitPreset = serde_json::from_value(v5.clone()).expect("v5 kit loads");
        assert!(matches!(kit.groove, Some(KitGrooveField::V5Selection(_))));
        let carried = kit.carried_groove().expect("the selected groove");
        assert_eq!(carried.groove, test_groove(4, "Madlib"), "only the selected one");
        assert_eq!(carried.timing_amount, 1.25);
        assert_eq!(carried.velocity_amount, 0.5);
        assert_eq!(carried.random_amount, 0.0);
        let rewritten = serde_json::to_value(&kit).expect("serialize");
        assert!(rewritten.get("grooves").is_none(), "the v5 list is never written back");

        // A rev-1 built-in selection resolves to the same MPC swing the
        // factory library now ships.
        v5["groove"] = serde_json::json!({"active": {"builtin": "mpc-16-66"}});
        let kit: ProjectKitPreset = serde_json::from_value(v5.clone()).expect("v5 kit loads");
        let carried = kit.carried_groove().expect("the built-in swing");
        assert_eq!(carried.groove, crate::groove::mpc_swing_groove(66, 0.25));
        assert_eq!(carried.timing_amount, 1.0);

        // No selection, a dangling one, or an unknown built-in: nothing.
        for groove in [
            serde_json::json!({"timing_amount": 0.5}),
            serde_json::json!({"active": {"rack": 9}}),
            serde_json::json!({"active": {"builtin": "mpc-16-99"}}),
        ] {
            v5["groove"] = groove;
            let kit: ProjectKitPreset = serde_json::from_value(v5.clone()).expect("v5 kit loads");
            assert!(kit.carries_grooves());
            assert!(kit.carried_groove().is_none());
        }
        let kit: ProjectKitPreset = serde_json::from_value(base).expect("groove-less v5 kit");
        assert!(kit.carries_grooves() && kit.carried_groove().is_none());
    }

    /// A v6 groove copy this build cannot read (an unknown pad role, a null
    /// slot offset) must fail the kit parse, not fall through the untagged
    /// field into an empty v5 selection that silently turns the groove off.
    #[test]
    fn unreadable_v6_kit_groove_copy_is_an_error_not_a_v5_selection() {
        let kit = serde_json::json!({
            "version": project_file_version(),
            "kit_version": 6,
            "metadata": {"name": "New Kit", "tags": [], "author": ""},
            "pads": [],
            "groove": {
                "groove": serde_json::to_value(test_groove(4, "Madlib")).unwrap(),
                "timing_amount": 1.0,
            },
        });
        let parsed: ProjectKitPreset = serde_json::from_value(kit.clone()).expect("v6 kit loads");
        assert!(matches!(parsed.groove, Some(KitGrooveField::Copy(_))));

        let mut broken = kit;
        broken["groove"]["groove"]["shared_row"]["slots"][0]["offset"] = serde_json::Value::Null;
        assert_eq!(
            broken["groove"]["groove"]["shared_row"]["slots"][0]["offset"],
            serde_json::Value::Null,
            "the fixture reached a slot offset"
        );
        let result = serde_json::from_value::<ProjectKitPreset>(broken);
        assert!(
            result.is_err(),
            "a broken v6 copy must not parse as a v5 selection: {:?}",
            result.map(|kit| kit.groove)
        );
    }

    #[test]
    fn container_preset_storage_roundtrips_validated_rack_payload() {
        let directory = std::env::temp_dir().join(format!(
            "eseq-rack-preset-storage-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let sound = ProjectSoundPreset {
            version: project_file_version(),
            metadata: ProjectSoundMetadata {
                name: "Wide Rack".to_string(),
                tags: Vec::new(),
                author: String::new(),
            },
            track: ProjectTrack {
                id: TrackId(1),
                name: None,
                name_user_authored: false,
                color: None,
                collapsed: false,
                kind: ProjectTrackKind::Rack {
                    routing: ProjectRackRouting::Broadcast,
                    slots: Vec::new(),
                },
            },
            rack: ProjectRackTrackPattern {
                macros: default_project_rack_macros(),
                routing: ProjectRackRouting::Broadcast,
                slots: Vec::new(),
            },
            voice: None,
            sequencers: Vec::new(),
        };

        let path =
            save_container_preset(&directory, "rackpreset", "rack preset", "Wide Rack", &sound)
                .expect("save rack preset payload");
        let restored = load_container_preset(&path, "rack preset")
            .expect("load validated rack preset payload");
        assert_eq!(restored.metadata.name, "Wide Rack");
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("Wide-Rack.rackpreset")
        );
        std::fs::remove_dir_all(&directory).expect("clean rack preset test directory");
    }

    #[test]
    fn effect_slot_persists_host_managed_asset_references() {
        let slot = ProjectEffectSlot {
            num_params: 2,
            defaults: vec![0.35, 1.0],
            plocks: StepLockRows::default(),
            plock_param_ids: StepLockRows::default(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: vec![10, 11],
            param_node_spans: vec![1, 1],
            tensor_params: Vec::new(),
            ir: Some("lexicon-300-rich-plate".to_string()),
            table: Some("vowel-bank".to_string()),
            sampler_slice_edits: None,
        };
        let json = serde_json::to_string(&slot).expect("serialize slot with assets");
        assert!(json.contains("\"ir\":\"lexicon-300-rich-plate\""), "{json}");
        assert!(json.contains("\"table\":\"vowel-bank\""), "{json}");
        let back: ProjectEffectSlot = serde_json::from_str(&json).expect("roundtrip assets");
        assert_eq!(back.ir.as_deref(), Some("lexicon-300-rich-plate"));
        assert_eq!(back.table.as_deref(), Some("vowel-bank"));
    }

    #[test]
    fn effect_slot_roundtrips_manual_slice_edits_without_detected_onsets() {
        let mut slot = ProjectEffectSlot::default();
        slot.sampler_slice_edits = Some(crate::analysis::SamplerSliceEdits {
            sample_hash: "a".repeat(64),
            user_added: vec![120],
            user_deleted: vec![240],
            user_moved: vec![crate::analysis::SliceMove { from: 360, to: 400 }],
        });

        let json = serde_json::to_string(&slot).expect("serialize slice edits");
        assert!(json.contains("sampler_slice_edits"), "{json}");
        assert!(!json.contains("onsets_frames"), "detected analysis must not persist: {json}");
        let back: ProjectEffectSlot = serde_json::from_str(&json).expect("roundtrip slice edits");
        assert_eq!(back.sampler_slice_edits, slot.sampler_slice_edits);
    }

    #[test]
    fn effect_slot_drops_manual_slice_edits_when_the_sample_hash_changes() {
        let original_hash = "a".repeat(64);
        let replacement_hash = "b".repeat(64);
        let mut slot = ProjectEffectSlot::default();
        slot.sampler_slice_edits = Some(crate::analysis::SamplerSliceEdits::for_sample_hash(
            original_hash.clone(),
        ));

        slot.discard_slice_edits_for_other_sample(Some(&format!(
            "samples/{replacement_hash}.wav"
        )));

        assert!(slot.sampler_slice_edits.is_none());
    }

    #[test]
    fn effect_slot_roundtrips_sparse_key_locks() {
        let mut key_locks = std::collections::BTreeMap::new();
        key_locks.insert(69, vec![Some(0.45), None]);
        let mut key_lock_param_ids = std::collections::BTreeMap::new();
        key_lock_param_ids.insert(
            69,
            vec![
                Some(ParamNodeId {
                    logical_id: 42,
                    node_param_idx: 0,
                }),
                None,
            ],
        );
        let slot = ProjectEffectSlot {
            num_params: 2,
            defaults: vec![0.1, 0.2],
            plocks: StepLockRows::default(),
            plock_param_ids: StepLockRows::default(),
            key_locks,
            key_lock_param_ids,
            param_node_indices: vec![10, 11],
            param_node_spans: vec![1, 1],
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let json = serde_json::to_string(&slot).expect("serialize key-lock slot");
        assert!(json.contains("\"key_locks_sparse\""), "{json}");
        assert!(!json.contains("\"key_locks\":{\""), "{json}");

        let back: ProjectEffectSlot = serde_json::from_str(&json).expect("roundtrip key-lock slot");
        assert_eq!(back.key_locks[&69][0], Some(0.45));
        assert_eq!(
            back.key_lock_param_ids[&69][0],
            Some(ParamNodeId {
                logical_id: 42,
                node_param_idx: 0,
            })
        );
    }

    #[test]
    fn effect_slot_roundtrips_tensor_defaults_and_sparse_whole_matrix_plocks() {
        let mut tensor_plocks = vec![None; MAX_STEPS];
        tensor_plocks[11] = Some(vec![0.0, 0.25, 0.75, 1.0]);
        let slot = ProjectEffectSlot {
            num_params: 0,
            defaults: Vec::new(),
            plocks: StepLockRows::default(),
            plock_param_ids: StepLockRows::default(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: Vec::new(),
            param_node_spans: Vec::new(),
            tensor_params: vec![TensorParamSnapshot {
                name: "strike_mask".to_string(),
                shape: vec![2, 2],
                cell_offset: 64,
                default: vec![0.1, 0.2, 0.3, 0.4],
                plocks: tensor_plocks,
            }],
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let json = serde_json::to_string(&slot).expect("serialize tensor slot");

        assert!(json.contains("\"tensor_params\""), "{json}");
        assert!(json.contains("\"plocks_sparse\""), "{json}");
        let back: ProjectEffectSlot =
            serde_json::from_str(&json).expect("roundtrip slot with tensor params");
        assert_eq!(back.tensor_params.len(), 1);
        assert_eq!(back.tensor_params[0].name, "strike_mask");
        assert_eq!(back.tensor_params[0].shape, vec![2, 2]);
        assert_eq!(back.tensor_params[0].cell_offset, 64);
        assert_eq!(back.tensor_params[0].default, vec![0.1, 0.2, 0.3, 0.4]);
        assert_eq!(
            back.tensor_params[0].plocks[11],
            Some(vec![0.0, 0.25, 0.75, 1.0])
        );
        assert!(back.tensor_params[0].plocks[10].is_none());
    }
}
