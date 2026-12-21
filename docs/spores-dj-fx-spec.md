# Spores DJ FX: per-card channel strip + FX catalog

Rev 2, 2026-12-18 (rev 2: full DJM inventory, §2.4). Extends `docs/spores-spec.md` (§7 Effects, §7.3 quadrants).

## 0. Why

Bringing a full track in with the stem/full toggle turns Spores into DJing,
and DJing wants effects you can throw onto one channel at a musical moment:
an 1/8 echo with a lot of feedback on the vocals, a phaser on the synths. The
original Spores web app hardcoded every effect. This spec copies the Pioneer DJM
effect workflow onto each card and puts the effects in a **Lisp data catalog**
that Spores, the mixer, macros and (later) the orb quadrants all draw from.

Decisions taken (2026-12-18):

- **Per card**: each card (Rhythm, Vocals, Synths) gets its own Beat FX unit,
  not one shared unit with a channel selector.
- **Color knob replaces the orb's Filter quadrant** as the way to filter a card.
- **Keyboard + mouse** first; MIDI later via the existing `eseq.midi` mapping.
- **FX catalog is core Lisp data**, not Spores-private.
- Customizable orb quadrant macros: deferred, but they will draw from the same
  catalog.

## 1. The DJM model being copied

| DJM part | What it is | Spores equivalent |
| --- | --- | --- |
| Sound Color FX | One bipolar knob per channel; center (detented) = dry; left/right = two characters (Filter: LP ← → HP). A shared PARAMETER knob sets flavor (resonance). | **Color knob** per card (§3.1) |
| Beat FX | Pick an effect; beat division ◀▶ (1/8 … 2 bars) locked to BPM; **LEVEL/DEPTH** knob moves several params along a curated curve (Echo: wet + feedback together); ON/OFF with **trails** (input is cut, tail rings out); X-Pad = hold a division to engage momentarily. | **Beat FX unit** per card (§3.2) |

What makes it work is that the user never touches raw params. Each effect has
at most two knobs, and each knob is a hand-tuned macro over the real params.
eseq already has that primitive: a macro mapped to several targets, each with
its own min/max/curve (`alez.spores.rig/fx-quadrants`, `macro-map-param`).

## 2. The FX catalog (core)

### 2.1 Shape

A new core module (working name `eseq.fx-catalog`, under `content/core/`)
holds entries declared as data:

```lisp
(def-fx :echo
  :label  "Echo"
  :device "Str8 Delay"            ; builtin name or content/effects folder
  :route  :send                   ; :send = trails via a return bus; :insert = in-chain
  :init   (("wet" 1) ("left sync" 1) ("right sync" 1) ("dry" 0))
  :beat   ("left div" "right div") ; params written from the beat division
  :beats  (1/8 1/4 1/2 3/4 1 2)    ; allowed divisions, default first
  :depth  (("feedback" 0.15 0.88 "exp")      ; (param min max curve) …
           (:send       0    1    "exp"))    ; :send = the card's send level
  :param  (("dampening" 0.2 0.9 "linear")))  ; optional second knob

(def-color :filter
  :label  "Filter"
  :device "Filter"
  :left   (("mode" :set 0) ("cutoff" 20000 250 "log-domain"))  ; LP sweep
  :right  (("mode" :set 1) ("cutoff" 20 6000 "log-domain"))    ; HP sweep
  :param  (("resonance" 0.7 4 "linear")))
```

- A **Depth/Param** list uses the same `(target min max curve)` grammar as
  `fx-quadrants`, so one interpreter serves both.
- `:beat` names the params a division writes. The catalog converts the
  division into each device's own enum (`sync div`, `left div`, `lfo div`, …).
- A `def-color` entry is bipolar: knob −1..0 drives `:left`, 0..1 drives
  `:right`, and exactly 0 is dry (the device is disabled at center so it costs
  nothing).

### 2.2 Generic API (usable outside Spores)

- `(fx-apply! entry target)`: puts the entry's device on a track/bus (or
  re-uses one already there), writes `:init`, creates and maps its Depth/Param
  macros. `target` is a track or bus id.
- `(fx-depth! handle v)`, `(fx-param! handle v)`, `(fx-beat! handle div)`,
  `(fx-on! handle bool)`.
- `(fx-entries)` / `(color-entries)` list the catalog for pickers.

Where it pays off outside Spores: a mixer strip "quick FX" button, macro
presets ("map this macro to Echo depth"), and the deferred orb quadrants
(a quadrant becomes "catalog entry + curve").

