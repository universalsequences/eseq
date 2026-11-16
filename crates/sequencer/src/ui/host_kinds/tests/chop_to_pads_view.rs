//! "Chop to pads" (docs/rack-pad-variants-spec.md §11): the Sampler panel's
//! button opens the modal on a drum-rack member, the modal previews what Lay
//! would do, and Lay creates one variant pad per chop, makes the member
//! mono and lands on the pads tab with the first chop focused. Opening it
//! again re-chops the same pads.

use super::panel_extras::wav_fixture;
use super::views::{tree_has_string_prop, distro};
use super::*;
use sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE as FIRST;

const SAMPLER: usize = 2;
/// The page the plain pad sits on starts here, so new chops do too.
const PLAIN: i32 = 0;

fn settle(h: &mut Harness) {
    for _ in 0..4 {
        h.editor.runtime_mut().run_reactive_cycle();
        h.editor.refresh_runtime_side_effects();
        for (name, payload) in h.custom_commands() {
            h.command(&name, payload);
        }
        h.share_buses_and_groups();
        h.sync();
        h.show_all();
    }
}

fn view(h: &mut Harness, field: &str) -> Value {
    h.eval(&format!("(let ((v eseq.chop-to-pads/chop-view)) v.{field})"))
}

fn numbers(value: &Value) -> Vec<f64> {
    items(value)
        .iter()
        .map(|item| match item {
            Value::Number(number) => *number,
            other => panic!("not a number: {other:?}"),
        })
        .collect()
}

/// The member's chop pads in chop order: (note, variant, start, end).
fn chops(h: &Harness, group: u64) -> Vec<(i32, u32, f32, f32)> {
    let group = h.app.groups.iter().find(|g| g.id == group).unwrap();
    let rack = group.rack.as_ref().unwrap();
    (rack.chop_pads_of(0).iter())
        .map(|pad| (pad.pad_note, pad.variant, pad.values["start"], pad.values["end"]))
        .collect()
}

