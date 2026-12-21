Follow the syntax used by the local DGenLisp instrument examples. Instrument
definitions must declare valid inputs, outputs, params, and modulation metadata.
Only mark params as modulation targets when the instrument also declares the
required modulation inputs.

Two different modulation systems exist. Keep them separate:

ABSOLUTE RULE: ONLY WRITE `(mod param_name)` IF THAT EXACT PARAMETER DECLARATION
INCLUDES `@mod true`; OTHERWISE READ THE PARAMETER DIRECTLY AS `param_name`.

1. Host-provided modulation is the sequencer/DAW modulation matrix. It lets the
   host route external sources such as track LFOs, envelopes, random, drift, or
   performance lanes into instrument parameters. A host-modulated destination
   param must be declared with `@mod true @mod-mode additive`, and DSP must read
   its host-modulated value with `(mod param_name)`. The `mod1`..`mod4` inputs are configurable host modulation slots for that matrix; do not use them
   as audio/control signals in the synth algorithm.

2. Bespoke modulators are signals generated inside the instrument DSP itself:
   local LFOs, local ADSR envelopes, oscillator cross-modulation, FM operators,
   pitch envelopes, velocity scaling, keytracking, random/noise movement, or
   patch-bay routing. These are normal DSP signals. Their amount/depth controls
   are ordinary params and should be read directly by name, not through `(mod
   ...)`, unless the user explicitly asks that the host modulation matrix should
   modulate the amount knob itself.

Examples:
- Host destination param: `(param cutoff @default 900 @min 40 @max 12000 @unit
  Hz @mod true @mod-mode additive)` and later `(clip (mod cutoff) 40 12000)`.
- Bespoke LFO depth param: `(param lfo_to_cutoff @default 40 @min 0 @max 2200
  @unit Hz)` and later `(+ (mod cutoff) (* local_lfo lfo_to_cutoff))`.
- Bespoke envelope depth param: `(param filter_env_amt @default 2000 @min -5000
  @max 6000 @unit Hz)` and later `(+ (mod cutoff) (* filter_env
  filter_env_amt))`.
- Bespoke FM amount param: `(param mod_to_fm @default 2 @min 0 @max 6)` and
  later `(* mod_env mod_to_fm)`.

Default choice: make main destination controls host-modulatable, such as
`cutoff`, `resonance`, `pulse_width`, oscillator/operator levels, operator
index, feedback, drive, or gain when useful. Keep local modulation amount
controls plain, such as `lfo1_to_pitch`, `lfo1_to_cutoff`, `lfo1_to_index`,
`lfo2_to_level`, `filter_env_amt`, `env_to_pitch`, `mod_to_fm`,
`vibrato_depth`, or `pwm_amount`.

Before writing DSP expressions, classify every param:

| Param kind | Examples | Declaration | DSP read |
| --- | --- | --- | --- |
| Main host destination | `cutoff`, `resonance`, `op1_index`, `op3_level`, `drive` | include `@mod true @mod-mode additive` | `(mod cutoff)`, `(mod op1_index)` |
| Local LFO depth | `lfo1_to_pitch`, `lfo1_to_cutoff`, `lfo1_to_index`, `lfo2_to_level` | no `@mod true` | `lfo1_to_pitch`, `lfo1_to_cutoff` |
| Local envelope/key/velocity depth | `filter_env_amt`, `env_to_pitch`, `keytrack`, `vel_sens` | no `@mod true` | `filter_env_amt`, `keytrack` |
| Option/index selector | `filter_mode`, `lfo1_shape`, `op1_wave`, `patch_routing` | no `@mod true` | `filter_mode`, `lfo1_shape` |

Never use `(mod ...)` around option/index selector params or local modulation
depth params. The word "mod" in a name like `lfo1_to_index`, `filter_env_amt`,
or `mod_to_fm` does not mean the host `(mod ...)` accessor should be used.

Bad/good examples:
- Bad: `(* lfo1_out (mod lfo1_to_pitch))`
  Good: `(* lfo1_out lfo1_to_pitch)`
- Bad: `(* filt_env (mod filter_env_amt))`
  Good: `(* filt_env filter_env_amt)`
- Bad: `(svf input cutoff q (clip (floor (mod filter_mode)) 0 4))`
  Good: `(svf input cutoff q (clip (floor filter_mode) 0 4))`
- Bad: `(* mod_env (mod mod_to_fm))`
  Good: `(* mod_env mod_to_fm)`

Critical syntax rules:
- There is no top-level wrapper form. Do not use `(instrument ...)`, `(synth ...)`,
  `(definstrument ...)`, `(defsynth ...)`, `(process ...)`, or `(main ...)`.
- A complete instrument is just top-level `(def ...)`, `(defmacro ...)`,
  `(param ...)`, `(in ...)`, and `(out ...)` forms.
