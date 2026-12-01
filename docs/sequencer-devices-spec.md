# Sequencer Devices: Pre-Instrument Modular Sequencers

Status: rev 1, 2026-12-01.

## 1. Motivation & Goal

Today a track can be driven externally by a separate pure-modulator track via mixer cables into `ext1..4` (`docs/mod-input-roles-spec.md`). That works, but has four structural frictions that keep it from feeling like an Autechre-style channel strip:

1. **Setup overhead**: creating a separate track, wiring mixer cables, opening `mods`, assigning `ext1..4` roles, and setting `mod-steps`.
2. **Clamped 0..1 signaling**: because mixer cables pass through `mod_in_clip` (`0..1`), pitch has to be packed as `0.5 + st/48` and duration as `2^(8v - 4)`.
3. **1-block latency**: cross-track `mod_trigger` inspects graph outputs after `render_chunk` and fires on block `N+1` (512 samples ≈ 10.7 ms), which flams against step-sequenced hits in `play` mode and lags behind step tracks.
4. **Not recallable as a Sound**: the sequencer does not travel inside a saved Instrument Rack / Sound preset (`ProjectSoundPreset`).

**Goal:** Give every track an ordered, chainable **Sequencer Stage** ahead of its instrument / rack:

```text
[ step seq / kind-seq / live keys ]
        │
        ▼
[ SEQ DEVICE 1 ] ─▶ [ SEQ DEVICE 2 ] ─▶ ... ─▶ [ INSTRUMENT / RACK ] ─▶ [ FX ... ]
```

- Dropping a sequencer device onto a track/rack **auto-wires** its outputs via first-class `@role` annotations (`trigger`, `gate`, `velocity`, `duration`, `note`, `mod`) using unclamped native units (semitones for `note`, steps for `duration`).
- Runs with **0-block latency** in a Pre-Dispatch Sequencer Stage on the audio thread — including across chained sequencers and continuous `@role mod` outputs.
- Step p-locks on sequencer device parameters apply **sample-accurately** via block sub-slicing.
- Travels inside `ProjectSoundPreset` (and pattern/scene snapshots), so loading a Sound / Instrument Rack recalls a complete self-playing `[SEQ] -> [RACK] -> [FX]` strip immediately.
- Keeps the stage seam event-oriented (`TrackEventStream`) so future polyphonic / control-logic devices (chord sequencers, `eseqlisp` scripts) plug into the exact same chain alongside DGenLisp signal devices.

---

## 2. DGenLisp `@role` Output Contract (`dgen-audio` + `eseq`)

### 2.1 Syntax in `dgen-audio` (`~/code/swift/dgen`)

Extend `(out ...)` in `LispEvaluator.swift` and `ManifestModOutput` in `Manifest.swift` to accept an optional `@role <name>` attribute whenever `@modulator <slot>` is present:

```lisp
(out trig_pulse 1 @modulator 1 @name trig @role trigger)
(out vel_sh     2 @modulator 2 @name vel  @role velocity)
(out note_st    3 @modulator 3 @name note @role note)
(out dur_steps  4 @modulator 4 @name dur  @role duration)
(out lorenz_x   5 @modulator 5 @name x    @role mod)
```

Validation rules in `LispEvaluator.swift`:
- `@role` without `@modulator` is a compile error (`@role requires @modulator on out`).
- Allowed values: `"trigger"`, `"gate"`, `"velocity"`, `"duration"`, `"note"`, `"mod"`. Any other value is a compile error listing valid roles.
- When omitted, `ManifestModOutput.role` is `nil` (omitted from JSON) and `eseq` interprets it as `ModOutputRole::Mod`.

In `eseq` (`crates/sequencer/src/lisp_host/dgen/dgen_manifest.rs`):
```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DGenModOutputRole {
    #[default]
    Mod,
    Trigger,
    Gate,
    Velocity,
    Duration,
    Note,
}
```
`DGenModOutput` gains `pub role: DGenModOutputRole`.

### 2.2 Native Units (No 0..1 Cable Clamping)

Sequencer device outputs are read directly from the device's output buffers inside the Pre-Dispatch Sequencer Stage — they do **not** pass through `mod_in_clip`:

| `@role` | Native unit & semantics |
|---|---|
| `trigger` | Schmitt rising edge (`>= 0.5` after `< 0.25`). Fires a note at the exact edge sample. |
| `gate` | Schmitt rising edge (`>= 0.5`) fires a note-on; falling edge (`< 0.25`) emits a `GateOff` for the voice(s) opened by that gate. |
| `velocity` | Sample-and-held at trigger/gate rising edge, clamped `0.0..=1.0`. |
| `note` | Raw **semitones** (`f32`) sampled at the rising edge. Default combine mode is **Add** to the latched step transpose (`latched.transpose + value`, which equals `value` when unlatched); per-output routing allows **Replace**. Flows straight through the track's FTS / microtonal `TrackTuning` in `fire_resolved`. |
| `duration` | Raw **steps** (`f32`) sampled at the rising edge, safety-clamped `0.0625..=64.0`. Ignored when the note is driven by `@role gate`. |
| `mod` | Continuous audio-rate modulation signal. Clamped at the destination `mod_in_clip` (or Rack Macro `0..1`) when routed there. |

### 2.3 Device Input Contract

A DGenLisp sequencer device uses the standard 9-input DGenLisp instrument contract:
- `in 1` (`gate`): `1.0` while the incoming step/live note gate is high, `0.0` otherwise.
- `in 2` (`pitch`): incoming note pitch in Hz (held from the most recent incoming event; defaults to track root / C4 if unlatched).
- `in 3` (`velocity`): incoming velocity `0..1` (held from most recent incoming event; default `1.0`).
- `in 4` (`trigger`): single-sample `1.0` impulse at every incoming step / kind-seq / live trigger `frame_offset` (even in Transform/Latch mode).
- `in 5` (`clock`): sample-accurate `0..1` bar-phase ramp derived from transport beats (or local BPM clock during stopped live audition).
- `in 6..9` (`mod1..4`): fed from the track's external mixer cables `ext1..4` (previous block's `mod_in_clip` capture, so external tracks can modulate this track's sequencer).

---

## 3. Data Model, Chaining & Routing

### 3.1 Sequencer Slot & Chain

Every track holds an ordered chain `sequencers: Vec<SequencerSlot>` (empty by default). The runtime/data model is an enum over device kinds so future event/control-logic devices (chord sequencers, `eseqlisp` transforms) share the exact same chain:

```rust
pub enum SequencerDeviceKind {
    /// Compiled DGenLisp DSP patch (single persistent mono instance).
    DGen {
        name: String, // saved instrument/sequencer name
    },
    // Future: Event / Control-Logic (e.g. Chord, LispScript)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SequencerChainMode {
    /// Incoming events excite the device & update the latch, and are consumed;
    /// only the device's emitted triggers continue downstream.
    /// Default when the device declares a `trigger` or `gate` output.
    #[default]
    Transform,
    /// Incoming events pass through downstream AND excite the device;
    /// device triggers merge into the stream sorted by frame_offset.
    Layer,
    /// Incoming events pass through untouched while still exciting the device;
    /// only continuous mod outputs act. Default when no trigger/gate output exists.
    ModOnly,
    /// Slot is bypassed (no excitation, no triggers, mod outputs zeroed).
    Bypass,
}
```

### 3.2 Per-Output Routing (Auto-Wired + Overridable)

Each `@modulator` output of a DGenLisp sequencer slot gets a `SequencerOutputRoute`:

```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteCombineMode {
    #[default]
    Add,
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SequencerOutputTarget {
    Off,
    Trigger,
    Gate,
    Velocity,
    Duration,
    Note { #[serde(default)] mode: NoteCombineMode },
    /// Routes continuous modulation into track mod lane 0..3 (`mod1..4`).
    ModLane { lane: u8 },
    /// Routes continuous modulation into Rack Macro 0..7.
    RackMacro { macro_id: u8 },
}
```

**Auto-wiring rules on load:**
- `@role trigger` → `Trigger`
- `@role gate` → `Gate`
- `@role velocity` → `Velocity`
- `@role duration` → `Duration`
- `@role note` → `Note { mode: Add }`
- `@role mod` (or omitted) → sequentially assigned to free `ModLane { lane: 0..3 }`, then `Off` if more than 4 mod outputs exist.
- Default slot `mode`: `Transform` if any output routes to `Trigger` or `Gate`; otherwise `ModOnly`.

Any binding can be reassigned in the slot's output-routing UI popover (stored in `SequencerSlot::output_routes`), and the overrides travel with the pattern and Sound preset.

### 3.3 Params, P-Locks & Rack Macros

