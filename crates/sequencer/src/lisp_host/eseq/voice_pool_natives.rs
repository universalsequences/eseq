/*!
The slice voice pool from Lisp (docs/voice-pool-spec.md §3).

These natives read and drive the shared pool table
(`audio_track::voice_pool::VoicePool`) directly, so they answer at call time
and work the same in the UI VM and in a generator `:tick`. They change
playback state only: which chop holds a voice, and each chop's strip. The
pool's tracks and the combos themselves are project structure, edited by the
`voice-pool-ensure` / `combo-ensure` / `combo-remove` host commands.

The saved values (docs/combo-values-spec.md) are read here too: the App
publishes the project's library to the table, and `chop-value` /
`combo-value` resolve a saved chop to a clip the project holds now. In the
UI VM (`register_voice_pool_ui_natives`) a strip set with `combo-voice-set!`
is also queued for the App, which saves it with the project as an undo
step; in a generator `:tick` it stays playback state.
*/

use super::super::*;
use super::sequencer_natives::{combo_ref, voice_key_of};
use crate::audio_track::voice_pool::{resolve_chop, ComboStatus, PoolSnapshot, StripEdit, VoiceStatus, VoiceStrip};
use crate::combo_values::{normalized_level, ComboLibrary, ComboValue, StoredChop, ValueRef};
use crate::generator::ComboRef;

pub const VOICE_POOL_SIGNATURE: &str = "(voice-pool)";
pub const VOICE_POOL_DOCS: &str =
    "The project's slice voice pool: {:size n :free n :steal \"oldest\"|\"quietest\" :stolen n :refused n :voices (...)}. Each voice is {:track index :combo id-or-nil :voice key-or-nil :held bool :busy bool}: the chop it plays or last played (a free voice stays routed to its last combo's bus). :stolen counts voices taken from a sounding one-shot, :refused slices dropped because every voice was held. Set the pool up with (host-command \"voice-pool-ensure\" (dict :size n :owner instance-id :steal \"quietest\")).";
pub const COMBOS_SIGNATURE: &str = "(combos)";
pub const COMBOS_DOCS: &str =
    "The project's combos: ({:id n :name s :bus bus-id :voices (...) :value ref-or-nil :hash hash-or-nil :dirty bool} ...). A combo is a set of chops that play together through one submix bus; :voices lists the strips set so far, each {:voice key :mute bool :level fader :fade ms :track index-or-nil}. :value is the saved combo it was last recalled from or saved as (a name, or \"#hash\"), :hash what that names now, and :dirty whether its strips have changed since. Create one with (host-command \"combo-ensure\" (dict :name s :owner instance-id)); its bus is an ordinary bus, so effects, sends, its fader and mute apply to the whole combo.";
pub const COMBO_ID_SIGNATURE: &str = "(combo-id name)";
pub const COMBO_ID_DOCS: &str =
    "The id of the combo named `name`, or nil while there is none (combo-ensure is applied on the next frame).";
pub const COMBO_HOLD_SIGNATURE: &str = "(combo-hold combo voice ...)";
pub const COMBO_HOLD_DOCS: &str =
    "Start a combo: claim a pool voice for each chop named (keywords, strings or numbers; a list works too) and hold it until combo-release. A held voice is never stolen, so a looping chop keeps its strip; a chop that is not held claims its voice when a slice of it plays and gives it back when it ends. `combo` is an id or a name. Returns the voices' track indices in order, nil for a chop no voice was left for (every voice held).";
pub const COMBO_RELEASE_SIGNATURE: &str = "(combo-release combo voice ...)";
pub const COMBO_RELEASE_DOCS: &str =
    "Stop holding the named chops' voices, or every voice of the combo with none named. What sounds rings out; each voice returns to the pool once it is silent. Returns how many were released.";
pub const COMBO_VOICE_SET_SIGNATURE: &str = "(combo-voice-set! combo voice :mute bool :level fader :fade ms :save bool)";
pub const COMBO_VOICE_SET_DOCS: &str =
    "Set the mixer strip of one chop of a combo, for example (combo-voice-set! c :vocals :mute true) to mute the vocals inside one combo, or (combo-voice-set! c :drums :level 0 :fade 2000) to fade the drums out over two seconds. :level is a fader position 0..1 like a track's volume (default: unity); :fade is how long the level change takes in milliseconds (default 0). The strip belongs to the chop: whichever pool track plays it takes the setting on, and it stays set while the chop has no voice. Applied on the app's next control pass (a frame; a block in an export). Called from the UI it is also saved with the project and is an undo step (a run of level changes of one strip, as a fader drag makes, is one step); :save false keeps it playback state. Called from a generator :tick it is always playback state.";