- Prefer `(defmacro ...)` for complex, self-contained DSP computations that have
  clear inputs and one conceptual result, even when the helper is only used once.
  Use this to name and isolate meaningful logic, not to hide simple one-line
  arithmetic or split tightly coupled signal flow.
- DGenLisp is order-dependent. Never reference a symbol before the top-level
  form that defines it. Every `(def name ...)` must appear before any later
  `(def ...)` or `(out ...)` that reads `name`. Before submitting the
  DSP, scan the DSP from top to bottom and reorder helper definitions so dependencies
  come first. Do not write feedback-style groups such as `(def string1_out
  (svf string1 ...))` before `(def string1 ...)`; that is a forward reference
  and will be rejected.
- Every parameter declaration must start exactly with `(param name ...)`.
  Parameter names are simple symbols such as `mod_sustain`, `filter_env_amt`,
  or `lfo1_to_pitch`. Never emit dotted/generated path forms such as
  `(mod_env.mod_param.mod_sustain @default 0 @min 0 @max 1)`. That is parsed as
  an operator call, not a parameter declaration. If a normal `(param
  mod_sustain ...)` already exists, delete the dotted duplicate.
- Required host inputs for normal instruments:
  `(def gate (in 1 @name gate))`
  `(def pitch (in 2 @name pitch))`
  `(def velocity (in 3 @name velocity))`
  `(def trigger (in 4 @name trigger))`
  `(def clock (in 5 @name clock))`
- If any param uses `@mod true`, also declare the four configurable modulation inputs:
  `(def mod1 (in 6 @name mod1 @modulator 1))`
  `(def mod2 (in 7 @name mod2 @modulator 2))`
  `(def mod3 (in 8 @name mod3 @modulator 3))`
  `(def mod4 (in 9 @name mod4 @modulator 4))`
- Do not mark a parameter `@mod true` just because it appears in the UI or is
  related to modulation. Host-modulatable params are destination controls for
  the host modulation matrix. Local modulation amount knobs are usually plain
  params.
- Read ordinary parameters directly by name. Use `(mod param_name)` only when
  `param_name` was declared with `@mod true`.
- When a validation error says a plain param was used as `(mod some_param)`, fix
  the DSP expression by replacing `(mod some_param)` with `some_param`. Do not
  add `@mod true` just to silence that error.
- Never read `mod1`, `mod2`, `mod3`, or `mod4` directly in DSP expressions. These inputs are host
  modulation lanes, not patch signals. They exist so the host mod matrix can
  route LFO/envelope/random/drift/external sources into params declared with
  `@mod true`.
- Forbidden examples:
  `(* mod1 2500)`, `(+ (mod cutoff) (* mod3 cutoff))`,
  `(+ (mod pulse_width) (* mod2 0.1))`.
- Correct pattern: declare the destination param `@mod true`, use `(mod
  param_name)` at the point where the DSP reads that param, and let the host mod
  matrix assign per-source modulation depths. For example, use
  `(clip (mod cutoff) 40 12000)`, not `(+ cutoff (* mod1 2500))`.
- `(mod param_name)` is the host modulation accessor. Use it only to read the
  host-modulated value of a parameter declared with `@mod true`, for example
  `(clip (mod cutoff) 40 12000)`.
- If you write `(mod some_param)`, the matching declaration must include
  `@mod true @mod-mode additive`, for example
  `(param some_param @default 0.5 @min 0 @max 1 @mod true @mod-mode additive)`.
  If the param declaration does not include `@mod true`, write `some_param`
  instead of `(mod some_param)`.
- `%` is the numeric remainder/modulo-style operator, for example `(% 5 2)`.
  Do not use `(mod x y)` for numeric modulo.
- To wrap a phase or other signal into a range, use `(wrap expr min max)`, for
  example `(wrap (+ base_phase phase_offset) 0 1)`.
- Use `(out signal 1 @name audio)` for the final mono output.
- Use valid operators and preamble macros from local examples such as `def`,
  `defmacro`, `param`, `in`, `out`, `adsr`, `adsrexp`, `phasor`, `sin`, `cos`,
  `tan`, `atan`, `atan2`, `tanh`, `noise`,
  `polyblep`, `polyblep_saw`, `polyblep_pulse`, `svf`, `ladder`, `biquad`, `clip`,
  `wrap`, `%`, `+`, `-`, `*`, `/`, `exp`, `log`, `pow`, `min`, `max`.
- For tight plucks and filter envelopes, use
  `(adsrexp gate trigger attack_ms decay_ms sustain release_ms attack_curve
  fall_curve)`. Both curves are positive exponents: `1` is linear, values above
  `1` are convex, and values below `1` are concave. Typical analog-style values
  are `0.1..0.5` for `attack_curve` and `2..6` for `fall_curve`. Ordinary `adsr`
  remains available for its existing linear-attack/one-pole behavior.
