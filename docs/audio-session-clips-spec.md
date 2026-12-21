# Audio clips in session scenes — spec

Status: rev 1 (2026-12-05); §7.1 Clip View added (eseq-asc.10). Epic `eseq-asc` (children `.1`-`.8`). Builds on
docs/audio-tracks-spec.md (region player, §9.2-§9.3) and
docs/audio-tracks-daw-parity-spec.md (warp), and replaces Spores' private
playback path (`sampler-retarget`, docs/spores-spec.md §5.3).

## 1. Summary

Audio tracks get **clip slots** the way Ableton's Session View has them: an
audio clip names a sample, where it starts, the region it loops and how it
warps, and sits in a slot row (only where its pad shows). Clicking its pad
in the mixer launches it on the transport's launch quantize and ties it to
the scene playing then; launching a scene launches every audio clip tied to
it; the clip-stop button stops the track and unties the scene. A launched clip plays
warped to the transport tempo (Beats by default), loops, and keeps playing
until another clip, a stop or a transport Stop. While a track plays a session
clip its arrangement regions are silent (Ableton's session-over-arrangement
rule); stopping the clip hands the track back to the arrangement. A
launched clip shows that: the track reads `track.latched` (and
`song.manual-latch`), its arrangement regions dim, and its header's
per-track return button lights; that button, or Back to Arrangement (the
transport's or the arrangement's), stops the clip
(docs/unified-transport-spec.md §10.3).

The same launch is a Lisp API, with per-launch overrides (start, loop, sample
BPM, legato, quantize, `:from-beat`), so a package such as Spores plays stems
as clips and owns no audio engine.

## 2. Current facts this builds on (verified 2026-12-05)

- Audio tracks play arrangement regions only: one region player node per
  track (`src/audio_track/`), fed an immutable `AudioTrackPlayback` through an
  `AtomicPtr` the control thread swaps (`App::sync_audio_track_playback`);
  retired snapshots are freed on the control thread once the rendered-sample
  counter passes the swap. The node maps each frame to a song beat through
  `SongPositionShared::render_mapping`.
- Audio tracks are latch-exempt (`set_audio_track_lane_mask`): scene launches
  never take their lane; their scene pattern cells are empty step patterns
  that play nothing and show as dead pads in the mixer grid.
- Note-track clips are pool patterns (`TrackPatternPool`) whose storage is
  split into sequence + Patch/Mix sound entities and serialized per scene
  (pool ids are rebuilt 1..=scene_count on load). None of that (steps, sound
  entities, per-scene dense serialization) means anything for audio.
- `sampler-retarget` (spores-spec §5.3) gives Spores quantized, frame-exact
  stem swaps with a `:from-beat` catch-up on a sampler voice; it is the only
  user of `GBE_SAMPLER_RETARGET`.
- Beats warp lives in `instruments::beats_warp::BeatsWarp`, already run by
  the region player for warped regions.

## 3. Decisions

1. **Clips are their own content, not pool patterns.** `AudioClip` lives in
   an App-owned `AudioClipStore`, per audio track, keyed by the stable
   `TrackId` (as `audio_inputs` are). A clip names its scene row by `SceneId`
   (`None`: an unplaced clip, shown in every bank). Reason: pool patterns
   carry step lanes and Patch/Mix sound entities an audio track never uses
   (it has one sound, `link_audio_track_sounds`), and their ids are not
   stable across save/load. The *launch semantics* are shared with note
   clips: transport launch quantize, scene launch, clip-stop, the mixer pad
   grid and its pad look (`t.cells`).
2. **The region player is the clip player.** No second node: the existing
   per-track node gains a session voice. A second, independently published
   pointer (`AudioTrackSlot::session`, an `AudioSessionPlayback`) carries the
   track's latest launch and the decoded sources of its clips, so arrangement
   republishes and session launches never wait on each other.
3. **The audio thread arms and fires launches itself**, per frame, against
   the render timeline (`transport_beats`: 0 at Play, the metronome's clock),
   which the callback publishes per block (`SessionClock` in the
   `AudioSlotRegistry`). Boundaries use `quantized_launch::launch_deadline`,
   the same grid math as quantized scene launches and sampler retargets.
4. **A launch is anchored, not started.** A playing voice is
   `(launch, anchor_beat)`: the source position at beat `b` is
   `start + (b - anchor) · frames_per_beat`, wrapped into the loop. Three
   things fall out of that for free:
   - *Catch-up*: a launch whose source is still decoding stays armed; when
     the source arrives after its boundary it fires at once with the anchor
     still on the boundary, so it plays where it would have been. Stems
     launched together (same issued beat → same boundary) are sample-aligned
     whatever order their decodes finish in.
   - *Legato*: the incoming clip takes the outgoing voice's anchor (Ableton's
     legato: the clip continues from the position the previous one had
     reached, measured from its own start).
   - *Play from the top*: on a Play edge every track's current launch is
     armed at beat 0, so all tracks start on Play's first frame.