#[test]
fn chop_to_pads_previews_lays_and_rechops_a_rack_members_sample() {
    assert!(FIRST <= PLAIN);
    let mut h = distro();
    h.app.graph_controller().add_blank_sampler_track().expect("sampler track");
    let path = wav_fixture("chop-to-pads", 44_100);
    let buffer = h.app.graph.track_buffer_ids[SAMPLER];
    h.app.register_loaded_sample_path("chop-to-pads", buffer, path.clone());
    let (group, _) = h.app.create_drum_rack_recorded(None).expect("rack");
    h.app.assign_rack_pad_track_recorded(group, PLAIN, SAMPLER).expect("the sampler's pad");
    if !h.app.state.pattern.track_params[SAMPLER].is_polyphonic() {
        sequencer::app::try_apply_command(
            &mut h.app,
            sequencer::app::AppCommand::ToggleTrackPolyphonic { track: SAMPLER },
        )
        .expect("start polyphonic");
    }
    h.shared.current_track.store(SAMPLER, Ordering::Relaxed);
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.share_buses_and_groups();
    h.eval("(set-layout (list :buf \"*fx*\" :hide-status true))");
    h.editor.set_layout_viewport(240, 60);
    settle(&mut h);

    // The button under the waveform opens the modal on this member.
    let mut buttons = Vec::new();
    super::views::widgets_with_prop(&h.buffer_tree("*fx*").0, "on-click", &mut buttons);
    let button = (buttons.into_iter())
        .find(|widget| widget.get("key") == Some(&Value::String("sampler-chop-to-pads".into())))
        .expect("the chop to pads button");
    h.fire_and_show(&button, "on-click", Value::Nil);
    settle(&mut h);
    assert_eq!(view(&mut h, "open"), Value::Bool(true));
    assert_eq!(view(&mut h, "rechop"), Value::Number(0.0));

    // Equal pieces need no analysis: four chops on the first free pads of
    // the plain pad's page, skipping the plain pad itself.
    h.eval("(let ((v eseq.chop-to-pads/chop-view))
              (set! v.source \"Equal\") (set! v.count 4))
            (eseq.chop-to-pads/refresh)");
    settle(&mut h);
    assert_eq!(view(&mut h, "error"), Value::String(String::new()));
    assert_eq!(numbers(&view(&mut h, "starts")), vec![0.0, 25.0, 50.0, 75.0]);
    assert_eq!(numbers(&view(&mut h, "notes")), vec![1.0, 2.0, 3.0, 4.0]);
    assert_eq!(view(&mut h, "created"), Value::Number(4.0));
    assert!(chops(&h, group).is_empty(), "a preview creates nothing");

    // The modal renders its grid, strip and buttons.
    h.eval("(set-layout (list :buf \"*sequencer*\" :hide-status true))");
    settle(&mut h);
    let tree = h.buffer_tree("*sequencer*").0;
    for key in ["chop-grid", "chop-strip", "chop-controls", "chop-commit"] {
        assert!(tree_has_string_prop(&tree, "key", key), "{key} is in the modal");
    }

    // Lay: the pads exist, the member is mono, the modal is closed and the
    // pads tab is on chop 1.
    let undo_before = h.app.history.undo_len();
    h.eval("(eseq.chop-to-pads/commit)");
    settle(&mut h);
    assert_eq!(
        chops(&h, group),
        vec![(1, 1, 0.0, 25.0), (2, 2, 25.0, 50.0), (3, 3, 50.0, 75.0), (4, 4, 75.0, 100.0)],
    );
    assert_eq!(h.app.history.undo_len(), undo_before + 1, "one undo entry");
    assert!(!h.app.state.pattern.track_params[SAMPLER].is_polyphonic());
    assert_eq!(view(&mut h, "open"), Value::Bool(false));
    let focused = h.eval(
        "(import eseq.effects.pad-variants :refer (pad-variant-view))
         (import eseq.effects.state :refer (instrument-view))
         (list pad-variant-view.note instrument-view.tab)",
    );
    assert_eq!(numbers(&focused), vec![1.0, 2.0]);

    // Double-clicking a variant pad in the rack panel opens the member's
    // pads tab on that pad (spec §6.2); a plain pad just opens the member.
    let open_pad = |h: &mut Harness, note: i32| {
        h.eval(&format!(
            "(import eseq.effects.pad-variants :refer (pad-variant-view))
             (import eseq.effects.state :refer (instrument-view))
             (set! instrument-view.tab 0)
             (let ((g (first (eseq.kinds/groups))))
               (eseq.sequencer/open-pad! (first (filter (lambda (p) (= p.note {note})) g.pads))))
             (list pad-variant-view.note instrument-view.tab)"
        ))
    };
    assert_eq!(numbers(&open_pad(&mut h, 3)), vec![3.0, 2.0]);
    assert_eq!(numbers(&open_pad(&mut h, PLAIN)), vec![3.0, 0.0]);
    h.eval("(eseq.effects.pad-variants/open-pad-in-tab 1)");
    settle(&mut h);

    // Again: a re-chop of the same pads, defaulting to their count.
    let target = h.eval(&format!("(dict :track {SAMPLER} :rack-slot -1 :selected -1)"));
    h.command("chop-to-pads-open", target);
    settle(&mut h);
    assert_eq!(view(&mut h, "rechop"), Value::Number(4.0));
    assert_eq!(view(&mut h, "count"), Value::Number(4.0));
    h.eval("(let ((v eseq.chop-to-pads/chop-view))
              (set! v.source \"Equal\") (set! v.count 2))
            (eseq.chop-to-pads/refresh)");
    settle(&mut h);
    assert_eq!(numbers(&view(&mut h, "notes")), vec![1.0, 2.0]);
    assert_eq!(numbers(&view(&mut h, "removed")), vec![3.0, 4.0]);
    h.eval("(eseq.chop-to-pads/commit)");
    settle(&mut h);
    assert_eq!(chops(&h, group), vec![(1, 1, 0.0, 50.0), (2, 2, 50.0, 100.0)]);

    // Playing a pad of this member from the keyboard focuses it in the open
    // pads tab, turning the grid to its page when it is off the one shown.
    h.app.add_rack_pad_variant(group, SAMPLER, 30).expect("a far pad");
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    settle(&mut h);
    let focus = |h: &mut Harness| {
        numbers(&h.eval(
            "(import eseq.effects.pad-variants :refer (pad-variant-view))
             (list pad-variant-view.note pad-variant-view.page)",
        ))
    };
    assert_eq!(focus(&mut h), vec![1.0, 0.0]);
    crate::event_loop::follow_played_rack_pad(&mut h.editor, 2);
    assert_eq!(focus(&mut h), vec![2.0, 0.0], "a pad on the page shown keeps the page");
    crate::event_loop::follow_played_rack_pad(&mut h.editor, 30);
    assert_eq!(focus(&mut h), vec![30.0, 2.0], "an off-page pad turns the grid to it");
    crate::event_loop::follow_played_rack_pad(&mut h.editor, 99);
    assert_eq!(focus(&mut h), vec![30.0, 2.0], "a note with no pad of this member is ignored");
    let _ = std::fs::remove_file(path);
}