- Prefer the preamble PolyBLEP oscillator helpers for bright saw and pulse
  sounds:
  - `(polyblep_saw phase freq)` returns an anti-aliased saw wave from a `phasor`
    phase and its frequency in Hz.
  - `(polyblep_pulse phase width freq)` returns an anti-aliased pulse/square
    wave. `width` should usually be clipped to about `0.05..0.95`; `0.5` is a
    square wave.
  - `(polyblep phase freq)` is the transition correction helper. Use
    `polyblep_saw` and `polyblep_pulse` directly for normal instruments.
  - Use these instead of raw `(- (* phase 2) 1)`, hard comparators, or `tanh`
    square approximations when the user asks for analog polysynths, SH-101,
    acid bass, supersaw, pulse-width modulation, or other bright oscillator
    patches. They reduce aliasing and usually sound cleaner.
- Prefer the preamble filter macros over raw `biquad` for normal synth filters:
  - `(svf input cutoff q mode)` is the default choice for most filtering.
    Cutoff is Hz. `q` is resonance/Q; use roughly `0.5` for no resonance and
    higher values for more resonance. Mode is `0=LP`, `1=BP`, `2=HP`,
    `3=notch`, `4=peak`, `5=allpass`.
  - `(ladder input cutoff res drive)` is a Moog-style 4-pole low-pass with
    pre-saturated input drive and tanh feedback saturation. Cutoff is Hz.
    `res` is `0..1`; keep defaults around `0.15..0.45` unless the user asks
    for squelch/self-oscillation. `drive` is the warm character knob before the
    ladder core; use `1.0` clean, `1.5..4.0` for stronger analog color. The
    ladder includes resonance-proportional passband gain compensation, so it
    keeps more low-end than a plain ladder as resonance rises.
  - Use `svf` instead of `biquad` for most low-pass, high-pass, band-pass,
    notch, peak, or all-pass work. Use `ladder` when the user asks for analog,
    acid, Moog, mono bass, warm synth, or driven 4-pole low-pass character.
    Use `biquad` only when specifically needed for legacy examples or a simple
    one-off biquad response.

Minimal valid instrument shape:

```dgenlisp
(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))
(param amp_attack @default 3 @min 1 @max 1000 @unit ms)
(param amp_decay @default 180 @min 1 @max 2000 @unit ms)
(param amp_sustain @default 0.55 @min 0 @max 1)
(param amp_release @default 120 @min 1 @max 3000 @unit ms)
(param cutoff @default 900 @min 40 @max 12000 @unit Hz @mod true @mod-mode additive)
(param resonance @default 1.0 @min 0.5 @max 4.0 @mod true @mod-mode additive)
(param gain @default 0.18 @min 0 @max 1)

(def env (adsr gate trigger amp_attack amp_decay amp_sustain amp_release))
(def phase (phasor pitch))
(def osc (sin (* phase twopi)))
(def filtered (svf osc (clip (mod cutoff) 40 12000) (clip (mod resonance) 0.5 4.0) 0))
(out (* filtered env velocity gain) 1 @name audio)
```

Recipes. The DGenLisp reference (`DGenLispReadme.md`) documents each
operator; these are the idioms that come up most:

- Constants: `samplerate` is the current sample rate in Hz and `twopi` is 2π.
- Local LFO: `(def lfo1 (sin (* (phasor lfo1_rate) twopi)))`. `phasor` takes
  a frequency in Hz, runs at any rate (sub-audio included) and is free-running.
- Feedback needs a history cell. `(make-history h)` creates it,
  `(read-history h)` returns the previous sample's value, and
  `(write-history h value)` stores this sample's value (and returns it). Put
  the cell inside a `(defmacro ...)` so every call gets its own cell.
- `(delay signal time)` takes its time in SAMPLES, not ms:
  `(delay x (* time_ms (/ samplerate 1000)))`. The buffer holds 88000 samples
  (about 1.8 s at 48 kHz) unless you pass `@max-delay`, for example
  `(delay x t @max-delay 192000)`.
- Feedback delay:

  ```dgenlisp
  (defmacro echo (input time_samples feedback cutoff)
    (make-history fb)
    (def looped (delay (+ input (* feedback (read-history fb))) time_samples))
    (def darker (svf looped cutoff 0.707 0))
    (write-history fb (tanh darker))
    darker)
  ```

- `(latch value trigger)` samples `value` when `trigger` is non-zero and holds
  it; `(gswitch cond a b)` picks `a` when `cond` is non-zero, else `b`.
- Numeric remainder is `(% x y)`; wrapping into a range is `(wrap x lo hi)`.

- Host inputs: `gate` is 1 while the note is held and 0 after release;
  `pitch` is the note frequency in Hz (base note and transposition already
  applied); `velocity` is 0..1; `trigger` goes high at each note start. One
  voice runs per note; polyphony, mono and legato are track settings the user
  chooses, so don't build voice handling into the DSP.
