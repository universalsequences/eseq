# Arrangement Automation

Status: rev 3, 2026-12-24. All five phases are built except bus effects
(phase 4), which wait on where a bus's lane should live: a bus has no row in
the arrangement.

## 1. Summary

Automation is a curve on the arrangement timeline that drives one parameter
over a span of beats. It exists for the material p-locks do not suit: live
takes and audio tracks, which have no step sequencer.

It does not replace patterns holding their own values. Automation is a set of
**spans**. Outside a span nothing changes: the pattern's value plays, and
editing pattern 1's cutoff still changes every place pattern 1 is used.

## 2. Rules

Which value plays, strongest first:

| Rank | Source | Scope |
|---|---|---|
| 1 | P-lock (a step's, or an audio region's lock) | that step or region |
| 2 | A knob being held, or left overridden by hand (§5) | live only |
| 3 | Persistent macro mapping or scene push owning the parameter | as today |
| 4 | **Automation span** | `[start, end)` on the timeline |
| 5 | The pattern's / take's / track's own value | everywhere else |

Processes and modulators keep working on top of whichever base value wins,
exactly as they do on a pattern's value now.

Consequences:

- A p-lock always beats automation, including on the note it is locked to.
- Automation never writes into a pattern, a take or a shared sound.
- Automation is heard only while the arrangement drives the track. A track
  launched live in session view plays its pattern's own values, and hears
  automation again on Back to Arrangement.

## 3. What is stored

Modelled on recorded scene pushes (`state/scene_push_lane.rs`), which already
solve curve storage, trimming, thinning, replay, lookahead and undo.

```rust
// state/automation.rs; a point is the scene push one: { beat, value },
// with beat measured from the span's start
pub struct AutomationSpan {
    pub id: ClipId,              // same allocator as clips
    pub start_beat: f64,
    pub end_beat: f64,           // exclusive
    pub points: Vec<ScenePushPoint>,
    // Linear; Exponential (frequencies and times spanning a decade or more,
    // declared or not: straight on the knob's own scale); Cubic (times in ms
    // that start at zero);
    // Stepped (switches and option lists: hold, don't ramp)
    pub shape: AutomationShape,
}

pub struct AutomationLane {
    pub track: usize,
    pub target: ParamTarget,
    pub spans: Vec<AutomationSpan>, // sorted, non-overlapping
}

// ProjectArrangement
pub automation: Vec<AutomationLane>,  // serde default, omitted when empty
```

- `track` is a position, remapped when tracks are moved or deleted, like the
  clip lanes. `target` is the existing serializable `ParamTarget`, saved
  without its runtime parameter id. `TrackVolume` and `TrackPan` name the
  track's own mixer strip; a send is `BusSend`.
- Values are in the parameter's own units, clamped to its range on load and
  on edit. A curve is linear between points. Switches and option lists hold
  each value until the next point instead of interpolating.
- An effect that is no longer at its stored slot is found by name if it is the
  only one of that name on the track; otherwise the lane is kept but inactive
  (to be shown dimmed). Known limit: two identical effects that trade places
  also trade automation.
- Instrument parameters match by parameter name only, so a lane survives
  swapping the instrument for one with a parameter of the same name.
- Deleting or moving a track carries its lanes.
- Project format goes from 25 to 26. Older projects load with no automation.

Span operations (trim, split, move, resize, clear a range) are the scene push
ones, shared through one macro rather than copied.

## 4. Recording

Automation records when the transport is playing and recording with the
**Take** toggle on.

1. Moving a knob starts a span at that moment. The pattern's value is not
   written, and no p-lock is made. This covers any track, armed or not, and
   needs no note to be played.
2. While the knob is held, its movement is recorded.
3. **On release the value holds until the current clip ends, and then the
   pattern takes over.** "Current clip" is resolved on that track:
   - over an arrangement clip or audio region: that clip's end;
   - while a take is being recorded on the track: the end of the take;
   - while a pattern launched live is being recorded: the next launch or stop
     on that track;
   - over empty timeline: the start of the next clip, or where recording
     stops if there is none. Set before a take's first note, it holds through
     that take.
4. Touching the same knob again continues the span. Whatever the new pass
   covers replaces older automation of that parameter there; the rest stays.
5. Stopping recording before the clip ends does not cut the hold short: the
   span still runs to the clip's end.
6. The pass commits with the take and launches in one undo step. Cancel drops
   all of it.

Hardware CCs send no release event, so a CC counts as released 500 ms after
its last message. The value holds either way, so the only effect is on when
the hold begins.

With the Take toggle **off**, session recording is unchanged: held knobs print
p-locks into the pattern.

**Rack macros change.** Today a macro moved during a take is written as
p-locks on the take. New takes record automation instead, so it can be seen
and edited. Existing takes keep their macro p-locks and sound the same.

## 5. Turning an automated knob by hand