pub const COMBO_VOICE_SET_KEYWORDS: &[&str] = &[":mute", ":level", ":fade", ":save"];
pub const COMBO_VALUE_SIGNATURE: &str = "(combo-value ref)";
pub const COMBO_VALUE_DOCS: &str =
    "A saved combo: {:hash s :names (...) :chops (...)}, or nil when `ref` names none. `ref` is a name, which follows the name when it is saved again, or \"#hash\" (at least 4 digits), which always means the same content. Each of :chops is {:voice key :mute bool :level fader :hash chop-hash :chop chop-or-nil}: :chop is the saved chop as a clip of this project plays it now (see chop-value), carrying its :voice, so (eseq.chop/combo-hit (combo-value \"verse\") :combo c) plays the combo. Save one with (host-command \"combo-save\" (dict :combo c :name \"verse\")); (host-command \"combo-recall\" (dict :combo c :value \"verse\")) gives a combo its strips.";
pub const COMBO_SAVED_SIGNATURE: &str = "(combo-saved combo)";
pub const COMBO_SAVED_DOCS: &str =
    "The saved combo that combo `combo` (an id or a name) refers to, as combo-value gives it, or nil: the one it was last recalled from or saved as.";
pub const COMBO_VALUES_SIGNATURE: &str = "(combo-values)";
pub const COMBO_VALUES_DOCS: &str =
    "Every saved combo of the project: ({:hash s :names (...) :voices (key ...)} ...), by hash. A value with no name is still there, under its hash, until it is forgotten or pruned.";
pub const CHOP_VALUE_SIGNATURE: &str = "(chop-value ref)";
pub const CHOP_VALUE_DOCS: &str =
    "A saved chop as this project plays it now: {:track index :clip id :offset frames :len frames :rate r :pitch semitones :gain g :hash s}, ready for eseq.chop/chop-hit. `ref` is a name or \"#hash\". A saved chop is a span of an audio source, not of a clip: it is found on whichever clip holds that audio (the one it was saved from first). nil when `ref` names none, or when no clip of the project holds its audio.";
pub const CHOP_VALUES_SIGNATURE: &str = "(chop-values)";
pub const CHOP_VALUES_DOCS: &str =
    "Every saved chop of the project: ({:hash s :names (...) :source s :start frame :len frames :rate r :pitch semitones :gain g :playable bool} ...), by hash. :playable is whether a clip of the project holds its audio now.";
pub const COMBO_LANE_SIGNATURE: &str = "(combo-lane)";
pub const COMBO_LANE_DOCS: &str =
    "What the arrangement recorded of combos: ({:id n :combo id-or-nil :track index-or-nil :start beat :end beat :events (...)} ...), by start. A region is what one arrangement pass played into one combo (or, for slices fired straight onto an audio track, that track): while the arrangement plays through it its events play and sequencer slices into the same combo or track do not. Each event is {:beat song-beat :kind :launch|:recall|:slice} with :value (a saved combo's hash) for a launch or a recall, :chop (a saved chop's hash) and :voice for a slice, and :dur in beats when it has one. Events hold references to saved values, never audio. Delete regions with (host-command \"combo-lane-delete\" (dict :ids (list id))), clear a span with (host-command \"combo-lane-clear\" (dict :start b :end b)).";
pub const COMBO_VOICE_SIGNATURE: &str = "(combo-voice combo voice)";
pub const COMBO_VOICE_DOCS: &str =
    "One chop of a combo: {:voice key :mute bool :level fader :fade ms :track index-or-nil :held bool :busy bool}. :track is the pool track playing it now.";

fn map_of(entries: Vec<(&str, EValue)>) -> EValue {
    EValue::Map(entries.into_iter().map(|(key, value)| (key.to_string(), lisp_value(value))).collect())
}

fn track_value(voice: Option<&VoiceStatus>) -> EValue {
    voice.map_or(EValue::Nil, |voice| EValue::Number(voice.track as f64))
}

fn strip_entries(strip: &VoiceStrip, voice: Option<&VoiceStatus>) -> Vec<(&'static str, EValue)> {
    vec![
        ("voice", EValue::String(strip.key.clone())),
        ("mute", EValue::Bool(strip.mute)),
        ("level", EValue::Number(f64::from(strip.level))),
        ("fade", EValue::Number(f64::from(strip.fade_ms))),
        ("track", track_value(voice)),
    ]
}

