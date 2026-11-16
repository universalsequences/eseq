# Rack Pad Variants — several pads per member track, each a saved parameter set

Status: rev 1, 2026-11-11 — design agreed in conversation, implementation in
progress. Epic `eseq-ldh3` (slices .1–.4, §10).
Related: `docs/drum-rack-v2-spec.md` (pads → member tracks),
`docs/key-locks-spec.md` (per-note locks, the closest existing feature),
`docs/jaki-plock-spec.md` (per-hit named params, which routes reuse).

## 1. Goal

A drum rack today maps each pad to exactly one member track, and every member
has exactly one pad. With trained latent kicks/snares, one instrument covers
hundreds of good sounds; what a kit needs is **many pads that play the same
member track with different saved parameter values** — "808 Clap" on C#1,
"808 Clap · tight" on D4, "808 Clap · long" on D#4.

A **variant pad** is a pad that plays its member track with a set of parameter
values layered over the patch. Everything that already addresses pads (the pad
grid, the armed-rack keyboard, recording, generators routed into the rack)
addresses variants the same way.

## 2. Locked decisions

1. **The data lives on the rack pad, not in the instrument's key locks.** A pad
   fires its member at base pitch, so every pad of one member sounds the same
   note: key locks (looked up by sounding pitch) cannot tell pads apart. And a
   variant belongs to the kit, not to the instrument preset.
2. **Key locks keep working unchanged.** A rack is sometimes just a group with
   a poly synth in it that is armed and played directly; that track's `keys`
   tab and its key locks are untouched.
3. **Precedence, per parameter:** patch default → key lock → **pad variant** →
   step p-lock → mods. A pad is a deliberate choice of sound and beats the
   patch's general per-note setting; a step p-lock is more specific still.
4. **Variants are edited in a new `pads` tab** on the member's instrument
   panel (`synth | mods | keys | pads`), shown only for rack members. It draws
   the rack's pad grid; this member's pads are highlighted, the rest dimmed.
5. **One sequencer row per member track, as now.** A variant is a property of
   a *step*, not a track: pattern length, timebase and every other track
   property stay per member. A step stores which variant it plays; its fill
   colour is the variant's colour, the same colour its pad cell shows.
6. **Steps reference a variant by a stable id, not by note.** Pads move
   (nudge, drag, swap); the step must keep playing the same variant. Editing a
   variant's values changes every step that uses it (reference, not copy).
7. **Generator routes list variants.** Every route menu that can target a
   rack member (Jaki rows, graph/neural sequencers, rack-owned or
   project-owned) lists each variant as its own entry, e.g.
   `2 Latent Kick · D4 tight`. A variant route is the member track plus the
   variant id on each hit.

## 3. Data model

### 3.1 Project

`ProjectRackPad` gains three fields (all `serde(default)`, so old projects
load as plain pads):

```rust
pub struct ProjectRackPad {
    pub pad_note: i32,
    pub member: usize,
    pub role: Option<PadRole>,
    /// 0 = the member's plain pad; 1.. = a variant, unique per member.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub variant: u32,
    /// Display name ("tight"); `None` shows the pad note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Instrument param name -> value, in the param's own units. Empty on a
    /// plain pad.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, f32>,
}
```

`ProjectRackPad` stops being `Copy`.

Invariants (replacing "a member backs at most one pad"):

- Every member has exactly one plain pad (`variant == 0`); it may have any
  number of variant pads (`variant >= 1`).
- `(member, variant)` is unique within a rack. Variant ids are allocated as
  `max(existing for member) + 1` and never reused while a pad holds them.
- `pad_note` stays unique within the rack; the pad-note domain is unchanged.
- Deleting a member deletes all its pads. Removing a variant pad leaves its
  steps pointing at a missing id; they play as the plain pad (§4.3).
- Values are keyed by **param name**, like key-lock presets, so they survive
  param reordering in `dsp.lisp`; a name the instrument no longer has is kept
  but ignored, so swapping back revives it.
- Choke groups stay per pad in the project but are *published per member
  track* (the runtime choke key is per track): a member's choke group is its
  plain pad's. The choke selector on a variant pad edits the plain pad's.

### 3.2 Step

`StepParam::Variant = 12`: default `0` (plain pad), range `0..=255`,
increment `1`. Because it is an ordinary step param it inherits storage,
serialization, undo, copy/paste, the step editor lanes, live printing and
generator `step-param:variant` per-hit params for free. `ResolvedStep` gains
`variant: u32`.

### 3.3 Runtime

