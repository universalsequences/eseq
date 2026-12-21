# Spores DJ FX: slice 0 measurements (eseq-j4q6.40.1)

Measured 2026-12-18 for `docs/spores-dj-fx-spec.md` §5 slice 0. Everything
below comes from the real audio callback (`sequencer::audio::HeadlessPump`)
driven between UI frames, plus code reading. File:line refs are against the
working tree of that date.

**Harness:** `crates/sequencer/src/ui/host_kinds/tests/dj_fx_measure.rs`
(ignored test `dj_fx_measure_swap_cpu_and_send_gating`). A two-sine
generator node (110 Hz + 330 Hz, peak 0.45) feeds a bus; a tap records the
bus after FX and fader (`BusNodeIds::pdc_id`). Host commands go through the
production dispatch (`Harness::command`), audio renders in 512-frame blocks
at 44.1 kHz, transport playing.

```sh
cargo nextest run -p sequencer --run-ignored only --no-capture -E 'test(dj_fx_measure)'
# optimized numbers (section 2):
cargo nextest run --cargo-profile fast -p sequencer --run-ignored only --no-capture -E 'test(dj_fx_measure)'
# sections 1–2 skipped:
DJFX_ONLY_SEND=1 cargo nextest run -p sequencer --run-ignored only --no-capture -E 'test(dj_fx_measure)'
```

**Click score.** This is the peak |second difference| of the mono output
within 4096 samples of the edit. On their own the generator's sines peak at
**0.0004**. A level step of size *a* scores about *a*. The tables give the
spike next to the steady value before and after the edit. Anything above
~0.01 against a 0.0004 baseline is an audible click. Spikes of 0.1–0.5 on a
0.45-peak signal are hard clicks.

## Answers in short

| # | Question | Answer |
| --- | --- | --- |
| 1 | Swap latency | The host command runs inside the UI frame and the graph edit lands at the **next audio block** (0 extra UI frames, ≤ 11.6 ms). UI-thread cost is **0.07–0.35 ms** for Rust built-ins and **18–31 ms** for the dgen Spore Gate, every add (fast profile: 17.7–18.8 ms). |
| 1 | Swap discontinuity | The graph does **no crossfade** on edits. Adding or deleting a device that is audibly changing the signal is a hard click (spike 0.04–0.56). Doing it while the device is transparent (wet 0 / neutral) is clean (spike = baseline). Toggling `enabled` also clicks on 6 of 10 devices. |
| 2 | Disabled cost | Every device early-outs to an exact passthrough when `enabled` ≤ 0.5. Disabled: +0.1–2.1 µs/block in the optimized `fast` profile (≤ 0.02 % of the 11.6 ms block), against +7.6–162 µs enabled. In the dev profile DJ Mixer's disabled cost is +10.5 µs, because it keeps recording while bypassed; in `fast` it is +0.7 µs. Track/bus chains have **no chain-level bypass**. |
| 3 | Send gating | **Not click-free.** Send gains are raw `gain` nodes with no smoothing (spike 0.23 for 0→1). Worse: **a macro mapped to `bus-send` has no effect while the transport plays.** The scheduler restamps the track's base send on every step. |
| 4 | FX Frequency | Recommendation: a small **"Band Select"** built-in on send/return entries, plus a **band-host wrapper** built-in for insert entries (about 3–4 days in all). Bus parallel paths and rack slots don't fit (details in §4). |
| 5 | Device facts | Details in §5. Space Echo glides on `sync div`: yes. Str8 Delay ping-pong: no, it has no cross-feedback. Roar crush: amplitude only, no sample-rate reduction. Slowdown: not a brake. DJ Mixer: roll yes, slip-roll re-capture no. Pitch: the shimmer's granular shifter is the one to reuse. |

**Recommendation for #1: swap-on-select, not preload-bypassed.**

- Preloading is impossible anyway: a bus has **8 effect slots**
  (`MAX_CUSTOM_FX`, `lisp_host/dgen/dgen_ffi.rs:102`). The card chains
  already use 2, 4 and 5 of them (`content/packages/alez.spores/src/rig.lisp:74-99`),
  and the catalog has 14 Beat FX entries.