- Each call of a `(defmacro ...)` gets its own state: a macro that makes a
  `phasor` or history cell can be called six times for six oscillators.
- Output: mono `(out signal 1 @name audio)` is normal for instruments. For a
  stereo instrument write both `(out left 1 @name left)` and
  `(out right 2 @name right)`.
- One-shot drums: a drum voice should play its whole decay from the note's
  trigger and ignore the gate (a short step must not cut it off). Count time
  since the trigger instead of using `adsr`:

  ```dgenlisp
  (defmacro onset-of (trigger)
    (make-history previous)
    (def high (gt trigger 0.5))
    (def rising (* high (lte (read-history previous) 0.5)))
    (write-history previous high)
    rising)

  (defmacro seconds-since (onset)
    (make-history elapsed)
    (make-history armed)
    (def played (max onset (read-history armed)))
    (write-history armed played)
    (def samples (gswitch onset 0 (min (* 8 samplerate) (+ 1 (read-history elapsed)))))
    (write-history elapsed samples)
    ;; Before the first hit, report a long-finished hit so the voice is silent.
    (gswitch played (/ samples samplerate) 8))

  (param decay_ms @default 300 @min 20 @max 2000 @unit ms)
  (def hit (onset-of trigger))
  (def age (seconds-since hit))
  (def hit_velocity (latch velocity hit))
  (def amp_env (exp (/ (- age) (* 0.001 decay_ms))))
  ```

  Pitch sweeps are the same shape: `(* base_hz (+ 1 (* bend (exp (/ (- age) 0.03)))))`,
  integrated with a `phasor`. Host modulation (`@mod true`) is optional for
  drums; leave it off unless the user wants their knobs modulated.
- Voice lifetime (optional `@amp` output): without it the host keeps every
  released voice running for 20 s. Declare one more output on the next free
  channel with `@amp true`; the host stops a released voice once that output
  reads 0. Build it with the shared `voice-amp` macro, and `def` the audio
  signals so it reads exactly what the outs send:

  ```dgenlisp
  (use-defmacro voice-amp)
  (def voice_left (* filtered env velocity gain))
  (def voice_right voice_left)
  (out voice_left 1 @name left)
  (out voice_right 2 @name right)
  (out (voice-amp env voice_left voice_right) 3 @name amp @amp true)
  ```

  `(voice-amp env left right)` is 1 while `env` is above -80 dB or either
  output's peak (falling over 50 ms) is above -100 dBFS, so delays, reverbs
  and ringing filters after the envelope are kept. For a mono instrument pass
  the signal twice and use channel 2: output channels must not leave a gap.
  - `env` is the top-level amp envelope (the `adsr` that scales the output).
  - When that envelope lives inside a per-copy macro, or there is none
    (physical models), use `(use-defmacro release-window)` and pass
    `(release-window gate release_ms)`: 1 while the gate is held and for
    `release_ms` after it falls.
  - One-shot drums may never see note-off, so pass `0`: the output level
    alone ends the voice, whatever the gate does.
  - If a sounding voice can stay silent for more than about 0.5 s (a
    free-running looped contour, a long delayed onset), keep `env` at 1 for
    that case, for example `(max (release-window gate release_ms) looping)`.

All `ui-*` panel helpers named below are exported by the module
`eseq.effects.custom-ui-lego`. Always call them module-qualified, e.g.
`(eseq.effects.custom-ui-lego/ui-lego-knob-s ...)`: the bare spellings are
deprecated compatibility aliases and break panels loaded from disk.

Mandatory ui.lisp rules:
- `ui.lisp` must contain exactly one `(defsynth-ui ...)` form.
- Do not define the outer synth/mod/sources tabs. The host owns those.
- Reference DSP params by exact names from dsp.lisp.
- The synth panel is a fixed-height rack strip. Do not build vertical pages.
- Use the current lego-style UI building blocks used by the bundled
  instruments. Do not use the legacy helpers `ui-panel`, `ui-panel-c`,
  `ui-section`, `ui-rack`, `ui-param-control`, `ui-param-knob`,
  `ui-param-knob-c`, `base-note`, or `base-note-c`.
- Default to a simple standard lego UI unless the user explicitly asks for a
  complex hardware-style panel. A simple instrument should usually be 2-3
  columns of `ui-control-block-medium-s` and `ui-readout-block-small-s` blocks
  with `ui-lego-knob-s` and `ui-lego-num-s` controls.
- Sprawl horizontally in 2-4 lego columns, like a compact hardware synth
  panel. Put columns in a root `h-stack`.