`App::publish_rack_choke_runtime` (already the funnel for every rack-topology
and pad edit) also publishes, per member track, its variant table:
`Vec<RackVariantRuntime { track, variant, values: Vec<(String, f32)> }>` into
`SequencerState`. The scheduler snapshot resolves the names against the
track's instrument descriptor at capture into
`SequencerTrackSnapshot::pad_variants: Vec<PadVariantOverlay>`
(`variant`, then `(param_idx, ParamNodeId, value)` triples). Resolving at
capture means an instrument swap re-resolves without a republish.

## 4. Engine

### 4.1 Sequenced hits

`fire_resolved` gets the step's `resolved.variant`. Right after the per-voice
key-lock merge (`key_locked_live_instrument_params`) it applies the overlay
for `(track, variant)` from the scheduler snapshot: every entry whose
`ParamNodeId` still matches the live slot and that has **no valid step
p-lock** on this step is upserted into the voice's params. The voice-param
fingerprint is computed from the merged set, so a voice that last played a
variant is re-dispatched when the next hit is plain. No event-size change.

### 4.2 Live hits

`KeyboardTrigger` gains `variant: u32`. The armed-rack lookup returns
`(track, variant)` for the pad under the key; the live voice path applies the
overlay the same way (no step, so no step-p-lock skip). Roll mode's
`RollCommand::NoteOn` carries the variant too.

### 4.3 Missing variants

A step or hit naming a variant the member has no pad for plays the plain pad.
No error: deleting a variant must never silence a pattern.

### 4.4 Scope

DGen (custom) instruments, samplers (§4.5) and rack-type members' slots.
Effect-chain params are a follow-up (§9).

### 4.5 Samplers

A sampler hit carries its values in `ScheduledSamplerParams` (start, end,
reverse, loop, warp, the slice controls…), not in voice params, so the
variant is layered there (`apply_pad_variant_to_sampler_params`) on every
path: sequenced hits, live pad hits, rack-slot samplers and retrig repeats
(`RetrigTarget::Step` carries the variant). Precedence is the same minus key
locks (samplers have none): patch → pad variant → step p-lock.

- Values are held as the panel shows them (`start`/`end` in percent) and
  converted to stored units when the snapshot resolves them, like a p-lock
  command's value. This applies to every instrument's `%` ratio params.
- A variant that sets `start` or `end` pins that edge the way a step p-lock
  does, so the pad plays its own cut even in slice mode. A variant can also
  set `slice base` to pick a detected slice per pad.

## 5. Recording

A hit from an armed rack on a variant pad writes the note into the member
track as today and sets the step's `Variant` to the pad's id; a plain pad
writes `0`. One step holds one variant: if two variants of the same member
land on the same step, the last hit wins.

## 6. UI

### 6.1 `pads` tab (member instrument panel)

- Shown only when the panel's track is a rack member; `synth | mods | keys`
  are unchanged.
- Draws the rack's pad grid at the rack panel's current page (same paging and
  octave map as the rack panel). This member's pads are bright, other members'
  pads are dimmed and not editable here.
- **Click one of this member's pads** to focus it. With a variant focused,
  turning a knob writes the variant's value instead of the patch default (the
  keys tab's gesture). Locked knobs show the key-lock-style indicator.
  Focusing the plain pad edits the patch as usual.
- **Click an empty cell** to create a new variant of this member on that
  note, seeded empty (it sounds like the plain pad until a knob is turned).
- Focused-variant header: name field, colour chip, "clear values", "delete
  variant".
- A clicked pad auditions the member with that variant.

### 6.2 Rack panel

- Variant pad cells show the member name plus the variant name (or note) and
  the variant colour.
- Double-clicking a pad selects the member track and opens its `pads` tab with
  that pad focused, so the pads never disappear.

### 6.3 Sequencer

- Step fill colour = variant colour (`VARIANT_PALETTE[variant % 6]`), shared
  with the pad cell. Plain steps look as they do now. A step's own p-locks
  keep their usual marker on top.
- The step editor lists a **Variant** lane with the variant's name.
- With a variant focused in the `pads` tab, toggling a step on paints that
  variant onto it.

### 6.4 Sampler panel

The Sampler header shows `pads` on a rack member (`synth | mods | pads`).
With a variant pad focused, the waveform shows that pad's start/end and
dragging the range writes them to the variant ("this pad plays this cut");
the knobs, toggles and dropdowns write the variant too. Focusing the plain
pad edits the patch as usual.

## 7. Routing from generators

