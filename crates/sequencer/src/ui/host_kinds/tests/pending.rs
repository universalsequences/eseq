//! Stage 7d-2: the provisional capture surface (`song.pending`,
//! `pending-lane`, `pending-scene`, `pending-launch`).

use super::*;
use sequencer::sequencer::PatternId;

const REFER_7D2: &str = "(import eseq.kinds :refer (track scenes song))
     (def lane-at (i) (nth song.pending-lanes i))
     (def launch-at (i) (nth song.pending-launches i))";

impl Harness {
    fn eval_7d2(&mut self, code: &str) -> Value {
        let source = format!("{REFER_7D2}\n{code}");
        self.editor
            .runtime_mut()
            .eval_str(&source)
            .unwrap_or_else(|error| panic!("{code}: {error:?}"))
            .unwrap_or(Value::Nil)
    }

    /// Start an arrangement capture (no committed song: the capture covers
    /// the whole song, so its starting state is content too) and anchor the
    /// record clock at beat 0; returns the anchor instant.
    fn start_capture(&mut self) -> Instant {
        self.app.set_arrangement_view_visible(true);
        // The Take | Pattern toggle on Take: notes record into takes.
        self.app.state.transport.record_into_takes.store(true, std::sync::atomic::Ordering::Relaxed);
        self.app.song_transport_play(true).expect("capture starts");
        assert!(self.app.pending_capture_active());
        let now = Instant::now();
        self.app.state.transport.record_clock.publish(0.0, now);
        let anchor = now + Duration::from_millis(1);
        self.app.state.transport.record_clock.publish(0.0, anchor);
        anchor
    }

    /// Record a note on `track` at `beats` past `anchor` (120 BPM).
    fn record_note(&mut self, anchor: Instant, track: usize, beats: f64, transpose: f32) {
        let press = anchor + Duration::from_secs_f64(beats * 0.5);
        assert!(self.app.take_record_note(track, press, transpose, 2.0));
    }

    fn pending_syncs(&self) -> u64 {
        self.frame.host_kinds.song.pending.syncs
    }

    fn pending_instances(&self) -> usize {
        [PENDING_LANE, PENDING_SCENE, PENDING_LAUNCH]
            .iter()
            .map(|kind| {
                (0..32)
                    .filter(|i| self.rt().keyed_instance(kind, &[*i]).is_some())
                    .count()
            })
            .sum()
    }

    /// The model's provisional content and quantized record head (the
    /// functions the host kinds push from).
    fn model_pending(&self) -> (PendingContent, f64) {
        let content = pending_capture_content(&self.app).expect("a capture take");
        (
            content,
            quantized_pending_head(&self.app).expect("a record head"),
        )
    }
}