Each `SequencerSlot` owns an `EffectSlotSnapshot` (built from the compiled DGenLisp `DGenManifest` descriptor, exactly like custom instruments and custom effects):
- Full per-step parameter locks (`plocks`)
- Live knob tweaking, recording, undo/redo, scene/pattern snapshots
- Rack Macro binding via `ProjectRackMacroTarget::SequencerParam { seq_slot: usize, param: String, param_index: usize }` (and matching runtime `RackMacroTarget::SequencerParam`)

### 3.4 Persistence

- `ProjectPattern` gains `sequencer_slots: Vec<Vec<ProjectSequencerSlot>>` (parallel to `effect_slots`, omitted when all tracks have empty chains).
- `ProjectSoundPreset` gains `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub sequencers: Vec<ProjectSequencerSlot>` (alongside `track`, `rack`, `voice`).
- Saving a track or Instrument Rack as a Sound captures its sequencer chain, parameter defaults, chain modes, and output routes. Recalling that Sound onto any track restores the full `[SEQ] -> [RACK] -> [FX]` strip.

---

## 4. Zero-Block-Latency Audio Engine Design

### 4.1 Pre-Dispatch Sequencer Stage in `audio/callback.rs`

Inside `render_audio_block`:

```text
1. Snapshot refresh, transport/clock compute, pool sync, live_params
2. Drain keyboard_rx → classify live key events (note-on / note-off / pressure)
3. begin_mod_trigger_block + collect_due_countdown_events + drain_scheduled_events
4. ──▶ run_sequencer_stage(data, num_tracks, nframes, block_start_sample, transport_playing) ──▶
5. dispatch_block_events_until (dispatches final BlockEvents at exact frame_offsets)
6. render_chunk (audio graph renders instruments/racks/FX reading block-N mod buffers)
7. detect_mod_triggers (cross-track ext1..4 cables)
```

### 4.2 Per-Track Execution Inside `run_sequencer_stage`

For each track with a non-empty, non-bypassed sequencer chain:

1. **Active check (transport & live audition):**
   - If `transport_playing`: active = `true`. Clock uses exact transport beat/bar phase (`host_transport_clock`).
   - If `!transport_playing`:
     - If one or more live keyboard notes are held on this track: active = `true`. Clock advances a per-track local audition phase at current `bpm` (`beats += nframes / (sample_rate * 60 / bpm)`), reset to `0.0` on the first key-on from idle.
     - If no live keys are held: active = `false`. Sequencer does not emit triggers; its published mod buffers are zeroed; any open gate-mode note from live audition receives its `GateOff`.
   - On transport start (rising `playing`) or pattern/mod reset: reset each sequencer slot's DSP memory (preserving param values and tensor init data), clear Schmitt states, and clear latches.

2. **Extract incoming `TrackEventStream` for block `N`:**
   - Partition this track's incoming `BlockEvent`s (scheduled `ResolvedTrigger` / `NetworkTrigger`, live keyboard note-ons/offs, and `SequencerParams` p-lock events) out of `data.block_events`.
   - Maintain a per-track `SequencerLatch` (same `Arc<ScheduledEvent>` pattern as `ModTriggerRuntime`, plus live-note latch payload when auditioning from keyboard).