- A swap is effectively instant.
- A swap is clean **as long as the device is transparent when it goes in or
  out**. So:
  - insert new devices at their neutral setting (wet / depth 0) and engage
    through a *smoothed* param, never through `enabled` or an insert;
  - when swapping while ON (the spec accepts dropping the tail), ramp depth
    to 0 for ~2 blocks (≈ 25 ms) first, then delete, or it clicks;
  - Spore Gate (dgen) costs 18–31 ms of UI thread per add. Either keep the
    `:trans` device resident or port the gate to a Rust built-in.

## 1. Device swap on a live bus

**Path:** `add-builtin-bus-effect` / `add-bus-effect` / `delete-bus-effect`
(`ui/host_commands/routing.rs:523-760`) → `add_builtin_bus_effect_sync` /
`delete_bus_effect_slot` (`app/effects.rs:4649`, `:4983`) →
`install_builtin_fx_node` / `remove_fx_slot_node` (`app/fx_chain.rs:1061`,
`:941`). Each queues one graph edit batch (`FxGraphEditBatch`,
`fx_chain.rs:9`). The audio callback applies queued edits at the start of
its next block. The test counts blocks until
`graph_edit_applied_batch_serial` ≥ `graph_edit_current_batch_serial`.
**Every add and delete was already applied by the first block rendered after
the command (0 extra blocks).**

The graph has no declick on edits. `add_node`/hot-swap take an `xfade`
flag, but it is ignored (`audiograph/graph_api.c:648-651`, `:691-694`).

Defaults are the descriptor defaults the host pushes on add (wet 0.5 for
Str8 Delay, mix 0.67 for Reverb, wet 0 for Delay, drive 0 for Roar, …).
Spikes are in sample units (baseline 0.0004).

| Device | UI ms (add) | add | disable | enable | delete |
| --- | --- | --- | --- | --- | --- |
| Str8 Delay | 0.31 | 0.158 | 0.206 | 0.087 | 0.117 |
| Delay (wet 0 default) | 0.12 | 0.0004 | 0.0004 | 0.0004 | 0.0004 |
| Space Echo | 0.22 | 0.0006 | **0.227** | **0.322** | 0.043 |
| Phaser-Flanger | 0.20 | 0.100 | 0.088 | 0.239 | 0.089 |
| Filter (LP 1 kHz) | 0.21 | 0.149 | 0.038 | **0.302** | 0.051 |
| Reverb | 0.26 | 0.226 | 0.196 | 0.098 | 0.064 |
| DJ Mixer | 0.24 | 0.150 + **230 ms silence** | 0.0014 | 0.0026 | **0.565** |
| Slowdown | 0.34 | 0.015 | 0.0021 | 0.0004 | 0.238 |
| Roar (drive 0 default) | 0.23 | 0.0004 | 0.0004 | 0.0004 | 0.0004 |
| Spore Gate (dgen), 1st add | **31.3** (fast 18.8) | 0.188 | 0.0004 | 0.0022 | 0.0004* |
| Spore Gate (dgen), 2nd add | **19.8** (fast 17.7) | 0.284 | 0.0004 | 0.0028 | 0.156 |

Delete took 0.13–0.21 ms on the UI thread for every device (0.06–0.13 ms in `fast`). The table's UI times are from the dev profile; in `fast` the built-in adds take 0.07–0.29 ms. The click scores were identical in both profiles.
\* The gate happened to be open at that instant.

What the table says:

- **Transparent in, transparent out is clean.** Delay at wet 0 and Roar at
  drive 0 score exactly baseline on every edit. Space Echo's add is clean
  because `dry` = 1 and the echo builds from empty tape.
- **`enabled` is a hard switch on most devices.** Each one jumps to
  `silence::passthrough` with no ramp: Str8 Delay (`str8_delay.rs:301`),
  Space Echo (`space_echo.rs:497`), Phaser-Flanger (`phaser_flanger.rs:462`),
  Filter (`filter.rs:210`), Reverb (`reverb/mod.rs:339`), Roar
  (`roar.rs:818`) and dgen effects (`lisp_host/dgen/dgen_ffi.rs:285`). The
  Filter bypass zeroes its integrators "to avoid click on re-enable"
  (`filter.rs:211`), but re-enabling a 1 kHz LP from zero state is the
  largest enable spike measured (0.30). Only **DJ Mixer** (5 ms wet gate,
  `dj_mixer.rs:537-546`) and **Slowdown** (5 ms wet slew, `slowdown.rs:673-680`)
  declick `enabled`. So Beat FX ON/OFF must drive a smoothed wet/depth param,
  not `enabled`.
