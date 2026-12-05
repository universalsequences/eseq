# Spore Roll

The stutter / roll of Spores' gate quadrant (`docs/spores-spec.md` §1.4,
§7.2) as a transport-locked beat repeat.

Every interval a repeat window opens: its first grid of audio plays through
and is recorded, then that slice repeats until the window closes.

## Controls

- **amount**: the quadrant drive; picks the interval as Spores did. Off at
  0; every 64 32nds (two bars) above 0, 24 from 0.2, 16 from 0.6; above 0.85
  a continuous roll every 8 32nds (a quarter note) with the window always
  open.
- **grid**: the repeated slice, 1/32, 1/16 or 1/8.
- **gate**: the window's share of the interval (held at 1 while rolling).

Repeats get 1.5 ms fades at both ends and the switch between dry and
repeats a 1 ms glide.

DJ Mixer's synced loop was considered for this (spec §7.2) and cannot do
it: its loop lengths are 1/16 to 2 bars in powers of two, so there is no
24-32nd cycle, and it has no interval/gate pattern, only a held loop.

Tempo and beat come from the host through the reserved `host_bpm` and
`host_beat` params (`content/authoring/effect-reference.md`); with the
transport stopped the pattern free-runs.
