//! Chops and combos as saved values (docs/combo-values-spec.md).
//!
//! A **chop value** is a span of one audio source and how it plays (rate,
//! pitch, gain). A **combo value** is a set of chops that play together:
//! each a voice key, a chop and that chop's strip (mute, level). Both are
//! immutable and stored under the hash of their content, so the same
//! content is stored once and a hash always means the same thing.
//!
//! A **name** is a pointer to a hash, like a branch to a commit: saving
//! under a name that exists moves the name and leaves the content it
//! pointed at where it was. A reference (`ValueRef`) is a name, which
//! follows such moves, or `#hash`, which never changes.
//!
//! The library is project state (`ProjectVoicePool::values`): it saves with
//! the project and every edit of it is an undo step. Nothing here plays
//! audio; `audio_track::voice_pool` publishes the library to the Lisp
//! natives and resolves a chop to a clip the project holds.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Hex digits of a value hash (64 bits of a SHA-256 digest).
pub const HASH_LEN: usize = 16;
/// The fewest digits of `#hash` a reference may give.
pub const MIN_HASH_PREFIX: usize = 4;

fn one() -> f32 {
    1.0
}

fn is_one(value: &f32) -> bool {
    *value == 1.0
}

fn is_zero(value: &f32) -> bool {
    *value == 0.0
}

fn round_to(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    let rounded = (value * scale).round() / scale;
    // -0.0 and 0.0 are one value.
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn digest(text: &str) -> String {
    let bytes = Sha256::digest(text.as_bytes());
    bytes.iter().take(HASH_LEN / 2).map(|byte| format!("{byte:02x}")).collect()
}

/// What names an audio source whatever path it was reached by: the content
/// hash of a file in the sample store (`samples/<sha256>.wav`), else the
/// reference itself.
pub fn source_identity(source: &str) -> String {
    let stem = std::path::Path::new(source).file_stem().and_then(|stem| stem.to_str()).unwrap_or("");
    if crate::sample_db::is_content_hash(stem) {
        stem.to_ascii_lowercase()
    } else {
        source.to_string()
    }
}

/// A span of one audio source and how it plays.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChopValue {
    /// A sample reference, as an audio clip's: `samples/<hash>.wav` or a
    /// path.
    pub source: String,
    /// The source frame it starts on.
    pub start: f64,
    /// Its length in source frames.
    pub len: f64,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub rate: f32,
    /// Semitones.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pitch: f32,
    /// Linear gain.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub gain: f32,
}

impl ChopValue {
    /// The value as it is stored and hashed: positions to a thousandth of a
    /// frame, rate and gain to six places, pitch to a ten-thousandth of a
    /// semitone. Two chops that differ by less are one value.
    pub fn normalized(&self) -> Self {
        Self {
            source: self.source.clone(),
            start: round_to(self.start.max(0.0), 3),
            len: round_to(self.len.max(0.0), 3),
            rate: round_to(f64::from(self.rate), 6) as f32,
            pitch: round_to(f64::from(self.pitch), 4) as f32,
            gain: round_to(f64::from(self.gain.max(0.0)), 6) as f32,
        }
    }

    /// The content hash: the source's identity, not its path, so a chop of
    /// a stored sample hashes alike on every machine.
    pub fn hash(&self) -> String {
        let chop = self.normalized();
        digest(&format!(
            "chop\n{}\n{:.3}\n{:.3}\n{:.6}\n{:.4}\n{:.6}",
            source_identity(&chop.source),
            chop.start,
            chop.len,
            chop.rate,
            chop.pitch,
            chop.gain
        ))
    }
}

/// A chop in the library: the value, and where it was last seen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredChop {
    #[serde(flatten)]
    pub chop: ChopValue,
    /// The clip it was saved from (clip ids are unique in a project): a
    /// hint for resolving it, not part of the value or its hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<u64>,
}

/// One chop of a combo value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComboValueChop {
    /// The voice key: which of the combo's chops it is.
    pub voice: String,
    /// The chop value's hash.
    pub chop: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mute: bool,
    /// Fader position 0..1.
    pub level: f32,
}

