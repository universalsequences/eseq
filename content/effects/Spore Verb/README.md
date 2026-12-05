# Spore Verb

The small reverb that sits in front of Spores' recording buffer
(`docs/spores-spec.md` §7.2), on its own: per channel a 407 Hz highpass, a
198-sample predelay, four parallel combs with damped negative feedback and
three series allpasses. The left channel's combs run 3 % longer than the
right's. The same reverb runs inside `Spore Halftime`.

## Controls

- **size**: comb length scale (Spores' "delay-rate"; 0.805 is the Spores
  setting, 31-44 ms combs at 44.1 kHz).
- **flanger**: stretches the allpass diffusion (Spores' flanger).
- **feedback**: comb feedback. Spores runs 0.83, up to 0.97 with its
  granular delay; near 1 the negative-feedback combs ring at their lowest
  modes (around 15 Hz) for a long time.
- **damping**: the one-pole in each comb loop.
- **mix**: dry/wet. Spores mixes at half level; here mix = 0 is the dry
  signal at unity.

Sample-count constants follow the sample rate (the original assumed
44.1 kHz).

## Verification

`tools/spores/zen_reference/compare.py --verb` probes the reverb's input and
output in the original zen graph, runs this effect on that input and
compares: within -57 dB at feedback 0.85-0.91, flanger 0-1.