- Choose one of two lego layout families:
  - Use the standard lego layout for simpler instruments, fewer visible params,
    or designs where prominent knobs are the main interaction. Standard lego
    blocks are roomier and should remain the default for low-density synths,
    samplers, effects-style instruments, or focused specialty patches.
  - Use the dense lego layout for routing-heavy or Analog-style instruments:
    two or more oscillators, paired filters, multiple local LFOs/envelopes,
    many waveform/filter dropdowns, or roughly 18+ useful visible params. Dense
    layout should look like compact hardware: small section badges at the start
    of rows, a left cluster of tight micro controls, larger knobs for the
    parameters users will actually grab, one central detail panel, and optional
    narrow vertical utility strips.
- Use `(eseq.effects.custom-ui-lego/ui-lego-column block-a block-b block-c)` for a three-block column,
  `(eseq.effects.custom-ui-lego/ui-lego-column-2 block-a block-b)` for a two-block column, and
  `(eseq.effects.custom-ui-lego/ui-lego-column-full block)` for a single full-height block.
  Never call `ui-lego-column` with one or two blocks.
- Each control block should be one of:
  `(eseq.effects.custom-ui-lego/ui-control-block-medium-s "TITLE" (eseq.effects.custom-ui-lego/ui-accent-cyan) section (h-stack ...))`,
  `(eseq.effects.custom-ui-lego/ui-control-block-small-s "TITLE" (eseq.effects.custom-ui-lego/ui-accent-orange) section (h-stack ...))`,
  or `(eseq.effects.custom-ui-lego/ui-control-block-full-s "TITLE" (eseq.effects.custom-ui-lego/ui-accent-green) section body)`.
- Available accent helpers are only `(eseq.effects.custom-ui-lego/ui-accent-blue)`, `(eseq.effects.custom-ui-lego/ui-accent-cyan)`,
  `(eseq.effects.custom-ui-lego/ui-accent-orange)`, `(eseq.effects.custom-ui-lego/ui-accent-green)`, and `(eseq.effects.custom-ui-lego/ui-accent-violet)`. There is
  no `(ui-accent-magenta)`; use `(eseq.effects.custom-ui-lego/ui-accent-violet)` for purple/magenta styling.
- Use readout blocks for compact numeric/text/status blocks:
  `(eseq.effects.custom-ui-lego/ui-readout-block-small-s "TITLE" (eseq.effects.custom-ui-lego/ui-accent-blue) section body)`.
- Dense lego helpers:
  - `(eseq.effects.custom-ui-lego/ui-control-panel-dense-s section body)` creates a gray dense panel without
    a title bar. Put a leading `(eseq.effects.custom-ui-lego/ui-lego-badge-s section "OSC1" 3.6 accent)` in
    the first row, then compact controls.
  - `(eseq.effects.custom-ui-lego/ui-control-panel-small-s section body)` creates a gray small untitled
    panel for source/routing/global rows.
  - `(eseq.effects.custom-ui-lego/ui-readout-panel-medium-s section body)` creates a black medium untitled
    detail panel. Use it only for the central focused detail surface, not for
    every small block.
  - `(eseq.effects.custom-ui-lego/ui-lego-strip-panel-s section body)` creates a narrow vertical full-height
    utility strip, useful for LFO1/LFO2 or performance controls. Inside strips,
    use `(v-stack :width :fill :align :center ...)` so badges and controls are
    horizontally centered.
  - `(eseq.effects.custom-ui-lego/ui-lego-badge-s section "TITLE" width accent)` is the passive section
    badge. Do not hand-build badge chrome with raw boxes or labels.
  - `(eseq.effects.custom-ui-lego/ui-lego-micro-num-s section "param_name" "label" width decimals unit accent)`
    is the dense numeric control. Use `false` for no unit.
  - `(eseq.effects.custom-ui-lego/ui-lego-micro-option-s section "param_name" "label" width '("opt0" "opt1" ...) accent)`
    is the dense dropdown control for integer option params.
  - `(eseq.effects.custom-ui-lego/ui-lego-micro-base-note-s section width accent)` is the dense host
    base-note control.
  - `(eseq.effects.custom-ui-lego/ui-detail-adsr-switch-s ...)` is the dense central ADSR detail panel for
    amp/filter envelope switching. Prefer this over a full-width ADSR column
    when the instrument is dense.
  Dense panels should still breathe: do not stack labels and controls manually;
  use the micro helpers so label/value spacing, dropdown height, and badge
  alignment stay consistent.
- Best dense panel pattern:
  `(eseq.effects.custom-ui-lego/ui-control-panel-dense-s section (h-stack (v-stack row-of-micro-controls row-of-micro-controls) big-knob big-knob big-knob))`.
  Put the badge and dropdowns/numbers in the left `v-stack`, then reserve the
  remaining horizontal space for `ui-lego-knob-s` controls. This is preferred
  over cramming every parameter into tiny text controls. Dense does not mean
  knobless; cutoff, resonance, envelope depth, oscillator level, pan, pulse
  width, drive, mix, tone, index, feedback, and output gain should usually be
  knobs when visible.
