# Audio clip waveform sculpting and generational resampling — spec

Status: rev 1 (2026-12-06). Design spec.
Builds on `docs/audio-session-clips-spec.md`, `docs/warp-markers-spec.md`,
`docs/export-bounce-spec.md`, and `docs/sample-provenance-spec.md`.

## 1. Summary & Philosophy

Ableton's Clip View excels at warping, looping, and tempo-locking clips, but
treats the underlying waveform as immutable. Old wave editors like SoundForge
treat the waveform itself as clay — you highlight a slice and reverse it,
apply reverb to one syllable, or Paste-Mix a kick directly onto a vocal — but
lose live looping, non-destructive revision, and tempo warping.

This spec defines a middle ground for session audio clips built around a
**two-scale workflow** and **progressive disclosure**:

1. **Micro-edit surface (Clip View — "Fast Tape on Top, Procedural Stack Underneath"):**
   - The waveform always displays **one unified, post-edit piece of audio** —
     no forced sub-clip boxes or mini-arrangement lanes.
   - Selecting a range and right-clicking (or using hotkeys) lets you sculpt
     the waveform directly: Reverse, Silence, Fade, Gain/Normalize, Paste
     Overwrite, Extract Selection to New Clip Slot, and live-positioned
     **Wet-Stamp Paste-Mix**.
   - Every operation — including prior **Warp** passes — is stored
     non-destructively in an ordered edit stack on the clip. A collapsed
     **Edits** drawer lets you dig back in to tweak, bypass, or delete any
     earlier op (re-evaluating downstream ops automatically), while staying
     out of the way during fast tape-style flow.
2. **Macro generational resampling (Session View):**
   - **Bake Clip → Next Slot** offline-renders a clip (its edit stack plus
     optional Track FX and loop-tail preroll) into a fresh `samples/<hash>.wav`
     clip one slot down, turning Session View columns into a generational
     resampling ladder where prior generations stay intact above as checkpoints.
   - **Resample Group → Click Target Slot** right-clicks a Group header,
     highlights valid audio-track clip slots, and offline-renders $N$ cycles of
     the longest active loop across the group straight into the clicked slot,
     leaving source tracks untouched.

## 2. Current facts this builds on (verified 2026-12-06)

- **Clip storage (`crates/sequencer/src/sequencer/state/audio_clips.rs`):**
  `AudioClip` holds `id`, `name`, `source`, `slot`, `scenes`, `start_frame`,
  `loop_start`, `loop_end`, `looping`, `warp: RegionWarp`, `transpose`,
  `gain_db`. Serialized in `ProjectFile::audio_clips` (`PROJECT_FILE_VERSION
  = 23` in `crates/sequencer/src/project.rs`).
- **Playback seam (`crates/sequencer/src/audio_track/mod.rs`, `session/`):**
  Each audio track's region player reads an immutable `AudioSessionPlayback`
  carrying `Arc<SourcePcm>` (interleaved stereo `Box<[f32]>` + `sample_rate`)
  swapped lock-free from the control thread (`AudioClipRuntime` in
  `crates/sequencer/src/app/audio_clips/mod.rs`). Clip swaps crossfade over
  256 frames (equal-power); starts/stops use `DECLICK_FRAMES` (64 frames).
- **Waveform & Clip View (`content/ui/audio-clip.lisp`,
  `crates/eseqlisp/src/widget_render/waveform.rs`):**
  - `audio-clip.lisp` renders the session clip panel (`session-clip-panel`)
    and waveform (`session-waveform-view`).
  - The waveform draws from `eseqlisp::audio::sample::SampleBuffer` by
    `:registry-key c.sample`, registered during background decode via
    `SampleBuffer::register_coarse` and `SampleBuffer::register_channels_from`.
  - Dragging across the waveform body already sets `audio-clip.range`
    (`:set-range` / `:end-range`) and highlights the selection; clicking sets
    `audio-clip.cursor` (`:set-cursor`).
  - `range-copy` (`audio-clip.lisp:1143`) checks `(>= audio-clip.region 0)`
    and therefore ignores session clip ranges (where `audio-clip.region` is
    `-1`), falling through to `song-region-copy`.
  - Onset/transient detection already runs asynchronously per clip source via
    the audio-track analysis queue and publishes `:onsets` to the waveform.
