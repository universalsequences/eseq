# M-VAVE FM-1 (eseq controller firmware)

The factory UI automatically loads `eseq.midi-fm1` from
`content/ui/midi-fm1.lisp`. It matches the input and output named
**FM-1 eseq**: an FM-1 running the controller firmware (ctl 0.7 or later)
from the `eseq-ctl` branch of the Felucca fork (`firmware/ctl/`), not the
stock firmware or Felucca itself. Enable the input in File > Settings if it
was previously disabled. The assignments are editable Lisp.

## The current track

The device is on one track at a time, the **current track**, and selecting
and arming are one thing on it:

- turning SELECT walks the track list and arms the row it lands on,
  disarming every other track and drum rack, and selects it;
- a drum rack is one row: landing on it arms the rack, so the keys play its
  pads (its first pad is selected);
- a track or rack armed from the computer becomes the current track too,
  even when another track is selected. With several armed, the armed rack
  holding the selected track wins, then the selected track if it is armed,
  then the armed rack, then the first armed track; with nothing armed it is
  the selected track.

### Inside a drum rack

SEL on a drum rack's row opens it: the list becomes the rack's own row
("< Kit") and its pads under it, and the pad last played on the rack (else
its first) is armed alone, the rack disarmed. A pad is then a track like any
other: the keys play it as an instrument, REC records into it, SEQ shows its
steps, EDIT held clears it. SELECT walks the pads and the rack's own row (the
whole rack armed); it stays inside. SEL or HOME closes the rack, back on its
row with the whole rack armed, and SEL opens it again on the pad it was on.

The keys play the current track, SEQ mode edits its steps, KNOB 1–4 are its
macros and EDIT held clears its pattern.

SEQ is the keys' mode (notes or steps); GLO and EDIT are layers over the
knobs, one at a time, over either. HOME leaves all three.

