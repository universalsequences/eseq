# Audio Tracks — DAW Parity Mini-Spec

Status: draft, 2026-11-30. Companion to `docs/audio-tracks-spec.md` (which
delivered Phases 1–2: placed audio, stereo lanes, fades/crossfades, clip editor,
region FX p-locks, and hardware recording).

This spec defines the next milestone: closing the gap between "waveforms on a
timeline" and a solid 90s-DAW audio workflow (Pro Tools / Cubase Audio / Logic /
early Ableton), anchored on four core capabilities plus the editing, utility,
and recording basics that make them usable day to day:

1. **Warp** (reusing the sampler's `beats_warp` + `warp_grid` + `AnalysisService`)
2. **Reverse** (non-destructive)
3. **Bounce Track / Group to Audio** (synth tracks, racks, and group buses → audio track)
4. **Consolidate / Merge Clips** (selected regions or time span → one new clip)
5. **90s-DAW timeline editing, clip utilities, and recording polish**

---

## 1. Summary of decisions

1. **Reverse is non-destructive.** `AudioRegion::reversed: bool` flips playback
   direction inside the region's window instead of baking a new WAV file. It is
   instant, zero-disk-cost, and works cleanly with trim, split, loop, fades,
   and warp. Consolidate bakes it into a new source when desired.
2. **Warp reuses `instruments::beats_warp` and `instruments::warp_grid` — no
   second time-stretcher.** v1 supports **Re-Pitch** (tempo-locked speed ratio,
   stateless) and **Beats** (`BeatsWarp` + uniform/transient-snapped grid via
   `AnalysisService` BPM/onsets). Because `BeatsWarp` is stateful across frames,
   `RegionPlayerState` holds a small fixed-size warp state (current voice +
   crossfade voice) reset on region transition, seek, or loop wrap — zero audio-
   thread allocations.
3. **Consolidate renders in-process from `AudioTrackPlayback`.** Merging clips
   on an audio track does not need the `audiograph` or a subprocess: a worker
   thread drives the same `AudioTrackPlayback` sample renderer (gain, fades,
   crossfades, pitch, reverse, warp, gaps as silence) into a new float32 WAV in
   `AppPaths::audio_dir()`, registers an `AudioSourceMeta`, and replaces the
   spanned regions in one undo step.
4. **Bounce Track / Group to Audio reuses the isolated `export-worker`
   subprocess.** Because the C `audiograph` is process-global
   (`bounce/worker.rs`), bouncing a synth track, rack, or group bus cannot run
   inside the interactive process. We extend `ExportOptions` / `PreparedExport`
   with a `BounceTarget` (`Master | Track(TrackId) | Group(GroupId)`) that taps
   the target's post-FX/post-fader `pdc_id` node (the same tap point
   `install_stem_taps` already uses in `bounce/session.rs`), writes the result
   into the audio store, and places an `AudioRegion` on a new audio track.
5. **Clip utilities stay non-destructive wherever possible.** Polarity invert
   (`Ø`) and channel mode (`Stereo | Mono | Left | Right | Swap`) live on
   `AudioRegion` and apply per frame in `PlaybackRegion`. **Normalize** scans
   peak amplitude over the region's active span and sets `gain_db` directly —
   no extra WAV files.
6. **Wire up what the backend already has before inventing new machinery.**
   `audio-region-move` already supports `:track` and `:copy`; `AudioRegion::muted`
   already exists in Rust and timeline dimming; `symphonia` is already a
   dependency. Close those UI/plumbing gaps first.
7. **Keep arrangement-wide systems in their own specs.** Continuous automation
   lanes, tempo maps, arrangement markers/locators, and disk streaming affect
   every track kind and belong in separate specs (§8), not bolted onto audio
   regions alone.

---

## 2. Data model additions

In `crates/sequencer/src/sequencer/state/audio_regions.rs`:

```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelMode {
    #[default]
    Stereo,
    Mono,       // (L + R) * 0.5 to both
    Left,       // L to both
    Right,      // R to both
    Swap,       // (R, L)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WarpMode {
    #[default]
    Beats,
    Repitch,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegionWarp {
    pub enabled: bool,
    #[serde(default)]
    pub mode: WarpMode,
    /// Detected or user-edited native tempo of the source (20..400 BPM).
    pub sample_bpm: f32,
    /// Source frame aligned to a downbeat (from AnalysisService or user nudge).
    #[serde(default)]
    pub anchor_frame: f64,
    /// Beats mode preserve division (warp_grid::PRESERVE_*).
    #[serde(default = "default_preserve")]
    pub preserve: i32,
    /// Beats mode tail fill (beats_warp::FILL_OFF | FILL_LOOP | FILL_PINGPONG).
    #[serde(default = "default_fill")]
    pub fill: i32,
    /// Beats mode per-segment decay (0.0..1.0).
    #[serde(default)]
    pub decay: f32,
}
```

Fields added to `AudioRegion` (all `#[serde(default, skip_serializing_if = ...)]`
so existing projects load unchanged):

```rust
pub name: Option<String>,        // overrides AudioSourceMeta::name when set
pub reversed: bool,
pub polarity_invert: bool,
pub channel_mode: ChannelMode,
pub warp: Option<RegionWarp>,
```

And on `AudioSourceMeta` (optional cached analysis, or computed lazily into a
runtime cache keyed by `meta.file`):

- `AnalysisService` (`crates/sequencer/src/analysis.rs`) already produces
  `AnalysisResult { bpm, bpm_confidence, onsets_frames, downbeat_frame }`.
- When a source is imported or loaded for a warped region, enqueue it on
  `App::sample_analysis` keyed by source file (or a dedicated analysis key) so
  `onsets_frames`, `bpm`, and `downbeat_frame` are available to `PlaybackRegion`
  as `Arc<[u32]>` without blocking the UI or audio thread.

### Pre-existing bug to fix alongside this

In `App::audio_region_resize` (`crates/sequencer/src/app/audio_tracks/mod.rs:472`),
left-edge trimming computes:

```rust
let shift_frames = (start_beat - region.start_beat) * spb * rate as f64;
```

missing `* region.speed()` (and later, warp/reverse mapping). Fix this by
routing left-edge trim through a single shared source-position mapper on
`AudioRegion` used by `tail_at`, `audio_region_resize`, `audio_region_set_window`,
and `PlaybackRegion` so trim, split, and playback can never disagree.

---

## 3. Warp & Reverse

### 3.1 Non-destructive Reverse

A region spans `[source_offset, source_end)` in source frames (or `[loop_start,
loop_end)` when looping). Let `span_frames` be the source frames covered by the
region's timeline length (or loop window).

- **Forward (`reversed = false`)**: elapsed source frames `e` reads
  `source_offset + e` (folded into `[loop_start, loop_end)` if looping).
- **Reversed (`reversed = true`)**: elapsed source frames `e` reads from the end
  of the window backward: `window_end - e` (folded backward into `[loop_start,
  loop_end)` if looping).
- **Split (`Cmd+E`) & left-trim**: both parts keep `reversed = true`, with the
  head keeping the upper sub-window and the tail taking the lower sub-window so
  splitting a reversed clip produces the exact same waveform and audio.
- **Crossfades**: `seconds_before_start` / `seconds_after_end` measure available
  handle material in the *playback direction* (after `window_end` for pre-roll
  into a reversed region; before `source_offset` for post-roll out of one).
- **Visuals**: `timeline` waveform content and the clip editor's `waveform`
  widget accept `:reversed true` and mirror peak reads / playhead motion across
  the active span.

### 3.2 Warp playback

Two warp modes, matching `instruments/sampler.rs`:

- **Re-Pitch (`WarpMode::Repitch`)**:
  - Tempo-locked speed: `step = playback_ratio(src_sr, host_sr) * (project_bpm / sample_bpm) * transpose_ratio`.
  - Stateless; `PlaybackRegion::voice_at` works identically to warp-off, except
    region timeline length stays locked in **beats** when project BPM changes
    (instead of shrinking/growing against the source).
- **Beats (`WarpMode::Beats`)**:
  - Uses `instruments::beats_warp::BeatsWarp` directly.
  - `target_ratio = project_bpm / sample_bpm`; `read_step = playback_ratio * transpose_ratio`
    (so `transpose` shifts pitch independently of tempo in Beats mode!).
  - Segment boundaries come from `warp_grid::next_segment_boundary(pos, anchor,
    sample_bpm, src_sr, preserve, &onsets)`.
  - `RegionPlayerState` holds two inline `BeatsWarp` instances (current region +
    crossfade partner) plus the `region_id` / expected beat they track. On region
    change, seek, loop wrap, or stale state, `BeatsWarp::reset(...)` re-anchors
    to the exact source frame for `beat` without allocating.
  - Reversed + Beats warp: `BeatsWarp` runs over a mirrored frame-read adapter
    (reading `window_end - frame`), keeping all boundary crossfade logic intact.