5. **Launch overrides are per launch.** `:start`, `:loop`, `:sample-bpm` on
   a launch apply to that launch only (performance state, not saved, no undo
   entry); the clip's own fields are the defaults. A loop or start change
   must land on the boundary together with the jump, so it cannot be a clip
   edit that takes effect at once.
6. **The current launch persists across Stop.** Transport Stop ramps every
   session voice out (64-frame declick) and drops armed launches; the
   track's current launch stays, and the next Play starts it from its start
   (decision 4). A clip stop (`audio-clip-stop`, the clip-stop button) clears
   it. A launch made while stopped just becomes current.
7. **Pitch is live, per track.** `audio-track-pitch!` sets a per-track
   semitone offset (performance value, not saved, no undo) added to the
   clip's `transpose`. In Beats mode it changes the voice read step only
   (tempo-independent); in Re-Pitch mode it is ignored (pitch follows tempo).
   A tape stop that moves it every frame republishes nothing.
8. **Swaps crossfade.** The outgoing voice keeps rendering under a
   256-frame equal-power crossfade into the incoming one. Clip starts and
   stops use the 64-frame declick ramp every region edge uses.
9. **Decoding is whole-file, background, untrimmed.** Sources are sample
   references (`samples/<hash>.wav` from the sample store, resolved through
   `resolve_sample_ref` and so FLAC too, or a path); they decode on a worker
   thread into `Arc<SourcePcm>` cached per path, never copied into the audio
   store (a Spores stem is ~100 MB as float WAV). Analysis frames
   (downbeats, sections) index the file as stored, so stems of one song stay
   sample-aligned. Streaming long sources is a follow-up (`eseq-asc.8`).
10. **Undo.** Clip create/delete/edit from the mixer and the Lisp API are not
    undoable in rev 1 (follow-up `eseq-asc.7`); launches never are.
11. **`sampler-retarget` stays as a small general tool** (§9).

## 4. Data model

```
AudioClipId(u64)                       // per project, never reused

AudioClip {
    id: AudioClipId,
    name: String,
    source: String,        // sample reference: "samples/<hash>.wav" or a path
    scene: Option<SceneId>,// the scene row it sits in
    start_frame: u64,      // where a launch plays from (source frames)
    loop_start: u64,       // loop region [loop_start, loop_end)
    loop_end: u64,         // 0 = the source's end
    looping: bool,         // default true
    warp: RegionWarp,      // enabled/mode/sample_bpm/anchor/preserve/fill/decay
    transpose: f32,        // semitones
    gain_db: f32,
}

AudioClipStore { clips: BTreeMap<TrackId, Vec<AudioClip>>, next_id }
```

Serialization: `ProjectFile::audio_clips: Vec<ProjectAudioClip>` — the clip
plus its track's `TrackId` and its scene as a scene *index* (SceneIds are not
serialized; `None` for unplaced). Project version **23**: older builds would
parse the file and drop every clip on the next save, so they refuse it.

## 5. Launch semantics

Request (control thread → audio thread, in the session snapshot):

```
SessionLaunch {
    token: u64,               // new token = a new launch
    clip: Option<AudioClipId>,// None = stop the track
    quantize: LaunchQuantize, // Off fires at once
    legato: bool,
    issued_beat: Option<f64>, // render-timeline beat the boundary counts from
    start_frame, loop: Option<(start, end)>, sample_bpm, anchor_frame,
    warp mode/preserve/fill/decay, transpose, gain,
}
```

Per frame, the node:

1. Reads the session clock (transport playing, block beat, beats per frame,
   play serial). Stopped: ramps the session voice out, clears armed.
2. On a new play serial: arms the current launch at beat 0 (no legato).
3. On a new token while playing: arms it at
   `launch_deadline(issued.clamp(0, now) or now, quantize)`.
4. When the armed launch's boundary has come *and its source is resident*:
   the playing voice moves to the fading slot, the launch becomes the voice
   with `anchor = boundary` (legato: the outgoing anchor). A stop launch
   just fades the voice out.
5. Renders: voice (+ fading voice under the crossfade). While a session voice
   is active or fading the arrangement regions are not rendered.