- **Track list:** the kinds API exposes each rack member's variants
  (`t.variants`: id, note, name). Route menus append one entry per variant
  after the member: `2 Latent Kick · D4 tight` (`· D4` when unnamed).
- **Jaki:** a row stores `:variant` beside `:route`. Emission adds
  `"step-param:variant" v` to the hit's `:params` (jaki-plock-spec §3), which
  the scheduler already folds into the hit's step fields at landing. A row's
  own `(plock "step-param:variant" …)` still wins, so a row can sequence
  variants per hit.
- **Graph / neural sequencers:** node routes gain an optional `route_variant`
  stamped onto the node's emissions the same way.
- Labels round-trip by text like today's route menus; a pick maps back to
  `(track, variant)`.

## 8. Kits

Kit export/import carries pads verbatim, so variants, names and values travel
with no extra format work; an old kit loads as plain pads.

## 9. Follow-ups (not v1)

- Effect-chain params per variant (instrument params only in v1).
- Turning a key lock into a pad variant ("spread key locks onto pads").
- Variant morphing / interpolation between two variants.

## 10. Slices

1. **Model + engine:** pad fields + invariants + load repair, `StepParam::Variant`,
   runtime publish, snapshot resolution, sequenced + live overlay, tests.
2. **Host commands:** add/remove/rename variant, set/clear a variant value,
   variant-aware armed-rack routing and recording, undo.
3. **`pads` tab + rack panel + step colouring/paint.**
4. **Routes:** kinds API `variants`, Jaki `:variant`, graph `route_variant`,
   route labels.

## 11. Chop to pads — lay a sampler's slices out as variant pads

Added 2026-11-16, design agreed in conversation. Epic `eseq-ldh3` children
(§11.9).

### 11.1 Goal

Automate the manual flow "focus a variant pad, drag start/end, focus the next
pad, drag start/end": one gesture cuts a rack-member sampler's sample into
chops and creates one variant pad per chop. This is the SP-404 "chop, assign
to pads" move. A 4×4 pad page is the bank.

### 11.2 Locked decisions

1. **Chops are frozen `start`/`end` values on ordinary variant pads.** Nothing
   references a slice index and the sampler does not need to be in slice mode
   afterwards (the lay leaves the member in classic mode). A variant that sets
   `start`/`end` already pins its own cut (§4.5), so every chop is trimmable
   by dragging its range in the `pads` tab, and turning `sens` later moves
   nothing.
2. **The plain pad is untouched.** It keeps playing the patch (the whole
   sample or the patch's own range). Every chop is a variant (`variant >= 1`).
3. **Never overwrite a pad.** Chops flow into empty pad notes in ascending
   order from a chosen start pad, skipping occupied notes.
4. **Chops remember that they are chops**, so laying again *re-chops* instead
   of adding (§11.5).
5. **One undo step** per lay or re-chop, including the mono change (§11.4).

### 11.3 Data model

`ProjectRackPad` gains one field:

```rust
/// 1-based ordinal of this pad within its member's chop layout; `None` on a
/// hand-made variant and on the plain pad.
#[serde(default, skip_serializing_if = "Option::is_none")]
pub chop: Option<u16>,
```

A sampler holds one sample, so a member has at most one chop layout and
`(member, chop)` is unique within a rack. No sample hash is stored: swapping
the member's sample leaves the chop pads playing the same percentages of the
new sample, and a re-chop fixes them.

A chop pad's `values` hold `start` and `end` in the panel's units (percent,
§4.5). Chop *k* ends where chop *k+1* starts; the last mapped chop ends at the
next slice boundary (or the end of the sample), not at the end of the file.

### 11.4 The modal

Opened from the **chop to pads** button under the sampler's waveform (shown
on a rack member, in classic and slice mode) and, in classic mode, from the
waveform's context menu, **"Chop to Pads…"**. Slice mode has no context menu:
an `:on-right-click` on the waveform's box takes the click away from the
waveform, which is how a right-click deletes a slice marker.

- **Source**
  - *Transients*: the sampler's own slice table (`SliceTable::slice_starts`,
    manual marker edits included).
  - *Equal*: `count` equal pieces of the sample. Needs no analysis.