- **Tempo-locked beat span**:
  - When Warp is enabled on a region, its source span maps to musical beats via
    `sample_bpm`: changing `transport.bpm` preserves `start_beat`/`end_beat` and
    stretches playback to fit; changing `sample_bpm` (including `÷2` / `×2`
    buttons for half/double-time detection fixes) scales the region's musical
    duration accordingly.

### 3.3 Clip editor UI (`content/ui/audio-clip.lisp`)

Replace the two disabled placeholders (`audio-clip-warp`, `audio-clip-reverse`):

- **Reverse** toggle button (`R` shortcut when clip editor focused, also in
  timeline context menu).
- **Warp** toggle button. When active, reveal a compact warp control row in the
  clip panel:
  - **Mode**: `Beats` | `Re-Pitch`
  - **Seg. BPM**: editable number picker (seeded from `AnalysisService`) +
    `÷2` / `×2` buttons
  - When mode = `Beats`:
    - **Preserve**: `Transients` | `1 Bar` | `1/2` | `1/4` | `1/8` | `1/16` | `1/32`
    - **Fill**: `Off` | `Loop` | `Ping-Pong`
    - **Decay**: `0..100%` knob/picker
- **Timeline edge stretch (nice-to-have in same slice)**: dragging a warped
  region's edge with a modifier (e.g. `Shift+drag` on edge) adjusts `sample_bpm`
  proportionally to time-stretch the clip visually to the grid.

*Planned follow-up (P8, after uniform Warp ships in P3):* explicit draggable
warp markers on the clip-editor waveform (a piecewise-linear `(beat, frame)`
table on `RegionWarp`, overriding uniform `sample_bpm` so loose live recordings
can be quantized/aligned beat-by-beat). Keeping `RegionWarp` behind a small
beat→frame mapping helper from day one avoids reworking playback when markers
arrive.

---

## 4. Consolidate / Merge Audio Clips (`Cmd+J`)

**User action:** Select 2+ audio regions on an audio track (via Shift+click) or
sweep a time selection covering 1+ audio regions (including gaps/silence) and
run **Consolidate** (`Cmd+J` or context menu).

### Pipeline

1. **Snapshot inputs on the control thread** (instant, non-blocking):
   - Resolve the target `(track, start_beat, end_beat)` from either the time
     selection or the bounding span `[min(start), max(end)]` of selected regions.
   - Build a standalone `AudioTrackPlayback` for that track at current `bpm` and
     `host_rate` (same builder as `sync_audio_track_playback`, clipped to the
     selection).
   - Refuse if any referenced source in the span is offline (same rule as
     bounce — never silently bake missing audio).
2. **Render offline on a background worker thread**:
   - Step a fresh `RegionPlayerState` across `[start_beat, end_beat)` in
     `ENGINE_BLOCK_FRAMES` blocks using the exact production `render_block`
     logic (so fades, crossfades, clip gain, pitch, polarity, channel mode,
     reverse, warp, and silent gaps render bit-for-bit identically to playback).
   - Write stereo 32-bit float WAV bytes into `AppPaths::audio_dir()` via
     `store_audio_bytes` (content-addressed `<sha256>.wav`).
3. **Commit on the control thread** (polled on the frame tick like recording
   takes):
   - Register `AudioSourceMeta` (name: `<track> consolidated` or `<first clip> [merged]`)
     and insert decoded PCM + waveform peaks into `AudioTrackRuntime`.
   - In one `edit_arrangement("Consolidate audio", ...)` step:
     - `occlude_audio_span(track, start_beat, end_beat, spb)`
     - insert one clean `AudioRegion` spanning `[start_beat, end_beat)` with
       neutral gain/fades/reverse/warp (since all of those are now baked).
   - Full undo restores the original regions (their sources remain untouched in
     the audio store).

