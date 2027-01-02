# Audio slice events — spec

Status: rev 2 (2026-12-30). Step 1 of the Spores redesign ("Spores: from
mashups to plunderphonics"). Builds on docs/audio-session-clips-spec.md (the
region player's session voice, the clip board) and the generator path of
docs/jaki-mixer-control-routes-spec.md (`seq-emit-control`).

## 1. Summary

A Lisp sequencer can fire **slices** of audio clips straight onto an audio
track. A slice names a clip, an offset into it, a length, a rate or pitch, a
gain and its edge fades. The track's region player starts it on the exact
sample its musical time lands on, from a small voice pool, so several slices
overlap on one track and a 0.3 second riff lands where it should. No MIDI
sampler track is involved.

Before this an audio track played one session clip at a time, only a launch
(`audio-clip-launch`) could start it, and a sequencer could emit only notes,
lock holds and mixer holds.

Slices do not replace launches. A launch is one looping, warped voice per
track, quantized to a boundary and tied to scenes. A slice is a one-shot,
unwarped span that mixes on top of whatever the track already plays (its
arrangement regions and its session clip) and ducks neither.

## 2. Lisp API

One native, callable from a generator `:tick` (`def-sequencer`, a kind's
`:generator`), next to `seq-emit` and `seq-emit-control`:

```lisp
(seq-emit-slice :track t :clip id
                :at offset-beats
                :offset frames :len frames :dur beats
                :rate ratio :pitch semitones
                :gain g
                :fade ms | (in-ms out-ms))
```

| Key | Meaning | Default |
|---|---|---|
| `:track` | The audio track's index. Required. | |
| `:clip` | One of that track's clips, by id (`audio-clip-create`, `audio-clip-ensure`). Required. | |
| `:at` | When it starts, in beats after the tick's boundary. | 0 |
| `:offset` | Where it starts, in source frames from the clip's start (`audio-clip-set! :start`). | 0 |
| `:len` | Its length in source frames. | to the clip's end |
| `:dur` | The longest it sounds, in beats. | its whole span |
| `:rate` | Playback speed. 1 is the source's own speed and pitch on any device rate; negative plays the span backwards, from its end. | 1 |
| `:pitch` | Transpose in semitones, multiplied into the rate. | 0 |
| `:gain` | Linear gain. | 1 |
| `:fade` | The fade at each edge in milliseconds, or `(in out)`. 0 is a hard cut. A fade never takes more than half the slice. | 2 |

Positions are source frames because every other clip native speaks frames
(`:start`, `:loop`, `:anchor`, warp markers, `audio-clip-status`' position),
and so do onset tables. `:dur` is the musical length: with it a hit lasts a
sixteenth at any tempo and rate.

The clip is the chop: its start (`AudioClip::start_frame`) is the slice's
origin and its end (`loop_end`) bounds the slice, so `:offset 0` with no
`:len` plays the whole chop once. The clip's gain and transpose apply (the
transpose as pitch). Its warp does not: a slice is varispeed. Rate and pitch
both repitch; neither time-stretches.

The clip's source must be resident. `(audio-clip-preload source)` loads it
ahead; a slice whose source is not loaded is silent and asks for the decode,
so the next ones sound.

A slice sequencer in full:

```lisp
(def-sequencer "chops"
  :resolution :16
  ;; Every sixteenth: an eighth-second cut, a little further in each time.
  :tick (seq-emit-slice :track 3 :clip verse
                        :offset (* 6000 (mod (gen-tick) 16)) :len 6000))
```

Errors: a malformed call follows the `seq-emit` contract (it reports and
emits nothing). A slice whose `:track` is not an audio track, or does not
hold `:clip`, is dropped and reported once per generator until its
definitions re-sync. The generator keeps running: a clip can be deleted
between the edit and the sequencer hearing of it, and the rest of what it
plays is still wanted.

## 3. Engine

```
:tick  seq-emit-slice            EmittedSlice        (beats, source frames)
generator runtime                SliceEmission       (+ sample time, :dur in frames)
scheduler lookahead              SliceStart          (clip resolved to numbers)
  -> ScheduledEventQueue         ScheduledEventKind::AudioSlice
audio callback, block of the sample
  -> AudioSlotRegistry::push_slice(track)            (the track's slot queue)
region player node               SliceVoice          (starts on sample_time)
```

- **Resolution** (`scheduler::lookahead::resolve_slice`) reads the clip from
  the `AudioClipBoard` index when the tick runs, so a clip edit made after a
  slice was scheduled never changes it.
- **Transport**: slices ride the note events' queue, so a resync, a pattern
  switch or a Stop clears pending slices with the notes, and an offline
  export schedules them through the same code. The callback dispatches a
  slice in the block its sample falls in; the node, not the dispatch, places
  it in the block (`sample_time - block_start`), so its start is exact at any
  block size. A slice handed over late joins where it would have been.
- **Voices** (`audio_track::slices`): 16 per track, inline in the node's
  state, no allocation on the audio thread. A seventeenth releases the
  oldest under the declick ramp. Each voice reads the clip's published
  source (`AudioSessionPlayback::sources`) with linear interpolation, and
  ramps linearly over its own fades.
- **Stop**: the callback publishes the transport to the slice voices every
  block, whatever the render is for. Stopped, sounding voices ramp out over
  the declick ramp and nothing new starts.
- **Reports** (`SliceReport`, per slot): slices started, slices dropped, and
  the clip of a slice that missed its source, which
  `App::sync_audio_clips` turns into a decode request.

- **Export**: the export worker makes every audio track clip playable
  before its first block (`App::load_audio_clip_sources`) when the project
  has a sequencer that could fire one: its source and slice sources decoded
  and its edit stack rendered, so slices are in the bounce from sample 0 and
  a sculpted clip sounds sculpted. Edits that do not finish rendering fail
  the export rather than bounce unedited
  (`bounce::worker::musical_tests::a_slice_sequencer_plays_its_clip_slices_in_the_export`,
  `a_sliced_clip_with_edits_exports_its_edited_audio`).
- **Bounds**: a slice stays inside its clip. `:offset` at or past the clip's
  end plays nothing, with or without `:len`; a clip with no end of its own
  (`:loop` end 0) ends with its source. A reverse slice reads from its last
  frame down to its first and no further, at any rate.

## 4. Not in this step

- Slice events were not recorded into the arrangement in this step. They
  are now, as references to saved chops: docs/combo-recording-spec.md.
- No time-stretch per slice: tempo-locking a slice is the sequencer's
  arithmetic on `:rate`, or a later warp mode.
- No per-slice pan, choke groups or voice-pool size setting.
- Processes and accumulators do not act on slice index, offset or length
  yet; a `:tick` computes them.
- No combo or submix primitives in this step: they are step 2,
  docs/voice-pool-spec.md. A chop (§5) still names a clip id on a track
  the package built, not a content hash. (Step 3 saves chops as values
  named by content hash and resolves them back to a clip:
  docs/combo-values-spec.md.)

## 5. Chops (`eseq.chop`)

`content/core/modules/chop.lisp`: the first piece of the DSL. A chop is
plain data, a span of one clip on one audio track:

```lisp
(dict :track t :clip id :offset frames :len frames)   ; + optional :rate :pitch :gain
```

Being data, a chop saves in a kind's `:document` and reads back in its
`:generator`, and a list of chops is a bank of pads.

| Function | Result |
|---|---|
| `(chop track clip offset len)` | A chop. |
| `(clip-chop track clip)` | All of a clip, start to end: its loop end, or its source's end for a clip with none (`:loop` end 0; `audio-clips`' `:frames`). nil for a clip the track does not hold, or one with no loop end whose source is not decoded yet (`audio-clip-preload`). Reads the clip, so it runs in the UI. |
| `(chop-sub c from len)` | The part of `c` from `from` frames in, kept inside `c`. |
| `(chop-split c n)` | `c` cut into `n` equal chops. |
| `(chop-cuts c cuts)` | `c` cut at ascending frame positions (onsets). |
| `(chop-nth chops i)` | Chop `i` of a bank, wrapping both ways (-1 is the last); nil for an empty bank. |
| `(chop-wrap i n)` | `i` wrapped into 0..n-1 for any integer. |
| `(chop-with c :pitch -12 …)` | `c` with keys replaced. |
| `(chop-hit c :at :dur :rate :pitch :gain :fade)` | Fires `c` from a `:tick` (`seq-emit-slice`). A nil chop fires nothing. |
| `(combo-hit value :combo c :at :dur …)` | Fires every chop of a saved combo (`(combo-value ref)`, `(combo-saved combo)`) into combo `c`, each on its own voice (docs/combo-values-spec.md §3). |

