//! "Chop to pads" (docs/rack-pad-variants-spec.md §11): lay a rack-member
//! sampler's chops out as variant pads, each with its own frozen
//! `start`/`end`, and re-chop a member that already has chop pads.
//!
//! [`plan_chop_layout`] is the whole decision (which pads are rewritten,
//! created and removed) as a pure function of the rack's pad map, so the
//! modal's preview and the recorded edit cannot disagree.

use super::edit::{EditError, EditOutcome};
use super::history::{MergeKey, RackPadsState};
use super::{App, AppCommand};
use crate::project::{ProjectRackConfig, ProjectRackPad};
use crate::sequencer::{DRUM_RACK_FIRST_PAD_NOTE, DRUM_RACK_LAST_PAD_NOTE, MAX_PAD_VARIANT};

/// One chop: where it starts and ends, in percent of the sample (the units a
/// variant's `start`/`end` values are held in, spec §4.5).
pub type Chop = (f32, f32);

/// What a lay or re-chop did (or, from [`plan_chop_layout`], would do).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChopLayoutSummary {
    /// Pad notes of the chops, in chop order.
    pub notes: Vec<i32>,
    /// How many of `notes` are new pads (the rest were rewritten in place).
    pub created: usize,
    /// Notes of the chop pads a re-chop with fewer chops deletes.
    pub removed: Vec<i32>,
}

/// The pad map after laying `chops` out for `member`.
///
/// The member's existing chop pads are reused in chop order: each keeps its
/// note, variant id, name and other values and only has `start`/`end`
/// rewritten. Chops beyond them become new variants on the empty notes from
/// `start_note` upwards, skipping occupied ones; existing chop pads beyond
/// `chops` are deleted. Hand-made variants and other members' pads are never
/// touched. Nothing is laid unless every chop fits.
pub fn plan_chop_layout(
    rack: &ProjectRackConfig,
    member: usize,
    chops: &[Chop],
    start_note: i32,
) -> Result<(RackPadsState, ChopLayoutSummary), String> {
    if chops.is_empty() {
        return Err("There is nothing to chop".to_string());
    }
    if chops.len() > MAX_PAD_VARIANT as usize {
        return Err(format!("A member takes at most {MAX_PAD_VARIANT} chops"));
    }
    for (start, end) in chops {
        let valid = start.is_finite() && end.is_finite() && *start >= 0.0 && *end <= 100.0;
        if !valid || start >= end {
            return Err(format!("A chop from {start}% to {end}% is not a range"));
        }
    }
    if !(DRUM_RACK_FIRST_PAD_NOTE..=DRUM_RACK_LAST_PAD_NOTE).contains(&start_note) {
        return Err(format!("Unsupported drum rack pad note {start_note}"));
    }

    let mut pads = rack.pads.clone();
    let mut choke_groups = rack.choke_groups.clone();
    choke_groups.resize(pads.len(), None);
    let mut summary = ChopLayoutSummary::default();

    // Existing chop pads, in chop order, as indices into `pads`.
    let mut existing: Vec<usize> = (0..pads.len())
        .filter(|index| pads[*index].member == member && pads[*index].chop.is_some())
        .collect();
    existing.sort_by_key(|index| pads[*index].chop);

    let mut surplus: Vec<usize> = existing.iter().skip(chops.len()).copied().collect();
    surplus.sort_unstable_by(|left, right| right.cmp(left));
    for (ordinal, (index, (start, end))) in existing.iter().zip(chops).enumerate() {
        let pad = &mut pads[*index];
        pad.values.insert("start".to_string(), *start);
        pad.values.insert("end".to_string(), *end);
        pad.chop = Some(ordinal as u16 + 1);
        summary.notes.push(pad.pad_note);
    }
    let mut next_variant = rack.next_variant_id(member);
    for index in surplus {
        summary.removed.insert(0, pads.remove(index).pad_note);
        choke_groups.remove(index);
    }

    let mut note = start_note;
    for (ordinal, (start, end)) in chops.iter().enumerate().skip(existing.len()) {
        while pads.iter().any(|pad| pad.pad_note == note) {
            note += 1;
        }
        if note > DRUM_RACK_LAST_PAD_NOTE {
            return Err(format!(
                "Only {} of {} chops fit on the free pads",
                summary.notes.len(),
                chops.len()
            ));
        }
        if next_variant > MAX_PAD_VARIANT {
            return Err("This member has no variant ids left".to_string());
        }
        let mut pad = ProjectRackPad::new_variant(note, member, next_variant);
        pad.name = Some((ordinal + 1).to_string());
        pad.chop = Some(ordinal as u16 + 1);
        pad.values.insert("start".to_string(), *start);
        pad.values.insert("end".to_string(), *end);
        pads.push(pad);
        choke_groups.push(None);
        summary.notes.push(note);
        summary.created += 1;
        next_variant += 1;
    }
    Ok((RackPadsState { pads, choke_groups }, summary))
}