/// A set of chops that play together, each with its strip.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ComboValue {
    /// Sorted by voice; a voice appears once.
    pub chops: Vec<ComboValueChop>,
}

/// A strip level as stored and hashed (four places).
pub fn normalized_level(level: f32) -> f32 {
    round_to(f64::from(level.clamp(0.0, 1.0)), 4) as f32
}

impl ComboValue {
    pub fn normalized(&self) -> Self {
        let mut by_voice: BTreeMap<String, ComboValueChop> = BTreeMap::new();
        for chop in &self.chops {
            by_voice.insert(
                chop.voice.clone(),
                ComboValueChop { level: normalized_level(chop.level), ..chop.clone() },
            );
        }
        Self { chops: by_voice.into_values().collect() }
    }

    pub fn hash(&self) -> String {
        let combo = self.normalized();
        let mut text = String::from("combo");
        for chop in &combo.chops {
            // The voice is JSON-quoted, so no key can imitate a separator.
            let voice = serde_json::to_string(&chop.voice).unwrap_or_default();
            text.push_str(&format!("\n{voice}\t{}\t{}\t{:.4}", chop.chop, u8::from(chop.mute), chop.level));
        }
        digest(&text)
    }

    pub fn chop(&self, voice: &str) -> Option<&ComboValueChop> {
        self.chops.iter().find(|chop| chop.voice == voice)
    }
}

/// A reference to a saved value: a name, or `#hash` (at least
/// [`MIN_HASH_PREFIX`] digits that match one value).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueRef {
    Name(String),
    Hash(String),
}

impl ValueRef {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        match text.strip_prefix('#') {
            Some(hash) if hash.len() >= MIN_HASH_PREFIX && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
                Ok(Self::Hash(hash.to_ascii_lowercase()))
            }
            Some(_) => Err(format!("\"{text}\" is not a hash: # and at least {MIN_HASH_PREFIX} hex digits")),
            None if text.is_empty() => Err("expected a name or a #hash".to_string()),
            None => Ok(Self::Name(text.to_string())),
        }
    }
}

impl std::fmt::Display for ValueRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Name(name) => write!(f, "{name}"),
            Self::Hash(hash) => write!(f, "#{hash}"),
        }
    }
}

/// A name a value may have: not empty, and not a `#hash`.
pub fn valid_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a name is empty".to_string());
    }
    if name.starts_with('#') {
        return Err(format!("the name \"{name}\" starts with #, which marks a hash"));
    }
    Ok(name.to_string())
}

fn lookup<'a, T>(
    values: &'a BTreeMap<String, T>,
    names: &BTreeMap<String, String>,
    reference: &ValueRef,
) -> Option<(&'a str, &'a T)> {
    match reference {
        ValueRef::Name(name) => {
            let hash = names.get(name)?;
            values.get_key_value(hash).map(|(hash, value)| (hash.as_str(), value))
        }
        ValueRef::Hash(prefix) => {
            let mut matches = values.range(prefix.clone()..).take_while(|(hash, _)| hash.starts_with(prefix.as_str()));
            let first = matches.next()?;
            // A prefix two values share names neither.
            matches.next().is_none().then_some((first.0.as_str(), first.1))
        }
    }
}

/// The project's saved chops and combos, and their names.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ComboLibrary {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    chops: BTreeMap<String, StoredChop>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    chop_names: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    combos: BTreeMap<String, ComboValue>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    combo_names: BTreeMap<String, String>,
}

impl ComboLibrary {
    pub fn is_empty(&self) -> bool {
        self.chops.is_empty() && self.chop_names.is_empty() && self.combos.is_empty() && self.combo_names.is_empty()
    }

    /// Store `chop` and return its hash. Stored already, only its hint
    /// moves (to the clip it was seen on last).
    pub fn put_chop(&mut self, chop: &ChopValue, clip: Option<u64>) -> String {
        let chop = chop.normalized();
        let hash = chop.hash();
        let entry = self.chops.entry(hash.clone()).or_insert_with(|| StoredChop { chop, clip });
        if clip.is_some() {
            entry.clip = clip;
        }
        hash
    }