fn text(value: &str) -> EValue {
    EValue::String(value.to_string())
}

fn names_value(names: Vec<&str>) -> EValue {
    lisp_list(names.into_iter().map(text).collect())
}

/// A saved-value reference argument: a name, or "#hash".
fn value_ref_arg(name: &str, args: &[EValue]) -> Result<ValueRef, String> {
    match args.first() {
        Some(EValue::String(reference) | EValue::Keyword(reference) | EValue::Symbol(reference)) => {
            ValueRef::parse(reference.trim_start_matches(':')).map_err(|error| format!("{name}: {error}"))
        }
        _ => Err(format!("{name}: expected a name or a \"#hash\"")),
    }
}

/// A saved chop as a clip of the project plays it now.
fn playable_chop(
    state: &crate::sequencer::SequencerState,
    hash: &str,
    stored: &StoredChop,
    voice: Option<&str>,
) -> EValue {
    let Some(resolved) = resolve_chop(&state.audio_player_slots().board, stored) else {
        return EValue::Nil;
    };
    let mut entries = vec![
        ("track", EValue::Number(resolved.track as f64)),
        ("clip", EValue::Number(resolved.clip as f64)),
        ("offset", EValue::Number(resolved.offset)),
        ("len", EValue::Number(resolved.len)),
        ("rate", EValue::Number(f64::from(stored.chop.rate))),
        ("pitch", EValue::Number(f64::from(stored.chop.pitch))),
        ("gain", EValue::Number(f64::from(stored.chop.gain))),
        ("hash", text(hash)),
    ];
    if let Some(voice) = voice {
        entries.push(("voice", text(voice)));
    }
    map_of(entries)
}

fn combo_value_map(
    state: &crate::sequencer::SequencerState,
    library: &ComboLibrary,
    hash: &str,
    value: &ComboValue,
) -> EValue {
    let chops = value
        .chops
        .iter()
        .map(|chop| {
            let playable = library
                .chop_by_hash(&chop.chop)
                .map_or(EValue::Nil, |stored| playable_chop(state, &chop.chop, stored, Some(&chop.voice)));
            map_of(vec![
                ("voice", text(&chop.voice)),
                ("mute", EValue::Bool(chop.mute)),
                ("level", EValue::Number(f64::from(chop.level))),
                ("hash", text(&chop.chop)),
                ("chop", playable),
            ])
        })
        .collect();
    map_of(vec![("hash", text(hash)), ("names", names_value(library.combo_names_of(hash))), ("chops", lisp_list(chops))])
}

/// The value a combo refers to, and whether its strips still are the
/// value's: every chop the value lists at its mute and level, every other
/// strip at the default.
fn combo_reference(library: &ComboLibrary, combo: &ComboStatus) -> (EValue, EValue, bool) {
    let Some(reference) = &combo.value else {
        return (EValue::Nil, EValue::Nil, false);
    };
    let Some((hash, value)) = ValueRef::parse(reference).ok().and_then(|reference| library.combo(&reference)) else {
        return (text(reference), EValue::Nil, true);
    };
    let unity = normalized_level(crate::mixer_volume::default_fader());
    let dirty = value.chops.iter().any(|chop| {
        let (mute, level) = combo
            .strips
            .iter()
            .find(|strip| strip.key == chop.voice)
            .map_or((false, unity), |strip| (strip.mute, normalized_level(strip.level)));
        mute != chop.mute || level != chop.level
    }) || combo
        .strips
        .iter()
        .any(|strip| value.chop(&strip.key).is_none() && (strip.mute || normalized_level(strip.level) != unity));
    (text(reference), text(hash), dirty)
}

fn snapshot_of(state: &crate::sequencer::SequencerState) -> PoolSnapshot {
    let slots = state.audio_player_slots();
    slots.pool.snapshot(state.audio_rendered_sample(), |track| slots.slice_activity(track))
}

fn combo_arg(state: &crate::sequencer::SequencerState, name: &str, args: &[EValue]) -> Result<u64, String> {
    let combo = args.first().ok_or_else(|| format!("{name}: expected a combo"))?;
    let pool = &state.audio_player_slots().pool;
    match combo_ref(combo).map_err(|error| format!("{name}: combo {error}"))? {
        ComboRef::Id(id) if pool.has_combo(id) => Ok(id),
        ComboRef::Id(id) => Err(format!("{name}: there is no combo {id} (combo-ensure)")),
        ComboRef::Name(combo) => pool
            .combo_named(&combo)
            .ok_or_else(|| format!("{name}: there is no combo \"{combo}\" (combo-ensure)")),
    }
}

