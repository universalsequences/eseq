# Spore Halftime

The halftime engine of Spores (zp-shield, 2023), ported from its zen graph
(`docs/spores-spec.md` §7.1). The input runs through a small Schroeder
reverb per channel and is recorded, channels swapped, into a one-bar loop
locked to the transport. Four overlapping grain voices read it back.

## Controls

- **halftime**: the read head sweeps half a bar every 4 beats and the grains
  play an octave down: tape halftime, eight grains a beat. Also sets the
  wet amount.
- **granular** (0..0.7): granular delay. Four grains a beat, each voice a
  further 128th-note behind, slight pitch jitter, pan spray, allpass
  diffusion and feedback into the reverb. Ignored for the clock and grain
  rate while halftime is up.
- **grid**: the granular delay step, from 8ths or from triplet 8ths.
- **reverse**: the whole bar, backwards, once a bar. **wet** is its wet
  amount; **flanger** lengthens the reverb's allpass diffusion.
- **random**: scales every random draw (pitch jitter, window attack, pan
  spray). 0 makes the effect deterministic.

The wet signal replaces the input by max(granular, halftime, wet). With
halftime off, the opposite channel's reverb returns at 0.4.

Tempo and beat come from the host through the reserved `host_bpm` and
`host_beat` params (`content/authoring/effect-reference.md`). With the
transport stopped the clock free-runs from where it was; transport start
resets it to the bar like the original's start click.

## Differences from the original

- Sample-count constants (reverb, diffuser and predelay lengths, the
  granular delay step, the filters' 44.1 kHz omega) follow the sample rate.
- One recording buffer: no second buffer and no tempo-change crossfade. A
  tempo change glides the bar length over 1.5 s, as the original, but from
  the current tempo rather than from 0.
- The octave-up voice the original could never reach (granular > 0.75) is
  gone.
- The write head and grain clocks count samples; float32 phases drift.

## Verification

`tools/spores/zen_reference` renders the original zen graph and
`compare.py` there checks this effect against it (44.1 kHz, 120 BPM,
`random` = 0 against noise-free renders): halftime, half halftime and
reverse + flanger match within -46 dB on impulses, noise bursts and a drum
loop. Granular delay is chaotic (its feedback amplifies rounding), so it is
checked over the first 250 ms (-36 dB or better) and by 50 ms envelope (within
0.4 dB).