Note on region FX p-locks: Consolidate operates **pre-FX** (clip audio only,
matching Ableton `Cmd+J` and Pro Tools Consolidate). If any region in the span
had FX p-locks, either warn or clear them on the merged clip; baking track FX is
what **Bounce to Audio** (§5) is for.

---

## 5. Bounce Track / Group to Audio

**User action:** Right-click a synth/sampler/rack track header, a group bus
header, or a time selection and choose:
- **Bounce Track to Audio** (or **Bounce Group to Audio**)
- **Bounce Selection to Audio** (when a time region is active, otherwise uses
  the track/group's occupied arrangement span or loop brace)

Options in a compact confirmation popover (or defaults with one click):
- **Range**: Selection / Track or group content / Entire arrangement
- **Tail**: default `2.0 s` (reverb/delay ring-out; extends the resulting audio
  region past the selection end, or trims cleanly to the selection if `0 s`)
- **Include**:
  - **Defaults to pre-aux-sends** (return buses are excluded by default so
    re-routing the bounced audio track to shared reverb/delay sends doesn't
    double them up; an optional "Include Aux Sends" toggle can be added later).
  - **Track bounce** (including a track inside a group): Post-FX by default
    (`track_node_ids[i].pdc_id`: instrument + track's own FX chain + track
    pan/fader — **never** the enclosing group's FX chain), or Pre-FX (raw
    instrument output).
  - **Group bounce**: Always **post-group-FX** (`bus_node_ids[b].pdc_id`) —
    captures all audible member tracks (with their own instruments, track FX,
    and levels) summed through the **group bus's full FX chain** and group
    fader/pan.
- **After bounce**: Keep source active | Mute source track/group (classic
  "freeze / bounce-in-place" workflow)

### Architecture (reusing `bounce/`)

The interactive app cannot construct a second `LiveGraph` in-process. Reuse the
existing `export-worker` subprocess pipeline (`crates/sequencer/src/bounce/`):

1. **Extend `ExportOptions` & `export-worker` CLI** with:
   ```rust
   pub enum BounceTarget {
       Master,
       Track { id: TrackId, pre_fx: bool },
       /// Taps the group bus post-FX / post-fader (`pdc_id`), capturing all
       /// member tracks summed through the group's full effect chain.
       Group { id: GroupId },
   }
   ```
2. **Tap the target in `PreparedExport`** (`crates/sequencer/src/bounce/session.rs`):
   - `install_stem_taps` already taps the exact post-FX/post-fader `pdc_id`
     node for every track (`track_node_ids[i].pdc_id`) and every group bus
     (`bus_node_ids[b].pdc_id`, which sits downstream of `merge_id -> bus FX
     chain -> gate_id -> volume_id`).
   - Add a lightweight `AudioCaptureTap` node (same `NodeVTable` pattern as
     `StemMeter`, writing L/R frames into a `Vec<f32>` buffer instead of
     computing RMS) connected to the target's `pdc_id` (or `voice_sum` for
     track `pre_fx`).
   - Still render the full graph (so sidechains, modulators, MIDI FX routing,
     and group member buses behave identically to live playback — no broken
     solo-in-place edge cases!), and write the *tap's* output to the destination
     WAV rather than the master output. If the target track or group itself is
     muted in the live project, unmute only the target's output gate in the
     worker's cloned snapshot so bouncing a muted track/group doesn't silently
     render zeros (while still respecting muted *member* tracks inside a group).
   - `BouncePlan` already handles PDC prefix trimming, beat-range alignment, and
     tail rendering cleanly.
3. **Commit into the live project** when `ExportJob` finishes:
   - Import the rendered WAV into `AppPaths::audio_dir()` (content-addressed),
     decode into `AudioTrackRuntime`, create a new audio track directly below
     the bounced track or group (named `<Source> (Audio)`), and place the
     `AudioRegion` at `start_beat` in one undoable step.
   - **Routing for the new audio track:**
     - **Bounced group:** created **outside** the group (routed to the group's
       parent / Master) so the group's baked FX chain is never applied twice.
     - **Bounced track inside a group:** created **inside the same group**
       (routed to the group bus) so the bounced audio continues feeding the
       group's FX chain identically to the original track.
   - If "Mute source" was selected, mute the source track or group bus in the
     same action (non-destructive, trivially reversible).

---

## 6. Timeline Editing & 90s Clip Utilities

