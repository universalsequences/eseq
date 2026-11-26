# alez/wake

Reactive Echo / Shadow P-Lock Sequencer (`alez/wake:wake`).

Runs no pattern of its own — instead, each lane watches audible hits on a source
track (from the step sequencer, `alez/neural:neural`, `alez/jaki:jaki`, or MIDI FX),
extracts a musical feature (`vel`, `pitch`, `density`, `env`, or `fold`), delays it
by 0–16 sixteenths, smooths it with slew/decay, and fires trigless + hit-window
parameter locks onto any target track parameter.