#[test]
fn pending_fields_match_the_model() {
    let mut h = Harness::new();
    h.sync();
    assert_eq!(h.eval_7d2("song.pending"), Value::Bool(false));
    let anchor = h.start_capture();
    h.record_note(anchor, 0, 4.0, 3.0);
    h.app.observe_manual_clip_launch(1, PatternId(0));
    h.sync();
    let (content, head) = h.model_pending();
    assert_eq!(h.eval_7d2("song.pending"), Value::Bool(true));
    assert_eq!(
        h.eval_7d2("song.pending-origin"),
        Value::Number(content.origin_beat)
    );
    assert_eq!(h.eval_7d2("song.pending-head"), Value::Number(head));
    assert_eq!(content.lanes.len(), 1);
    assert_eq!(
        h.eval_7d2("(len song.pending-lanes)"),
        Value::Number(content.lanes.len() as f64)
    );
    for (i, lane) in content.lanes.iter().enumerate() {
        let field = |h: &mut Harness, name: &str| {
            h.eval_7d2(&format!("(let ((l (lane-at {i}))) l.{name})"))
        };
        assert_eq!(
            field(&mut h, "track"),
            h.eval_7d2(&format!("(track {})", lane.track))
        );
        assert_eq!(field(&mut h, "index"), Value::Number(i as f64));
        assert_eq!(field(&mut h, "start"), Value::Number(lane.punch_in_beat));
        assert_eq!(
            field(&mut h, "end"),
            Value::Number(lane.span().end_beat(head))
        );
        assert_eq!(
            field(&mut h, "num-steps"),
            Value::Number(lane.num_steps as f64)
        );
        assert_eq!(field(&mut h, "length"), Value::Number(lane.length_beats));
        assert_eq!(field(&mut h, "events"), pattern_events_value(&lane.events));
    }
    // The whole-song capture's starting scene, then every launch.
    assert!(
        !content.scene_events.is_empty(),
        "the capture's starting scene"
    );
    assert_eq!(
        h.eval_7d2("(len song.pending-scenes)"),
        Value::Number(content.scene_events.len() as f64)
    );
    for (i, (start, scene)) in content.scene_events.iter().enumerate() {
        let scene = scene.expect("a launched scene");
        let code =
            format!("(let ((s (nth song.pending-scenes {i}))) (list s.index s.start s.scene))");
        let expected = format!("(list {i} {start} (nth (scenes) {scene}))");
        assert_eq!(h.eval_7d2(&code), h.eval_7d2(&expected));
    }
    let launches = &content.track_events;
    assert!(!launches.is_empty(), "the clip launch at least");
    assert_eq!(
        h.eval_7d2("(len song.pending-launches)"),
        Value::Number(launches.len() as f64)
    );
    for (i, launch) in launches.iter().enumerate() {
        let field = |h: &mut Harness, name: &str| {
            h.eval_7d2(&format!("(let ((l (launch-at {i}))) l.{name})"))
        };
        assert_eq!(
            field(&mut h, "track"),
            h.eval_7d2(&format!("(track {})", launch.track))
        );
        assert_eq!(field(&mut h, "start"), Value::Number(launch.start_beat));
        assert_eq!(
            field(&mut h, "num-steps"),
            Value::Number(launch.num_steps as f64)
        );
        assert_eq!(field(&mut h, "length"), Value::Number(launch.length_beats));
        assert_eq!(
            field(&mut h, "events"),
            pattern_events_value(&launch.events)
        );
        let cell = format!("(let ((c (launch-at {i}))) (list c.cell.pid c.cell.track))");
        let expected = format!("(list {} (track {}))", launch.pattern_id.expect("a launch"), launch.track);
        assert_eq!(h.eval_7d2(&cell), h.eval_7d2(&expected));
    }
}

#[test]
fn the_pending_surface_costs_nothing_without_a_capture_and_rebuilds_on_its_revision() {
    let mut h = Harness::new();
    for _ in 0..3 {
        h.sync();
    }
    assert_eq!(h.pending_syncs(), 0, "no capture take: no work");
    assert_eq!(h.pending_instances(), 0);
    let anchor = h.start_capture();
    h.sync();
    let syncs = h.pending_syncs();
    assert_eq!(syncs, 1);
    for _ in 0..3 {
        h.sync();
    }
    assert_eq!(
        h.pending_syncs(),
        syncs,
        "an idle capture tick rebuilds nothing"
    );
    // A recorded note moves the pending revision: one rebuild.
    h.record_note(anchor, 0, 2.0, 0.0);
    h.sync();
    assert_eq!(h.pending_syncs(), syncs + 1);
    assert_eq!(h.eval_7d2("(len song.pending-lanes)"), Value::Number(1.0));
}