Not recording, arrangement playing, playhead inside a span:

- The knob overrides the automation for that parameter, and the pattern's
  value is not changed.
- The parameter's automation indicator turns gray, and the track shows as live.
- Back to Arrangement, on the track or globally, restores it. So does
  starting playback again.

Outside a span, or stopped, a knob edits the pattern's value as it does now.

## 6. Seeing and editing it

- Each arrangement track header gets one automation toggle. Open, it shows
  **one** lane beneath the track, with a picker for the parameter. The last
  parameter touched on that track is preselected.
- The picker lists parameters that have automation first, then the rest by
  device.
- The lane shows both layers:
  - **automation spans** as a solid line in the track's colour, with points;
  - **what the patterns set** everywhere else, as a thin gray stepped line.
    It is derived from the clips each time it is drawn and never stored, so
    editing pattern 1's cutoff moves the line at every pattern 1.
- Drawing or dragging on a gray stretch creates a span over that clip,
  starting from the pattern's value. The pattern is untouched.
- Edits: click a segment to add a point, drag to move, double-click to delete,
  drag across to select a range, Delete to clear it. Clearing returns that
  stretch to the pattern. Points follow the arrangement snap; Cmd bypasses it.
- Knobs with automation anywhere on the timeline carry a small dot. During
  playback inside a span, the knob moves with the curve.
- Recording draws live in the lane as it happens.

**Automation moves with clips.** Moving, copying, splitting or deleting a clip
takes the automation under it on that track along, and replaces what it lands
on. Region cut, copy, paste and duplicate include it; a rack clip carries its
members'. Trimming a clip leaves it in place, and so does dragging an audio
region to another track, whose devices are its own.

## 7. Playback

Two paths are needed, as for scene pushes:

- **Notes about to be scheduled.** Note-ons take their device values when they
  are scheduled, ahead of the audio. The scheduler is given the spans it is
  about to play through and folds them into the snapshot's base values for
  that chunk (`with_live_macro_overrides`). P-locks beat automation here for
  free, because they already beat base values.
- **Sounding notes, effects and the mixer.** The control loop sends the
  curve's value at the rendered position, skipping values that did not change.

The bounce drives the same two paths per render block, so exports match.

Things to get right:

- The scheduler works in chunks, and a chunk holds one value per parameter. A
  chunk must end wherever a span or push starts, ends or steps; otherwise a
  note exactly on that beat plays the value from just before it.
- The first notes after Play are scheduled before the song clock runs, so the
  schedule is published while playback is being prepared. An export schedules
  each block before its controls run, so its schedule must reach one block
  further.

- The engine's scene push slot holds **one** push. Automation needs its own
  table beside it, merged under macros and pushes, not a reuse of that slot.
- The control path must not overwrite a p-lock that is currently holding. On
  parameters with p-locks, it stays quiet until the lock's hold ends. The
  scene push path still does not handle this.
- Both paths follow loop wraps, seeks and tempo changes through the song
  clock. Seeking into a span applies its value before the first note.
- At a span's end the value returns to whatever pattern is playing *then*.
- Control-rate updates may step audibly on volume and filter cutoff. Volume
  and pan ramp in the mixer node. Whether synth and effect parameters need
  smoothing is decided by listening, in phase 1.
- Budget: 32 lanes moving at once without a visible change in the UI frame
  time or the scheduler's load meter.

## 8. Phases

Each phase is usable alone and leaves the app shippable.

1. **Engine.** Data model, saving, undo, both playback paths, bounce.
   Instrument, effect and rack macro parameters.
2. **Recording.** Take-toggle capture, the hold-to-clip-end rule, rack macros
   moved over, manual override and Back to Arrangement.
3. **The lane.** Header toggle, picker, both lines, drawing and editing, live
   recording feedback, the knob dot.
4. **Mixer.** Volume, pan and sends (built); bus effects (not built).
5. **Clips carry automation.** Move, copy, split, delete and region edits.

Release needs 1 to 5. Phases 1 to 3 are enough to try the feel.

## 9. Tests that matter most

- A p-lock wins over a span, on its step and for as long as it holds.
- Clips 1, 2, 3, 1 with a span over the first 1 only: editing pattern 1's
  cutoff is heard at the last 1 and not under the span.
- Release mid-clip holds to the clip's end, then the next pattern's value
  plays on its first note, not one lookahead late.
- The first note of a span has the span's value, including after a seek and
  after a loop wrap.
- Recording a pass changes no pattern, take or shared sound.
- One undo removes the notes, launches and automation of a pass together.
- Save, load, save again gives the same file. A swapped device leaves the lane
  inactive.
- A bounce matches live playback.

## 10. Not in this spec

- Automation inside session clips; curved segments; tempo automation.
- MIDI effect, process and per-slot rack parameters (use a rack macro).
- Several lanes open per track at once.
- Converting p-locks to automation or back.