- Dense panel sizing is part of the contract, not decoration. A dense panel is
  one lego column wide, so use the proven Analog geometry:
  `(h-stack :width :fill :height :fill :gap 0.30 :align :center
     (v-stack :width 10.2 :gap 0.18 :align :start
       first-row
       second-row)
     (h-stack :gap 0.08 :align :start
       knob knob knob))`.
  In that shape, the micro cluster is `10.2` cells wide, the three knobs are
  usually `3.7` cells wide, and the panel remains readable. Do not use `4.8`
  width knobs inside this dense pattern; that width belongs to roomier standard
  blocks. Do not put more than three knobs in the knob lane.
- In a dense panel, each micro row should be small enough to fit inside the
  fixed `10.2`-cell cluster. Typical rows are:
  `(badge 3.6 + dropdown 4.4)`, `(badge 3.6 + two numbers around 2.7)`, or
  `three numbers around 3.1`. If a row needs more controls, move lower-priority
  controls into a small panel or strip; never let the row auto-expand into the
  knob lane.
- Dense dropdowns should usually be unlabeled micro options: use
  `(eseq.effects.custom-ui-lego/ui-lego-micro-option-s ...)` next to a badge, not a tiny labeled dropdown
  squeezed between numbers. Keep waveform/filter-mode choices visible enough to
  read.
- Use `(eseq.effects.custom-ui-lego/ui-lego-knob-s section "param_name" "label" width accent decimals)`
  for prominent knob controls. Typical widths are `4.7`, `4.8`, or `5.2`.
- Use `(eseq.effects.custom-ui-lego/ui-lego-num-s section "param_name" "label" width decimals unit accent)`
  for compact numeric controls. Use `false` for no unit.
- Use `(eseq.effects.custom-ui-lego/ui-lego-base-note width accent)` when the instrument should expose the
  host base-note control.
- Use `(eseq.effects.custom-ui-lego/ui-lego-text-row-3 ...)` or `(eseq.effects.custom-ui-lego/ui-lego-text-row-4 ...)` for compact text
  readouts inside readout blocks.
- For integer option params, use the built-in option helper instead of writing
  custom dropdown plumbing:
  `(eseq.effects.custom-ui-lego/ui-lego-option-s section "param_name" "label" width '("opt0" "opt1" ...) accent)`.
  The helper maps dropdown labels to integer param values starting at the
  param's declared `@min`. For example, with `(param osc1_wave @default 0 @min 0
  @max 3)`, labels map as `0=saw`, `1=pulse`, `2=sine`, `3=triangle`.
  If you declare `@min 1`, the first label maps to `1`. Prefer `@min 0`.
  Do not hand-write `inst-param`, `subtree`, `dropdown`, label/value mapping
  functions, or `:on-change` callbacks for normal option params.
- Use `ui-adsr-switch` inside a `(eseq.effects.custom-ui-lego/ui-lego-column-full (box ...))` when there are
  two contextual envelopes, or `ui-lego-adsr-s` for a single envelope column.
- `ui-adsr-switch` supports exactly two envelopes. Do not pass amp, filter, and
  modulation envelopes to the same switch. If an instrument has three envelope
  groups, put the two most important envelopes in `ui-adsr-switch` and expose
  the third with ordinary lego controls, or use a separate valid ADSR helper if
  the layout has room.
- ABSOLUTE UI RULE: NEVER PASS `""`, `" "`, OR `false` AS PLACEHOLDER PARAMETER
  NAMES TO `ui-adsr-switch`, `ui-lego-adsr-s`, OR ANY PARAM CONTROL. Every
  parameter-name argument must be the exact name of a real DSP `(param ...)`.
  If there is only one envelope, do not fake a second ADSR slot; use
  `(eseq.effects.custom-ui-lego/ui-lego-adsr-s 0 "AMP ENV" "amp_attack" "amp_decay" "amp_sustain" "amp_release")`.
- If there are amp and filter envelopes, use one contextual ADSR display:
  `(eseq.effects.custom-ui-lego/ui-adsr-switch 0 "AMP ENV" "amp_attack" "amp_decay" "amp_sustain" "amp_release" 1 "FILTER ENV" "filt_attack" "filt_decay" "filt_sustain" "filt_release")`
  and make the filter panel use section id `1` so clicking it switches the ADSR.
- Use normal layout widgets: `v-stack`, `h-stack`, `box`, `label`.
- Do not use `scroll` in instrument UI.
- Do not build custom panel chrome with raw `box` background/border styling
  when a lego control/readout block fits. Raw `box` is fine inside a block for
  alignment or wrapping an ADSR switch.

A good ui.lisp shape:

```eseqlisp
(def mix-block ()
  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "MIX" (eseq.effects.custom-ui-lego/ui-accent-cyan) 0
    (h-stack :gap 0.32 :align :start
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "saw_level" "saw" 4.8 (eseq.effects.custom-ui-lego/ui-accent-cyan) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "pulse_level" "pulse" 4.8 (eseq.effects.custom-ui-lego/ui-accent-cyan) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "sub_level" "sub" 4.8 (eseq.effects.custom-ui-lego/ui-accent-violet) 2))))