/// Where a lay's chops come from (spec §11.4, "Source" and "Which").
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChopSource {
    /// The sampler's slices at `sensitivity`, in time order from
    /// `from_frame` (the selected slice; `None`: the start of the sample).
    Transients {
        sensitivity: f32,
        from_frame: Option<u32>,
    },
    /// The whole sample cut at its best transients: the sensitivity ranking
    /// taken as far as the count allows, whatever `sens` says.
    Best,
    /// Equal pieces of the whole sample.
    Equal,
}

/// `count` equal pieces of a whole sample. Needs no analysis.
pub fn equal_chops(count: usize) -> Vec<Chop> {
    let at = |index: usize| (index as f64 / count as f64 * 100.0) as f32;
    (0..count).map(|index| (at(index), at(index + 1))).collect()
}

/// At most `count` chops of the sample `table` describes, in time order, and
/// how many slices the source found before the count capped them.
///
/// A chop ends where the next slice starts, mapped or not, so the last mapped
/// chop does not run to the end of the file.
pub fn chops_from_slices(
    table: &crate::analysis::SliceTableShared,
    source: ChopSource,
    count: usize,
) -> (Vec<Chop>, usize) {
    if matches!(source, ChopSource::Equal) {
        return (equal_chops(count), count);
    }
    let len = table.sample_len_frames;
    if len == 0 || count == 0 {
        return (Vec::new(), 0);
    }
    let percent = |frame: u32| (f64::from(frame) / f64::from(len) * 100.0) as f32;
    let pairs = |starts: &[u32], skip: usize| -> Vec<Chop> {
        (skip..starts.len().min(skip + count))
            .map(|index| {
                let end = starts.get(index + 1).copied().unwrap_or(len);
                (percent(starts[index]), percent(end))
            })
            .filter(|(start, end)| start < end)
            .collect()
    };
    match source {
        ChopSource::Equal => (equal_chops(count), count),
        ChopSource::Transients {
            sensitivity,
            from_frame,
        } => {
            let starts: Vec<u32> = table.slice_starts(sensitivity).collect();
            let skip = from_frame.map_or(0, |from| {
                // The slice holding `from`: an inactive marker picked in the
                // panel still names the slice it sits in.
                starts.iter().rposition(|start| *start <= from).unwrap_or(0)
            });
            (pairs(&starts, skip), starts.len())
        }
        ChopSource::Best => {
            let slices = |sensitivity: f32| table.slice_starts(sensitivity).count();
            let found = slices(1.0);
            // The slice count grows with sensitivity: bisect for the most
            // slices that still fit the count.
            let (mut low, mut high) = (0.0_f32, 1.0_f32);
            if found > count {
                for _ in 0..24 {
                    let middle = (low + high) / 2.0;
                    if slices(middle) <= count {
                        low = middle;
                    } else {
                        high = middle;
                    }
                }
            } else {
                low = 1.0;
            }
            let starts: Vec<u32> = table.slice_starts(low).collect();
            (pairs(&starts, 0), found)
        }
    }
}

