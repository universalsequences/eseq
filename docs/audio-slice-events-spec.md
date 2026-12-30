# Audio slice events — spec

Status: rev 1 (2026-12-30). Step 1 of the Spores redesign ("Spores: from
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
hold `:clip`, is the generator's error: it is reported once and the generator
parks until its definitions re-sync, like a failed tick.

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

## 4. Not in this step

- Slice events are not recorded into the arrangement (session launches are;
  `app/audio_clips/capture.rs`).
- Arrangement export does not play slices. The export worker never runs
  `App::sync_audio_clips`, so it publishes neither clip sources nor the
  track-to-slot map; there a slice's generator reports "not an audio track"
  and parks, which also drops that generator's notes from the export. An
  offline render on a synced `App` (`OfflineAudioSession`, as the
  end-to-end test drives it) does play them.
- No time-stretch per slice: tempo-locking a slice is the sequencer's
  arithmetic on `:rate`, or a later warp mode.
- No per-slice pan, choke groups or voice-pool size setting.
- Processes and accumulators do not act on slice index, offset or length
  yet; a `:tick` computes them.
- No chop, combo or submix primitives; a slice still names a clip id on a
  track the package built.