### 6.1 Timeline gestures (`content/ui/arrangement.lisp` + `timeline.rs`)

| Feature | Interaction | Notes |
|---|---|---|
| **Cross-track drag** | Drag region vertically onto another audio lane | `audio-region-move` already accepts `:track`; extend `audio-move-ghost` / `audio-move-finish` to track target lane (reject non-audio lanes) |
| **Duplicate-drag** | `Opt/Alt` + drag region | Pass `:copy true` to `audio-region-move` (already implemented in Rust!) |
| **Snap bypass** | Hold `Cmd` while dragging/resizing (or toolbar Snap toggle) | Add `:snap-bypass` / modifier check in `timeline.rs` so audio edits can land freely off-grid |
| **Slip edit** | `Opt+Cmd` + drag inside region | New `App::audio_region_slip(id, delta_beats, live)` shifts `source_offset` while keeping `start_beat` / `end_beat` fixed (clamped to `[0, source_end]`) |
| **Clip mute** | `0` key (or context menu) on selected region(s) | Calls existing `audio-region-set :muted` across selection |
| **Nudge** | `,` / `.` (or `Alt+Left/Right`) | Moves selected region(s) by current grid step (or 10 ms with snap off) |
| **Visual clip gain** | Automatic on timeline waveform | Pass `:gain` (linear multiplier from `gain_db`) in `:content` so waveform height reflects clip gain |
| **Direct Finder drop** | Drop `.wav/.aiff/.flac/.mp3` from OS onto an audio lane | Route `BackendEvent::FileDrop` in `event_loop.rs` to hit-test an audio lane before falling back to the sample-library import modal |

### 6.2 Right-click context menu on audio lanes & regions

Enable `:on-right-click` for audio lanes in `arrangement.lisp`:
- **On a region**: Mute (`0`), Split at Cursor (`Cmd+E`), Duplicate (`Cmd+D`),
  Consolidate (`Cmd+J`), Reverse (`R`), Normalize (to `-0.3 dBFS`), Polarity
  Invert (`Ø`), Channel Mode (`Stereo / Mono / Left / Right / Swap`), Rename,
  Bounce Track to Audio, Delete (`Backspace`).
- **On empty audio lane**: Paste (`Cmd+V`), Insert Audio File… (OS file picker).

### 6.3 Clip utilities & non-WAV import

- **Normalize**: `App::audio_region_normalize(ids, target_db)` scans the active
  source span of each region in `AudioTrackRuntime::pcm` and sets `gain_db =
  (target_db - peak_db).clamp(-60.0, 24.0)` in one undo step.
- **Polarity & Channel Mode**: applied in `PlaybackRegion::voice_at` right after
  `read_stereo_at` (before gain/fades) — negligible CPU cost, reflected in
  consolidate and bounce automatically.
- **Clip editor standalone audition**: Play button + `Space` (when clip editor
  waveform is focused) triggers the existing `audio/preview.rs` voice on the
  bound region's active window (or swept `:range`), with clip gain / pitch /
  reverse applied.
- **Non-WAV import**: Switch `import_audio_file` (`app/audio_tracks/mod.rs`)
  from WAV-only `decode_wav_bytes` to `symphonia`-backed decode (already used in
  sample import), writing canonical 32-bit float WAV into `AppPaths::audio_dir()`.

---

## 7. Recording Polish & Internal Resampling

1. **Count-in (1 / 2 / 4 bars)**: Transport setting (`count_in_bars: u8`). When
   pressing Record from stopped, run the metronome for `N` bars before
   `begin_song_capture_take` and transport playback begin.
2. **Auto-punch in / out**: Optional punch range (defaults to loop brace when
   punch-in/out toggles are armed) so playback runs before/after the range while
   `begin_audio_takes` / `finish_audio_takes` engage strictly inside it.
3. **True tape-style `MonitorMode::Auto`**: While armed and playing back, mute
   live input monitoring whenever the audio track has an unmuted region sounding
   at the current beat unless the track is actively recording (punched in).
4. **Internal routing as audio track input ("Resampling")**:
   - Extend `AudioTrackInput` from hardware-only to:
     ```rust
     pub enum InputSourceSpec {
         Hardware { device: String, left: u16, right: Option<u16> },
         Track { track: TrackId },
         Group { group: GroupId },
         Master,
     }
     ```
   - Internal sources tap the target node's post-fader output inside the audio
     graph into an `InputRing` (reusing the exact same `InputRing` + `TakeWriter`
     + live red waveform preview path already built for hardware recording!).
   - Feedback guard: refuse selecting the audio track itself or a downstream bus
     containing it (cycle check).