### 2.3 Extensibility

Entries are ordinary module definitions, so the content-tier ladder applies:
factory entries ship in core, a package can `(export …)` more, and a user's
`init.lisp` can `override` a factory entry's curves. The catalog dedupes by
id with the latest tier winning, the same way other content tiers resolve.

### 2.4 The full DJM inventory

Decision (2026-12-18): copy the whole DJM-900NXS2-class FX section: every
Beat FX type, every Color FX type, X-Pad and FX Frequency. Names below are
generic descriptions; the UI uses our own labels. "BPM" = the device already
has a tempo input (`EffectDescriptor::bpm_param_idx`).

**Beat FX (14)**

| Id | Behaviour | Depth moves | eseq device | Gap |
| --- | --- | --- | --- | --- |
| `:delay` | One repeat at the division | wet | Str8 Delay, low fb | — |
| `:echo` | Decaying repeats | wet + feedback | Str8 Delay | — |
| `:ping-pong` | Repeats alternate L/R | wet + feedback | Str8 Delay (R offset) | verify offset = half division |
| `:spiral` | High-feedback echo; changing the division glides the delay time, so pitch bends | wet + feedback | Space Echo (tape glide) | verify glide on `sync div` change |
| `:reverb` | Reverb | send + decay | Reverb | — |
| `:trans` | Rhythmic cut at the division | cut depth | Spore Gate | division enum → rate |
| `:filter` | Filter sweeps once per division | wet + lfo amt | Filter (LFO sync) | — |
| `:flanger` | One sweep per division | blend + feedback | Phaser-Flanger | — |
| `:phaser` | One sweep per division | blend + spread | Phaser-Flanger | — |
| `:pitch` | Pitch shift, ±1 oct over the knob | shift amount (bipolar, center = 0) | **new** | pitch shifter (granular, reuse Spore Halftime grains) |
| `:slip-roll` | Roll whose length follows the division live | wet | DJ Mixer | — |
| `:roll` | Captures at engage, repeats at the division | wet | DJ Mixer | — |
| `:vinyl-brake` | Turntable stop over the division | brake speed | Slowdown | division → brake length |
| `:helix` | Captures the current sound and keeps it cycling with no decay; Depth blends it over the live signal | wet | **new** (or Str8 Delay fb 1.0 + input gate) | input gate on the delay, or a small dgen effect |

**Color FX (6)**, bipolar, center = dry:

| Id | Left | Right | Devices | Gap |
| --- | --- | --- | --- | --- |
| `:filter` | Low-pass sweep | High-pass sweep | Filter | — |
| `:space` | Reverb, low-passed | Reverb, high-passed | Reverb + Filter | — |
| `:dub-echo` | Echo, low-passed | Echo, high-passed | Space Echo + Filter | — |
| `:sweep` | Gate (tightens) | Band-pass narrowing | Spore Gate + Filter BP | — |
| `:noise` | Filtered noise added, LP | Filtered noise added, HP | **new** | noise generator effect |
| `:crush` | Bit/sample crush | Crush + HP | **new** (or Roar) | bitcrusher (check Roar modes first) |

Each Color entry has one PARAMETER mapping (shared knob): resonance,
reverb size, echo feedback, gate rate, noise level, crush rate.

**Controls copied as-is**

- **Beat ◀ ▶**: steps the entry's allowed divisions (1/16 … 16 beats;
  each entry lists its own).
- **X-Pad**: momentary engage *at* a division. Keyboard: hold g/h/j, then
  digits 1–7 pick the division and engage while held (§3.3).
- **FX Frequency LOW / MID / HI**: the Beat FX only affects the chosen bands;
  the others pass dry. Needs a band-split wrapper around one device:
  3-way Linkwitz–Riley crossover → selected bands through the device, the
  rest dry → sum. This is a Rust built-in hosting a child device, or three
  parallel paths; slice 0 picks one.
- **ON/OFF with trails**, **post-fader**, **shared Color selector + PARAMETER**
  (§3).

Curves are tuned by ear through the live Spores harness
(`spores-live-audio-harness`). The bar: Depth at 1.0 is as extreme as a DJM
gets but never runs away (feedback ≤ ~0.9 except Helix).

## 3. The per-card strip in Spores

### 3.1 Color knob

- One per card, bipolar, default entry `:filter`, starts at 0 (dry).
- One **shared** Color PARAMETER knob (resonance for `:filter`) and one
  shared Color entry choice, as on the DJM; only the bipolar knob is per
  card.
