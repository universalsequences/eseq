# Voice pool and combo submix — spec

Status: rev 1 (2026-12-31). Step 2 of the Spores redesign ("Spores: from
mashups to plunderphonics"). Builds on docs/audio-slice-events-spec.md
(`seq-emit-slice`, the region player's slice voices).

## 1. Summary

Step 1 fires slices of audio clips on a track: up to 16 overlap there, and
they all share that track's one mixer strip.

A **voice pool** is a fixed set of hidden audio tracks handed out like synth
voices. A **combo** is a set of chops that play together through one submix
bus. A slice emitted into a combo claims a pool track for its chop and plays
there, so:

- every chop of a combo has its own mixer strip (mute, fader), set from Lisp
  by the chop's name: mute the vocals inside one combo and nothing else;
- every voice a combo uses feeds that combo's bus, an ordinary bus: its
  fader, mute, sends and effects apply to the whole combo.

A one-shot gives its voice back when it ends. With every voice busy, the
oldest (or quietest) one-shot is cut and its voice taken. A chop held with
`combo-hold` keeps its voice until released and is never taken.

Nothing new plays audio. The pool's voices are audio tracks, each with the
region player, strip and inserts every audio track has; a combo's bus is a
bus; routing a voice into it is the track's output.

## 2. Model

| Thing | What it is | Where it lives |
|---|---|---|
| Pool voice | An audio track, hidden from the track lists (`t.pool-voice`). | `ProjectInstances::voice_pool.voices` (track ids), saved |
| Combo | An id, a name and a submix bus. | `ProjectInstances::voice_pool.combos`, saved |
| Voice key | Which chop of the combo a slice is: a keyword, string or whole number, compared as text (`:vocals`, "vocals"; 3, "3"). | In the `seq-emit-slice` call |
| Assignment | Which pool track plays which `(combo, key)`. | The shared table, playback state |
| Strip | Mute, level and fade of one `(combo, key)`. | The shared table, playback state; set from the UI, also saved (docs/combo-values-spec.md) |

The shared table is `audio_track::voice_pool::VoicePool`, in the
`AudioSlotRegistry` next to the clip board. It is locked only on control
threads: the scheduler (claims), the Lisp VMs (natives) and the App (routing
and strips). The audio thread never touches it.

### Claiming

`VoicePool::claim(combo, key, start sample, end sample)` picks, in order:

1. the voice the chop already has, while it sounds or is held: more of a
   chop plays on the voice it has (up to the track's 16 overlapping slices);
2. a free voice: the one the chop last had (its strip is already there),
   then one never used, so each chop of a combo has a strip of its own
   while the pool lasts, then one the combo last used (it already feeds
   the bus), then the one idle longest, so tails ring out;
3. the one-shot the steal policy names: the oldest claim (`"oldest"`, the
   default) or the track that was quietest in the last rendered block
   (`"quietest"`: the peak of its slices, before its fader). Its first
   slice carries `cut`, and the track's player releases everything older
   under the declick ramp on the frame that slice starts.

Held voices are never candidates. With every voice held, the slice is
dropped and reported (`seq-emit-slice: every pool voice is held by a
combo`), once per generator, like any slice a track cannot play.

A one-shot's voice is free again when the audio thread reports its track
silent after the slice's sample (`SliceReport::activity`), or, when the
slice's length is known at schedule time (`:dur`, or its span once the
source is decoded), for anything that starts after its end. The second rule
matters because the scheduler runs ahead of the audio: two one-shots a beat
apart are both scheduled before either sounds, and must still share a voice.

For the same reason a voice that passes from one chop to another does not
change strips when it is claimed. The table keeps the former chop as the
track's owner until its known end, or until the new slice's own sample when
it is cut or its end is unknown, and the control pass applies whichever
owner holds at the rendered sample. One handover is remembered per voice: a
voice passed on twice inside one lookahead takes the last chop's strip at
the first handover.

### Playing another track's clip

A clip belongs to the track that holds it; a pool voice plays it from
elsewhere. `SliceStart::source_slot` names the owner's player slot, and the
voice's player reads the session clips that slot published. No source is
copied or published twice. A source that is not resident is reported by the
voice and decoded for its owner (`App::sync_audio_clips`).

## 3. Lisp API

### Structure (host commands, each one undo step)

```lisp
(host-command "voice-pool-ensure" (dict :size 8 :owner self.id :steal "quietest"))
(host-command "combo-ensure" (dict :name "verse" :owner self.id))
(host-command "combo-remove" (dict :name "verse"))        ; or :id
```

- `voice-pool-ensure` grows the pool to `:size` tracks (at most 16), named
  "Voice 1"…; it never shrinks. `:owner` makes an instance own the new
  tracks, so deleting it removes them. `:steal` is `"oldest"` or
  `"quietest"`.
- `combo-ensure` creates the combo and a bus of the same name when there is
  none; `:owner` makes the instance own the bus. A combo whose bus is
  deleted is gone.
- All three apply on the next frame, like any host command: read the result
  with `(combo-id name)` / `(voice-pool)`.

### Reading (UI and `:tick`)

| Native | Result |
|---|---|
| `(voice-pool)` | `{:size :free :steal :stolen :refused :voices ({:track :combo :voice :held :busy} …)}` |
| `(combos)` | `({:id :name :bus :voices ({:voice :mute :level :fade :track} …)} …)` |
| `(combo-id name)` | The combo's id, or nil. |
| `(combo-voice combo key)` | `{:voice :mute :level :fade :track :held :busy}` |

### Playing (`:tick`)

```lisp
(seq-emit-slice :track t :clip id … :combo c :voice key)
```

`:combo` is a combo's id or name. `:track` then only names the clip's
owner; the slice plays on the chop's pool voice. `:voice` defaults to the
clip (`clip-<id>`): each clip is a chop of its own. `:combo nil` / `:voice
nil` are "none", so an optional combo passes straight through.

`eseq.chop/chop-hit` takes the same keys, or reads them off the chop:
`(chop-hit c :combo "verse" :voice :vocals)`, or
`(chop-with c :combo "verse" :voice :vocals)` once.

### Holding and strips (UI and `:tick`)

```lisp
(combo-hold c :drums :bass :vocals)      ; start: a voice each, kept
(combo-release c)                        ; or (combo-release c :vocals)
(combo-voice-set! c :vocals :mute true)  ; mute the vocals inside this combo
(combo-voice-set! c :drums :level 0 :fade 2000)   ; fade the drums out
```

- `combo-hold` returns the voices' track indices, nil where every voice was
  already held. A held voice that had to be taken from a one-shot cuts it
  when the chop's first slice starts.
- `combo-release` leaves what sounds ringing; the voice is free once silent.
- A strip belongs to the `(combo, key)`, not to a track: it stays set while
  the chop has no voice, and whichever pool track plays the chop takes it
  on. `:level` is a fader position 0..1 (a track's volume unit; default
  unity). `:fade` is the time the level change takes, in milliseconds.

A combo sequencer in full:

```lisp
(def-sequencer "verse"
  :resolution :4
  :requires (eseq.chop)
  :tick (do
          (eseq.chop/chop-hit drums  :combo "verse" :voice :drums  :dur 1)
          (eseq.chop/chop-hit vocals :combo "verse" :voice :vocals :dur 1)))
```

## 4. Engine

```
:tick  seq-emit-slice :combo     EmittedSlice.voice       (combo, key)
scheduler lookahead              resolve_slice            clip from :track,
                                   VoicePool::claim       voice track, cut
  -> ScheduledEventQueue         AudioSlice { track: the voice's }
audio callback                   push_slice(voice track)
region player node               SliceVoice (source_slot: the owner's)
App control pass                 App::sync_voice_pool     route + strip
```

- **Control pass.** `App::sync_voice_pool` runs at the top of
  `drain_due_mixer_controls`, so on every event loop frame and before every
  block of an export. It publishes the project's pool to the table (tracks
  by stable id, combos whose bus exists), then for every voice with an
  owner: sets the track's output to the combo's bus when it differs
  (`set_track_output_all_scenes_unrecorded`: every scene, no undo entry),
  and sets the track's mute and fader to the chop's strip, pushing only a
  change. Fades are linear ramps over rendered samples, advanced here.
- **Timing.** A slice starts on its exact sample, as in step 1. Routing and
  strips are applied on the control pass after the claim. In an export the
  pass runs between scheduling a block and rendering it, so they are in
  place before the first frame. Live they land a frame after the scheduler
  claims, which is normally ahead of the slice by the scheduler's
  lookahead; a voice that changes combo with less notice plays its first
  milliseconds into its previous combo's bus. Voices go back to their own
  chop and combo first, so that is the exception. Note that
  `combo-voice-set!`, `combo-hold`, and `combo-release` mutate the shared
  table immediately when called—so when invoked from a generator `:tick`,
  they take effect at lookahead evaluation time rather than being
  sample-scheduled to the tick's beat.
- **Export.** An export fixes its delay compensation before the first
  block and rejects a route it did not plan for. `prepare_bounce_routing`
  therefore plans every pool track into every combo bus, as it does for
  the routes of the song's scenes, so a voice changing combo mid-export is
  legal and sample-aligned. A combo made during the export is not.
- **Transport.** Stop ramps every slice out (step 1), so one-shot voices
  free themselves. Holds and strips are not transport state: they stay
  until released or changed. Slices pending in the queue that a resync
  clears leave their voice claimed until its sample passes in silence.
- **Projects.** Opening a project clears every assignment and strip
  (`ProjectInstances::generation`). The pool's tracks and combos save and
  load with the instances, and undo with the edits that made them.
- **Hidden.** `t.pool-voice` is true for a pool track. The grid and mixer
  (`eseq.drum-rack-v2/render-items-in`) and the arrangement's track list
  (`eseq.track-collapse/visible-track-indices`) leave such tracks out.

## 5. Memory

Decoded audio is held in three places, and each lets go when the stem is
swapped out:

- **The clip runtime's source cache** (`AudioClipRuntime::pcm`, one
  `Arc<SourcePcm>` per source, stereo f32 at the file's rate). A source is
  kept while a clip names it. `App::release_unreferenced_clip_audio` runs
  on the control pass whenever the clips or the decoded set changed and
  drops every source no clip, clipboard or staged stamp names, with its
  analysis. Before this step only a project load pruned the cache, so a
  deleted clip's source stayed decoded for the rest of the session.
- **The region players' session snapshots**, which hold an `Arc` per
  resident clip. A track is republished when its clips change; the old
  snapshot is retired and freed once the audio thread has rendered past
  the swap. `sync_audio_clips` now reclaims retired snapshots every pass
  (before, only the next publish did).
- **Pool voices hold nothing.** A voice reads its clip through the owner
  track's snapshot on every block (`source_slot`), so a voice returning to
  the pool has no buffer to release, and a slice whose clip is deleted
  under it ends on the next block.

Spores is what made this visible: a stem swapped out of a card kept its
segment clips on the rig tracks, and each clip kept its stem decoded. Now
`release-orphan-clips!` (eseq `alez.spores.play`) deletes the clips Spores
made for stems no card slot holds, after every add, move and removal. A
stem put back gets fresh clips, so Clip View edits made to a swapped-out
stem's clips are not kept.

## 6. Not in this step

- Spores does not use the pool yet: Hit mode still fires on the rig's
  tracks (docs/audio-slice-events-spec.md §6).
- Strips are playback state: not saved, not undoable, not automatable. A
  package that wants them back after a reload sets them again. (Step 3
  saves the ones set from the UI and makes them undo steps:
  docs/combo-values-spec.md §3. A `:tick`'s stay playback state.)
- `combo-release` does not cut what sounds; fade or mute the strip, or stop
  emitting.
- A session launch or arrangement region on a pool track is not prevented:
  it is an audio track. Nothing in the UI offers one.
- Per-voice pan, sends and inserts are the track's own and work, but have
  no `combo-voice-set!` key yet.
- No pool-size or steal-policy UI; no display of voices and combos beyond
  `(voice-pool)` and `(combos)`.
- The UI's waveform peak registry (`SampleBuffer`, filled by the async
  waveform loader) is never evicted: it holds reduced peaks, not audio, so
  it is a fraction of a stem's size, but it still grows with every stem
  drawn. Spores' per-song analysis caches (`analysis-cache`,
  `sections-cache`, `sr-cache`) are likewise never trimmed.
- Clips of a deleted track stay in the clip store (for undo) until the
  project is saved and loaded, and keep their sources decoded until then.
- The hidden flag is honoured by the grid, mixer and arrangement lists
  only: other places that enumerate `(tracks)` (route menus, the MIDI
  controller maps) still list pool tracks.