5. **Loop recording & take stacks / comping (later slice)**:
   - When recording crosses `loop_range.end`, split takes per pass into an
     `AudioTakeLane` stack under the region so the user can pick/swipe-comp
     between takes instead of overwriting linearly.

---

## 8. Adjacent Arrangement-Wide Specs (Explicitly Separate)

These are real 90s-DAW pillars exposed by audio tracks, but they span synth,
rack, bus, and audio tracks alike and deserve their own focused specs:

- **Continuous automation lanes** (volume, pan, sends, FX parameters with
  breakpoints/curves, alongside existing per-region p-locks).
- **Arrangement markers / locators** (named jump points on the ruler) and
  **tempo / time-signature track**.
- **Global audio store usage index & GC (deferred to the end):** Keep the single
  global content-addressed `AppPaths::audio_dir()` (`audio/<sha256>.wav`) store
  — **no per-project audio folders**. Add a lightweight index tracking which
  projects reference which audio hashes (updated on save), enabling both safe
  deferred GC and cross-project sample exploration later.
- **Async decode & disk streaming** for long stems / multi-track recordings.

---

## 9. Suggested Implementation Order

| Slice | Scope | Why here |
|---|---|---|
| **P1 — Quick-win editing & bugfix** | Fix `audio_region_resize` speed bug; wire cross-track drag, Alt-drag copy, clip mute (`0`), snap bypass (`Cmd`), slip edit, right-click clip menu, clip rename, visual clip-gain scaling | Highest immediate UX lift; half the Rust plumbing already exists |
| **P2 — Non-destructive Reverse & Clip Utilities** | `reversed`, `polarity_invert`, `channel_mode`, Normalize, clip-editor standalone audition, `symphonia` import + direct Finder drop | Small, self-contained, immediately makes clip editor & audio menu feel real |
| **P3 — Warp (Re-Pitch + Beats)** | `RegionWarp`, `AnalysisService` wiring for audio sources, stateful `BeatsWarp` in `RegionPlayerState`, clip-editor Warp controls (uniform `sample_bpm` + transient-snapped grid) | Delivers the biggest missing audio-track capability using existing DSP |
| **P4 — Consolidate (`Cmd+J`)** | Offline in-process `AudioTrackPlayback` render worker → content-addressed WAV → single-undo region replacement | Natural companion right after Reverse + Warp + fades are all in `PlaybackRegion` |
| **P5 — Bounce Track / Group to Audio** | `BounceTarget` + `AudioCaptureTap` in `export-worker` → new audio track (outside group for group bounce, inside group for member track bounce) + optional mute source | Unlocks CPU relief and audio resampling of synth tracks & group buses |
| **P6 — Recording polish & Internal Resampling** | Count-in, auto-punch, true Auto monitor, internal Track/Group/Master `InputRing` tap | Completes live tracking & real-time resampling workflows |
| **P7 — Loop recording & take comping** | Per-pass take stacks + comp lanes | Builds cleanly on P6 once punch/count-in are solid |
| **P8 — Draggable warp markers** | Piecewise-linear `(beat, frame)` warp markers on the clip-editor waveform | Needed for aligning loose live takes; builds directly on P3's warp engine |
| **P9 — Global audio store usage index & GC** | Track `(audio_hash -> project)` references for cross-project exploration and safe GC | Low priority until after core workflows are shipping |

---

## 10. Settled Decisions Log

1. **Bounce sends & group boundaries:** Pre-aux-sends by default. Bouncing a
   group always bakes the group bus's FX chain (new audio track lands outside
   the group). Bouncing a track inside a group bakes *only* that track's own FX
   chain — not the group's — and places the new audio track inside the same
   group so it still runs through the group FX.
2. **Global audio store over per-project folders:** No per-project audio
   folders; keep the global content-addressed store and add a project-usage
   index later (P9) for both GC and cross-project sample exploration.
3. **Draggable warp markers:** Definitely in scope, scheduled as P8 so P3 ships
   uniform `sample_bpm` + transient-snapped `BeatsWarp` first.