- One `Filter` insert per card bus, placed **after** the orb-driven effects
  and before the bus compressor.
- Replaces the orb Q2 filter targets: `:synths "Filter" "cutoff"` and
  `:vocals "Filter" "cutoff"` leave `fx-quadrants` so two controls never fight
  over one param. The vocals HP 49 Hz stays as a fixed rest value.

### 3.2 Beat FX unit

Per card: effect picker, beat ◀ ▶, Depth knob, ON. No second knob: the
DJM's Beat FX has none, so each entry's Depth curve has to carry the
effect alone. (An entry's `:param` stays in the catalog for non-Spores
users but is not shown on the strip.)

**Position: post-fader.** Like the DJM, the unit is fed *after* the card's
level (including the stem ↔ full crossfade gain) and returns into the master
mix, not back through the card bus. Pulling a card down while its echo
is on leaves the echoes ringing ("echo out").

**Routing by `:route`:**

- `:insert`: one insert slot at the end of the card bus, after the Color
  filter and the bus compressor. ON/OFF
  toggles the device's `enabled`; Depth goes to 0 when off.
- `:send`: one **FX return bus per card** (three new rig buses, grouped with
  their card) holding the send-type device at 100 % wet. The card bus sends
  to it; ON/OFF opens/closes **the send**, so tails ring out (trails). The
  send taps post-compressor/post-level and the return feeds the Mix bus
  directly.

**Switching effect.** Only the selected entry's device exists. Choosing a new
entry swaps the device on that card's insert slot or return bus (§5 slice 0
measures the swap). You pick an effect before you engage it, so a few frames
of rebuild are fine. Swapping while ON drops the old tail; accepted.

**Defaults.** Rhythm `:roll`, Vocals `:echo` 1/8, Synths `:phaser` 1/2. They
can be changed per card, and the choice is saved with the session instance.

### 3.3 Keyboard + mouse

These follow the existing Spores grammar: hold a key, then move the mouse.

| Input | Action |
| --- | --- |
| hold **g / h / j** (rhythm / vocals / synths) | Beat FX **momentary ON** (X-Pad). Release → OFF (trails) |
| … while held, move mouse vertically | Depth |
| … while held, **← / →** | Step beat division |
| **Shift + g/h/j** | Latch ON / OFF |
| hold **b / n / m** + move mouse horizontally | Color knob for that card (bipolar); release keeps the value |
| double-tap **b / n / m** | Color back to center |
| mouse on the card strip | Knobs drag; double-click resets; picker = dropdown; ◀▶ buttons |

g/h/j and b/n/m are unused by `alez.spores` today (f stars a pressed card). Being one row apart, they
read as three columns under the existing z/x/c and q/w/e card keys.

### 3.4 UI

A compact strip at the bottom of each card: `[Color ◐] [Echo ▾] [◀ 1/8 ▶] [Depth ◔] [ON]`.
ON lights in the card color. While Depth is engaged, the orb overlay shows
"Echo 1/8 · 72%" the same way the quadrant readout does. Rendering is checked
with the `render-panel` capture workflow.

## 4. Interactions

- **Orb quadrants** keep their targets minus the Q2 filters. Beat FX and
  Color run after them in the chain, so they stack.
- **Stem ↔ full-track toggle**: the strip sits on the card bus, so it
  follows whatever the card plays, stem or full track.
- **Undo**: knob moves and ON/OFF are performance controls, so they make no
  undo entries (same as the gain macros). Changing an entry or the default
  division is a session edit.
- **MIDI later**: every strip control is a macro, so `eseq.midi` CC mapping
  works with no new code.

## 5. Slices

0. **Measure**: how long a device swap on a live bus takes and whether it
   glitches; the CPU cost of a disabled built-in; whether a send closing to 0 is
   click-free; how to host FX Frequency (wrapper built-in or parallel paths).
1. **Catalog core**: `def-fx` / `def-color`, the target interpreter (shared
   with `fx-quadrants`), `fx-apply!` and friends on any track/bus, plus tests.
2. **Color knob in Spores**: shared selector + PARAMETER, per-card bipolar
   knob, Q2 filter targets removed, b/n/m gesture. Ships with `:filter`.
3. **Beat FX inserts**: picker, beat ◀▶, Depth, ON, f/g/h momentary + latch,
   X-Pad digits.
4. **Send route + trails**: per-card return buses, post-fader, send gating.
5. **Catalog from existing devices** (every row of §2.4 with no gap), tuned
   by ear.