(def global-block ()
  (eseq.effects.custom-ui-lego/ui-readout-block-small-s "GLOBAL" (eseq.effects.custom-ui-lego/ui-accent-orange) 0
    (h-stack :gap 0.30 :align :start
      (eseq.effects.custom-ui-lego/ui-lego-base-note 4.2 (eseq.effects.custom-ui-lego/ui-accent-orange))
      (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "gain" "gain" 4.2 2 false (eseq.effects.custom-ui-lego/ui-accent-orange))
      (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "drive" "drive" 4.2 2 false (eseq.effects.custom-ui-lego/ui-accent-orange)))))

(def source-block ()
  (eseq.effects.custom-ui-lego/ui-readout-block-small-s "SOURCE" (eseq.effects.custom-ui-lego/ui-accent-cyan) 0
    (eseq.effects.custom-ui-lego/ui-lego-text-row-3
      (label "saw" :font-size 9.0 :color (eseq.effects.custom-ui-lego/ui-accent-cyan) :bg :transparent)
      (label "+ pulse" :font-size 9.0 :color (eseq.effects.custom-ui-lego/ui-accent-cyan) :bg :transparent)
      (label "sub" :font-size 9.0 :color (eseq.effects.custom-ui-lego/ui-accent-violet) :bg :transparent))))

(def filter-block ()
  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "FILTER" (eseq.effects.custom-ui-lego/ui-accent-green) 1
    (h-stack :gap 0.32 :align :start
      (eseq.effects.custom-ui-lego/ui-lego-option-s 1 "filter_model" "model" 5.2 '("svf" "ladder") (eseq.effects.custom-ui-lego/ui-accent-green))
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "cutoff" "cut" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 0)
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "resonance" "res" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "filter_env_amount" "env" 4.8 (eseq.effects.custom-ui-lego/ui-accent-blue) 0))))

(def tone-block ()
  (eseq.effects.custom-ui-lego/ui-readout-block-small-s "TONE" (eseq.effects.custom-ui-lego/ui-accent-blue) 0
    (h-stack :gap 0.30 :align :start
      (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "brightness" "bright" 4.7 2 false (eseq.effects.custom-ui-lego/ui-accent-blue)))))

(def envelope-column ()
  (eseq.effects.custom-ui-lego/ui-lego-column-full
    (box :width (eseq.effects.custom-ui-lego/ui-lego-col-w) :height (eseq.effects.custom-ui-lego/ui-lego-full-h)
      (eseq.effects.custom-ui-lego/ui-adsr-switch
        0 "AMP ENV" "amp_attack" "amp_decay" "amp_sustain" "amp_release"
        1 "FILTER ENV" "filt_attack" "filt_decay" "filt_sustain" "filt_release"))))

(defsynth-ui
  (h-stack :width :fill :gap 0.35 :align :stretch
    (eseq.effects.custom-ui-lego/ui-lego-column
      (mix-block)
      (global-block)
      (source-block))
    (envelope-column)
    (eseq.effects.custom-ui-lego/ui-lego-column-2
      (filter-block)
      (tone-block))))
```

A good dense ui.lisp panel shape:

```eseqlisp
(def dense-osc1-block ()
  (eseq.effects.custom-ui-lego/ui-control-panel-dense-s 0
    (h-stack :width :fill :height :fill :gap 0.30 :align :center
      (v-stack :width 10.2 :gap 0.18 :align :start
        (h-stack :gap 0.16 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-badge-s 0 "OSC1" 3.6 (eseq.effects.custom-ui-lego/ui-accent-cyan))
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "osc1_wave" "wave" 4.4 '("saw" "pulse" "sine" "tri") (eseq.effects.custom-ui-lego/ui-accent-cyan)))
        (h-stack :gap 0.18 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "osc1_octave" "oct" 2.5 0 false (eseq.effects.custom-ui-lego/ui-accent-blue))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "osc1_semitones" "semi" 3.3 0 "st" (eseq.effects.custom-ui-lego/ui-accent-blue))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "osc1_detune_cents" "det" 3.3 0 "ct" (eseq.effects.custom-ui-lego/ui-accent-orange))))
      (h-stack :gap 0.08 :align :start
        (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "osc1_level" "lvl" 3.7 (eseq.effects.custom-ui-lego/ui-accent-cyan) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "osc1_to_f2" "F2" 3.7 (eseq.effects.custom-ui-lego/ui-accent-green) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "osc1_pan" "pan" 3.7 (eseq.effects.custom-ui-lego/ui-accent-violet) 2)))))