#[test]
fn pending_instances_are_positional_and_go_when_the_capture_ends() {
    let mut h = Harness::new();
    let anchor = h.start_capture();
    h.record_note(anchor, 0, 2.0, 0.0);
    h.sync();
    let lane = h.eval_7d2("(lane-at 0)");
    let launch = h.eval_7d2("(launch-at 0)");
    // A second lane re-pushes values in place: the first handle stays.
    h.record_note(anchor, 1, 1.0, 5.0);
    h.sync();
    assert_eq!(h.eval_7d2("(len song.pending-lanes)"), Value::Number(2.0));
    assert_eq!(h.eval_7d2("(lane-at 0)"), lane);
    assert_eq!(h.eval_7d2("(launch-at 0)"), launch);
    // Cancel: every pending instance goes, and the song reads idle.
    h.app.song_capture_cancel().expect("cancel");
    h.sync();
    assert_eq!(h.eval_7d2("song.pending"), Value::Bool(false));
    assert_eq!(h.eval_7d2("(len song.pending-lanes)"), Value::Number(0.0));
    assert_eq!(h.eval_7d2("(len song.pending-scenes)"), Value::Number(0.0));
    assert_eq!(
        h.eval_7d2("(len song.pending-launches)"),
        Value::Number(0.0)
    );
    assert_eq!(h.pending_instances(), 0);
    for id in [lane, launch] {
        let Value::Instance(id) = id else {
            panic!("{id:?}")
        };
        assert!(!h.rt().instance_is_live(id));
    }
    let syncs = h.pending_syncs();
    h.sync();
    assert_eq!(h.pending_syncs(), syncs, "cleared once, then nothing");
    // A stop commits and clears it the same way.
    let anchor = h.start_capture();
    h.record_note(anchor, 0, 1.0, 0.0);
    h.sync();
    assert_eq!(h.eval_7d2("song.pending"), Value::Bool(true));
    h.app.song_transport_stop().expect("stop");
    h.sync();
    assert_eq!(h.eval_7d2("song.pending"), Value::Bool(false));
    assert_eq!(h.pending_instances(), 0);
}

impl Harness {
    /// Field `name` of `(launch-at i)`.
    fn launch_field(&mut self, i: usize, name: &str) -> Value {
        self.eval_7d2(&format!("(let ((l (launch-at {i}))) l.{name})"))
    }

    /// Move the record head to `beats` (the record clock anchored now; at
    /// 1 BPM the wall time a sync takes moves it by a hair).
    fn set_record_head(&mut self, beats: f64) {
        let transport = &self.app.state.transport;
        transport.bpm.store(1, std::sync::atomic::Ordering::Relaxed);
        transport.record_clock.publish(beats, Instant::now());
    }
}

#[test]
fn a_launched_patterns_pool_edit_mid_capture_rebuilds_its_launch() {
    let mut h = Harness::new();
    h.start_capture();
    h.sync();
    // The whole-song capture's starting clip on track 0.
    assert_eq!(h.launch_field(0, "track"), h.eval_7d2("(track 0)"));
    let events = h.launch_field(0, "events");
    let syncs = h.pending_syncs();
    sequencer::app::edit::try_apply_command(
        &mut h.app,
        sequencer::app::AppCommand::ToggleStep { track: 0, step: 3 },
    )
    .expect("step edit applies");
    h.sync();
    assert_eq!(h.pending_syncs(), syncs + 1, "a pool edit rebuilds");
    assert_ne!(h.launch_field(0, "events"), events, "the new step shows");
    let launch = &h.model_pending().0.track_events[0];
    assert_eq!(
        h.launch_field(0, "events"),
        pattern_events_value(&launch.events),
        "it shows the model's"
    );
    // A length change: num-steps and length follow.
    let steps = num(h.launch_field(0, "num-steps")) as usize;
    let length = h.launch_field(0, "length");
    let n = if steps == 8 { 12 } else { 8 };
    sequencer::app::edit::try_apply_command(
        &mut h.app,
        sequencer::app::AppCommand::SetTrackNumSteps { track: 0, n },
    )
    .expect("length edit applies");
    h.sync();
    assert_eq!(h.launch_field(0, "num-steps"), Value::Number(n as f64));
    assert_ne!(h.launch_field(0, "length"), length);
    let launch = &h.model_pending().0.track_events[0];
    assert_eq!(
        h.launch_field(0, "length"),
        Value::Number(launch.length_beats)
    );
}