- **Offline rendering & mixer:**
  - `crates/sequencer/src/bounce/session.rs` and `crates/sequencer/src/audio/offline.rs`
    provide deterministic offline rendering (`OfflineAudioSession`,
    `HeadlessEngine`) for full track/group/bus graphs.
  - `content/ui/mixer.lisp` already defines `group-menu-actions`,
    `audio-clip-context-menu`, and `audio-clip-slot-list`.

## 3. Core Architectural Decisions

### 3.1 Procedural Edit Stack, not flat 1D slices
A clip is **not** modeled as a flat Edit Decision List of non-overlapping
sub-regions. Flat slices break immediately on overlapping audio (`PasteMix`),
reversing regions that already contain layered audio, and any future
selection-scoped processing whose output spills past the selection boundary.

Instead, a clip owns an ordered, non-destructive **edit stack**:

```text
Source File (SourcePcm)
   │
   ▼
History Stack: Vec<ClipEdit>   (Warp, Reverse, PasteMix, Fade, Gain, ...)
   │
   ▼  (evaluated off the audio thread & cached)
rendered_pcm: Arc<SourcePcm>   +   rendered_onsets: Arc<[u32]>
   │
   ▼  (runs LIVE on the audio thread — existing session player unchanged)
Active Top Warp (clip.warp: RegionWarp) + clip.transpose + clip.gain_db
```

### 3.2 Warp-as-an-Op (Auto-Checkpoint)
Every gesture on the Clip View canvas **must act on what the user currently
sees and hears** — the unified post-edit waveform.

If a clip has active warping (e.g., Beats mode with 1/4 preserve, 82% decay,
and 4 yellow warp markers) and the user commits a SoundForge edit (e.g.,
Paste-Mix a kick or Reverse beat 2):

1. **Auto-fold non-identity Warp:** If `clip.warp` is non-identity (see §5.1),
   it is automatically pushed onto `clip.edits` as `ClipEdit::Warp` directly
   before the new edit.
2. **Render combined canvas:** `clip.edits` evaluates
   `Source → Warp₁(Beats 82%) → PasteMix(kick)` into a fresh `rendered_pcm`
   at the clip's canonical render BPM (project BPM at edit time, or source
   native rate if unwarped).
3. **Reset Active Top Warp cleanly:**
   - The old pre-edit yellow warp markers move into `Warp₁` and leave the main
     rail (preventing the split-brain bug where dragging a marker over a pasted
     kick secretly stretches only the vocal underneath).
   - `clip.warp` resets to a **clean, transparent warp** at the render BPM:
     `enabled` preserves whether the clip was warped, `sample_bpm = render_bpm`
     (1:1 ratio, zero stretching), `markers = []`, `decay = 0.0` (pass-through
     sustain).
   - Onset detection re-runs on `rendered_pcm`, so transient pseudo-markers now
     appear above *both* the warped vocal hits and the newly pasted kick.
4. **No junk ops:** Subsequent SoundForge edits made while `clip.warp` is still
   identity do **not** push empty `Warp` ops. A new `Warp` op only folds in if
   the user actually modifies `clip.warp` (adds markers, changes mode/decay,
   changes BPM) *and then* performs another SoundForge edit on top.
5. **Reversible & re-evaluable:**
   - `Cmd+Z` immediately after the edit pops both the edit and the folded
     `Warp₁` back into live `clip.warp`, restoring the original yellow markers
     and sidebar settings identically.
   - Opening the **Edits** drawer and modifying `Warp₁` (e.g. changing Beats
     decay from `82%` → `50%`) re-runs `Warp₁` and all subsequent ops cleanly
     on top of it, hot-swapping the updated `rendered_pcm` into playback.

### 3.3 Unified waveform by default, progressive disclosure for edit history
- The waveform shows the **true summed post-edit audio** with no permanent
  splice boxes dividing the canvas.