All but `clip-chop` are pure and run in a tick. A tick sees the module
through `:requires`, by qualified names:

```lisp
;; In a view or command: the clip, cut in sixteen.
(set! self.pads (chop-split (clip-chop track clip) 16))

;; The kind's generator: one pad a sixteenth, walking the bank.
:generator (:resolution :16 :requires (eseq.chop)
            :tick (eseq.chop/chop-hit (eseq.chop/chop-nth self.pads (gen-tick)) :dur 0.25))
```

A `def-sequencer` evaluated as scratch source imports it itself
(`(import eseq.chop)` above the definition).

`simulate_instance` (the agent's tick check) lists the slices a tick fired
next to its notes.

## 6. Spores: Hit mode

The first play mode beyond Loop. Each card has a **Hit** pill; the expanded
card adds its settings. A card in Hit mode stops looping its section and
fires short slices of it instead:

| Setting | Choices | Default |
|---|---|---|
| every | 1/16, 1/8, 1/4, 1/2, bar | 1/4 |
| length | 1/32, 1/16, 1/8, 1/4 | 1/8 |
| chance | 100, 75, 50, 25 % | 100 % |
| from | follow (the part the loop would be on now), hold (the part it was on when picked), random | follow |

- The settings live on the session card (`:hit`, `alez.spores.play/hit-of`)
  and save with it (`encode-card` row 16; a session saved before Hit mode
  loads with every card looping).
- `play/sync-hits!` projects the cards in Hit mode into the instance's
  document field `hits`: the settings, the selected slot's section as one
  chop per stem track (`clip-chop` of the section's clip), how many beats
  that section lasts (its warp markers' slope) and the slot's transpose.
  It runs when the session changed and writes only a changed value. The
  kind's tick does it, and a session edit wakes the tick while a card is in
  Hit mode, so an edit made while stopped is in place before Play. It waits
  for the rig's tracks to be grouped (`rig/rig-tracks-ready?`), not for the
  whole rig.
- Entering Hit mode loads the section's stems (`audio-clip-preload`): no
  launch does, and the first hit should sound.
- The kind's `:generator` (`alez.spores.hits/hit-tick`, every sixteenth)
  fires each chop from the chosen sixteenth to the section's end with
  `chop-hit`, cut at its musical length by `:dur`: a hit lasts its length
  whatever the source's tempo or the transpose.
- **Export and headless playback**: `alez.spores.kind` needs the editor, so
  the manifest marks the kind `"needs_ui": true` (docs/instance-kinds-spec.md
  §8.1). The scheduler's runtime and the export worker then skip the import
  and register the kind from its `def-kind` form's playing slots
  (`:generator`, `:document`, `:routes`), which reach only
  `alez.spores.hits`. A Spores project exports, hits included
  (`a_spores_instance_in_hit_mode_plays_its_hits_in_the_export`).
- Slices play on the card's own rig tracks, so its fader, mute, crossfade
  and FX apply. They are varispeed: at the source's own tempo and, with a
  transpose, repitched.
- Section picks keep working: the next hits come from the new section.
  Sections do not auto-advance in Hit mode (nothing loops to its end).
