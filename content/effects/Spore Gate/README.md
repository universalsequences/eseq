# Spore Gate

The tempo-synced trance gate of Spores' gate quadrant
(`docs/spores-spec.md` §1.4, §7.2): a square gain pattern locked to the
transport.

## Controls

- **amount**: the quadrant drive. Scales the depth, and with rate on auto
  picks the step as Spores' display read it: 1/4 below 0.7, triplet 1/8
  below 0.95, else 1/16. At 0 the gate stays open.
- **rate**: auto, or a fixed 1/4, 1/8T or 1/16.
- **depth**: how far the gain drops in the closed part of each step.
- **duty**: the open part of each step.
- **smoothing**: one-pole time constant on the gain edges, in ms.

Tempo and beat come from the host through the reserved `host_bpm` and
`host_beat` params (`content/authoring/effect-reference.md`): the pattern
re-locks to the transport every block, free-runs while it is stopped and
restarts at the transport position when it starts.