Status per slot (node → control, atomics): applied token, armed token,
playing clip, boundary beat, anchor beat, source position (frames) at the end
of the last block, source rate. The App copies them per frame into
`SequencerState::audio_clip_status` (by track index) for natives and the
mixer; `requested` is written there by the launching native at call time so
`:pending` holds from the call.

Warp modes: **Beats** runs `BeatsWarp` over the loop window with the
timeline locked to the expected position every frame (no drift);
**Re-Pitch** reads at the expected position (tempo-locked); **warp off**
reads at native rate × pitch from the anchor. Beats runs off the uniform grid
(onsets are a follow-up), anchored at the launch's `anchor_frame`.

## 6. Playback in the region player

- `AudioTrackSlot` gains `session: AtomicPtr<AudioSessionPlayback>`,
  `clock: *const SessionClock` and the status atomics. `AudioTrackPlayers`
  publishes session snapshots with the same retire/reclaim rule as region
  snapshots.
- `RegionPlayerState` gains the session voice, armed launch, fading voice,
  crossfade counter, seen token/serial and two session Beats voice slots
  (inline, no RT allocation).
- The callback publishes `SessionClock` right before `render_chunk`, only for
  playback output (an export renders the arrangement alone).

## 7. Host and Lisp API

Natives (`ui/host_commands/audio_clips.rs`):

| Call | Does |
| --- | --- |
| `(audio-clip-create track source [:name n :scene i])` | new clip (looping, Beats); returns its id |
| `(audio-clip-ensure track source [:name n])` | the track's clip of `source` (made if missing); returns its id |
| `(audio-clip-set! track clip [:start f :loop (a b) :looping b :sample-bpm b :anchor f :warp :beats\|:repitch\|:off :transpose st :gain-db db :name s :scene i\|nil])` | edit a clip (takes effect at its next launch) |
| `(audio-clip-delete! track clip)` | delete; a playing clip stops |
| `(audio-clips track)` | list of clip dicts |
| `(audio-clip-launch track clip [:quantize q :start f :loop (a b) :anchor f :sample-bpm b :legato b :from-beat b])` | launch; returns the token |
| `(audio-clip-stop track [:quantize q])` | stop the track's clip |
| `(audio-clip-status track)` | `{:clip :requested :applied :armed :pending :loading :applied-beat :anchor-beat :position :sample-rate}` |
| `(audio-track-pitch! track semitones)` | live pitch offset |
| `(audio-clip-preload s)` | decode a source ahead of time |

`q` is `:now`, `:sixteenth`, `:eighth`, `:beat`, `:half`, `:bar` or a
transport label (`"1/16"` … `"1 bar"`); a native launch defaults to `:bar`,
the mixer uses the transport's launch quantize. Stopped, every launch is
immediate (it becomes current). *As built:* `source` is a sample hash (16+
hex digits: `samples/<hash>.wav`), a `samples/…` ref or a path. Clip ids
and launch tokens come from a board in the `AudioSlotRegistry`, so the
natives answer at call time (`audio-clip-ensure` indexes a new clip before
the App applies its create); `:pending` stays true while stopped (the
launch waits for Play).

Mixer and scenes:

- `t.cells` of an audio track are its clips (pattern cells of audio tracks
  are not listed: they never played). A cell's `pid` is the clip id;
  `active` = playing, `queued` = armed, `assigned` = tied to the current
  scene, `banks` = the bank holding the scene of its row (an unplaced
  clip: every bank).
- **Scene ties.** A clip's row never ties it to a scene: a scene plays the
  clip tied to it, one per track, and a clip may be tied to any number of
  scenes. `set-scene-cell` / `launch-track-pattern` on an audio track launch
  the clip and tie the current scene to it; `clear-scene-cell :stop` stops
  the track and unties the current scene; a plain `clear-scene-cell :scene
  n` unties scene n; `delete-track-pattern` deletes the clip. While an
  arrangement pass records, launches and stops leave the ties alone, so
  jamming over a performance keeps the scenes as set up. A tie goes to the
  scene playing at the launch, even with a quantized scene switch pending.
  Ties save as scene rows (`tied_scenes`).