3. **Run slots in chain order (`slot 0 .. slot K-1`):**
   For each DGenLisp slot:
   - **Build block-`N` input buffers** (pre-allocated fixed-size `[f32; MAX_BLOCK_FRAMES]` scratch arrays on `AudioCallbackData`, zero heap allocations):
     - `in[0]` (`gate`), `in[1]` (`pitch`), `in[2]` (`velocity`), `in[3]` (`trigger`): filled sample-accurately from the current `TrackEventStream`'s events (`frame_offset`), updating held pitch/velocity/gate state across samples.
     - `in[4]` (`clock`): sample-accurate `0..1` bar phase ramp.
     - `in[5..9]` (`mod1..4`): copied from the track's external `mod_in_clip` lane buffer (previous block) or upstream mod lane if chained.
   - **Sample-exact p-lock sub-slicing:**
     - Collect sorted unique `frame_offset`s within `0..nframes` where a step carries p-locks (or Rack Macro updates) for this sequencer slot.
     - For each contiguous sub-slice `[start, end)`:
       1. Apply any p-lock / macro param updates scheduled at `start` directly into the slot's DSP `memory` (via the param's `cell_id`).
       2. Invoke `(slot.process_fn)(in_ptrs_at(start), out_ptrs_at(start), (end - start) as i32, memory, ctx)`!
     - Because DGenLisp `process_fn` operates cleanly on arbitrary sub-block frame counts `1..=max_frames`, a p-lock on step 5 takes effect on the **exact sample** step 5 fires.
   - **Extract emitted events from output buffers (`0..nframes`):**
     - Run persistent Schmitt edge detection (`>= 0.5` rise, `< 0.25` re-arm) on outputs routed to `Trigger` or `Gate`.
     - At each rising edge frame `f`:
       - Update the latch with any incoming event at `<= f` first (so a coinciding step latches before the sequencer pulse fires!).
       - Sample any `Velocity`, `Duration`, and `Note` outputs at frame `f`.
       - Emit a `SeqTrigger` event at `frame_offset = f` carrying the sampled overrides (raw semitones + `Add`/`Replace`, raw steps, velocity, and whether gate-controlled).
     - At each falling edge of a `Gate` output at frame `f`: emit a `SeqGateOff` event at `frame_offset = f`.
   - **Combine with incoming stream per `SequencerChainMode`:**
     - `Transform`: outgoing stream = emitted events only.
     - `Layer`: outgoing stream = incoming events merged with emitted events (sorted by `frame_offset`).
     - `ModOnly` / `Bypass`: outgoing stream = incoming events unchanged.
   - **Accumulate continuous mod outputs:**
     - For outputs routed to `ModLane { lane }`: add/write the block-`N` output slice into the track's `seq_mod_buffers[lane]` (for the zero-latency graph source node).
     - For outputs routed to `RackMacro { macro_id }`: sample (or block-average / end-of-block / event-edge sample) and feed into rack macro modulation for block `N`.

4. **Re-insert final `TrackEventStream` into `data.block_events`:**
   - Emitted `SeqTrigger` / `SeqGateOff` events enter `data.block_events` at their exact `frame_offset` in block `N`.
   - `dispatch_block_events_until` fires them through the exact same `fire_resolved` / rack routing / choke-group / voice-allocation pipeline as scheduled notes — with **0-block latency**.

### 4.3 Zero-Latency Continuous Mod Bridge into the Audio Graph

Every track already owns four `mod_in_clip` nodes (`instruments/track_modulator/mod.rs`) whose `MOD_IN_CLIP_STATE_PUBLISH` cell encodes `(track, lane)`. Rather than adding extra graph nodes per track, we add a symmetric callback-to-graph mailbox (`instruments/seq_mod_lanes.rs`, mirroring `mod_trigger_lanes.rs`):
- Before `render_chunk`, `run_sequencer_stage` publishes block `N`'s pre-computed `seq_mod_buffers[lane][0..nframes]` into `seq_mod_lanes` (or marks the lane inactive when no sequencer mod targets it).
- During `render_chunk`, `mod_in_clip_process`:
  1. Reads external mixer cable input (`ext_val`, or `0.0` when `inputs_silent()`).
  2. Publishes `ext_val` to `mod_trigger_lanes` (so cross-track `ext1..4` cables feeding the sequencer's own `in 6..9` never self-feedback with the sequencer's output).
  3. If `seq_mod_lanes` is active for `(track, lane)`, adds `seq_val` for sample `i` and clamps `(ext_val + seq_val).clamp(0.0, 1.0)` into the clip output (bypassing the `inputs_silent()` early return when `seq_mod_lanes` is active).
- Every existing custom DGenLisp instrument, sampler voice, and rack slot automatically receives the sequencer's audio-rate modulation on `mod1..4` in **block `N`**, sample-aligned with the triggers, and the mixer port indicator lights up automatically.

### 4.4 Real-Time & Thread-Safety Guarantees

- Compiled sequencer DSP instances (`DGenSequencerRuntime`: `process_fn`, `memory: Vec<f32>`, `manifest`, `lib_keepalive`) are built on the control/UI thread and swapped into the audio thread via a lock-free handoff ring (outgoing runtimes dropped on the reclaimer thread — never freed on the audio callback thread).
- All per-block scratch buffers and per-track event staging vectors are pre-allocated on `AudioCallbackData` (`ArrayVec` / fixed-capacity slices) — zero heap allocations in `render_audio_block`.

---

## 5. UI Design (Integrated with the Instrument Rack)

In `content/ui/effects/instrument-panel.lisp`, a Rack track already separates its Rack interior from Track FX via `rack-slot-track-fx-divider`:

```text
┌─ Rack Container (left of track-fx divider) ───────────────────────────────────┐
│ [Rail: Seq | Macros | Slots | Chain]                                          │
│   │ [Seq Device(s) Panel] │ [Macro Bank] │ [Slot List] │ [Instrument] [SlotFX]│
└───────────────────────────────────────────────────────────────────────────────┘ │ [Track FX...]
```

- **Feels like part of the Rack**:
  - The Rack's vertical icon rail (`rack-panel-view-toolbar`) gains a **Seq** tab button (with an active indicator when the track has sequencer devices).
  - The Sequencer Device panel(s) render inside `rack-instrument-panel-row` immediately to the **left** of the Instrument card, sharing `:instrument-panel-bg`, matching header chrome, and sitting to the left of `rack-slot-track-fx-divider`.
  - On non-rack single-instrument tracks, adding a sequencer renders the exact same Sequencer Device panel flush-left of the Instrument panel with a shared connector border.
- **Sequencer Device card contents**:
  - **Header**: power/bypass dot, device name, chain mode pill (`Transform` / `Layer` / `Mod` / `Bypass`), **Routes** popover button (`trig → Trigger`, `note → Note (+step)`, `mod1 → Mod 1`, each reassignable via dropdown), actions menu (`Swap`, `Open Code/Patcher`, `Add Sequencer`, `Remove`).
  - **Body**: renders the device's `@param` controls via the exact same custom-UI / auto-grid widget pipeline used by custom instruments and effects (so custom `ui.lisp`, probes/oscilloscopes, p-lock highlights, and Rack Macro mapping arming work out of the box!).
- **Adding devices**:
  - Drag-and-drop a pure-modulator/sequencer instrument onto the Rack's Seq drop zone or click `+ Seq` in the rack rail / header menu.
  - Also supports live editing in the existing DGenLisp code editor & patcher.

---

## 6. Phased Implementation Plan

1. **Slice 1 — `@role` in `dgen-audio` & `eseq` (`DGenManifest`)**
   - Add `@role` parsing/validation on `(out ... @modulator ...)` and `role: String?` on `ManifestModOutput` in `~/code/swift/dgen`, with Swift tests.
   - Add `DGenModOutputRole` to `DGenModOutput` in `eseq` (`dgen_manifest.rs`), with Rust tests verifying both JSON parsing and real DGenLisp compilation (via `ESEQ_DGENLISP_TOOL`).
2. **Slice 2 — Sequencer Device Data Model, Persistence & Host Commands**
   - `SequencerSlot`, `SequencerChainMode`, `SequencerOutputTarget`, `NoteCombineMode`, `ProjectSequencerSlot` in `sequencer` state, `SchedulerSnapshot`, `ProjectPattern`, and `ProjectSoundPreset`.
   - `RackMacroTarget::SequencerParam`.
   - `App` / `GraphController` lifecycle (add/remove/swap/reorder/mode/route/param/p-lock sequencer slots) + undo + Lisp/host commands.
   - Unit/integration tests for serialization round-trips (project + Sound preset) and auto-wiring defaults.
3. **Slice 3 — Zero-Latency Pre-Dispatch Sequencer Stage & Audio Graph Mod Bridge**
   - Lock-free `DGenSequencerRuntime` handoff to audio thread.
   - Pre-Dispatch Sequencer Stage in `audio/callback.rs`: input buffer synthesis, sample-exact p-lock sub-slicing, Schmitt `trigger`/`gate` detection, unclamped `note`/`duration`/`velocity`, chaining (`Transform`/`Layer`/`ModOnly`/`Bypass`), transport stop/start reset, and live keyboard audition.
   - Zero-latency `seq_mod_source` graph nodes feeding `track_nodes.mod_in_clip_ids`.
   - Deterministic audio-thread tests proving: 0-block latency against step triggers, sample-exact p-lock sub-slicing, unclamped semitone `note` + FTS quantization, 2-slot chaining, continuous `@role mod` alignment, and live keyboard audition while stopped.
4. **Slice 4 — Rack-Integrated UI, Starter Devices & Visual Verification**
   - Rack rail **Seq** toggle, Sequencer Device card + output-routing popover + param/p-lock/macro UI in `content/ui/effects/`.
   - 3 starter DGenLisp sequencer devices (e.g. Ratchet, Clock-Burst, Lorenz Chaos) under `content/instruments/` (or `content/sequencers/`).
   - Layout + visual capture verification (`metal_seq capture`).
5. **Follow-up (separate bead)** — Instruments browser filter for pure-modulator / sequencer devices.