impl App {
    /// Lay `chops` out as variant pads of member track `track`, or re-chop
    /// it when it already has chop pads ([`plan_chop_layout`]). `mono` also
    /// makes the member monophonic so chops cut each other. One undo entry.
    pub fn chop_rack_member_to_pads(
        &mut self,
        group_id: u64,
        track: usize,
        chops: &[Chop],
        start_note: i32,
        mono: bool,
    ) -> Result<ChopLayoutSummary, EditError> {
        let fail = EditError::ReplayFailed;
        let group = (self.groups.iter().find(|group| group.id == group_id))
            .ok_or_else(|| fail(format!("Track group {group_id} does not exist")))?;
        let member = (group.members.iter().position(|member| *member == track))
            .ok_or_else(|| fail(format!("Track {track} is not in this drum rack")))?;
        let rack = (group.rack.as_ref())
            .ok_or_else(|| fail(format!("Track group {group_id} is not a drum rack")))?;
        let (after, summary) = plan_chop_layout(rack, member, chops, start_note).map_err(fail)?;

        super::edit::finish_active_gesture(self);
        let checkpoint = self.history.undo_len();
        // Mono first: it is the step that can fail (the plan above already
        // vetted the pads), and a failure here has changed nothing yet.
        if mono && self.state.pattern.track_params[track].is_polyphonic() {
            super::edit::try_apply_command(self, AppCommand::ToggleTrackPolyphonic { track })?;
        }
        let key = MergeKey::new(format!("rack-chop:{group_id}:{track}"));
        self.apply_rack_pads_edit(group_id, "Chop to pads", key, after)?;
        super::edit::squash_history_since(self, checkpoint, "Chop to pads");
        Ok(summary)
    }