- `switch-pattern` (scene launch) also launches each audio track's clip
  tied to that scene; a track with no clip tied to it stops, and a track no
  scene is tied to at all (Spores' rig, which launches from Lisp) is left
  alone.
- Pads draw the clip's waveform (`seq-sample-waveform`) and its playhead.

### 7.1 Clip View (eseq-asc.10)

Ableton's Clip View for session clips lives in the audio region editor
(`content/ui/audio-clip.lisp`, the lower panel's *piano-roll* buffer on an
audio track). A bound arrangement region (double-click) still wins; with
none bound the editor shows the track's **shown clip**:

1. the last clip launched on the track (any launch: mixer, scene, Lisp,
   Spores) or selected with `(audio-clip-select! track clip)` — kept across
   stops, as Ableton's clip selection is;
2. else none (the Clip View shows nothing to edit).

Clicking a mixer clip cell of an audio track (`launch-track-pattern`)
launches it as before and also shows it: the track's bound region lets go
and the lower panel switches to the editor if it showed something else
(Ableton: clicking a clip opens it).

The host pushes `track.audio-session` = `{:clips :shown :playing}` (each
clip's stored fields in seconds, its waveform key, and whether its source
has decoded) and, per tick, `track.session-position` (the playing clip's
source second, or nil), which the waveform's playhead binds live. The shown
clip's source decodes on its own (the App requests it every frame until
resident or failed); each decoded clip source registers a waveform whose
finest level is 16 frames per bucket (a stem's peaks at one frame per
bucket would cost more than the PCM).

The editor shows the whole source; the marker bar is the loop brace while
the clip loops, else start to end; a looping clip's start marker is a
draggable slice. Warp on/off, Beats / Re-Pitch, sample BPM with ÷2 / ×2,
transpose and gain write back with `audio-clip-set!`. What the editor shows
is the clip, not a launch's overrides (Spores' per-launch `:start`/`:loop`/
`:sample-bpm`): the playhead still shows where the voice is.

Edits reach the sound at once where the engine allows: an `audio-clip-set!`
of a sounding field (start, loop, looping, sample BPM, anchor, warp,
transpose, gain) on the clip a track is playing relaunches it immediately,
legato, with the overrides its launch was made with (so a Spores launch's
own `:sample-bpm` still wins); on the clip that is the track's current
launch while stopped it re-resolves that launch, so Play starts the edit.
A launch still waiting for its boundary keeps what it resolved. Each such
relaunch is a new launch token.

`(audio-clips track)` lists each clip's stored settings (`:sample-bpm`, nil
for the project tempo; `:warp` "beats"/"repitch"/"off"; `:transpose`
`:gain-db` `:start` `:loop` `:looping` `:anchor`), and `audio-clip-set!`
applies its edit to that index at call time, so it reads back in the same
evaluation. `:sample-bpm nil` clears the clip's own tempo.

## 8. Spores port

- The rig's eight tracks are **audio tracks** (`instance-add-owned-track
  :type "audio"`), each with its Utility insert and gain macro as before.
- `play-slot!` eagerly populates one bar-aligned, looping clip per playable
  segment in consecutive clip slots (`audio-clip-create ... :scene <row>`)
  with `:start`, `:loop`, `:anchor`, `:sample-bpm`, and per-downbeat
  `:warp-marker-frames` stored directly on each clip, then launches the
  active segment clip with no timing overrides (sharing one `:from-beat`
  from `audio-clip-clock-beat` across simultaneous stem launches). Identical
  launches are skipped so choosing an option never restarts the other slot
  (eseq-j4q6.39).
- Launches are made whether or not the transport plays: stopped, they become
  current and Play starts them all on its first frame. `on-play-edge!` only
  reapplies gains and pitch.
- Pitch (transpose + key match + tape detune) is `audio-track-pitch!`.
- Card playheads read `(audio-clip-status t)` `:position`.

## 9. `sampler-retarget`

Kept as a small general tool for sampler tracks (it is cheap, tested, and
retargeting a playing sampler voice has uses beyond stems, e.g. a
sample-flipping instrument). Spores no longer uses it; spores-spec §5.3
points here.

## 10. Phasing (beads under `eseq-asc`)

1. `.1` Spec (this document).
2. `.2` Model + store + serialization (v23).
3. `.3` Session voice in the region player: clock, arm/fire, catch-up,
   legato, play-from-top, stop, crossfade, status (unit tests on the node).
4. `.4` Host: decode loader, publish, status board, natives, mixer/scene
   routing (`t.cells` of audio tracks).
5. `.5` Mixer pads: waveform + playhead for audio clips.
6. `.6` Spores on audio tracks + clips; live-audio and kind-view tests.
7. `.7` Undo for clip create/delete/edit (follow-up).
8. `.8` Disk streaming / memory budget for long sources (follow-up).

## 11. Non-goals (rev 1)

Recording into session clips; follow actions; clip envelopes; warp markers
in session clips; dragging samples onto mixer slots (Lisp API and packages
create clips); session → arrangement capture of audio clips.