- **DJ Mixer is not transparent when enabled with loop off.** Its wet read
  sits `length` (230 ms) behind the write head (`dj_mixer.rs:581-600`), so
  an enabled, non-looping DJ Mixer outputs a 230 ms-late copy. Added enabled,
  it outputs **230 ms of silence** (empty buffer). Deleting it then jumps
  from the late copy to dry (0.565). The roll entries must keep it
  `enabled` 0 at rest and raise `enabled` + `loop` together.
- **Spore Gate is the only slow add.** `add-bus-effect` compiles/loads the
  saved dgen effect on the UI thread (`load_bus_effect_to_slot_sync` →
  `compile_saved_effect`, `app/effects.rs:4931`, `:933`). That costs 31 ms cold and still 20 ms warm in the dev profile (18.8 / 17.7 ms in `fast`), so
  each swap to `:trans` drops 1–2 UI frames.

## 2. CPU: absent vs enabled vs disabled

All ten devices early-out when disabled. Each one checks `enabled` first
and calls `effects::silence::passthrough` (locations listed in §1; Delay
`delay.rs:95`). DJ Mixer's "settled bypass" still memcpys the input into
its loop buffer and keeps its length glide moving (`dj_mixer.rs:376-412`).
Slowdown's settled bypass records history (`slowdown.rs:628-634`). The
graph still schedules a disabled node, copies its buffers, and runs its
effect-modulator node. Every device here with modulation targets gets one
(`install_builtin_fx_node`, `fx_chain.rs:1079`).

**There is no chain-level bypass for track or bus slots.** The rack "slot
bypass" (`audio/rack.rs:611`, `push_rack_slot_effects_gate` `:620-650`)
just pushes each effect's own `enabled` param to 0. Nothing removes nodes
from processing. The latency planner treats a disabled slot as zero latency
(`app/graph/latency.rs:251-258`).

µs per 512-frame block for the whole headless graph (real-time budget
11 610 µs), min of 3 rounds × 1500 blocks. "absent" is the same bus with
the slot empty. Deltas below ~2 µs are within run-to-run noise; another
agent was building concurrently on the machine.

| Device | dev: enabled Δ | dev: disabled Δ | fast: enabled Δ | fast: disabled Δ |
| --- | --- | --- | --- | --- |
| Str8 Delay | +61.4 | +4.8 | +48.5 | +0.5 |
| Delay | +11.1 | +3.6 | +7.6 | +2.1 |
| Space Echo | +188.8 | −0.4 | +162.3 | +0.8 |
| Phaser-Flanger | +38.9 | +3.1 | +34.9 | +0.4 |
| Filter | +18.1 | +1.4 | +15.0 | +1.3 |
| Reverb | +28.2 | +1.1 | +23.0 | +1.3 |
| DJ Mixer | +21.8 | **+10.5** | +15.2 | +0.7 |
| Slowdown | +60.4 | +1.7 | +56.3 | +0.4 |
| Roar | +73.9 | +2.9 | +53.4 | +0.5 |
| Spore Gate (dgen) | +8.9 | +0.2 | +7.6 | +0.1 |

"dev" is the test profile (opt-level 1, debug assertions on). "fast" is
`--cargo-profile fast`, release opt-level. Enabled costs depend on settings:
these are defaults with a non-silent input, so tail sleep never engages.

Memory per instance (state is graph-owned f32): DJ Mixer 2 × 480 000 floats
≈ **3.8 MB** (`dj_mixer.rs:4`), Str8 Delay 2 × 96 000 ≈ 0.77 MB
(`str8_delay.rs:4`), Slowdown ≈ 2 × 12.2 s of history ≈ 4.3 MB at 44.1 kHz
(`slowdown.rs:60`).

Conclusion: a disabled built-in is cheap (≤ 2 µs, ≤ 0.02 % of a block, optimized).
Preloading would still be the wrong trade, because of the 8-slot ceiling
and the click on `enabled`.

## 3. Send gating

**Audio path.** A track→bus send is a pair of plain `gain` nodes
(`apply_track_bus_sends`, `app/graph/bus_routing.rs:563-735`; nodes made
with `add_gain_node` at `:645-667`). They are fed from the track's post-FX
stereo fader (`TrackNodeIds::delay_id`, `app/mod.rs:894-895`), so sends are
**post-fader**. `gain_process` multiplies by the stored value with **no
smoothing** (`audiograph/graph_nodes.c:46-59`). `apply_params` writes the
new value at the start of the next block (`audiograph/graph_engine.c:605-660`).
Every level change is therefore a step at a block boundary. Compare the
track/bus fader (`stereo_panner.rs:139`, 60 Hz one-pole) and Utility
(`utility.rs:69`, 5 ms), which do smooth.

