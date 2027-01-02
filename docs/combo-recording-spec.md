# Recording combos into the arrangement — spec

Status: rev 1 (2027-01-02). Step 4 of the Spores redesign ("Spores: from
mashups to plunderphonics"). Builds on docs/combo-values-spec.md (saved
chops and combos), docs/voice-pool-spec.md (combos, pool voices, strips)
and docs/audio-slice-events-spec.md (`seq-emit-slice`).

## 1. Summary

An arrangement pass (Record with the transport's Take target: capture on
top of song playback) now records what is played through combos and
slices:

- every **slice a sequencer fires** (`seq-emit-slice`, `chop-hit`,
  `combo-hit`), into a combo or straight on an audio track;
- every **combo launch** (`combo-launch`, new in this step);
- every **combo recall** made by hand (`combo-recall`).

They are recorded as **references to saved values**, never as audio: a
slice names a chop value by hash, a launch and a recall name a combo value
by hash. The chops the slices played are saved as chop values when the pass
is committed. Playing the arrangement back, live or in an export, fires
the same values on the same beats.

Session clip launches are still recorded as printed regions
(docs/audio-session-clips-spec.md); that path is unchanged.

## 2. The combo lane

`ProjectArrangement::combo_lane` is a list of **combo regions**
(`sequencer/state/combo_lane.rs`), saved with the project (an arrangement
without the field loads with an empty lane):

```json
{ "id": 12, "target": { "combo": 3 }, "start_beat": 4.0, "end_beat": 12.0,
  "events": [
    { "beat": 0.0, "kind": "recall", "value": "9f2c…" },
    { "beat": 0.0, "kind": "slice", "voice": "drums", "chop": "41ab…" },
    { "beat": 1.5, "kind": "launch", "value": "77e0…", "dur": 2.0 } ] }
```

- A region belongs to one **target**: a combo (by id) or, for slices fired
  with no combo, an audio track (by its stable track id).
- Event beats count from the region's start. `dur` is in beats and absent
  for "the chop's whole span"; `fade_in` / `fade_out` are seconds and
  absent at the default.
- Regions of one target do not overlap; the lane is sorted by start. Ids
  come from the arrangement's clip id allocator.
- A region is an **authority span** as well as a list of events (§4).

## 3. Recording

The lane records whenever an arrangement capture pass is open
(`begin_song_capture_take` … `finish_song_capture_take`); there is no
separate arm.

- **Slices** are noted by the scheduler where it resolves them
  (`scheduler::lookahead::resolve_slice`), on the song beat of the sample
  they start on, with the span that plays (as "save what's playing" sees
  it), the emitted rate and gain, `:dur` and the fades. A slice whose
  length is not known yet (no `:len` on a clip with no end whose source is
  still decoding) is not noted. Slices fired in session playback (no
  arrangement playing) are not recorded.
- **Recalls** are noted by `App::combo_recall_recorded` on the beat of the
  control pass that makes them.
- **Launches** (`App::combo_launch_recorded`) note a recall on the beat
  they are made and a launch on the beat the chops sound (two engine
  blocks later while playing, so the voices' routing and strips are in
  place).
- The value each combo refers to when the pass begins is remembered; a
  region for that combo that does not open with a recall or launch of its
  own starts with a recall of it, provided the combo's strips still stand
  at that value. A combo whose strips were moved by hand since its last
  recall has no such event (§7).

At Stop (`App::finish_combo_capture`), for each target played into:

- events at or past the Stop beat are dropped (the scheduler looks ahead);
- one region is made from the target's first event to the Stop beat, and
  **replaces** what the lane had for that target over that span (a region
  it cuts is split around it);
- the chops of its slices are put in the project's library;
- an arrangement that ends before the Stop beat is extended to it.

All of it is one undo step ("Record combos"), separate from the pass's
launch splice and from printed session clips. The Stop status reports the
number of events and regions. A recording holds at most 200,000 events;
more are counted and reported, not recorded.

## 4. Playback

The lane plays whenever the arrangement plays.

- **Launches and slices** are fired by the scheduler
  (`run_combo_lane_stage`), sample-accurately, through the same
  `AudioSlice` events a sequencer's slices use. A saved chop is resolved to
  a clip that holds its audio now (`resolve_chop`); in a combo it claims
  its pool voice by key as a live slice would.
- **Recalls** (and the recall a launch implies) are applied by the App on
  the control pass (`App::drive_combo_lane`) as **playback state**: the
  combo's voices take the value's strips and `(combos)` shows the value as
  the combo's, but the project's own strips and reference are not edited,
  and come back when the song stops. Starting mid-song chases: a combo has
  the last recall recorded at or before the playhead. A recall made by
  hand during playback stands until the lane's next recall for that combo.
- **Authority.** While the arrangement plays through a region and no
  recording is open, a sequencer's slices into that region's target are
  not played: the region has the combo (or the track) and what it recorded
  is heard, once, even with the sequencer that was recorded still running.
  Outside regions sequencers play as before.
- **While recording**, live slices always play and are recorded. From a
  pass's first event into a target, the lane stops playing that target for
  the rest of the pass: what is heard is what will replace it.
- An event that cannot play (its chop's audio is no longer in the project,
  its combo is gone, no voice is free) is dropped and counted
  (`ComboLaneRuntime::dropped`); playback goes on.
- A region whose track is gone is not published.

## 5. Values

Events pin hashes, so a recording reproduces what played even after a name
is moved to another value. `combo-values-prune` keeps every combo and chop
value the lane refers to. Forgetting a value by hand is still allowed; its
events then drop (§4).

## 6. Commands and natives

- `(host-command "combo-launch" (dict :combo c :value ref [:dur beats]
  [:fade ms | (in out)]))`: recall `ref` into the combo (one undo step)
  and fire each of its chops once on its own voice, now. With the
  transport stopped the chops still sound.
- `(combo-lane)`: the regions, `{:id :combo :track :start :end :events}`,
  each event `{:beat :kind :value | :chop :voice :dur}` with `:beat` in
  song beats.
- `(host-command "combo-lane-delete" (dict :ids (list id)))`, and
  `(host-command "combo-lane-clear" (dict :start b :end b [:combo c |
  :track t]))`. One undo step each.

## 7. Export

The export worker plays the lane through the same scheduler stage and
control pass. It loads the audio clips' sources when the arrangement has a
combo lane, sequencer or not, and publishes the lane before the first
block (`bounce/session.rs`).
`bounce::worker::musical_tests::a_recorded_pass_of_combos_and_slices_exports_as_it_was_played`
records a pass and checks that the export of the saved project is
sample-identical to what the pass played, with the recorded sequencer
still in the project and with it removed.

## 8. Not in this step

- No arrangement UI for the lane: it is not drawn on the timeline and
  cannot be moved or trimmed there. `(combo-lane)` and the two commands
  are the surface.
- Spores is not wired onto combos; Hit mode's per-card sequencer and
  chopping are unchanged. Hit mode's slices are sequencer slices, so a
  pass records them like any other (onto their rig tracks).
- Recalls and strips are control-pass timed (a block), not sample-timed.
- A combo's strips at the start of a pass are recorded only when they
  stand at a saved value (§3). `combo-voice-set!` moves during a pass are
  not recorded.
- `combo-launch` is not quantized.
- A song loop that wraps during a pass is not treated specially: events of
  every lap land on the same beats.
- Slices are recorded with the rate and gain they were emitted with; the
  clip's own transpose and gain apply again at playback, as they do for a
  saved chop (docs/combo-values-spec.md §6).
