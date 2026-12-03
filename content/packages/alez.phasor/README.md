# alez/phasor

Coupled-phase / interference parameter-lock sequencer (`alez/phasor:phasor`).

1–8 phase oscillators coupled through an interactive N×N matrix (Kuramoto-style
pull toward sync with positive coupling, antiphase dispersion with negative
coupling). Each oscillator maps its phase, neighbor phase-difference, weighted
interference sum, or zero-crossing pulse onto any track parameter (`instrument`,
`fx`, `rack-macro`, `rack-slot`, `step`), sculpting both sustaining voices and
landing hits via `:lock true`.