Measured on bus "DJ Send" fed by the generator through track 0's send:

| Change | How | Spike | Note |
| --- | --- | --- | --- |
| 0 → 1 | `set-track-bus-send` | **0.235** | hard click |
| 1 → 0 | `set-track-bus-send` | 0.067–0.160 | hard click |
| 0 → 0.5 / 0.5 → 0 | `set-track-bus-send` | 0.112 / 0.152 | hard click |
| 0 → 1, 1 → 0 | macro → `bus-send`, transport **stopped** | 0.336 / 0.282 | hard click. It landed at once in the dev run and ~1.2 s late in the `fast` run (nondeterministic). |
| 0 → 1 | macro → `bus-send`, transport **playing** (track 0 and an audio track) | — | **output stays silent** (in 3 of 3 runs; one run passed 4096 samples before being restamped) |
| 30-frame ramp 0→1 | macro, playing | 0.21 zipper spikes | then silent |
| 0 → 1 | `set-track-bus-send`, audio track, playing | 0.237 | lands **93–104 ms** (8–9 blocks) late |

**Macro → bus-send is overwritten during playback.** The macro pushes the
gain once (`app/effect_params.rs:1162-1210`). On every step event, the
scheduler stamps the track's **base** send value (step lock, else the live
baseline, else the snapshot) onto the same gain nodes
(`resolve_track_send_params`, `scheduler/params.rs:76-121`). The macro
override layer applied to scheduler snapshots covers rack macros,
instrument params and effect-slot params, and has no bus-send case
(`apply_track_macro_overrides`, `sequencer/snapshot.rs:738-772`). So within
one step the macro value is replaced by the base (0). This also applies to
the Spores orb's **Throw** quadrant, which maps `:send-a` through exactly
this target (`rig.lisp:345-349`). It should be checked in the app, because
throws may be silent while playing. Base changes made with
`set-track-bus-send` do stick: they write the base and the live baseline
atomics. On an audio track they arrive 8–9 blocks late, presumably because
lookahead-stamped events still carry the old value.

**Consequences for the spec's send route (§3.2):**

1. Trails by gating the *send* need two fixes: a declicked send gain (a
   smoothed gain node type for sends, ~5 ms) and bus-send macro overrides
   honored by the scheduler (add a `BusSend` case to the snapshot override
   layer, or have `resolve_track_send_params` consult overrides).
2. A workaround that needs neither: keep the sends at a fixed level and
   put a **Utility first on each FX return bus** as the ON/OFF gate. Its
   gain is a smoothed bus-effect param (5 ms), and bus-effect macros are not
   restamped by track steps. The echo after it keeps ringing when the gate
   closes, which gives trails. Caveat: sends are per track and
   bus-to-bus sends do not exist, so the return is fed from the card's
   tracks (post their faders) and **not** from the card bus. The card's
   Color filter and compressor would not reach the Beat FX input.

## 4. Hosting FX Frequency (LOW / MID / HI)

| Option | Fit |
| --- | --- |
| **A. Parallel paths via buses** | Poor. Bus chains are strictly serial: each slot is wired predecessor → node → successor (`FxChainHost::connections`, `app/fx_chain.rs:686`; `rewire_fx_chain`, `:1290`), and only ports 0–1 carry audio between slots (`adapted_audio_port_connections`). A band split needs 3 return buses per card fed by track sends, a band-reject on the dry card bus, and 3 device instances. That means 9 extra buses, 3× CPU and phase-matching across buses. |
| **B. Rack-slot chains** | Not applicable. Parallel rack slots (`FxChainLocator::RackSlot`) exist only inside Instrument/Drum racks on rack tracks. Spores cards are audio tracks summed into group buses. |
| **C. Rust built-in wrapper hosting a child device** | Works for every Rust built-in. Spore Gate and other dgen effects are not wrappable this way. |
| **D. Input band filter only** | Enough for send-route entries. |

