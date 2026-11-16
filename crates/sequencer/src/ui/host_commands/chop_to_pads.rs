//! The "Chop to pads" modal (`content/ui/chop-to-pads.lisp`,
//! docs/rack-pad-variants-spec.md §11.4): right-click a rack-member
//! sampler's waveform, Chop to pads….
//!
//! `chop-to-pads-open` remembers the member; every control change sends
//! `chop-to-pads-preview`, which cuts the sample (`chops_from_slices`), plans
//! the layout (`plan_chop_layout`, the same function the edit applies) and
//! hands the modal what it would do; `chop-to-pads-audition` plays one
//! previewed chop dry through the preview player, so nothing is created
//! before `chop-to-pads-commit` lays the previewed chops as one recorded
//! edit (`rack_kinds::chop_to_pads`).

use crate::*;
use sequencer::app::rack_chop::{chops_from_slices, plan_chop_layout, Chop, ChopSource};
use std::path::PathBuf;
use std::sync::Arc;

pub(super) const COMMANDS: &[&str] = &[
    "chop-to-pads-open",
    "chop-to-pads-close",
    "chop-to-pads-preview",
    "chop-to-pads-audition",
    "chop-to-pads-commit",
];

/// The member the modal is open on, and the chops it last previewed.
struct Draft {
    group: u64,
    track: usize,
    /// The slice picked in the sampler panel when the modal opened.
    selected_frame: Option<u32>,
    chops: Vec<Chop>,
    note: i32,
    /// The sample, decoded on the first audition: (interleaved stereo, rate).
    audio: Option<(Arc<Vec<f32>>, u32)>,
}

thread_local! {
    static DRAFT: std::cell::RefCell<Option<Draft>> = const { std::cell::RefCell::new(None) };
}

/// The rack `track` is a member of, and its member index there.
fn member_of_rack(app: &app::App, track: usize) -> Option<(u64, usize)> {
    app.groups.iter().find_map(|group| {
        group.rack.as_ref()?;
        let member = group.members.iter().position(|member| *member == track)?;
        Some((group.id, member))
    })
}

/// Member `track`'s index in rack `group`, and that rack.
fn rack_member(
    app: &app::App,
    group: u64,
    track: usize,
) -> Result<(usize, &sequencer::project::ProjectRackConfig), String> {
    (app.groups.iter().find(|candidate| candidate.id == group))
        .and_then(|group| {
            Some((group.members.iter().position(|member| *member == track)?, group.rack.as_ref()?))
        })
        .ok_or_else(|| "the rack is gone".to_string())
}

/// The member's slice table with its manual marker edits, and the patch's
/// slice sensitivity. `None` until the sample is analysed.
fn slice_table(
    app: &app::App,
    track: usize,
) -> (Option<sequencer::analysis::SliceTableShared>, f32) {
    let Some(slot) = app.state.pattern.instrument_slots.get(track) else {
        return (None, 0.5);
    };
    let builtin;
    let desc = match app.graph.instrument_descriptors.get(track) {
        Some(desc) => desc,
        None => {
            builtin = sequencer::effects::EffectDescriptor::builtin_sampler();
            &builtin
        }
    };
    let sensitivity =
        state_values::sampler_slice_sensitivity(slot, desc, None).unwrap_or(0.5);
    let buffer = app.graph.track_buffer_ids.get(track).copied().unwrap_or(-1);
    let edits = slot.sampler_slice_edits.read().unwrap();
    let path = app.sampler_path_ref_for_track(track).map(PathBuf::as_path);
    let edits = sequencer::analysis::edits_for_sample_path(edits.as_ref(), path);
    let table = (app.sample_analysis.cache().table(buffer)).map(|table| table.with_edits(edits));
    (table, sensitivity)
}

/// The first note of the pad page `note` is on (pages start at a C).
fn page_start(note: i32) -> i32 {
    note.div_euclid(12).clamp(-3, 3) * 12
}