- A collapsed **Edits** accordion sits beneath `Warp` in `session-clip-panel`
  with a compact summary count (e.g. `Edits (3)`). When collapsed, the Clip
  View feels like fast tape; when expanded, each op can be inspected, bypassed,
  tweaked, or deleted, and hovering an op highlights its span on the waveform.

### 3.4 Snapshot Slice Clipboard (distinct from whole-clip clipboard)
`AudioClipRuntime::clipboard` currently copies whole `AudioClip` settings for
Session View slot paste (`audio-clip-copy` / `audio-clip-paste`). Waveform
sculpting introduces a separate **Slice Clipboard**:
- Copying a selection (`Cmd+C` or right-click → *Copy Slice*) captures an
  immutable stereo PCM snapshot (`Arc<SourcePcm>` + optional source BPM
  metadata) of **what is currently heard in that range** (post-edit + active
  top warp).
- Pasting (`Paste Mix` or `Paste Overwrite`) stamps an independent snapshot —
  mutating or deleting the original clip never mutates previously pasted
  stamps ("stamp and mutate").
- On commit, the snapshot's PCM is persisted in the existing content-addressed
  sample store (`samples/<hash>.wav`), so project files stay compact and
  self-contained with zero broken external references.

### 3.5 Zero real-time audio-thread DSP expansion
All edit-stack evaluation runs **off the audio thread** (fast synchronous pass
on the control thread for sub-millisecond ops, or off-thread worker for long
warped files), producing an `Arc<SourcePcm>` that swaps into
`AudioTrackSlot::session` through the existing lock-free pointer. The audio
thread continues running only the single Active Top Warp over `rendered_pcm`.

### 3.6 Clear boundary between Clip Edits and Generational Resampling
- **Inside a clip (`clip.edits`):** Non-destructive, re-evaluable recipe
  covering micro-edits (`Warp`, `Reverse`, `PasteMix`, `PasteOverwrite`, fades,
  gain, silence).
- **Across slots (`Bake Clip → Next Slot`, `Resample Group → Target Slot`):**
  Offline print-to-tape producing a brand-new `samples/<hash>.wav` with sample
  provenance (`docs/sample-provenance-spec.md`), capturing full Track FX and
  Group Bus FX chains while preserving the source clip(s) untouched.
  *(Need an effect on just one syllable or drum hit? Extract the selection to a
  clip slot or track, shape it with the full Track FX chain, Bake to next slot,
  and Paste-Mix the result back into your main loop. Dedicated in-clip
  selection FX is intentionally tabled until real usage clarifies the right
  native UI surface — see §9.)*

## 4. Data Model & Serialization

### 4.1 Coordinate system & edge handling

```rust
/// A span in the clip's current timeline at the point this op executes:
/// - Frames when unwarped (native sample rate), or when anchored directly in
///   the rendered buffer's frame space.
/// - Beats when warped, so BPM re-evaluations keep beat-aligned ops locked
///   to musical positions without stretching pasted one-shots.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "unit", rename_all = "snake_case")]
pub enum EditPos {
    Frames { frame: f64 },
    Beats { beat: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditRange {
    pub start: EditPos,
    pub end: EditPos,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeMode {
    /// Short equal-power crossfade (default 3 ms) at edit boundaries.
    #[default]
    MicroFade,
    /// Snap boundaries to nearest zero-crossing within ±5 ms.
    ZeroCross,
    /// Sample-exact hard cut (for intentional clicks/glitches).
    HardCut,
}
```

### 4.2 `ClipEdit` operations

