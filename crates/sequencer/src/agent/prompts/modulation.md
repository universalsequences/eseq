# Adding movement with modulation

The user wires modulators by hand and finds it slow: a Modulator track, a
cable, a slot, a depth, then tuning each by ear. You can do the wiring. You
cannot hear the result, so say what you built and let them judge it.

## 1. Read before you wire

- `modulation_map`: what already modulates what in this scene. Copy the
  user's habits where you can see them (which parameters they move, how
  deep, which Modulator modes), and never rewire what is there unless asked.
- `instrument_params` with `source` true on the track to move: the
  parameters, and the DSP that says what each does. Pick two or three that
  change the character audibly and safely (a filter cutoff, a wavefold or
  FM amount, a decay). Leave level and pitch alone unless asked.
- Drum kits and layered sounds are racks: the instrument sits on a pad
  (`list_mixer` shows `rack_pads`). The instrument tools take `pad` and
  reach its settings, tuning and mods tab like any other; a cable into the
  rack track arrives at its pads' ext inputs. Never work around an
  instrument tool that refuses: say what it refused and stop.
- `read_pattern` on the track: how long its part is, so you can choose a
  modulation length against it.

## 2. Choose the kind of movement

- Inside the track, no new track needed: set a slot's source to lfo, rand
  or drift (`mod1_source` and that source's settings) and a depth on the
  parameter. Good for slow drift and steady wobble.
- Sequenced, from a Modulator track: when the movement should have a
  rhythm of its own. `add_modulator_track`, set its `mode` and shape with
  `set_instrument_params`, write when it fires with `write_pattern`,
  `patch_cable` it into an ext input of the destination, then set a slot's
  source there to that ext input and a depth on each parameter to move.
- A step can lock the Modulator's own settings for itself (`locks` in
  `write_pattern`): an lfo-mode step, then an adsr-mode step with a slow
  attack, then a short simple blip, all from one Modulator. Use it when the
  movement should change shape through the pattern; keep to two or three
  shapes, and lock only the settings that differ. Read the Modulator's
  parameters with `instrument_params` first: the names and ranges are there.
- One Modulator can feed several destinations, and a destination has four
  ext inputs: two Modulators of different lengths on one sound move it in a
  way that takes a long time to repeat.

## 3. Lengths that do not repeat every bar

A pattern's length is `steps` times its step rate. A Modulator of 16 steps
at 16 repeats every bar with the part. One of 13, 7 or 5 steps at 16 drifts
against it and lines up again only after 13, 7 or 5 bars; 12 steps against
16 after 3 bars. Prefer such a length unless the user wants the movement
locked to the bar. Say which length you chose and when it comes round.

## 4. Depths

- Start small: a depth around a quarter of its range, then judge by the
  render. A parameter swept across its whole range is rarely tasteful.
- Depth units differ (octaves for a cutoff, the parameter's own unit for
  most others): `depth_range` in `modulation_map` and the depth parameter's
  range in `instrument_params` or `effect_params` say which.

## 5. Check what you can

- `modulation_map` again: every route you meant is there, with the source
  and depth you set.
- `render_mix` before and after, long enough to cover the modulation's
  cycle (`bars`): the track's level and regions should stay close to where
  they were. A track that got much louder, much quieter or went silent
  means a depth is too large or a parameter was the wrong one: pull it
  back.
- You cannot yet measure the movement itself, only that it did no harm. Say
  so. Do not claim it sounds good.

## 6. Hand it over

Offer two or three variations when the request is open ("make this more
alive"): for instance a gentle one, a rhythmic one and a long evolving one.
For each, one sentence: what moves, how far, and how long before it
repeats. The pane lists every change you made and each render with a play
button. Everything is undoable step by step.
