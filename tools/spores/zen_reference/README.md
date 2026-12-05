# Spore Halftime zen reference

The golden reference for `content/effects/Spore Halftime` (spores-spec §7.1):
the zp-shield `halftime` zen graph rendered offline with the real zen
compiler.

- `extract_ir.py`: flattens the graph out of the zequencer project JSON
  (`~/code/zp-shield/Qm…W265`) into `halftime-ir.json` (435 zen nodes, the
  same walk that produced the SSA listing in
  `.local/spores-research/zen-halftime-extract.md`). Re-run only if the
  project changes; the JSON is checked in so rendering does not need it.
- `render.mjs`: rebuilds the graph node by node from the IR with the zen
  library zequencer shipped (`~/code/visual-sampler/sequencer/src/zen`,
  bundled with esbuild from `~/code/zen/node_modules`), emits the C that
  zequencer compiled to WASM, compiles it with `cc` and renders a raw stereo
  float file. `controls()` maps the curve-mapped channel values (ht, gd, rv,
  rvw, fl, bpm) onto the graph's zen params as the zequencer macros did
  (extract §2). Run `node render.mjs --help`-style flags; see its header.
- `signals.py`: deterministic test signals (8th-note impulses, beat noise
  bursts, a kick/snare/hat loop from the VCSL factory samples) and the
  reference configs (`off`, `halftime`, `halftime-half`, `granular`,
  `reverse-flanger`).
- `make_reference.py`: renders every signal x config at 120 BPM, 44.1 kHz to
  `~/.cache/eseq-spores-zen/ref/<signal>/` as `.f32` and `.wav`.
- `compare.py`: renders the eseq port over the same inputs with the pinned
  DGenLisp (through `tools/audition`), driving `host_bpm` / `host_beat` as
  the audio callback does, and reports error metrics against the noise-free
  renders. Without granular delay the port must match sample for sample
  (<= -40 dB); granular delay feeds back with enough gain to amplify
  rounding without bound (zen's graph compiled in float32 is already ~0 dB
  off its double render within 20 ms), so it is held to the first 250 ms
  (<= -30 dB) and the 50 ms RMS envelope (<= 1.5 dB). Last run: halftime
  -55 dB, half -60 dB, reverse + flanger -46 dB, granular -38 dB early /
  0.18 dB envelope.

## Noise

zen's noise is C `rand()`; renders are seeded (`--seed`) and so repeatable,
but the port's noise is a different generator. Each config is therefore also
rendered with every `zen.noise` replaced by 0 (`*-nonoise`), and compared
against the port with its `random` param at 0, which zeroes the same terms
(grain rate jitter, window attack jitter, pan spray).

## Deliberate differences from zequencer

`zen.message` (telemetry) is the identity, the transport start click is the
first sample, params are constant for a render, and each history is written
once per sample in its own scope (the reverb's comb/allpass histories inside
the reverb function). None of these touch the audio path's arithmetic.

Two do, deliberately, and each has a flag restoring the original:

- The BPM glide (a 1.5 s one-pole on the tempo) starts at the tempo, not
  at 0 (`--tempo-glide`). From 0 the bar length runs to millions of samples
  for the first seconds, which the port does not reproduce.
- The buffer write heads round `phase * length` to the frame
  (`--raw-writer`). The phasor sums 1/length in double, so now and then the
  product lands just under the frame count and the head writes one frame
  twice and skips the next.
