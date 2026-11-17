# Rebirth 303

A DGenLisp port of the TB-303 voice of Propellerhead's ReBirth RB-338 2.01, as
documented by the Acid-Recall reimplementation:

- Source: https://github.com/smldms/Acid-Recall (GPL-3.0),
  `crates/orb-engine/src/tb303.rs` (voice, note-on, both sound models) and
  `crates/orb-engine/src/tables/mod.rs` (filter table, pitch table, cutoff
  smoother).
- eseq is GPL-3.0-only, the same licence.

The voice is pure synthesis: no sample, table dump or other file of the
original is stored here. The filter and pitch tables are closed-form and are
evaluated in `dsp.lisp`.

What differs from the original, on purpose:

- The original is a 16-step pattern device. Here a note's accent is its
  velocity (`accent_thresh`) and a slide is a legato note.
- A new voice's cutoff smoother starts settled on the knob instead of at 0.5.
- The knobs take any value in 0..127 instead of integers only.
- The original runs at 44100 Hz; other rates rescale every coefficient.

Checked at 44100 Hz against an independent Python transcription of the same
source (both sound models; plain, accented and slid notes): the waveforms
agree to about 1e-4 of their RMS, the float32 rounding of the DSP.