/// Voice keys from the arguments after the combo: each a key, or a list of
/// keys.
fn key_args(name: &str, args: &[EValue]) -> Result<Vec<String>, String> {
    let mut keys = Vec::new();
    for arg in args {
        match arg {
            EValue::List(items) => {
                for item in items {
                    keys.push(voice_key_of(&item.borrow()).map_err(|error| format!("{name}: a voice {error}"))?);
                }
            }
            other => keys.push(voice_key_of(other).map_err(|error| format!("{name}: a voice {error}"))?),
        }
    }
    Ok(keys)
}

/// Register the pool natives on a scheduler VM's `runtime`: a generator
/// `:tick` may hold, release and set strips too, as playback state.
pub fn register_voice_pool_natives(runtime: &mut Runtime, state: Arc<crate::sequencer::SequencerState>) {
    register_pool_natives(runtime, state, false);
}

/// Register the pool natives on the UI VM's `runtime`: the same, and a
/// strip set with `combo-voice-set!` is saved with the project
/// (docs/combo-values-spec.md §5).
pub fn register_voice_pool_ui_natives(runtime: &mut Runtime, state: Arc<crate::sequencer::SequencerState>) {
    register_pool_natives(runtime, state, true);
}

fn register_pool_natives(runtime: &mut Runtime, state: Arc<crate::sequencer::SequencerState>, saves_strips: bool) {
    let s = Arc::clone(&state);
    runtime.register_native_with_docs("voice-pool", VOICE_POOL_SIGNATURE, VOICE_POOL_DOCS, move |_args, _ctx| {
        let snapshot = snapshot_of(&s);
        let voices = snapshot
            .voices
            .iter()
            .map(|voice| {
                let (combo, key) = match &voice.owner {
                    Some((combo, key)) => (EValue::Number(*combo as f64), EValue::String(key.clone())),
                    None => (EValue::Nil, EValue::Nil),
                };
                map_of(vec![
                    ("track", EValue::Number(voice.track as f64)),
                    ("combo", combo),
                    ("voice", key),
                    ("held", EValue::Bool(voice.held)),
                    ("busy", EValue::Bool(voice.busy)),
                ])
            })
            .collect();
        Ok(map_of(vec![
            ("size", EValue::Number(snapshot.voices.len() as f64)),
            ("free", EValue::Number(snapshot.voices.iter().filter(|voice| !voice.busy).count() as f64)),
            ("steal", EValue::String(snapshot.steal.name().to_string())),
            ("stolen", EValue::Number(snapshot.stolen as f64)),
            ("refused", EValue::Number(snapshot.refused as f64)),
            ("voices", lisp_list(voices)),
        ]))
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("combos", COMBOS_SIGNATURE, COMBOS_DOCS, move |_args, _ctx| {
        let snapshot = snapshot_of(&s);
        let library = s.audio_player_slots().pool.library();
        let combos = snapshot
            .combos
            .iter()
            .map(|combo| {
                let (value, hash, dirty) = combo_reference(&library, combo);
                let strips = combo
                    .strips
                    .iter()
                    .map(|strip| map_of(strip_entries(strip, snapshot.voice_of(combo.id, &strip.key))))
                    .collect();
                map_of(vec![
                    ("id", EValue::Number(combo.id as f64)),
                    ("name", EValue::String(combo.name.clone())),
                    ("bus", EValue::Number(combo.bus as f64)),
                    ("voices", lisp_list(strips)),
                    ("value", value),
                    ("hash", hash),
                    ("dirty", EValue::Bool(dirty)),
                ])
            })
            .collect();
        Ok(lisp_list(combos))
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("combo-id", COMBO_ID_SIGNATURE, COMBO_ID_DOCS, move |args, _ctx| {
        let [EValue::String(name) | EValue::Keyword(name) | EValue::Symbol(name)] = args.as_slice() else {
            return Err("combo-id: expected a combo name".to_string());
        };
        let id = s.audio_player_slots().pool.combo_named(name.trim_start_matches(':'));
        Ok(id.map_or(EValue::Nil, |id| EValue::Number(id as f64)))
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("combo-hold", COMBO_HOLD_SIGNATURE, COMBO_HOLD_DOCS, move |args, _ctx| {
        let combo = combo_arg(&s, "combo-hold", &args)?;
        let slots = s.audio_player_slots();
        let rendered = s.audio_rendered_sample();
        let tracks = key_args("combo-hold", &args[1..])?
            .iter()
            .map(|key| match slots.pool.hold(combo, key, rendered, |track| slots.slice_activity(track)) {
                Ok(claim) => Ok(EValue::Number(claim.track as f64)),
                Err(crate::audio_track::voice_pool::ClaimError::Exhausted) => Ok(EValue::Nil),
                Err(error) => Err(format!("combo-hold: {error}")),
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(lisp_list(tracks))
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "combo-release",
        COMBO_RELEASE_SIGNATURE,
        COMBO_RELEASE_DOCS,
        move |args, _ctx| {
            let combo = combo_arg(&s, "combo-release", &args)?;
            let pool = &s.audio_player_slots().pool;
            let keys = key_args("combo-release", &args[1..])?;
            let released = if keys.is_empty() {
                pool.release(combo, None)
            } else {
                keys.iter().map(|key| pool.release(combo, Some(key))).sum()
            };
            Ok(EValue::Number(released as f64))
        },
    );

    let s = Arc::clone(&state);
    runtime.register_native_with_docs_and_keywords(
        "combo-voice-set!",
        COMBO_VOICE_SET_SIGNATURE,
        COMBO_VOICE_SET_DOCS,
        COMBO_VOICE_SET_KEYWORDS.iter().copied(),
        move |args, _ctx| {
            let combo = combo_arg(&s, "combo-voice-set!", &args)?;
            let key = args
                .get(1)
                .ok_or_else(|| "combo-voice-set!: expected a voice".to_string())
                .and_then(|key| voice_key_of(key).map_err(|error| format!("combo-voice-set!: the voice {error}")))?;
            let (mut mute, mut level, mut fade) = (None, None, 0.0f32);
            let mut save = saves_strips;
            let mut rest = args[2..].chunks(2);
            for pair in &mut rest {
                let [EValue::Keyword(name) | EValue::Symbol(name) | EValue::String(name), value] = pair else {
                    return Err("combo-voice-set!: expected keyword/value pairs".to_string());
                };
                match (name.trim_start_matches(':'), value) {
                    ("mute", value) => mute = Some(!eseqlisp::vm::is_falsey(value)),
                    ("level", EValue::Number(value)) if value.is_finite() => level = Some(*value as f32),
                    ("fade", EValue::Number(value)) if value.is_finite() => fade = *value as f32,
                    // A tick's strips are never the project's.
                    ("save", value) => save = saves_strips && !eseqlisp::vm::is_falsey(value),
                    ("level" | "fade", _) => return Err(format!("combo-voice-set! :{name} expects a number")),
                    (other, _) => return Err(format!("combo-voice-set! unknown key :{other}")),
                }
            }
            let pool = &s.audio_player_slots().pool;
            pool.set_strip(combo, &key, mute, level, fade).map_err(|error| format!("combo-voice-set!: {error}"))?;
            if save && (mute.is_some() || level.is_some()) {
                pool.queue_strip_edit(StripEdit { combo, key, mute, level });
            }
            Ok(EValue::Bool(true))
        },
    );

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("combo-voice", COMBO_VOICE_SIGNATURE, COMBO_VOICE_DOCS, move |args, _ctx| {
        let combo = combo_arg(&s, "combo-voice", &args)?;
        let key = args
            .get(1)
            .ok_or_else(|| "combo-voice: expected a voice".to_string())
            .and_then(|key| voice_key_of(key).map_err(|error| format!("combo-voice: the voice {error}")))?;
        let snapshot = snapshot_of(&s);
        let strip = snapshot
            .combo(combo)
            .and_then(|combo| combo.strips.iter().find(|strip| strip.key == key))
            .cloned()
            .unwrap_or_else(|| VoiceStrip::new(&key));
        let voice = snapshot.voice_of(combo, &key);
        let mut entries = strip_entries(&strip, voice);
        entries.push(("held", EValue::Bool(voice.is_some_and(|voice| voice.held))));
        entries.push(("busy", EValue::Bool(voice.is_some())));
        Ok(map_of(entries))
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("combo-value", COMBO_VALUE_SIGNATURE, COMBO_VALUE_DOCS, move |args, _ctx| {
        let reference = value_ref_arg("combo-value", &args)?;
        let library = s.audio_player_slots().pool.library();
        Ok(library.combo(&reference).map_or(EValue::Nil, |(hash, value)| combo_value_map(&s, &library, hash, value)))
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("combo-saved", COMBO_SAVED_SIGNATURE, COMBO_SAVED_DOCS, move |args, _ctx| {
        let combo = combo_arg(&s, "combo-saved", &args)?;
        let library = s.audio_player_slots().pool.library();
        let snapshot = snapshot_of(&s);
        let value = snapshot
            .combo(combo)
            .and_then(|combo| ValueRef::parse(combo.value.as_deref()?).ok())
            .and_then(|reference| library.combo(&reference))
            .map_or(EValue::Nil, |(hash, value)| combo_value_map(&s, &library, hash, value));
        Ok(value)
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("combo-values", COMBO_VALUES_SIGNATURE, COMBO_VALUES_DOCS, move |_args, _ctx| {
        let library = s.audio_player_slots().pool.library();
        let values = library
            .combos()
            .map(|(hash, value)| {
                map_of(vec![
                    ("hash", text(hash)),
                    ("names", names_value(library.combo_names_of(hash))),
                    ("voices", lisp_list(value.chops.iter().map(|chop| text(&chop.voice)).collect())),
                ])
            })
            .collect();
        Ok(lisp_list(values))
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("combo-lane", COMBO_LANE_SIGNATURE, COMBO_LANE_DOCS, move |_args, _ctx| {
        use crate::audio_track::combo_lane::LaneTarget;
        use crate::sequencer::ComboEventKind;
        let number = |value: f64| EValue::Number(value);
        let regions = s.audio_player_slots().lane.regions();
        let regions = regions
            .iter()
            .map(|region| {
                let events = region
                    .events
                    .iter()
                    .map(|event| {
                        let mut entries = vec![("beat", number(region.start_beat + event.beat))];
                        let dur = match &event.kind {
                            ComboEventKind::Recall { value } => {
                                entries.extend([("kind", EValue::Keyword("recall".into())), ("value", text(value))]);
                                None
                            }
                            ComboEventKind::Launch { value, dur, .. } => {
                                entries.extend([("kind", EValue::Keyword("launch".into())), ("value", text(value))]);
                                *dur
                            }
                            ComboEventKind::Slice { voice, chop, dur, .. } => {
                                entries.extend([("kind", EValue::Keyword("slice".into())), ("chop", text(chop))]);
                                entries.push(("voice", voice.as_deref().map_or(EValue::Nil, text)));
                                *dur
                            }
                        };
                        entries.push(("dur", dur.map_or(EValue::Nil, number)));
                        map_of(entries)
                    })
                    .collect();
                let (combo, track) = match region.target {
                    LaneTarget::Combo(id) => (number(id as f64), EValue::Nil),
                    LaneTarget::Track(track) => (EValue::Nil, number(track as f64)),
                };
                map_of(vec![
                    ("id", number(region.id as f64)),
                    ("combo", combo),
                    ("track", track),
                    ("start", number(region.start_beat)),
                    ("end", number(region.end_beat)),
                    ("events", lisp_list(events)),
                ])
            })
            .collect();
        Ok(lisp_list(regions))
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("chop-value", CHOP_VALUE_SIGNATURE, CHOP_VALUE_DOCS, move |args, _ctx| {
        let reference = value_ref_arg("chop-value", &args)?;
        let library = s.audio_player_slots().pool.library();
        Ok(library.chop(&reference).map_or(EValue::Nil, |(hash, stored)| playable_chop(&s, hash, stored, None)))
    });

    let s = Arc::clone(&state);
    runtime.register_native_with_docs("chop-values", CHOP_VALUES_SIGNATURE, CHOP_VALUES_DOCS, move |_args, _ctx| {
        let library = s.audio_player_slots().pool.library();
        let board = &s.audio_player_slots().board;
        let values = library
            .chops()
            .map(|(hash, stored)| {
                map_of(vec![
                    ("hash", text(hash)),
                    ("names", names_value(library.chop_names_of(hash))),
                    ("source", text(&stored.chop.source)),
                    ("start", EValue::Number(stored.chop.start)),
                    ("len", EValue::Number(stored.chop.len)),
                    ("rate", EValue::Number(f64::from(stored.chop.rate))),
                    ("pitch", EValue::Number(f64::from(stored.chop.pitch))),
                    ("gain", EValue::Number(f64::from(stored.chop.gain))),
                    ("playable", EValue::Bool(resolve_chop(board, stored).is_some())),
                ])
            })
            .collect();
        Ok(lisp_list(values))
    });
}
