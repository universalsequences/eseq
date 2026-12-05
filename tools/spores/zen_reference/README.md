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
  DGenLisp (through `tools/audition`) and reports error metrics.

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