    /// Store `combo` and return its hash. Every chop it names must be
    /// stored.
    pub fn put_combo(&mut self, combo: &ComboValue) -> Result<String, String> {
        let combo = combo.normalized();
        if let Some(missing) = combo.chops.iter().find(|chop| !self.chops.contains_key(&chop.chop)) {
            return Err(format!("the chop #{} of voice {} is not saved", missing.chop, missing.voice));
        }
        let hash = combo.hash();
        self.combos.entry(hash.clone()).or_insert(combo);
        Ok(hash)
    }

    /// Point `name` at chop `hash`. Returns the hash it pointed at before.
    pub fn name_chop(&mut self, name: &str, hash: &str) -> Result<Option<String>, String> {
        let name = valid_name(name)?;
        if !self.chops.contains_key(hash) {
            return Err(format!("there is no chop #{hash}"));
        }
        Ok(self.chop_names.insert(name, hash.to_string()))
    }

    /// Point `name` at combo `hash`. Returns the hash it pointed at before.
    pub fn name_combo(&mut self, name: &str, hash: &str) -> Result<Option<String>, String> {
        let name = valid_name(name)?;
        if !self.combos.contains_key(hash) {
            return Err(format!("there is no combo value #{hash}"));
        }
        Ok(self.combo_names.insert(name, hash.to_string()))
    }

    /// The chop `reference` names now: its hash and the value.
    pub fn chop(&self, reference: &ValueRef) -> Option<(&str, &StoredChop)> {
        lookup(&self.chops, &self.chop_names, reference)
    }

    /// The combo `reference` names now: its hash and the value.
    pub fn combo(&self, reference: &ValueRef) -> Option<(&str, &ComboValue)> {
        lookup(&self.combos, &self.combo_names, reference)
    }

    pub fn chop_by_hash(&self, hash: &str) -> Option<&StoredChop> {
        self.chops.get(hash)
    }

    /// Every stored chop, by hash.
    pub fn chops(&self) -> impl Iterator<Item = (&str, &StoredChop)> {
        self.chops.iter().map(|(hash, chop)| (hash.as_str(), chop))
    }

    /// Every stored combo, by hash.
    pub fn combos(&self) -> impl Iterator<Item = (&str, &ComboValue)> {
        self.combos.iter().map(|(hash, combo)| (hash.as_str(), combo))
    }

    /// The names that point at chop `hash`, in order.
    pub fn chop_names_of(&self, hash: &str) -> Vec<&str> {
        self.chop_names.iter().filter(|(_, target)| *target == hash).map(|(name, _)| name.as_str()).collect()
    }

    /// The names that point at combo `hash`, in order.
    pub fn combo_names_of(&self, hash: &str) -> Vec<&str> {
        self.combo_names.iter().filter(|(_, target)| *target == hash).map(|(name, _)| name.as_str()).collect()
    }

    /// Forget a chop: a name is only un-pointed (the value stays); a hash
    /// removes the value and every name of it, unless a combo uses it.
    pub fn forget_chop(&mut self, reference: &ValueRef) -> Result<(), String> {
        match reference {
            ValueRef::Name(name) => {
                self.chop_names.remove(name).map(|_| ()).ok_or_else(|| format!("no chop is named \"{name}\""))
            }
            ValueRef::Hash(_) => {
                let hash =
                    self.chop(reference).map(|(hash, _)| hash.to_string()).ok_or(format!("there is no chop {reference}"))?;
                if let Some((user, _)) =
                    self.combos.iter().find(|(_, combo)| combo.chops.iter().any(|chop| chop.chop == hash))
                {
                    return Err(format!("the chop #{hash} is used by the combo value #{user}"));
                }
                self.chops.remove(&hash);
                self.chop_names.retain(|_, target| *target != hash);
                Ok(())
            }
        }
    }