How option C works: the wrapper's state is a header (3-way Linkwitz–Riley
crossover state, band toggles) followed by the child's state. Its process
fn splits the input into bands, calls the child's `process`
(`NodeVTable.process`) on the sum of the selected bands, and adds the dry
unselected bands back. Every child built-in in the catalog has zero latency
and fixed-size state (Slowdown's is sized at creation from the sample rate),
and their mod inputs 2..5 pass straight through. The descriptor is the
child's with `node_param_idx` shifted by the header size, plus three band
booleans.

Option D applies to the send-route entries (echo, spiral, reverb, helix).
These are 100 % wet on a return bus while the dry signal stays whole, so
"only these bands go into the effect" is just a band-select filter at the
head of the return chain. It is a plain serial node.

**Recommendation:**

1. A **"Band Select"** built-in: LR4 3-band, 3 toggles, outputs the sum of
   the selected bands. All bands on means unity, by LR4 allpass summation.
   It goes first on each FX return bus. Cost ≈ 1 day. CPU ≈ 8–10 biquads
   per channel, roughly the same as Filter (+18 µs dev).
2. A **band-host wrapper** for `:insert` entries (trans, filter, flanger,
   phaser, pitch, rolls, brake). Cost ≈ 2–3 days: crossover, state
   embedding, param-index remap, mod-port passthrough, save/load under a
   distinct built-in name.
3. Give `:trans` a Rust gate (≈ 30 lines of the Spore Gate logic). That
   makes it wrappable and removes the 18–31 ms dgen add. The alternative is
   adding the crossover to the dgen DSP itself.

## 5. Device facts for catalog entries

**(a) Space Echo glides on `sync div` changes. Yes.** In sync mode the
division sets a target tape speed (`target_speed`, `space_echo.rs:282-293`).
Every sample slews the speed with ~120 ms motor inertia
(`speed_smooth`, `:595-596`; `smooth_speed += …`, `:816`). Head delays are
`HEAD_MS / smooth_speed` (`:898-914`), so a division change repitches the
material on tape: the Spiral bend. The `speed_change_glides_instead_of_jumping`
test (`:1748`) covers the rate knob, which takes the same smoothed path.
`sync div` is an enum of 11 values: 1/32, 1/16, 1/16T, 1/8, 1/8T, 1/8.,
1/4, 1/4T, 1/4., 1/2, 1 bar (`SYNC_BEATS`, `:232-244`). The index order is
not monotonic in time, so a catalog that steps divisions must map them
explicitly.

**(b) Str8 Delay `left offset` / `right offset`** scale each side's synced
time by `1 + offset` (±50 %, `synced_ms`, `str8_delay.rs:120-125`). The two
sides are **independent mono lines with no cross-feedback**: each side
writes `input + its own filtered echo × feedback` (`:463`). Offsets can
put R at 1.5× or 0.5× L, but a line's first echo always equals its repeat
period, so true ping-pong is impossible. The left-right pattern collides
(e.g. at 3× the division) instead of alternating. A `:ping-pong` entry
needs a small DSP change: a ping-pong flag that feeds L's echo into R's
write (and back) and sums the input into one side. The plain `Delay`
(`delay.rs:154-160`) has no cross-feed either: `width` only scales R's time.
Other limits: the delay is at most 96 000 samples (**2.18 s at 44.1 kHz**,
`str8_delay.rs:4`), so 4 beats fit at ≥ 110 BPM and 2-bar echoes don't fit.
Wet is a dry/wet crossfade (`:479-480`), so the DJM-style "echo over full
dry" needs wet ≤ 0.5 or an output gain.

**(c) Crush.** Roar (and Saturator, same node: `app/effects.rs:2342`)
has a **Bit Crusher shaper** (`SHAPER_BIT_CRUSHER`, `roar.rs:44`). It is
amplitude quantization only, from 64 down to 2 levels by stage amount
(`:424-427`), running unoversampled at the host rate (`:668-670`). There is
**no sample-rate reduction or decimation** anywhere in the built-ins. The
other hits are a downsampling comment in `tape.rs:116` and Beads' "dirty
tape" codec bandwidth (`content/effects/Beads/dsp.lisp:20-22`). `:crush`
can ship on Roar's bit crusher. A sample-and-hold stage would be new DSP.

**(d) Slowdown** (`effects/slowdown.rs:1-16`, params `:28-50`):

- params: `enabled`, `speed` 0.25–1 (default 0.5), `sync` (default on),
  `time` ms (free), `beats` 0.125–4 (default 4), `smooth` ms, `tone`,
  `mix`, plus `mode` (varispeed / stretch / stretch+pitch), `slice`,
  `xfade`, `pitch` −24..0 st;
- it is a **rolling-buffer varispeed**: the head falls behind at a
  *constant* `speed`, then restarts through a crossfade every cycle. The
  cycle **does sync to beats** (`beats`, locked to the transport beat
  phase, `:657`);
- it is **not a turntable brake**. There is no speed ramp to 0, and speed
  bottoms out at 0.25×. A `:vinyl-brake` entry would need either a host
  ramp of `speed` 1 → 0.25 over the division (the speed slews in 5 ms, so a
  per-frame macro ramp works), still not reaching a stop, or a small "brake"
  mode: speed ramps 1 → 0 over `beats`, then holds silence until disengaged.

**(e) DJ Mixer** (`builtin_dj_mixer`, `effects/mod.rs:7137`):

- params: `enabled`, `speed` −1..1, `length` 12–230 ms (free mode), `loop`,
  `sync`, `div` (1/16, 1/8, 1/4, 1/2, 1 bar, 2 bars: `SYNC_DIV_BEATS`,
  `dj_mixer.rs:16`), `warp`, plus mod depths;
- **Roll: yes.** With `sync` on, raising `loop` locks the window to the
  transport grid (`sync_window_at_transport_phase`, `:467-480`). The
  buffer stops recording while looping (`:517`, `:549`), and each
  grid boundary restarts the frozen window with a crossfade (`:496-509`).
  That is a capture-at-engage roll;
- **Slip roll: no.** Changing `div` while looping only changes the loop
  length (smoothed) over the *same* frozen audio. A DJM slip roll
  re-records on a division change, which here would need recording to
  continue while looping (it is frozen) or a re-capture flag;
- remember that an enabled DJ Mixer with `loop` off is a 230 ms-late copy
  (§1). The engage control is `enabled` + `loop` together, and `enabled`
  is declicked (5 ms wet gate).

**(f) Spore Gate** (`content/effects/Spore Gate/dsp.lisp`):

- params: `amount` 0–1 (drive; on auto it also picks the step: 1/4 below
  0.7, 1/8T below 0.95, else 1/16), `rate` auto / 1/4 / 1/8T / 1/16, `depth`
  0–1, `duty` 0.05–0.95, `smoothing` 0.5–30 ms (default 3);
- the host writes `host_bpm` and `host_beat` (reserved). The host adds
  `enabled` to every dgen effect (`dgen_ffi.rs:135-142`);
- **gap for `:trans`:** the DJM's divisions (1/16 … 16 beats) are missing:
  there is no 1/8, 1/2, 1 beat or longer. It needs a wider `rate` enum or a
  continuous `beats` param.

**(g) Pitch shifter for `:pitch` (±1 oct):**

- **`GranularPitchShifter`** in `effects/converb/shimmer.rs:86-133` is the
  one to reuse: a dual-head Hann-windowed granular shifter, ±24 st, ~68 ms
  grains, zero allocation. Today it is private and used only inside the
  shimmer feedback path. Lifting it into a tiny Rust built-in (`semitones`
  −12..+12, `mix`) is ≈ 0.5–1 day, and that built-in is wrappable for FX
  Frequency;
- Beads (`content/effects/Beads/dsp.lisp:71`) has ±24 st pitch, but it is
  a heavy 32-grain dgen processor;
- Spore Halftime grains only play an octave **down**, tied to its one-bar
  loop;
- Slowdown's stretch+pitch mode only goes **down** (`pitch` −24..0);
- `instruments/complex_warp.rs` is a sampler warp engine, not an insert.

## Not measured / caveats

- CPU is whole-graph wall time on a shared machine, so treat ±2 µs as
  noise. dgen CPU is one compiled build of Spore Gate.
- The click scores use a synthetic two-sine source. Real material masks
  small steps better, but the 0.1–0.5 spikes are audible on anything.
- Swap tests used each device's defaults. "Transparent at wet/depth 0" was
  measured directly only for Delay and Roar. For the other devices it
  follows from their mix formulas (e.g. `str8_delay.rs:479-480`).
- The send findings were measured on a new project's track 0 and a fresh
  audio track. They were **not** re-checked on the Spores rig's own tracks.
  The live rig test needs `ESEQ_TEST_SAMPLE_LIBRARY`.