```rust
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipEdit {
    /// Unique per clip, stable across undo/bypass/reorder.
    pub id: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bypassed: bool,
    pub op: ClipEditOp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClipEditOp {
    /// Folded prior Warp stage rendered into a uniform-tempo canvas.
    Warp {
        warp: RegionWarp,
        /// Target BPM the warped canvas was materialized at (project BPM at fold).
        render_bpm: f64,
        /// Original active loop bounds in source frames before folding, used to
        /// preserve loop framing and bound rendering for multi-minute files.
        source_frames: u64,
    },
    Reverse {
        range: EditRange,
        #[serde(default)]
        edge: EdgeMode,
        #[serde(default = "default_xfade_ms")]
        xfade_ms: f32,
    },
    Silence {
        range: EditRange,
        #[serde(default)]
        edge: EdgeMode,
        #[serde(default = "default_xfade_ms")]
        xfade_ms: f32,
    },
    Gain {
        range: EditRange,
        gain_db: f32,
        #[serde(default = "default_xfade_ms")]
        xfade_ms: f32,
    },
    Fade {
        range: EditRange,
        direction: FadeDirection, // In | Out
        /// Curve shape exponent (matches existing `fade_shape` / `fade_curve_power`).
        #[serde(default = "default_fade_curve")]
        curve: f32,
    },
    /// Stamp an immutable audio snapshot onto the canvas at `at`.
    PasteMix {
        at: EditPos,
        /// Content-addressed sample ref ("samples/<hash>.wav").
        slice_source: String,
        #[serde(default)]
        gain_db: f32,
        /// Semitone repitch of the stamped slice (0 = original pitch/speed).
        #[serde(default)]
        transpose: f32,
        #[serde(default)]
        reversed: bool,
        #[serde(default = "default_xfade_ms")]
        fade_in_ms: f32,
        #[serde(default = "default_xfade_ms")]
        fade_out_ms: f32,
    },
    /// Replace `[at, at + slice_len)` with the snapshot (with edge crossfade).
    PasteOverwrite {
        at: EditPos,
        slice_source: String,
        #[serde(default)]
        gain_db: f32,
        #[serde(default)]
        transpose: f32,
        #[serde(default)]
        reversed: bool,
        #[serde(default)]
        edge: EdgeMode,
        #[serde(default = "default_xfade_ms")]
        xfade_ms: f32,
    },
}
```

### 4.3 `AudioClip` & Project File changes

- `AudioClip` gains:
  ```rust
  pub edits: Vec<ClipEdit>,
  pub next_edit_id: u64,
  ```
- `ProjectAudioClip` gains `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub edits: Vec<ClipEdit>`.
- `PROJECT_FILE_VERSION` bumps from **23 → 24** when any saved clip has
  non-empty `edits` (or unconditionally to 24), so older builds never open and
  silently discard clip edits. Loading v23 files defaults `edits` to empty.

## 5. Evaluation Engine & Caching

### 5.1 Identity Warp detection & folding rules

`clip.warp` is considered **identity** (does not need to fold into a
`ClipEdit::Warp` op) when:
- `!warp.enabled`, **OR**
- `warp.markers.is_empty()` **and** `sample_bpm` matches `project_bpm` within
  `1e-3` BPM **and** `anchor_frame == 0` **and**
  (`warp.mode != WarpMode::Beats` || `warp.decay <= 1e-3`).

When a SoundForge edit is committed on a clip whose `clip.warp` is
**non-identity**:
1. Snapshot `old_warp = clip.warp.clone()` and compute `render_bpm = project_bpm`.
2. Push `ClipEditOp::Warp { warp: old_warp, render_bpm, source_frames }` onto
   `clip.edits`.
3. Remap `clip.start_frame`, `clip.loop_start`, and `clip.loop_end` from old
   source frames → new rendered frames via the folded `WarpMap` so the loop
   brace and start flag stay glued to the exact same audio!
4. Reset `clip.warp`:
   - `enabled = true`
   - `sample_bpm = Some(render_bpm as f32)`
   - `anchor_frame = 0` (preserving bar-1 alignment with the remapped grid)
   - `markers.clear()`
   - `decay = 0.0`
5. Push the new SoundForge `ClipEdit` (whose coordinates are in the new
   rendered timeline) onto `clip.edits`.

**Preserving audio outside the loop brace:**
- For normal clip lengths (e.g., warped output ≤ 60 seconds / ~2.88M frames at
  48 kHz), `ClipEditOp::Warp` renders the **entire warped source**, so grayed-out
  audio outside the yellow loop brace remains accessible if the user later
  slides the loop brace.