- **Which** (Transients only)
  - *First*: the first `count` slices at the modal's `sens`. `sens` starts at
    the patch's value and is adjustable in the modal without writing the
    patch.
  - *From selected*: the same, starting at the slice picked in the sampler
    panel when the modal opened (offered only when one is picked).
  - *Best*: the whole sample cut at its `count` best transients: the
    sensitivity ranking taken as far as the count allows, so `sens` is
    hidden. (Sensitivity already activates onsets best-first, so "strongest
    N" is "the sens that yields N".)
- **Count**: 1–32 chops. Default 16 on a first lay, the existing chop count
  on a re-chop. Readout: "23 slices → 16 mapped".
- **Pad grid**: the rack's pad page. Pads the lay leaves alone are dimmed;
  the pads it would create or rewrite are highlighted and numbered 1…N; chop
  pads a re-chop would delete are marked ×. Clicking an empty pad moves the
  start pad. Default start pad: the first note of the plain pad's page (of
  the first chop pad's page on a re-chop); occupied notes are skipped. Chops
  that do not fit on the page continue upwards; the readout says how many
  are on other pages. *One octave* caps the count at 12.
- **Chop strip**: the sample left to right, one numbered block per mapped
  chop, gaps where it is not mapped.
- **Audition**: clicking a highlighted pad or a strip block plays that chop
  dry through the preview player (`audio::preview::play_region`), so nothing
  is created before Lay.
- **Mono** toggle, default on: sets the member's voice mode to mono so
  chops cut each other. (Mono is the choke for variants of one member; no new
  choke mechanism.)
- **Lay** (**Re-chop** on a re-chop) commits; Esc cancels and leaves nothing
  behind.

The host cuts and plans (`chop_to_pads.rs`: every control change sends
`chop-to-pads-preview`, answered with the chops and `plan_chop_layout`'s
pads), so the grid shows exactly what the commit does.

On commit: variants are created (ids allocated per §3.1, never reusing a
deleted id), named `1`…`N`, the `pads` tab opens and chop 1 is focused.

Not built yet (`eseq-ldh3.16`): the real waveform in the modal with
hover-linked pads, auditioning from the armed computer keyboard and through
the member's chain, arming the rack on commit, and the `pads` tab's "unlink"
button (the `unlink-pad-chop` command exists; the kinds API does not expose
`chop` yet).

### 11.5 Re-chop

When the member already has chop pads the modal opens in re-chop mode: the
existing chop pads are the highlighted ones and the button reads **Re-chop**.

- Chop *k* keeps its pad note, variant id, name and every value other than
  `start`/`end`; only `start`/`end` are rewritten. Steps therefore keep
  playing "chop k", now with the new cut. Hand trims of `start`/`end` are
  overwritten, which is the point of re-chopping.
- More chops than before: the extra ones are new variants on the next empty
  notes.
- Fewer chops than before: surplus chop pads are deleted; the modal states
  the count before commit ("3 pads removed"). Steps that used them play the
  plain pad (§4.3).
- Hand-made variants (`chop: None`) are never touched.
- `unlink-pad-chop` clears `chop`, turning the pad into a hand-made variant
  a re-chop will skip (no button yet, §11.4).

### 11.6 Chops to pattern

A second checkbox in the modal, default off: **Write pattern**. On commit it
also writes the member track's current pattern so the chops replay the sample
in its original order and timing: one step per mapped chop at the chop's
start time under the sampler's `bpm`, `StepParam::Variant` set, `Delay`
carrying the off-grid remainder, duration to the next chop. Pattern length
grows to cover the mapped span. It replaces the member's existing steps (the
modal warns when the pattern is not empty) and is part of the same undo step.

Two chops that land on one step: the later one wins (§5), and the modal
reports how many were dropped so the user can raise the step resolution.

### 11.7 Tap to mark

With the sampler in slice mode and the sample auditioning, a key press adds a
slice marker at the playhead (`:add-slice` with the playhead frame). Feeds the
*Transients* source through the existing manual-edit overlay; no new model.

### 11.8 Not in this section

- Rack-panel double-click → `pads` tab with that pad focused is §6.2, tracked
  in `eseq-ldh3.8`.
- A shared colour family for one chop layout waits on the pad-colour work in
  `eseq-ldh3.7`; until then chop pads take the usual per-variant colour.
- Piano roll showing a variant member's variants as rows instead of notes:
  separate idea bead.
- Sub-chopping one pad's range onto further pads.

### 11.9 Slices

1. **Model + host command** (built): `chop` field, invariants, load repair;
   `chop-to-pads` (lay and re-chop) taking explicit chop boundaries, start
   pad and mono flag; one undo step; tests.
2. **Modal** (built): button and context-menu entry, transient source with
   live `sens`, count / which / start-pad preview, audition, post-commit
   focus.
3. **Equal-divide source** (built).
4. **Chops to pattern.**
5. **Tap to mark.**
6. **Modal polish** (`eseq-ldh3.16`, §11.4 "Not built yet").