| Control | Action |
| --- | --- |
| Keys | Play the armed instrument (not mapped: ordinary notes) |
| OCT- / OCT+ | Shift the keys by octaves, on the device |
| SELECT | Previous / next row of the track list: armed and selected |
| KNOB 1–4 | First four macros of the current track's Instrument Rack (nothing on a drum rack) |
| PRESETS | Previous / next scene, using the transport's launch quantization |
| PLAY / REC | Toggle playback / recording; lit while playing / recording |
| EDIT (short press) | Switch EDIT mode: KNOB 1–4 are the pattern's length, timebase, swing and the tempo |
| SEL | Open the drum rack you are on; in one, close it |
| HOME | Back to the top: out of SEQ, GLO and EDIT mode, out of an open drum rack (the rack armed again) |
| EDIT (hold 1 s) | Clear the current track's pattern (a drum rack: every pad's); undoable |
| MASTER pot | Mix/master volume |
| SEQ | Switch SEQ mode on and off (the keys: steps or notes) |
| GLO | Switch GLO mode on and off (GLO or EDIT: the knobs' layer, one at a time) |

The other buttons (FX, ENV, LFO, ARP, SAVE) and ALGORITHM in
keyboard mode send CCs that nothing is mapped to yet.

## The screen

- Right: the track list in display order. A plain group is a header with its
  members indented under it; a drum rack is one row with a pad icon. The
  current track is highlighted and an armed one has a red dot. It scrolls to
  keep the current track in view.
- Left: the current track's full name (two rows), what it is and whether it
  is armed (and how many more are), four lines (the project in keyboard
  mode, the knobs' values in SEQ and GLO mode), the mode with the octave,
  and the last control touched.
- Bottom: play or stop, record, the tempo, MET while the metronome is on,
  and bar.beat.

## SEQ mode

With SEQ lit, the 16 white keys are one page (16 steps) of the current
track's pattern:

- a white key toggles its step;
- a lit key is a step that is on, and the playhead runs across the page;
- ALGORITHM turns the page when the pattern is longer than 16 steps;
- the black keys do nothing.

A short press on an off step turns it on, on an on step turns it off. Hold
steps and turn KNOB 1–4 to set them (p-locks): transpose, velocity, duration
and the ratchet (retrig and rate together: 1 to 32 hits spread evenly across
the step). A step a knob set stays on when let go. The screen graphs that
value across the page while you turn, and the line under the name says
which step and what it is.

With nothing held, playing and recording, KNOB 1–4 print the same four into
the steps as they play, as the sequencer footer's pickers do: the value
starts from the step under the playhead, and the print ends a moment after
you stop turning. The screen becomes a colourful pixel graph of what is
printed, each step flashing as it is written (its key flickers too). With
nothing held and not recording, the knobs do nothing in SEQ mode. The
pattern's length, timebase and swing are on EDIT mode's knobs.

On a drum rack there are no steps to show yet: the keys are dark and the
screen says SEL opens it to pick a pad.

The device keeps no pattern of its own. A key press asks eseq to toggle the
step, and the LEDs change when eseq sends the page back, so they always show
what eseq has.

## EDIT mode

A short press on EDIT: KNOB 1–4 are the current track's pattern length (in
steps), timebase, swing, and the tempo. The keys stay what they were, so in
SEQ mode you see the steps as the pattern changes.

## GLO mode

With GLO lit, KNOB 1–4 are global settings (the keys still play):

| Knob | Setting |
| --- | --- |
| KNOB 1 | Metronome: clockwise on, back off |
| KNOB 2 | Record quantize (off, 1/16 … 1 bar) |
| KNOB 3 | Scene transpose, in semitones (−48 to +48) |
| KNOB 4 | Tempo |

A drum pattern with a click: land on the rack with SELECT, hold EDIT to clear
it, GLO and KNOB 1 for the metronome, REC and play. Then SELECT to a synth
(the rack disarms) and record over it.

## Protocol

From the device, on MIDI channel 1: notes from F3 (53), buttons CC 102–113
(127 down, 0 up), relative encoders CC 20–26 (two's complement), MASTER CC 7,
and CC 111 for the mode (127 SEQ, 0 keyboard). EDIT (CC 106) sends 127 only
once held for a second, and 0 when let go after that. In SEQ mode, on
channel 2: notes 0–15 for the steps, CC 25 for the page knob and CC 20–23
for KNOB 1–4. CC 107 is GLO mode (127 on, 0 off); in it, on channel 3:
CC 20–23 for KNOB 1–4; SEQ mode's knobs send CC = 0 once still for 250 ms
(let go), which ends a print. EDIT mode is CC 114 (127 on, 0 off); in it, on
channel 4: CC 20–23 for KNOB 1–4. HOME (CC 108) leaves SEQ, GLO and EDIT mode
on the device first (CC 111, 107, 114 = 0). SEL is CC 103.

To the device, SysEx `F0 7D 45 cmd … F7`, at most 44 data bytes each, sent
with the `midi-send` host command
(`(host-command "midi-send" (dict :device name :bytes (list …)))`; a string
in the list stands for its ASCII bytes, anything else as `?`):

| cmd | data | |
| --- | --- | --- |
| `01` | page, pages, 16 step bytes | The page shown (0-based), how many there are (0: nothing to show, a drum rack), each step 0 off / 1 on |
| `02` | step | The playhead within the shown page, 0–15, or `7F` for none |
| `03` | line, text | The left pane: 0 the current track's name, 1 under it, 2–5 four lines |
| `04` | flags, bpm (2), bar (2), beat | Flags 1 playing, 2 recording, 8 metronome; then tempo and bar (14 bit, high 7 bits first) and beat (1–4) |
| `06` | row, flags, name | A row of the track list (0–10). Flags: bits 0–1 depth, 4 current, 8 armed, 16 a group's header, 32 a drum rack |
| `07` | rows, total, first | How many rows are shown (the rest blank), of how many, from which (the scroll bar) |
| `08` | param, 16 levels | The graph of a step value set on held steps or printed, across the shown page: param 0 transpose (63 none), 1 velocity, 2 duration, 3 ratchet; each 0–126, 127 a step without a trig. `08 7F`: over |