fn open(app: &app::App, editor: &mut Editor, payload: &Value) -> Result<(), String> {
    let Value::Map(map) = payload else { return Err("Missing sampler".into()) };
    let track = map_usize(map, "track").ok_or("Missing track")?;
    if map_number(map, "rack-slot").is_some_and(|slot| slot >= 0.0) {
        return Err("Chop to pads works on a drum rack member".into());
    }
    let (group, member) =
        member_of_rack(app, track).ok_or("Chop to pads works on a drum rack member")?;
    if app.sampler_path_ref_for_track(track).is_none() {
        return Err("This sampler has no sample".into());
    }
    let (table, sensitivity) = slice_table(app, track);
    // The picked marker indexes every candidate, whatever the sensitivity.
    let selected_frame = map_number(map, "selected")
        .filter(|index| *index >= 0.0)
        .zip(table.as_ref())
        .and_then(|(index, table)| table.slice_markers(sensitivity).0.get(index as usize).copied());
    let (_, rack) = rack_member(app, group, track)?;
    let existing = rack.chop_pads_of(member);
    let plain = rack.pad_index_for_member(member).map_or(0, |index| rack.pads[index].pad_note);
    // A re-chop's extra chops continue after the pads it already has.
    let note = existing.first().map_or(page_start(plain), |pad| page_start(pad.pad_note));
    let rechop = existing.len();
    DRAFT.with(|draft| {
        *draft.borrow_mut() = Some(Draft {
            group,
            track,
            selected_frame,
            chops: Vec::new(),
            note,
            audio: None,
        })
    });
    super::sample_region::activate_modal_tile(editor);
    let rt = editor.runtime_mut();
    let open = rt.global_value("eseq.chop-to-pads/open").ok_or("Chop to pads UI is unavailable")?;
    rt.invoke(open, vec![map_value([
        ("sens", Value::Number(f64::from(sensitivity))),
        ("note", Value::Number(f64::from(note))),
        ("rechop", Value::Number(rechop as f64)),
        ("selected", Value::Bool(selected_frame.is_some())),
    ])])
    .map_err(|error| format!("{error:?}"))?;
    Ok(())
}

fn close(editor: &mut Editor) -> Result<(), String> {
    DRAFT.with(|draft| *draft.borrow_mut() = None);
    sequencer::audio::preview::stop();
    editor.runtime_mut().eval_str("(eseq.chop-to-pads/close)").map_err(|error| format!("{error:?}"))?;
    Ok(())
}

/// What the modal's controls ask for, cut and planned. The preview the modal
/// shows; the draft keeps the chops for audition and commit.
fn preview(app: &app::App, editor: &mut Editor, payload: &Value) -> Result<(), String> {
    let Value::Map(map) = payload else { return Err("Missing settings".into()) };
    let (group, track, selected_frame) = DRAFT.with(|draft| {
        let draft = draft.borrow();
        let draft = draft.as_ref().ok_or("Open Chop to pads first")?;
        Ok::<_, String>((draft.group, draft.track, draft.selected_frame))
    })?;
    let count = map_usize(map, "count").unwrap_or(16).clamp(1, 32);
    let note = map_number(map, "note").map_or(0, |note| note as i32);
    let source = extract_string_from_payload(payload, "source").unwrap_or_default();
    let which = extract_string_from_payload(payload, "which").unwrap_or_default();
    let (table, patch_sensitivity) = slice_table(app, track);
    let sensitivity = map_number(map, "sens").map_or(patch_sensitivity, |sens| sens as f32);
    let source = match (source.as_str(), which.as_str()) {
        ("equal", _) => ChopSource::Equal,
        (_, "best") => ChopSource::Best,
        (_, which) => ChopSource::Transients {
            sensitivity,
            from_frame: selected_frame.filter(|_| which == "selected"),
        },
    };
    let (member, rack) = rack_member(app, group, track)?;

    let cut = match (&table, source) {
        (_, ChopSource::Equal) => Ok((sequencer::app::rack_chop::equal_chops(count), count)),
        (Some(table), _) => Ok(chops_from_slices(table, source, count)),
        (None, _) => Err("The sample is still being analysed".to_string()),
    };
    let planned = cut.and_then(|(chops, found)| {
        let (_, summary) = plan_chop_layout(rack, member, &chops, note)?;
        Ok((chops, found, summary))
    });
    let (error, (chops, found, summary)) = match planned {
        Ok(planned) => (String::new(), planned),
        Err(error) => (error, Default::default()),
    };
    let numbers = |values: &mut dyn Iterator<Item = f64>| list_value(values.map(Value::Number));
    let result = map_value([
        ("error", Value::String(error)),
        ("found", Value::Number(found as f64)),
        ("starts", numbers(&mut chops.iter().map(|chop| f64::from(chop.0)))),
        ("ends", numbers(&mut chops.iter().map(|chop| f64::from(chop.1)))),
        ("notes", numbers(&mut summary.notes.iter().map(|note| f64::from(*note)))),
        ("created", Value::Number(summary.created as f64)),
        ("removed", numbers(&mut summary.removed.iter().map(|note| f64::from(*note)))),
    ]);
    DRAFT.with(|draft| {
        if let Some(draft) = draft.borrow_mut().as_mut() {
            draft.chops = chops;
            draft.note = note;
        }
    });
    let rt = editor.runtime_mut();
    let show = rt
        .global_value("eseq.chop-to-pads/show-preview")
        .ok_or("Chop to pads UI is unavailable")?;
    rt.invoke(show, vec![result]).map_err(|error| format!("{error:?}"))?;
    Ok(())
}