- For very long stems (> 60 seconds, e.g., full Spores stems), folding crops
  to a bounded window around `[min(start, loop_start), loop_end]` with generous
  margins (e.g., ±8 bars clamped to source bounds) and notifies the user cleanly
  via status toast. This avoids multi-hundred-megabyte memory spikes without
  affecting normal loops.

### 5.2 Deterministic offline evaluator & prefix cache

```rust
pub struct EditEvalContext<'a> {
    pub sample_rate: u32,
    pub project_bpm: f64,
    pub resolve_slice: &'a dyn Fn(&str) -> Option<Arc<SourcePcm>>,
}
```

- **Prefix cache per clip:** `AudioClipRuntime` caches `(op_hash_prefix,
  Arc<SourcePcm>)` per step of `clip.edits` for the currently inspected/edited
  clip.
  - Dragging a live wet-stamp `PasteMix` (changing `at`, `gain_db`, `transpose`,
    or `reversed`) reuses the cached buffer immediately before the stamp and
    runs only the single stamp blend (**< 1 ms** for a 4-bar loop).
- **Sample-rate & pitch handling in `PasteMix` / `PasteOverwrite`:**
  - If `slice_source`'s sample rate differs from the canvas sample rate, or
    `transpose != 0`, resample cleanly with cubic/Hermite interpolation
    (`ratio = (slice_sr / canvas_sr) * 2^(transpose / 12)`).
  - `PasteMix` blends additively (`out[i] += slice[i] * gain * edge_env`) and
    never hard-clips intermediate floats (soft headroom preserved; playback
    mixer/master handles output scaling).

### 5.3 Waveform display, onsets, & live playback handoff

- When `clip.edits` is empty and no staged preview is active, the clip behaves
  100% identically to today (`c.sample = clip_waveform_key(&clip.source)`).
- When `clip.edits` is non-empty (or a staged preview is live):
  - `AudioClipRuntime` stores `rendered_pcm: HashMap<AudioClipId, RenderedClip>`
    (with monotonic `edit_rev`).
  - Registers the rendered stereo buffer in `SampleBuffer` under key
    `clip-edit:<clip_id>:<edit_rev>` (unregistering the previous `edit_rev`),
    and publishes that key as `c.sample`.
  - Runs onset detection on `rendered_pcm` (async on commit; skipped during
    mid-drag wet-stamp scrubbing to keep 60fps instant) and publishes the new
    onsets to both the waveform `:transients` and `SessionSource.onsets`.
  - Publishes the new `Arc<SourcePcm>` to `AudioTrackSlot::session`. When the
    edited clip is currently playing and its frame length / loop mapping did
    not change (e.g., Reverse, Gain, Fade, PasteMix, PasteOverwrite), the audio
    player swaps the buffer **in place with a 256-frame equal-power crossfade
    without restarting the playhead**, so the loop plays continuously without
    stutter.

## 6. Clip View UX & Interactions

### 6.1 Selection, snapping, & Slice Clipboard

- **Copy Slice (`Cmd+C` / `Ctrl+C`):** When Clip View shows a session clip and
  `audio-clip.range` is non-empty, copies that rendered audio slice into the
  Slice Clipboard (fixing the current fall-through to `song-region-copy`).
  When no range is selected, `Cmd+C` falls back to normal clip copy.
- **Snap modes while selecting or dragging a wet stamp:**
  - Default when warped: **Musical Grid**.
  - Hold `Cmd` (macOS) / `Ctrl`: **Freehand (off-grid)** for Burial-style
    micro-timing by eye/ear.
  - Toggle button / `Shift` modifier (or snap menu): **Transient Snap** — snaps
    selection edges and wet-stamp placement directly to detected onsets in the
    canvas waveform.
- **Audition (`Space`):** When transport is stopped and a range is selected in
  a session clip, `Space` auditions just that selection through the preview
  voice (matching arrangement Clip View behavior).

### 6.2 Waveform Right-Click Context Menu

Add `:context-menu` action emission to `waveform.rs` (carrying `:time`,
`:screen-x`, `:screen-y`, and whether the click landed inside the active range
or at a cursor point).

