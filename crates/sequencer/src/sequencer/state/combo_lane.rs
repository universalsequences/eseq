//! Recorded combo playing on the arrangement (docs/combo-recording-spec.md).
//!
//! An arrangement take records what was played through saved combo values:
//! a combo launched or recalled by hand, and every slice a sequencer fired.
//! Each becomes an event on the **combo lane**, and an event holds a
//! reference, never audio: the hash of a saved combo value or of a saved
//! chop value (`combo_values::ComboLibrary`).
//!
//! Events are grouped in regions, one per thing played into (a combo, or
//! for a slice fired straight onto an audio track, that track) and pass.
//! Like push regions and audio regions, combo regions live in
//! `ProjectArrangement` beside the clip lanes: they share its validation,
//! undo patches and the `ClipId` allocator and are never compiled into song
//! rows. The scheduler fires their launches and slices on their samples and
//! the App applies their recalls (`app::combo_lane`).

use super::*;

/// What a combo region plays into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComboLaneTarget {
    /// A combo, by `ProjectCombo::id`: its chops play on pool voices.
    Combo(u64),
    /// An audio track, by its stable `TrackId`: slices fired straight onto
    /// it (`seq-emit-slice` with no `:combo`).
    Track(u64),
}

fn default_fade() -> f32 {
    crate::audio_track::slices::DEFAULT_SLICE_FADE_SECONDS
}

fn is_default_fade(value: &f32) -> bool {
    *value == default_fade()
}

/// What happened at a recorded event. `value` and `chop` are hashes of
/// saved values: what played, whatever name it was reached by.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComboEventKind {
    /// `combo-recall`: the combo takes the value's strips and refers to it.
    Recall { value: String },
    /// `combo-launch`: a recall, and every chop of the value fired once.
    Launch {
        value: String,
        /// The longest each chop sounds, in beats (`None`: its whole span).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dur: Option<f64>,
        /// Edge fades in seconds.
        #[serde(default = "default_fade", skip_serializing_if = "is_default_fade")]
        fade_in: f32,
        #[serde(default = "default_fade", skip_serializing_if = "is_default_fade")]
        fade_out: f32,
    },
    /// One slice a sequencer fired: a saved chop, cut at `dur`.
    Slice {
        /// The voice key it played on, in a combo region.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        voice: Option<String>,
        chop: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dur: Option<f64>,
        #[serde(default = "default_fade", skip_serializing_if = "is_default_fade")]
        fade_in: f32,
        #[serde(default = "default_fade", skip_serializing_if = "is_default_fade")]
        fade_out: f32,
    },
}

impl ComboEventKind {
    /// The combo value a recall or launch names.
    pub fn recalled(&self) -> Option<&str> {
        match self {
            Self::Recall { value } | Self::Launch { value, .. } => Some(value),
            Self::Slice { .. } => None,
        }
    }
}

/// One recorded event, `beat` beats after its region's start.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComboEvent {
    pub beat: f64,
    #[serde(flatten)]
    pub kind: ComboEventKind,
}

/// What was played into `target` over `[start_beat, end_beat)`. While the
/// arrangement plays through it the region has the target: its events
/// play, and sequencer slices aimed at the target do not
/// (docs/combo-recording-spec.md §4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComboRegion {
    /// Drawn from `ProjectArrangement::next_clip_id`.
    pub id: ClipId,
    pub target: ComboLaneTarget,
    pub start_beat: f64,
    /// Exclusive; must be `> start_beat`.
    pub end_beat: f64,
    /// Sorted by `beat`, offsets from `start_beat`.
    pub events: Vec<ComboEvent>,
}

impl ComboRegion {
    pub fn contains(&self, beat: f64) -> bool {
        beat >= self.start_beat && beat < self.end_beat
    }

    /// The part of the region before arrangement beat `beat` (`None` when
    /// nothing is left).
    fn head_to(&self, beat: f64) -> Option<Self> {
        if beat <= self.start_beat {
            return None;
        }
        let mut head = self.clone();
        if beat < self.end_beat {
            head.end_beat = beat;
            let length = beat - self.start_beat;
            head.events.retain(|event| event.beat < length);
        }
        Some(head)
    }

    /// The part of the region from arrangement beat `beat` on, its events
    /// rebased to the new start (`None` when nothing is left).
    fn tail_from(&self, beat: f64) -> Option<Self> {
        if beat >= self.end_beat {
            return None;
        }
        let mut tail = self.clone();
        if beat > self.start_beat {
            let cut = beat - self.start_beat;
            tail.start_beat = beat;
            tail.events.retain(|event| event.beat >= cut);
            for event in &mut tail.events {
                event.beat -= cut;
            }
        }
        Some(tail)
    }
}

impl ProjectArrangement {
    /// The combo region that has `target` at `beat`.
    pub fn combo_region_at(&self, target: ComboLaneTarget, beat: f64) -> Option<&ComboRegion> {
        self.combo_lane.iter().find(|region| region.target == target && region.contains(beat))
    }