#[test]
fn a_scene_reassignment_mid_capture_rebuilds_the_launches_it_expands() {
    let mut h = Harness::new();
    h.command("clone-pattern", Value::Nil);
    h.sync();
    h.start_capture();
    h.sync();
    assert_eq!(h.launch_field(0, "track"), h.eval_7d2("(track 0)"));
    let before = num(h.eval_7d2("(let ((l (launch-at 0))) l.cell.pid)")) as u64;
    let other = h
        .shared
        .state
        .track_pattern_cells(0)
        .iter()
        .map(|cell| cell.pattern_id)
        .find(|pattern| pattern.0 != before)
        .expect("a second pattern in track 0's pool");
    let scene = h.app.state.capture_project_scenes().current_scene;
    let app = &h.app;
    assert!(app.state.set_scene_cell(
        scene,
        0,
        other,
        app.tracks.len(),
        &app.graph.track_buffer_ids,
        &app.graph.track_sample_rates,
        &app.tracks,
        &app.graph.track_instrument_types,
    ));
    h.sync();
    assert_eq!(
        h.eval_7d2("(let ((l (launch-at 0))) l.cell.pid)"),
        Value::Number(other.0 as f64),
        "the starting clip names the newly assigned pattern"
    );
    let launch = &h.model_pending().0.track_events[0];
    assert_eq!(launch.pattern_id, Some(other.0));
    assert_eq!(
        h.launch_field(0, "events"),
        pattern_events_value(&launch.events)
    );
}

#[test]
fn a_capture_started_in_the_tick_another_ended_shows_its_own_content() {
    let mut h = Harness::new();
    let anchor = h.start_capture();
    h.record_note(anchor, 0, 2.0, 0.0);
    h.sync();
    assert_eq!(h.eval_7d2("(len song.pending-lanes)"), Value::Number(1.0));
    // Cancel and start again before the next tick.
    h.app.song_capture_cancel().expect("cancel");
    h.start_capture();
    h.sync();
    assert_eq!(h.eval_7d2("song.pending"), Value::Bool(true));
    assert_eq!(
        h.eval_7d2("(len song.pending-lanes)"),
        Value::Number(0.0),
        "the cancelled take's lane is gone"
    );
    assert!(h.model_pending().0.lanes.is_empty());
}

#[test]
fn the_record_head_moves_only_the_head_fields_a_quantum_at_a_time() {
    let mut h = Harness::new();
    let anchor = h.start_capture();
    h.record_note(anchor, 0, 0.0, 0.0);
    h.set_record_head(2.1);
    h.sync();
    assert_eq!(h.eval_7d2("song.pending-head"), Value::Number(2.0));
    let end = h.eval_7d2("(let ((l (lane-at 0))) l.end)");
    let syncs = h.pending_syncs();
    let pushes = h.frame.host_kinds.song.pending.head_pushes;
    // Inside the quantum: nothing.
    h.set_record_head(2.15);
    h.sync();
    assert_eq!(h.frame.host_kinds.song.pending.head_pushes, pushes);
    // Across a 0.25-beat boundary: the head and the lane's end, no rebuild.
    h.set_record_head(2.3);
    h.sync();
    assert_eq!(h.frame.host_kinds.song.pending.head_pushes, pushes + 1);
    assert_eq!(h.pending_syncs(), syncs, "the head rebuilds no content");
    assert_eq!(h.eval_7d2("song.pending-head"), Value::Number(2.25));
    let moved = h.eval_7d2("(let ((l (lane-at 0))) l.end)");
    assert_ne!(moved, end);
    let (content, head) = h.model_pending();
    assert_eq!(moved, Value::Number(content.lanes[0].span().end_beat(head)));
}

/// eseq-0l17.59: reading the kinds moves no model generation. A view's
/// first eval in a new import pass re-imports eseq.kinds, re-registering
/// every kind with an unchanged declaration: no schema change, so the host
/// keeps the song structure and the pending content it pushed.
#[test]
fn kind_reads_move_no_generation() {
    let mut h = Harness::new();
    let anchor = h.start_capture();
    h.record_note(anchor, 0, 2.0, 0.0);
    h.sync();
    // A new import pass (as a transactional eval or a hot reload starts):
    // the next view eval re-evaluates eseq.kinds.
    let report =
        (h.editor.runtime_mut()).eval_source_transactional(None, "(def kb-pass 1)", vec![]);
    assert!(report.success);
    let schema = h.rt().instance_kind_schema_generation();
    let generation = h.frame.host_kinds.song.generation();
    let structure = h.frame.host_kinds.song.structure_syncs;
    let syncs = h.pending_syncs();
    let lane = h.eval_7d2("(lane-at 0)");
    assert!(matches!(lane, Value::Instance(_)), "{lane:?}");
    h.eval_7d2("(let ((l (lane-at 0))) (list l.start l.end l.events song.pending-head))");
    h.sync();
    assert_eq!(
        h.rt().instance_kind_schema_generation(),
        schema,
        "no schema change"
    );
    assert_eq!(h.frame.host_kinds.song.generation(), generation);
    assert_eq!(h.frame.host_kinds.song.structure_syncs, structure);
    assert_eq!(h.pending_syncs(), syncs, "no pending rebuild");
    assert_eq!(h.eval_7d2("(lane-at 0)"), lane, "the same instance");
}