- **When a range is selected:**
  - `Reverse` (`r` when range active)
  - `Fade In` / `Fade Out`
  - `Gain / Normalize…`
  - `Silence` (`Backspace` / `Delete` when range active)
  - ---
  - `Copy Slice` (`Cmd+C`)
  - `Paste Mix` (`Cmd+Shift+V`, enabled when Slice Clipboard is non-empty)
  - `Paste Overwrite` (`Cmd+V`, enabled when Slice Clipboard is non-empty)
  - ---
  - `Extract Selection to New Clip Slot` (saves the selected slice into the
    sample store and creates a fresh clip in the next empty slot of the track)
- **When no range is selected (clicked at cursor):**
  - `Paste Mix at Cursor` (`Cmd+Shift+V`)
  - `Paste Overwrite at Cursor` (`Cmd+V`)

### 6.3 Always-Reserved Waveform Toolbar & Live "Wet-Stamp" Paste-Mix Staging

To guarantee **zero layout shift**, the Clip View reserves a slim 1-row toolbar
above the waveform at all times:
- **Default state (minimal):** Shows snap mode (`Grid` / `Transients` / `Free`)
  and quick selection/bake actions when applicable (kept sparse so the waveform
  dominates).
- **Wet-Stamp Paste-Mix state:** Transforms cleanly into the staging bar.

Triggering **Paste Mix** enters a transient staging state on `audio-clip`
(while the clip can keep looping freely), using standard in-layout `eseq`
widgets (no floating popovers):

1. **Visual overlay (`waveform.rs`):** A new `:stamp-overlay` prop renders a
   translucent tinted band `[start, end)` with subtle left/right bounds, a
   draggable body handle, and a faint ghost silhouette of *just* the pasted
   slice behind the main white **live summed waveform** so you can align quiet
   transients by eye while seeing the combined wave reshape.
2. **Direct manipulation & staging toolbar:**
   - Drag inside the stamp band horizontally to reposition its timing (respects
     Grid / `Cmd`-Freehand / Transient Snap).
   - The reserved 1-row toolbar above the waveform displays:
     - `Gain` (`-36..+12 dB`)
     - `Pitch` (`-24..+24 st`)
     - `Rev` toggle
     - `Fade` (`0..50 ms`)
     - `Stamp` (`Enter`) / `Cancel` (`Esc`)
3. **Commit / Cancel:**
   - Pressing `Enter`, clicking `Stamp`, or **clicking outside the stamp band**
     commits the `ClipEditOp::PasteMix` op (saving its slice snapshot to the
     sample store if not already stored) and returns the toolbar and waveform
     to normal clay mode.
   - Pressing `Esc` discards the staged op and restores the prior buffer.

### 6.4 Collapsible `Edits` Drawer

Placed directly below `session-warp-section` in `session-clip-panel`
(`content/ui/audio-clip.lisp`):

- **Collapsed by default** (`edits-folded: true`). Header shows `Edits` (or
  `Edits (N)` when non-empty).
- **When expanded:** Ordered stack list (chronological, clearly numbered):
  - Each row shows op icon + concise label (e.g. `Warp · Beats 82%`,
    `Paste-Mix · kick`, `Reverse`, `Fade Out`), a **Bypass** dot, and a
    **Delete** (`×`) button.
  - Hovering a row highlights its affected span on the waveform.
  - Clicking a row opens its inline editor:
    - `PasteMix` / `PasteOverwrite`: re-enters wet-stamp staging in place.
    - `Warp`: exposes `Mode`, `Preserve`, `Loop Mode`, `Decay`, `BPM` controls
      inline in the drawer (with live stack re-evaluation).
    - `Gain` / `Fade` / `Reverse` / `Silence`: inline gain/curve/edge controls.
  - Footer actions: `Bake → Next Slot` (with Track FX) and `Bake Dry → Next Slot`.

## 7. Generational Resampling in Session View

### 7.1 Bake Clip → Next Slot

Accessible from:
- Right-click clip pad in Session View (`audio-clip-context-menu` in
  `content/ui/mixer.lisp`) → `Bake to Next Slot` (and `Bake Dry to Next Slot`).