    /// Turn a chop pad into a hand-made variant a re-chop skips (§11.5).
    pub fn unlink_rack_pad_chop(
        &mut self,
        group_id: u64,
        pad_note: i32,
    ) -> Result<EditOutcome, EditError> {
        let fail = EditError::ReplayFailed;
        let mut after = self.rack_pads_state(group_id).map_err(fail)?;
        let pad = (after.pads.iter_mut().find(|pad| pad.pad_note == pad_note))
            .ok_or_else(|| fail(format!("Drum rack has no pad {pad_note}")))?;
        if pad.chop.take().is_none() {
            return Ok(EditOutcome::NoOp);
        }
        let key = MergeKey::new(format!("rack-chop-unlink:{group_id}:{pad_note}"));
        let outcome = self.apply_rack_pads_edit(group_id, "Unlink chop pad", key, after)?;
        super::edit::finish_active_gesture(self);
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: i32 = DRUM_RACK_FIRST_PAD_NOTE;

    fn rack_with(pads: Vec<ProjectRackPad>) -> ProjectRackConfig {
        let mut rack = ProjectRackConfig::default();
        for pad in pads {
            rack.push_pad(pad);
        }
        rack
    }

    fn range(pad: &ProjectRackPad) -> (f32, f32) {
        (pad.values["start"], pad.values["end"])
    }

    #[test]
    fn a_first_lay_fills_empty_notes_in_order_and_skips_occupied_ones() {
        let rack = rack_with(vec![
            ProjectRackPad::new(C, 0),
            ProjectRackPad::new(C + 2, 1),
        ]);
        let chops = [(0.0, 25.0), (25.0, 50.0), (50.0, 100.0)];
        let (after, summary) = plan_chop_layout(&rack, 0, &chops, C).expect("lay");
        assert_eq!(summary.notes, vec![C + 1, C + 3, C + 4]);
        assert_eq!((summary.created, summary.removed.len()), (3, 0));
        assert_eq!(&after.pads[..2], &rack.pads[..], "existing pads are untouched");
        let laid = &after.pads[2..];
        assert_eq!(laid.iter().map(|pad| pad.variant).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(laid.iter().map(|pad| pad.chop).collect::<Vec<_>>(), vec![Some(1), Some(2), Some(3)]);
        assert_eq!(laid.iter().map(range).collect::<Vec<_>>(), chops.to_vec());
        assert_eq!(laid[1].name.as_deref(), Some("2"));
        assert_eq!(after.choke_groups.len(), after.pads.len());
    }

    #[test]
    fn a_rechop_rewrites_only_the_range_and_keeps_ids_notes_names_and_values() {
        let rack = rack_with(vec![ProjectRackPad::new(C, 0)]);
        let (first, _) = plan_chop_layout(&rack, 0, &[(0.0, 50.0), (50.0, 100.0)], C).unwrap();
        let mut rack = ProjectRackConfig { pads: first.pads, choke_groups: first.choke_groups, ..rack };
        // The user renames chop 2, reverses it and adds a hand-made variant.
        rack.pads[2].name = Some("snare".to_string());
        rack.pads[2].values.insert("reverse".to_string(), 1.0);
        let mut hand = ProjectRackPad::new_variant(C + 3, 0, 3);
        hand.values.insert("start".to_string(), 10.0);
        rack.push_pad(hand.clone());

        let chops = [(0.0, 30.0), (30.0, 60.0), (60.0, 100.0)];
        let (after, summary) = plan_chop_layout(&rack, 0, &chops, C).expect("re-chop");
        assert_eq!(summary.notes, vec![C + 1, C + 2, C + 4]);
        assert_eq!((summary.created, summary.removed.len()), (1, 0));
        let snare = &after.pads[2];
        assert_eq!((snare.variant, snare.pad_note), (2, C + 2));
        assert_eq!(snare.name.as_deref(), Some("snare"));
        assert_eq!(snare.values["reverse"], 1.0);
        assert_eq!(range(snare), (30.0, 60.0));
        assert_eq!(after.pads[3], hand, "a hand-made variant is never touched");
        assert_eq!((after.pads[4].variant, after.pads[4].chop), (4, Some(3)));
    }

    #[test]
    fn a_rechop_with_fewer_chops_deletes_the_surplus_and_never_reuses_their_ids() {
        let rack = rack_with(vec![ProjectRackPad::new(C, 0)]);
        let (first, _) =
            plan_chop_layout(&rack, 0, &[(0.0, 30.0), (30.0, 60.0), (60.0, 100.0)], C).unwrap();
        let rack = ProjectRackConfig { pads: first.pads, choke_groups: first.choke_groups, ..rack };
        let (after, summary) = plan_chop_layout(&rack, 0, &[(0.0, 100.0)], C).expect("re-chop");
        assert_eq!((summary.created, summary.removed.clone()), (0, vec![C + 2, C + 3]));
        assert_eq!(summary.notes, vec![C + 1]);
        assert_eq!(after.pads.len(), 2);
        assert_eq!(after.choke_groups.len(), 2);
        assert_eq!(range(&after.pads[1]), (0.0, 100.0));
    }

    fn table(onsets: &[u32], len: u32) -> crate::analysis::SliceTableShared {
        crate::analysis::SliceTableShared {
            onsets_frames: onsets.to_vec(),
            // Later onsets rank first, so "best" differs from "first".
            onset_rank: (0..onsets.len() as u32).rev().collect(),
            sample_len_frames: len,
            sample_rate: 44_100,
            bpm: 120.0,
            downbeat_frame: None,
            manual_edits: None,
        }
    }

    #[test]
    fn chops_follow_the_source_and_end_at_the_next_slice() {
        let table = table(&[100, 200, 300, 400], 1000);
        let every = ChopSource::Transients { sensitivity: 1.0, from_frame: None };
        let (chops, found) = chops_from_slices(&table, every, 3);
        assert_eq!(found, 5);
        assert_eq!(chops, vec![(0.0, 10.0), (10.0, 20.0), (20.0, 30.0)],
            "the last mapped chop ends at the next slice, not the end of the file");

        let from = ChopSource::Transients { sensitivity: 1.0, from_frame: Some(250) };
        let (chops, _) = chops_from_slices(&table, from, 16);
        assert_eq!(chops, vec![(20.0, 30.0), (30.0, 40.0), (40.0, 100.0)]);

        let (chops, found) = chops_from_slices(&table, ChopSource::Best, 3);
        assert_eq!(found, 5);
        assert_eq!(chops, vec![(0.0, 30.0), (30.0, 40.0), (40.0, 100.0)],
            "the best-ranked onsets, covering the whole sample");

        let (chops, found) = chops_from_slices(&table, ChopSource::Equal, 4);
        assert_eq!((chops.len(), found), (4, 4));
        assert_eq!((chops[0], chops[3]), ((0.0, 25.0), (75.0, 100.0)));
        assert!(chops_from_slices(&table, ChopSource::Equal, 0).0.is_empty());
    }

    #[test]
    fn a_lay_that_does_not_fit_or_is_not_a_range_changes_nothing() {
        let rack = rack_with(vec![ProjectRackPad::new(C, 0)]);
        let chops = [(0.0, 50.0), (50.0, 100.0)];
        assert!(plan_chop_layout(&rack, 0, &chops, DRUM_RACK_LAST_PAD_NOTE).is_err());
        assert!(plan_chop_layout(&rack, 0, &[], C).is_err());
        assert!(plan_chop_layout(&rack, 0, &[(50.0, 50.0)], C).is_err());
        assert!(plan_chop_layout(&rack, 0, &[(0.0, 120.0)], C).is_err());
        assert!(plan_chop_layout(&rack, 0, &[(f32::NAN, 10.0)], C).is_err());
    }
}