    /// Clear `[start, end)` of `target`'s regions: a region across the span
    /// is cut in two, its later part under a fresh id.
    pub fn occlude_combo_span(&mut self, target: ComboLaneTarget, start: f64, end: f64) -> Result<(), String> {
        if !(end > start) {
            return Ok(());
        }
        let mut kept = Vec::with_capacity(self.combo_lane.len());
        for region in std::mem::take(&mut self.combo_lane) {
            if region.target != target || region.end_beat <= start || region.start_beat >= end {
                kept.push(region);
                continue;
            }
            let head = region.head_to(start);
            let tail = region.tail_from(end);
            let split = head.is_some() && tail.is_some();
            kept.extend(head);
            if let Some(mut tail) = tail {
                if split {
                    tail.id = self.allocate_clip_id()?;
                }
                kept.push(tail);
            }
        }
        self.combo_lane = kept;
        self.sort_combo_lane();
        Ok(())
    }

    /// Add `region` under a fresh id, replacing what its target had over
    /// its span. Returns the id.
    pub fn insert_combo_region(&mut self, mut region: ComboRegion) -> Result<ClipId, String> {
        self.occlude_combo_span(region.target, region.start_beat, region.end_beat)?;
        region.id = self.allocate_clip_id()?;
        region.events.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        let id = region.id;
        self.end_beat = self.end_beat.max(region.end_beat);
        self.combo_lane.push(region);
        self.sort_combo_lane();
        Ok(id)
    }