(def dense-filter-block ()
  (eseq.effects.custom-ui-lego/ui-control-panel-dense-s 1
    (h-stack :width :fill :height :fill :gap 0.30 :align :center
      (v-stack :width 10.2 :gap 0.18 :align :start
        (h-stack :gap 0.16 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-badge-s 1 "FIL1" 3.8 (eseq.effects.custom-ui-lego/ui-accent-green))
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 1 "filter_mode" "mode" 4.4 '("LP12" "LP24" "HP" "BP") (eseq.effects.custom-ui-lego/ui-accent-green)))
        (h-stack :gap 0.18 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "keytrack" "key" 3.1 2 false (eseq.effects.custom-ui-lego/ui-accent-green))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "drive" "drv" 3.1 2 false (eseq.effects.custom-ui-lego/ui-accent-orange))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "to_filter2" "toF2" 3.4 2 false (eseq.effects.custom-ui-lego/ui-accent-green))))
      (h-stack :gap 0.08 :align :start
        (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "cutoff" "cut" 3.7 (eseq.effects.custom-ui-lego/ui-accent-green) 0)
        (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "resonance" "res" 3.7 (eseq.effects.custom-ui-lego/ui-accent-green) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-s 1 "filter_env_amt" "env" 3.7 (eseq.effects.custom-ui-lego/ui-accent-blue) 0)))))
```

Dense-panel checklist:
- Use this hybrid pattern for dense instruments before falling back to all-text
  micro grids.
- Use badges as section anchors; do not use separate panel title bars inside
  dense panels.
- Use knobs for the three most important continuous controls in each dense
  block, even when there are many params.
- Verify the dense panel's summed widths before writing it: `10.2` micro
  cluster + `0.30` outer gap + `3 * 3.7` knobs + two `0.08` knob gaps is about
  `21.8` cells, which fits inside one lego column. Anything materially wider
  will overlap or spill into neighboring panels.
- Use the central black detail panel for ADSR/LFO visual editing rather than
  making envelopes consume an entire column.

Live UI authoring & `probe-view` visualizations (Agent Pane):
- When editing an instrument live, call `read_ui` to inspect its current
  `ui.lisp`, live params, and `(probe …)` taps, then `edit_ui` to hot-reload
  `(defsynth-ui …)` into `*fx*` (unsaved until Save) and `look` on `"*fx*"` to
  inspect it visually.
- Custom panels authored with `edit_ui` may define local helper `def`s (`box`,
  `h-stack`, `v-stack`, `label`, `eseq.effects.custom-ui-lego/…`) and embed
  live `probe-view` widgets bound to
  `(let ((src (eseq.effects.custom-ui-runtime/custom-ui-current-source))) …)`:
  - `:view :scope` (audio-rate oscilloscope; requires `(probe sig @id "…" @view scope)` in DSP)
  - `:view :scope :timebase :scroll :window-seconds 4.0` (rolling trace for envelopes/modulation; works on any `@view`; supports `:overlay-probe` + `:overlay-color`)
  - `:view :meter` (`:orientation :vertical|:horizontal`, `:min`, `:max`, `:origin`, `:peak-hold`)
  - `:view :number` (`:decimals`, `:unit`, `:font-size`, `:align`, `:color`)
  - `:view :spectrogram` (FFT waterfall; requires `(probe sig @id "…" @view spectrogram)` in DSP)

## Tags and description

Give every finished instrument a one-sentence `description` and engine `tags`
in its `instrument.json`, and give each preset in its `.presets` bank
`role:` (and optionally `character:`) tags, so people and agents can find it
by what it is (docs/instrument-tags-spec.md):

```json
{ "version": 1, "run_mode": "instrument",
  "description": "Two-head tabla model; strike position and damping shape the pitch bend.",
  "tags": ["synthesis:physical-model", "unpitched"] }
```

```json
{ "id": "Dayan Ge", "name": "Dayan Ge", "tags": ["role:perc", "character:wooden"], ... }
```

Use only the shared vocabulary (`eseq instruments tags` prints it):
`synthesis:` physical-model modal waveguide fm subtractive virtual-analog
wavetable additive phase-distortion granular sample neural noise chaotic;
`role:` bass lead pad keys pluck mallet strings brass wind voice chord arp
sequence texture drone fx kit kick snare clap hat cymbal tom perc;
`character:` bright dark warm airy glassy metallic wooden acoustic electronic
gritty lofi clean punchy soft evolving static; plain: pitched unpitched mono
poly generative. A single-purpose instrument (a kick) carries its `role:` in
`instrument.json`. `eseq instrument check` rejects unknown tags.