    /// Forget a combo: a name is only un-pointed (the value stays); a hash
    /// removes the value and every name of it. Its chops stay.
    pub fn forget_combo(&mut self, reference: &ValueRef) -> Result<(), String> {
        match reference {
            ValueRef::Name(name) => {
                self.combo_names.remove(name).map(|_| ()).ok_or_else(|| format!("no combo value is named \"{name}\""))
            }
            ValueRef::Hash(_) => {
                let hash = self
                    .combo(reference)
                    .map(|(hash, _)| hash.to_string())
                    .ok_or(format!("there is no combo value {reference}"))?;
                self.combos.remove(&hash);
                self.combo_names.retain(|_, target| *target != hash);
                Ok(())
            }
        }
    }

    /// Drop every value nothing reaches: a combo with no name that `keep`
    /// (the hashes the live combos refer to) does not list, then a chop
    /// with no name that no remaining combo uses. Returns how many went.
    pub fn prune(&mut self, keep: &BTreeSet<String>) -> usize {
        self.prune_keeping(keep, &BTreeSet::new())
    }

    /// [`Self::prune`], also keeping the chops `keep_chops` lists: the ones
    /// the arrangement's recorded slices name.
    pub fn prune_keeping(&mut self, keep: &BTreeSet<String>, keep_chops: &BTreeSet<String>) -> usize {
        let before = self.chops.len() + self.combos.len();
        let named: BTreeSet<&String> = self.combo_names.values().collect();
        self.combos.retain(|hash, _| named.contains(hash) || keep.contains(hash));
        let mut used: BTreeSet<&str> = self.chop_names.values().map(String::as_str).collect();
        used.extend(self.combos.values().flat_map(|combo| combo.chops.iter().map(|chop| chop.chop.as_str())));
        used.extend(keep_chops.iter().map(String::as_str));
        let used: BTreeSet<String> = used.into_iter().map(str::to_string).collect();
        self.chops.retain(|hash, _| used.contains(hash));
        before - (self.chops.len() + self.combos.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORED: &str = "samples/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.wav";

    fn chop(start: f64) -> ChopValue {
        ChopValue { source: STORED.to_string(), start, len: 24_000.0, rate: 1.0, pitch: 0.0, gain: 1.0 }
    }

    fn combo(library: &mut ComboLibrary, level: f32) -> ComboValue {
        let drums = library.put_chop(&chop(0.0), Some(7));
        let vocals = library.put_chop(&chop(48_000.0), Some(8));
        ComboValue {
            chops: vec![
                ComboValueChop { voice: "vocals".into(), chop: vocals, mute: true, level },
                ComboValueChop { voice: "drums".into(), chop: drums, mute: false, level: 0.8 },
            ],
        }
    }

    #[test]
    fn a_chop_is_hashed_by_its_content_and_its_sources_identity_not_its_path() {
        let a = chop(0.0);
        assert_eq!(a.hash().len(), HASH_LEN);
        assert_eq!(a.hash(), chop(0.0).hash());
        assert_ne!(a.hash(), chop(1.0).hash());
        assert_ne!(a.hash(), ChopValue { pitch: 12.0, ..chop(0.0) }.hash());
        // The same stored sample reached by another path is the same chop.
        let elsewhere = ChopValue { source: format!("/library/{}", STORED.replace(".wav", ".flac")), ..chop(0.0) };
        assert_eq!(a.hash(), elsewhere.hash());
        // A source outside the store is named by its path.
        assert_ne!(a.hash(), ChopValue { source: "/tmp/a.wav".into(), ..chop(0.0) }.hash());
        // Less than the stored precision apart is one value.
        assert_eq!(a.hash(), ChopValue { start: 0.0001, gain: 1.000_000_1, ..chop(0.0) }.hash());
    }

    #[test]
    fn the_same_content_is_stored_once_and_a_name_is_a_pointer_that_moves() {
        let mut library = ComboLibrary::default();
        let verse = combo(&mut library, 0.5);
        let first = library.put_combo(&verse).unwrap();
        // The same chops in another order, the level a rounding apart.
        let mut again = combo(&mut library, 0.500_01);
        again.chops.reverse();
        assert_eq!(library.put_combo(&again).unwrap(), first);
        assert_eq!(library.combos().count(), 1);
        assert_eq!(library.chops().count(), 2);

        assert_eq!(library.name_combo("verse", &first).unwrap(), None);
        let by_name = ValueRef::parse("verse").unwrap();
        assert_eq!(library.combo(&by_name).unwrap().0, first);
        assert_eq!(library.combo(&by_name).unwrap().1.chops[0].voice, "drums", "sorted by voice");

        // Saving other content under the name moves the name; the hash
        // still means what it meant.
        let louder = library.put_combo(&combo(&mut library.clone(), 0.9)).unwrap();
        assert_ne!(louder, first);
        assert_eq!(library.name_combo("verse", &louder).unwrap(), Some(first.clone()));
        assert_eq!(library.combo(&by_name).unwrap().0, louder);
        let by_hash = ValueRef::parse(&format!("#{first}")).unwrap();
        assert_eq!(library.combo(&by_hash).unwrap().1.chop("vocals").unwrap().level, 0.5);
        // A unique prefix of a hash is enough; one that is not names nothing.
        let prefix = ValueRef::parse(&format!("#{}", &first[..6])).unwrap();
        assert_eq!(library.combo(&prefix).unwrap().0, first);
        assert!(ValueRef::parse("#12").is_err());
        assert!(ValueRef::parse("#nothex").is_err());
        assert!(library.name_combo("#verse", &first).is_err());
        assert!(library.name_combo("ghost", "0000000000000000").is_err());
        assert_eq!(library.combo_names_of(&louder), vec!["verse"]);
        assert!(library.combo_names_of(&first).is_empty());
    }

    #[test]
    fn forgetting_a_name_keeps_the_value_and_prune_drops_what_nothing_reaches() {
        let mut library = ComboLibrary::default();
        let verse = library.put_combo(&combo(&mut library.clone(), 0.5)).unwrap_err();
        assert!(verse.contains("is not saved"), "a combo's chops are stored first: {verse}");
        let value = combo(&mut library, 0.5);
        let verse = library.put_combo(&value).unwrap();
        library.name_combo("verse", &verse).unwrap();
        let drums = value.chop("drums").unwrap().chop.clone();
        library.name_chop("kick loop", &drums).unwrap();
        let spare = library.put_chop(&chop(96_000.0), None);

        // A chop a combo uses cannot be forgotten by hash.
        let drums_ref = ValueRef::Hash(drums.clone());
        assert!(library.forget_chop(&drums_ref).unwrap_err().contains("is used by"));
        assert_eq!(library.chop(&ValueRef::Name("kick loop".into())).unwrap().1.clip, Some(7));

        library.forget_combo(&ValueRef::Name("verse".into())).unwrap();
        assert!(library.combo(&ValueRef::Name("verse".into())).is_none());
        assert!(library.combo(&ValueRef::Hash(verse.clone())).is_some(), "the value outlives its name");

        // Kept by a live combo's reference: only the spare chop goes.
        assert_eq!(library.prune(&BTreeSet::from([verse.clone()])), 1);
        assert!(library.chop_by_hash(&spare).is_none());
        // Kept by nothing: the combo goes, and the chop only it used; the
        // named chop stays.
        assert_eq!(library.prune(&BTreeSet::new()), 2);
        assert!(library.combos().next().is_none());
        assert_eq!(library.chops().map(|(hash, _)| hash.to_string()).collect::<Vec<_>>(), vec![drums.clone()]);
        library.forget_chop(&drums_ref).unwrap();
        assert!(library.is_empty());
    }

    #[test]
    fn the_library_round_trips_through_json() {
        let mut library = ComboLibrary::default();
        let value = combo(&mut library, 0.5);
        let hash = library.put_combo(&value).unwrap();
        library.name_combo("verse", &hash).unwrap();
        let json = serde_json::to_string(&library).unwrap();
        let back: ComboLibrary = serde_json::from_str(&json).unwrap();
        assert_eq!(back, library);
        assert_eq!(back.combo(&ValueRef::Name("verse".into())).unwrap().1.hash(), hash);
    }
}