    fn sort_combo_lane(&mut self) {
        self.combo_lane
            .sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat).then(a.target.cmp(&b.target)).then(a.id.cmp(&b.id)));
    }

    /// The hashes of the saved combo values and chop values the lane names.
    pub fn combo_lane_references(&self) -> (std::collections::BTreeSet<String>, std::collections::BTreeSet<String>) {
        let mut combos = std::collections::BTreeSet::new();
        let mut chops = std::collections::BTreeSet::new();
        for event in self.combo_lane.iter().flat_map(|region| &region.events) {
            match &event.kind {
                ComboEventKind::Recall { value } | ComboEventKind::Launch { value, .. } => {
                    combos.insert(value.clone());
                }
                ComboEventKind::Slice { chop, .. } => {
                    chops.insert(chop.clone());
                }
            }
        }
        (combos, chops)
    }

    pub(super) fn validate_combo_lane(&self, seen_ids: &mut HashSet<ClipId>) -> Result<(), String> {
        let mut last_end: HashMap<ComboLaneTarget, f64> = HashMap::new();
        let mut last_start = 0.0_f64;
        for (idx, region) in self.combo_lane.iter().enumerate() {
            let at = || format!("Combo region {}", idx + 1);
            let (start, end) = (region.start_beat, region.end_beat);
            if !start.is_finite() || start < 0.0 {
                return Err(format!("{} start beat {start} must be finite and non-negative", at()));
            }
            if !end.is_finite() || end <= start {
                return Err(format!("{} ends at beat {end} which is not after its start beat {start}", at()));
            }
            if end > self.end_beat {
                return Err(format!(
                    "{} ends at beat {end} which is past the arrangement end beat {}",
                    at(),
                    self.end_beat
                ));
            }
            if !seen_ids.insert(region.id) {
                return Err(format!("{} reuses clip id {}; clip ids must be unique", at(), region.id.0));
            }
            if region.id.0 >= self.next_clip_id {
                return Err(format!(
                    "{} has id {} but next_clip_id is {}; ids must be less than the allocator",
                    at(),
                    region.id.0,
                    self.next_clip_id
                ));
            }
            if start < last_start {
                return Err(format!("{} starts before the region ahead of it; the lane is sorted by start", at()));
            }
            last_start = start;
            if last_end.insert(region.target, end).is_some_and(|previous| start < previous) {
                return Err(format!("{} overlaps the region before it for the same combo or track", at()));
            }
            let length = end - start;
            let mut previous = 0.0_f64;
            for (event_idx, event) in region.events.iter().enumerate() {
                if !event.beat.is_finite() || event.beat < 0.0 || event.beat >= length {
                    return Err(format!(
                        "{} event {} at beat {} is outside the region (length {length})",
                        at(),
                        event_idx + 1,
                        event.beat
                    ));
                }
                if event.beat < previous {
                    return Err(format!("{} events are not sorted by beat", at()));
                }
                previous = event.beat;
                let fits = match (&region.target, &event.kind) {
                    (ComboLaneTarget::Track(_), ComboEventKind::Slice { voice: None, .. }) => true,
                    (ComboLaneTarget::Track(_), _) => false,
                    (ComboLaneTarget::Combo(_), ComboEventKind::Slice { voice, .. }) => voice.is_some(),
                    (ComboLaneTarget::Combo(_), _) => true,
                };
                if !fits {
                    return Err(format!("{} event {} does not belong to what the region plays into", at(), event_idx + 1));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slice(beat: f64, chop: &str) -> ComboEvent {
        ComboEvent {
            beat,
            kind: ComboEventKind::Slice {
                voice: Some("drums".into()),
                chop: chop.into(),
                dur: Some(0.25),
                fade_in: default_fade(),
                fade_out: default_fade(),
            },
        }
    }

    fn region(target: ComboLaneTarget, start: f64, end: f64, events: Vec<ComboEvent>) -> ComboRegion {
        ComboRegion { id: ClipId(0), target, start_beat: start, end_beat: end, events }
    }

    /// A new region replaces what its target had over its span: the region
    /// under it is cut in two with its events kept on their beats, and
    /// another target's region is left alone.
    #[test]
    fn a_region_replaces_its_targets_span_and_keeps_the_rest_on_its_beats() {
        let a = ComboLaneTarget::Combo(1);
        let b = ComboLaneTarget::Combo(2);
        let mut arrangement = ProjectArrangement::empty(0);
        let old = arrangement
            .insert_combo_region(region(a, 0.0, 16.0, vec![slice(1.0, "aa"), slice(6.0, "bb"), slice(13.0, "cc")]))
            .unwrap();
        arrangement.insert_combo_region(region(b, 2.0, 10.0, vec![slice(0.0, "dd")])).unwrap();
        let new = arrangement.insert_combo_region(region(a, 4.0, 12.0, vec![slice(2.0, "ee")])).unwrap();

        let spans: Vec<_> = arrangement
            .combo_lane
            .iter()
            .map(|r| (r.target, r.start_beat, r.end_beat, r.events.iter().map(|e| r.start_beat + e.beat).collect::<Vec<_>>()))
            .collect();
        assert_eq!(
            spans,
            vec![
                (a, 0.0, 4.0, vec![1.0]),
                (b, 2.0, 10.0, vec![2.0]),
                (a, 4.0, 12.0, vec![6.0]),
                (a, 12.0, 16.0, vec![13.0]),
            ]
        );
        assert_eq!(arrangement.combo_lane[0].id, old);
        assert_eq!(arrangement.combo_lane[2].id, new);
        let ids: HashSet<_> = arrangement.combo_lane.iter().map(|r| r.id).collect();
        assert_eq!(ids.len(), 4, "the cut-off tail has an id of its own");
        arrangement.validate_combo_lane(&mut HashSet::new()).unwrap();
        assert_eq!(arrangement.combo_region_at(a, 5.0).map(|r| r.id), Some(new));
        assert!(arrangement.combo_region_at(b, 10.0).is_none(), "a region's end is exclusive");

        let (combos, chops) = arrangement.combo_lane_references();
        assert!(combos.is_empty());
        assert_eq!(chops.into_iter().collect::<Vec<_>>(), vec!["aa", "cc", "dd", "ee"]);
    }

    #[test]
    fn the_lane_round_trips_and_an_arrangement_saved_before_it_loads_empty() {
        let mut arrangement = ProjectArrangement::empty(1);
        arrangement
            .insert_combo_region(region(
                ComboLaneTarget::Combo(3),
                0.0,
                8.0,
                vec![
                    ComboEvent { beat: 0.0, kind: ComboEventKind::Recall { value: "00ff".into() } },
                    ComboEvent {
                        beat: 4.0,
                        kind: ComboEventKind::Launch { value: "00ff".into(), dur: Some(2.0), fade_in: 0.0, fade_out: default_fade() },
                    },
                    slice(5.0, "abcd"),
                ],
            ))
            .unwrap();
        let json = serde_json::to_value(&arrangement).unwrap();
        assert_eq!(json["combo_lane"][0]["target"]["combo"], 3);
        assert_eq!(json["combo_lane"][0]["events"][1]["kind"], "launch");
        assert!(json["combo_lane"][0]["events"][2].get("fade_in").is_none(), "a default fade is not written");
        let back: ProjectArrangement = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(back, arrangement);

        let mut old = json;
        old.as_object_mut().unwrap().remove("combo_lane");
        let loaded: ProjectArrangement = serde_json::from_value(old).unwrap();
        assert!(loaded.combo_lane.is_empty());
        assert!(serde_json::to_value(&loaded).unwrap().get("combo_lane").is_none());
    }

    #[test]
    fn a_lane_with_overlapping_regions_of_one_target_or_stray_events_is_invalid() {
        let a = ComboLaneTarget::Combo(1);
        let mut arrangement = ProjectArrangement::empty(0);
        arrangement.insert_combo_region(region(a, 0.0, 8.0, vec![slice(1.0, "aa")])).unwrap();
        let valid = arrangement.clone();

        arrangement.combo_lane.push(ComboRegion { id: ClipId(7), ..region(a, 4.0, 9.0, Vec::new()) });
        arrangement.next_clip_id = 8;
        assert!(arrangement.validate_combo_lane(&mut HashSet::new()).unwrap_err().contains("overlaps"));

        let mut stray = valid.clone();
        stray.combo_lane[0].events[0].beat = 8.0;
        assert!(stray.validate_combo_lane(&mut HashSet::new()).unwrap_err().contains("outside the region"));

        let mut wrong = valid;
        wrong.combo_lane[0].target = ComboLaneTarget::Track(1);
        assert!(wrong.validate_combo_lane(&mut HashSet::new()).unwrap_err().contains("does not belong"));
    }
}
