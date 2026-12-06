# Warp markers and transients for audio clips

Status: rev 1, 2026-12-05. Steps 1-3 built; step 4 open.
Parent: `docs/audio-session-clips-spec.md`.

Ableton's clip view is usable because its markers are direct: transients
show as ticks under the ruler, a double-click turns one into a warp marker,
and dragging a warp marker stretches the audio on both sides of it. This
spec brings that to session audio clips (and, once it works there, to
arrangement audio regions, which share the warp engine).

## 1. Today

- A clip's warp is one straight line: `RegionWarp { sample_bpm,
  anchor_frame, preserve, fill, decay }`. Source second `s` sits at beat
  `(s - anchor) * bpm / 60` from bar 1.
- The session player (`audio_track/session/mod.rs`) maps beats to source
  frames with that line (`expected_position`) and drives `BeatsWarp` at one
  ratio, `live_bpm / sample_bpm`.
- `warp_grid::next_segment_boundary` cuts Beats segments on the grid and,
  with Preserve = Transients, snaps cuts to onsets within tolerance.
- The Clip View ruler is the same line (`TimeRulerMode::Tempo { origin,
  beat }`), and `:snap-to-grid` snaps to it.

## 2. Step 1: transients (built)

- A clip source is analysed once it is resident (the audio tracks' queue,
  key `clip:<source>`): onsets and a tempo.
- The clip publishes `:onsets` (seconds); the waveform's `:transients`
  draws them as ticks in a strip under the loop bar. The strip is reserved
  even while the list is empty, so the body never jumps.
- `SessionSource.onsets` reaches `BeatsWarp`: Transients preserve now cuts
  at real onsets for clips (it fell back to the grid before).
- A clip dropped on a slot (`audio-clip-create … :guess-tempo true`) takes
  the analysis' tempo guess once it lands, unless its tempo was set first:
  a loop of 30 s or less as a whole number of bars (1-16) at the tempo in
  60..=200 nearest the detection, longer audio the detection folded into
  70..=180. A playing clip relaunches in place with it. Other clips keep
  `sample_bpm: nil` ("follow the project"); Spores sets its own.
- Audio-source analysis ids count down from -1,000,000, clear of the -1
  that means "no sample" to the sampler's analysis readers.

## 3. Step 2: the warp map

`RegionWarp` (a clip's and a region's warp) carries `markers:
Vec<WarpMarker { frame: f64, beat: f64 }>`, sorted, strictly increasing
in both (`warp_map::normalize_markers`). The map from beat to source
frame:

- 0 markers: today's line (`sample_bpm`, `anchor_frame`).
- 1 marker: the line through it at `sample_bpm`.
- 2+ markers: piecewise linear between neighbours; before the first and
  after the last, `sample_bpm` again, so moving a marker re-stretches only
  the two segments beside it (the end segments' slopes, extended, made an
  inner marker's move speed up or slow down the whole tail).

`sample_bpm` stays the clip's nominal tempo (the BPM field). With two or
more markers it only times the audio before the first and after the last
(open: editing it should rescale every marker after the first, Ableton's
behaviour); a session launch's `anchor_frame` override yields to the
markers, its `sample_bpm` override times those ends. The clip view draws
the same ends: `waveform.rs` `piecewise` (slope 1 on the sample-tempo
ruler) and `audio-clip.lisp` `marker-lookup` copy this map. Stretching a
region (Shift-drag its edge) scales the marker beats about the one playing
at its start, keeping the audio span.

One shared module, `warp_map`, gives `beat_at(frame)`, `frame_at(beat)` and
`segment_at(beat) -> (frame_per_beat, segment end beat)`. Users:

- **Player**: `expected_position` becomes `frame_at`; the Beats ratio is
  per segment (`live_bpm * frames_per_beat / (60 * src_rate)`), changing at
  segment ends exactly like a BPM change (the ratio is already smoothed);
  grid boundaries become `frame_at(next grid beat)`; Re-Pitch reads
  `frame_at` directly.
- **Ruler**: `TimeRulerMode::Warped { points }` labels bars and beats at
  `frame_at(beat) / rate`; `grid_step`/`snap_to_grid` snap in beats then
  map back.
- **Fields**: Start / Position / Length (bars.beats.sixteenths) convert
  through the map instead of `sixteenth-seconds`.
- **Project file**: `markers` under the clip's `warp`, skipped when empty
  (files without it load as today).

Loop and start stay in source frames, so moving a marker keeps them on the
same audio (Ableton keeps them on the audio too). A loop wraps in map
beats, so each pass replays the same beats.

Arrangement regions: `PlaybackRegion.warp_map` (built only for a warped,
forward region with two or more markers, so every other region plays as
before) drives Beats and Re-Pitch; `AudioRegion::source_frame_after`,
`beats_between`, `played_frame(_from)` and `wrapped_frame_from` route
split, trim, slip, stretch, loop-set and retime through it, folding loops
in map beats as the player does. Reversed regions keep the uniform line
for now. Still uniform (approximate with markers): audition's range and
ratio, and crossfade pre/post-roll seconds.

`normalize_markers` (applied on load and on `AudioRegionPatch.warp_markers`)
keeps markers at least a frame and 1/256 beat apart, so a segment never
degenerates and a grid lookup is O(1) steps. A marker change resets the
Beats voice onto the new map (`markers_key` in the region's config tag
and on `SessionSource`).

Lisp API: `audio-clip-set! … :warp-marker-frames ((frame beat) ...)` and
the region patch's `warp-marker-frames` write markers in source frames (an
empty list clears them); clips and regions publish `:warp-markers` as
`((seconds beat) ...)`, the Clip View's units. As in Ableton, the ruler
and grid stay even (the clip's beats) and the audio stretches: the
waveform takes `:warp-markers`, its axis becomes beat time (source 0 at
0, a ruler beat per beat), it moves every source time it is given onto
that axis and every action's back, and it draws one linear shader piece
per marker segment in view (segments under a column merge; interior piece
edges skip the outline). Start / Position / Length count through the
markers (`clip-beat`, `beat-seconds` in `audio-clip.lisp`); zoom and
scroll limits use the clip's length in beats (`view-total`).

Built 2026-12-05: map, both players, project file, region edits, clip
stretched waveform/fields/Lisp API. Still uniform: the arrangement
region's Clip View (seconds ruler, linear playhead), eseq-asc.11.6.

## 4. Step 3: editing markers (built)

The Clip View's transient strip is the marker strip once a clip is warped
(it grows to hold the handles; transients stay as small ticks at its foot):

- Each marker is a yellow handle with a thin line down through the audio.
- Double-click the strip: a marker at the beat the warp puts that point on
  (so nothing moves), on a transient within a handle's reach. The first
  marker brings one at 1.1.1 on the anchor (or at the source's end when it
  is itself at 1.1.1), so a lone marker never re-anchors the clip.
- Drag a handle: its beat moves, its audio stays, the audio either side
  stretches; snapped to the grid unless Cmd is held; kept 1/128 beat from
  its neighbours. Shift-drag slides the audio under a fixed beat (the
  pointer's travel at the stretch around the marker).
- Click selects; Delete/Backspace, Alt-click, right-click or a double-click
  on a handle deletes it.
- The waveform keeps 1.1.1 at the clip's origin (`clip-origin`: the anchor,
  or the line through a lone marker), so the grid stays put while markers
  move; with two or more markers the view may reach left of 0 when they
  put source 0 there. A lone marker's drag is counted in beats from the
  press (its line, and so the grid's origin, moves with it) and slides
  need two markers.

Widget: `:warp-markers` (every marker, `(seconds beat)`),
`:selected-warp-marker`, and actions `:add-warp-marker (:time :beat)`,
`:select-warp-marker`, `:move-warp-marker (:index :beat | :source)`,
`:end-warp-marker-drag`, `:delete-warp-marker`. `audio-clip.lisp` previews
a drag in `warp-pending` and writes once on release through
`audio-clip-set! :warp-marker-frames`.

Open: undo (no audio clip edit is undoable yet, eseq-asc.11.8) and the
strip's right-click menu (Set 1.1.1 Here, Warp From Here; eseq-asc.11.9).

## 5. Step 4: editing transients

Insert Transient / Delete Transient on the strip's menu, saved per source
like the sampler's slice edits (`SamplerSliceEdits`, keyed by content
hash), so every clip of a sample shares them and Beats warp hears them.

## 6. Open questions

- Arrangement regions: decided 2026-12-05, in step 2. The map lives on
  `RegionWarp`, so `AudioRegion.warp` carries markers the same way and
  the arrangement player reads the same `warp_map`.
- Auto-warp long stems (markers at detected downbeats) is out of scope
  until the marker editing feels right.