- Clip View panel header / `Edits` drawer → `Bake → Next Slot`.

Behavior:
1. **Length:** One full loop cycle (`loop_end - loop_start` in beats at project
   BPM) when `clip.looping == true`, or full one-shot span when unlooped.
2. **Preroll for seamless loops (default On when looping & With Track FX):**
   Renders **2 cycles** offline through an isolated `OfflineAudioSession`
   containing the track's full FX chain, and captures **cycle 2** — so reverb,
   delay, and saturation tails from the end of cycle 1 wrap seamlessly onto
   beat 1 of the baked clip!
3. **Storage & provenance:** Writes the stereo WAV to the content-addressed
   sample store (`samples/<hash>.wav`) with a provenance record
   (`docs/sample-provenance-spec.md`) citing source clip/sample and FX chain.
4. **Placement:** Inserts a fresh `AudioClip` into the **next empty slot**
   below the source clip on the same audio track (with `name = "<clip> (gen N)"`
   or `"<clip> [bake]"`, `warp.enabled = true`, `sample_bpm = project_bpm`,
   `looping = clip.looping`, `edits = []`). Leaves the original clip intact
   above it.

### 7.2 Resample Group → Click Target Slot

Accessible from right-clicking any Group header (`group-menu-actions` in
`content/ui/mixer.lisp`):

1. **Menu item:** `Resample into Clip…` (with compact inline/submenu cycle
   selector: `1×`, `2×`, `4×` loops; default `1×` with `Preroll tail: On`).
2. **Target-slot pick mode:**
   - Session View enters a crisp, cancelable pick state (`Esc` or right-click
     cancels) with a subtle status banner:
     *"Click any audio track clip slot to resample Group 1 (Esc to cancel)"*.
   - All audio-track clip slots (empty or occupied; clicking an occupied slot
     prompts/replaces cleanly with undo) highlight as valid targets — including
     slots on tracks *inside* the group itself.
3. **Loop-length calculation ($L_{\max}$):**
   - Inspects every unmuted member track of the group that has an active
     playing/selected session clip or active pattern:
     - Audio track clip: its loop length in beats (through `WarpMap` if warped,
       else duration converted at project BPM).
     - Note/sampler/rack track: its active pattern length in beats.
   - `cycle_beats = max(member_loop_beats)` (fallback: 4 beats / 1 bar if no
     member has a defined loop).
   - Total captured span = `N * cycle_beats`.
4. **Offline render:**
   - Spins up an `OfflineAudioSession` / `HeadlessEngine` snapshot of the group
     (unmuted member tracks + their active clips/patterns + member track FX +
     group bus FX, routed through the group bus output tap — ignoring master
     mute/other tracks).
   - Runs on a background worker thread; the target clip slot displays a subtle
     rendering indicator while in flight (typically < 0.5 s for a 4-bar loop).
   - If `Preroll tail` is enabled, renders `1 * cycle_beats` preroll first (so
     reverbs/delays fill the buffer) and captures the following `N * cycle_beats`.
5. **Commit:**
   - Saves rendered stereo PCM to `samples/<hash>.wav` with group-resample
     provenance.
   - Places the new `AudioClip` into the clicked slot (`sample_bpm =
     project_bpm`, `looping = true`, `warp.enabled = true`).
   - **Leaves all member tracks' playback, mute, and solo states completely
     untouched.**

## 8. Phased Implementation Plan & Verification

Each phase ships as an independently useful, testable increment:

### Phase 1 — Edit Stack Foundation, Slice Clipboard, & Basic Tape Ops
- **Backend:** `ClipEdit` / `ClipEditOp` data model (`Warp`, `Reverse`,
  `Silence`, `Gain`, `Fade`, `PasteOverwrite`), `PROJECT_FILE_VERSION = 24`,
  offline evaluator + prefix cache, Warp auto-fold & `Cmd+Z` unfold, Slice
  Clipboard (`App::slice_clipboard`), sample-store persistence for slice
  snapshots, seamless crossfaded live buffer hot-swap, onset re-analysis.