/// eseq-vum0.5: a scene push performed while a take records shows on the
/// push lane right away (no :id, so nothing can grab it), grows with the
/// record head while held, keeps its end once released, and gives way to
/// the committed region at Stop. The push row is there from the start.
#[test]
fn a_recording_push_draws_on_the_push_lane_as_it_happens() {
    let mut h = super::views::distro();
    h.settle();
    assert_eq!(
        h.eval("(len (eseq.arrangement/pending-push-items))"),
        Value::Number(0.0)
    );
    h.start_capture();
    h.set_record_head(4.0);
    h.app.begin_scene_push(0, 0.25);
    h.set_record_head(5.0);
    h.app.set_scene_push_value(0.75);
    h.set_record_head(6.0);
    h.settle();
    let pending = |h: &mut Harness, field: &str| {
        h.eval(&format!(
            "(let ((p (first (eseq.arrangement/pending-push-items)))) (get p :{field}))"
        ))
    };
    assert_eq!(
        h.eval("(len (eseq.arrangement/pending-push-items))"),
        Value::Number(1.0)
    );
    assert_eq!(pending(&mut h, "id"), Value::Nil, "provisional: no id");
    let number = |value: Value| match value {
        Value::Number(n) => n,
        other => panic!("a number, got {other:?}"),
    };
    let start = number(pending(&mut h, "start"));
    assert!((start - 4.0).abs() < 0.05, "starts where the push began: {start}");
    let held_end = number(pending(&mut h, "end"));
    assert!(held_end >= 5.9, "a held push runs to the record head: {held_end}");
    assert_eq!(
        h.eval("(len (get (first (get (eseq.arrangement/push-curve) :spans)) :points))"),
        Value::Number(2.0),
        "the curve so far"
    );

    h.set_record_head(8.0);
    h.settle();
    let grown = number(pending(&mut h, "end"));
    assert!(grown >= 7.9, "it grows with the head: {grown}");

    h.app.end_scene_push();
    h.set_record_head(12.0);
    h.settle();
    let released = number(pending(&mut h, "end"));
    assert!(
        (released - 8.0).abs() < 0.05,
        "released: it keeps the end it was let go at: {released}"
    );

    h.app.song_transport_stop().expect("stop");
    h.settle();
    assert_eq!(
        h.eval("(len (eseq.arrangement/pending-push-items))"),
        Value::Number(0.0)
    );
    assert_eq!(
        h.eval("(len (eseq.arrangement/push-items))"),
        Value::Number(1.0),
        "committed at Stop"
    );
}

/// A parameter is marked as automated from its first recorded move, not from
/// Stop: on its knob and in its track's menus in the arrangement.
#[test]
fn a_recorded_move_is_marked_as_automation_at_once() {
    let mut h = Harness::new();
    h.app.set_arrangement_view_visible(true);
    h.start_capture();
    h.settle();
    assert!(h.app.automated_params().is_empty());
    let volume = sequencer::process::ParamTarget::TrackVolume;
    assert!(h.app.record_automation(0, &volume, 0.5, Instant::now()));
    h.settle();
    assert_eq!(h.app.recorded_automation().1.len(), 1);
    assert!(h.app.state.committed_arrangement().is_none_or(|song| song.automation.is_empty()));
    assert_eq!(h.app.automated_params().len(), 1);
    let marked = h.eval(
        "(let ((t (first (eseq.kinds/tracks)))) \
           (len (filter |d| (not (empty? (get d :automated))) t.automation-options)))",
    );
    assert_eq!(marked, Value::Number(1.0));
}