6. **New DSP**: pitch shifter, helix, noise, crush.
7. **FX Frequency** LOW/MID/HI.
8. **Strip UI polish + orb overlay readout.**
9. (Deferred) **Orb quadrants from the catalog**.

## 6. Open questions

Resolved 2026-12-18 by following the DJM: Depth only on the Beat FX strip,
one shared Color parameter knob, Beat FX post-fader into the master mix.

- Later (eseq-j4q6.40.9): DJM **FX Frequency** buttons (LOW / MID / HI) that
  limit Beat FX to bands, e.g. echo only the highs. Needs a band-split
  wrapper around the device (crossover → FX on selected bands → sum).

## 7. As built (rev 3, 2026-12-18)

Built uncommitted: `content/packages/alez.fx/` (`alez.fx.catalog`,
`alez.fx.chain`), `content/packages/alez.spores/src/fx.lisp`, kind wiring,
tests `crates/sequencer/src/ui/host_kinds/tests/spores_dj_fx.rs`.
Measurements: `docs/spores-dj-fx-measurements.md` (eseq-j4q6.40.1).

Changes from §3 forced by what the host does:

- **Strip buses.** A chain holds at most 8 devices (`MAX_CUSTOM_FX`) and the
  rig's card buses use up to 5, so Color + insert Beat FX live on an owned
  `<Card> Strip` bus that the card bus outputs into. Send Beat FX live on an
  owned `<Card> FX` return bus. The rig owns 9 buses and 28 macros.
- **Send gating via a Utility.** A macro on a track→bus send is overwritten by
  the scheduler while playing, and send gains are unsmoothed. Card tracks'
  sends to their return are fixed at 1; a `Utility` first on the return bus
  is the ON/OFF gate (gain −70 → 0 dB, 5 ms smoothed). Consequence: the send
  path is fed pre card bus, so Color and the card compressor do not reach a
  send Beat FX.
- **Color `:both`.** One param follows only one macro, so a param both knob
  sides move (echo level, reverb mix) is driven by |knob| through a fifth
  per-card macro.
- **Swap on select.** Devices are swapped when the entry changes (live next
  audio block). Preloading cannot fit 8 slots.
- **Orb Q2** maps no filter now; projects saved earlier get the stray
  mappings unmapped on reopen.

Known gaps (beads under eseq-j4q6.40):

- Catalog entries that are approximations until DSP lands: `:ping-pong`
  (Str8 Delay has no cross-feedback), `:slip-roll` (DJ Mixer does not
  re-capture on a division change), `:vinyl-brake` (Slowdown never stops),
  `:trans` (Spore Gate lacks 1/8, 1/2, 1+ beat divisions; 18–31 ms UI cost per
  add, as dgen). `:pitch`, `:helix`, Color `:noise` / `:crush` not yet in the
  catalog.
- Swapping or toggling a device that is audibly changing the sound clicks (no
  graph crossfade); gates should ramp before a delete.
- `djfx` config is runtime state: not yet saved with the session.
- Division writes go through `p.base` and leave undo entries.
- Orb readout while an FX is engaged is the mode-hint line only.

On-card strip (built): each card's bottom row is Color knob (bipolar, `·`
recentres) │ BEAT FX dropdown, ◀ division ▶, Depth knob, ON toggle. A
shared "COLOR FX" bar above the cards picks Filter / Space / Dub Echo /
Sweep and sets PARAM. Cards grew 14.2 → 17.4 rows. Orb Q2 is now labelled
"Reverse".

### 7.1 Color FX sound fixes (2026-12-18)

Measured by `spores_dj_fx::audio::every_color_fx_is_audible_through_a_card`
(noise bursts through the Rhythm card, tail energy after each burst):

- Space / Dub Echo first put LP/HP Filters after the effect, on the whole
  signal: the knob mostly filtered the dry mix and the effect sat under it.
  Now one device each, the side colouring only the effect (Reverb `in hi cut`
  / `in lo cut`; Space Echo `treble` / `bass`), |knob| bringing it in on a
  `log` curve. Reverb `mix` is a linear crossfade, so it stays ≤ 45% with
  `wet gain` +18 dB. Full turn: Space tail −2.9 / −14 dB, Dub Echo −9 / −12 dB
  of the dry burst's energy; dry burst within 6.5 dB.
- Filter at centre was not dry: the parked 20 Hz HP with the shared
  resonance rang. Each Filter's `wet` now follows its own side (0 at centre).
- Reverb `decay` is 0..1 (Space PARAM and Beat FX `:reverb` Depth were mapped
  as 30..90 and pinned at max).