- **UI:** Fix `range-copy` for session clips; add `:context-menu` to
  `waveform.rs`; right-click menu on Clip View selection/cursor; `Extract
  Selection to New Clip Slot`; collapsed `Edits` drawer with bypass/delete and
  historical `Warp` param editing.
- **Verification:**
  - Unit tests for every op (edge crossfades, zero-cross, reverse round-trip,
    Warp auto-fold + loop-brace preservation + `Cmd+Z` unfold, historical
    `Warp #1` decay edit re-evaluating downstream ops, project v23→v24
    save/load round-trip).
  - UI layout tests + `metal_seq capture` PNG inspection of Clip View with
    selection context menu and expanded `Edits` drawer.

### Phase 2 — Live "Wet-Stamp" Paste-Mix
- **Backend:** `ClipEditOp::PasteMix` evaluator (cubic interpolation pitch/rate
  shift, edge fades, additive blend), staged preview host commands
  (`audio-clip-stamp-begin`, `audio-clip-stamp-update`,
  `audio-clip-stamp-commit`, `audio-clip-stamp-cancel`) with prefix-cached
  sub-millisecond updates.
- **UI:** `:stamp-overlay` rendering & horizontal drag in `waveform.rs` (Grid,
  `Cmd`-Freehand, Transient Snap), in-layout staging toolbar (`Gain`, `Pitch`,
  `Rev`, `Fade`, `Stamp`/`Cancel`), re-opening an existing `PasteMix` op from
  the `Edits` drawer.
- **Verification:**
  - Unit tests verifying additive blend, pitch ratio math, beat-anchored BPM
    re-evaluation (pasted one-shot stays un-stretched when project BPM changes),
    and cancel leaving clip untouched.
  - Layout + `metal_seq capture` PNG inspection of active wet-stamp overlay &
    staging toolbar.

### Phase 3 — Generational Resampling in Session View
- **Backend:** `audio-clip-bake` (dry or with Track FX, preroll loop wrap) and
  `group-resample-into-clip` (longest-loop computation across mixed audio +
  note/rack member tracks, offline `OfflineAudioSession` render via group bus
  tap, provenance recording, async worker thread).
- **UI:** `Bake to Next Slot` & `Bake Dry to Next Slot` in clip slot context
  menu & Clip View; `Resample into Clip…` in `group-menu-actions`, target-slot
  highlight/pick mode in `mixer.lisp`, rendering progress indicator on target
  slot.
- **Verification:**
  - Offline render integration tests verifying single-clip bake with FX tail
    wrap and 2-track group resample combining two audio clips (with differing
    loop lengths) into a target slot inside the group while leaving source
    tracks untouched.
  - `metal_seq capture` PNG inspection of target-slot pick mode in Mixer view.

## 9. Deferred / Future Follow-ups

- **Selection-Scoped FX (`ClipEditOp::ApplyFx` with tail spill / loop wrap):**
  Tabled intentionally for rev 1. `eseq` does not have floating anchored
  popovers (only dropdowns and modals), and the combination of *Extract
  Selection to Clip Slot → Track FX → Bake to Next Slot → Paste-Mix* already
  covers the musical workflow cleanly without bolting on an awkward UI
  primitive. Once we've lived with the new system, the right native UI surface
  will emerge naturally, and the `ClipEditOp` enum is already shaped to accept
  an `ApplyFx` variant cleanly.
- **Historical Warp Marker focus-drag mode:** Phase 1 lets you tweak a folded
  `Warp #1` op's `Mode`, `Preserve`, `Loop Mode`, `Decay`, and `BPM` directly
  from the `Edits` drawer. Temporarily switching the top rail into focus mode
  to re-drag `Warp #1`'s historical yellow markers is supported by the data
  model and can be added once real-world usage shows whether it is needed.
- **Drag-from-Session-to-Waveform Paste-Mix:** Dragging any Session View clip
  pad or browser sample directly onto the Clip View waveform to enter
  Wet-Stamp Paste-Mix at the drop point.
- **Arrangement `AudioRegion` parity:** Once proven on session clips, the same
  `ClipEdit` stack and evaluator can attach cleanly to arrangement
  `AudioRegion`s.