/// Play previewed chop `:index` dry. The sample is decoded once per open.
fn audition(app: &app::App, payload: &Value) -> Result<(), String> {
    let Value::Map(map) = payload else { return Err("Missing chop".into()) };
    let index = map_usize(map, "index").ok_or("Missing chop")?;
    DRAFT.with(|draft| {
        let mut draft = draft.borrow_mut();
        let draft = draft.as_mut().ok_or("Open Chop to pads first")?;
        let (start, end) = *draft.chops.get(index).ok_or("No such chop")?;
        if draft.audio.is_none() {
            let path = app.sampler_path_for_track(draft.track).ok_or("This sampler has no sample")?;
            let path = sequencer::app_paths::resolve_sample_ref(&path);
            let decoded = sequencer::instruments::sample_core::decode_stereo(&path)?;
            draft.audio = Some((Arc::new(decoded.samples), decoded.sample_rate));
        }
        let (samples, rate) = draft.audio.clone().ok_or("This sampler has no sample")?;
        let frames = (samples.len() / 2) as f64;
        let frame = |percent: f32| (f64::from(percent) / 100.0 * frames).round() as usize;
        sequencer::audio::preview::play_region(samples, rate, frame(start), frame(end), false);
        Ok(())
    })
}

fn commit(
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
    payload: &Value,
) -> Result<(), String> {
    let (group, track, chops, note) = DRAFT.with(|draft| {
        let draft = draft.borrow();
        let draft = draft.as_ref().ok_or("Open Chop to pads first")?;
        Ok::<_, String>((draft.group, draft.track, draft.chops.clone(), draft.note))
    })?;
    if chops.is_empty() {
        return Err("There is nothing to chop".into());
    }
    let mono = extract_bool_from_payload(payload, "mono");
    let count = chops.len();
    super::rack_kinds::chop_to_pads(app, editor, ctx, group, track, chops, note, mono)?;
    // The first chop's pad, to focus now that the pads exist.
    let first = rack_member(app, group, track)
        .ok()
        .and_then(|(member, rack)| rack.chop_pads_of(member).first().map(|pad| pad.pad_note));
    close(editor)?;
    if let Some(first) = first {
        let source = format!("(eseq.chop-to-pads/committed {first})");
        editor.runtime_mut().eval_str(&source).map_err(|error| format!("{error:?}"))?;
    }
    editor.show_transient_message(&format!(
        "Laid {count} chop{} on the pads",
        if count == 1 { "" } else { "s" }
    ));
    Ok(())
}

pub(super) fn handle(
    name: &str,
    payload: Value,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let result = match name {
        "chop-to-pads-commit" => commit(app, editor, ctx, &payload),
        _ => run(name, &payload, app, editor),
    };
    report(name, result, editor);
}

/// Every command but the commit, which needs the event loop to land its edit.
#[cfg(test)]
pub(crate) fn handle_for_test(name: &str, payload: Value, app: &mut app::App, editor: &mut Editor) {
    let result = run(name, &payload, app, editor);
    report(name, result, editor);
}

fn run(name: &str, payload: &Value, app: &app::App, editor: &mut Editor) -> Result<(), String> {
    match name {
        "chop-to-pads-open" => open(app, editor, payload),
        "chop-to-pads-close" => close(editor),
        "chop-to-pads-preview" => preview(app, editor, payload),
        "chop-to-pads-audition" => audition(app, payload),
        _ => Ok(()),
    }
}

fn report(name: &str, result: Result<(), String>, editor: &mut Editor) {
    if let Err(message) = result {
        editor.handle_host_event(HostEvent::Error(format!("{name}: {message}")));
    }
}
