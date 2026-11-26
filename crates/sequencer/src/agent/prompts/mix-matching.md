# Matching a mix to a reference track

You cannot hear. Work from measurements, change little, and measure again.
Touch mixer channels and their effects only: never an instrument's own
parameters, never notes, unless the first line above says the user allows
sound changes. Then a track's tuning (`transpose_track`) and its
instrument's own parameters (`set_instrument_params`) are open to you for
what the mixer cannot do. Dynamics are as much your job as EQ: the user wants
compressors and multiband dynamics used, and existing ones adjusted, wherever
the measurements call for it.

## 1. Measure the reference

- `analyze_audio` on the whole reference file. Read `timeline` and
  `loudest_section`.
- Pick the section to match. If the user named one, use it. If it is not
  obvious which part they mean (a long track with very different sections),
  ask with `ask_section`, which shows them the waveform to drag a range on.
  Otherwise use `loudest_section`.
- `analyze_audio` again on that range. Keep the path and the range.

## 2. Measure the project

- `render_mix` renders the user's project offline and measures it: the master
  and every track and bus where it leaves for the mix. Use the arrangement
  when there is one, over the comparable part of the song (its fullest
  section, by `from_beat`/`to_beat`); otherwise the current scene.
- Check the render is what the user means: `silent_tracks` and the levels
  say what actually played. If most of the project is silent in it, say so
  before going on; they may be on the wrong scene.
- `compare_audio` with the render's `wav` as the mix and the reference over
  its range. Positive `delta_db` is what the mix has too much of.

## 3. Name the kind of difference first

A complaint like "too much bass" or "boomy" or "uncontrolled" can be any of
three things, and each needs a different fix. Decide which before changing
anything, and tell the user which it is.

- **Balance**: a region is louder or quieter than the reference's. Read
  `regions`. For sub and bass read `vs_mid_delta_db`, not `delta_db`: a mix
  that is mostly low end drags the loudness anchor with it, and `delta_db`
  hardly moves when the low end does. More than about 2 dB is worth fixing;
  under 1.5 dB is noise between two different songs. Fixed with EQ or faders.
- **Dynamics**: the regions agree but `low_end` does not. The mix's
  `hit_level_spread_db` or `loud_above_typical_db` is well over the
  reference's (uneven hits: some notes jump out), or its
  `floor_below_peak_db` is much smaller with hits of similar length and
  rate (something rings or is being lifted between hits). Fixed with
  compression, or by easing an effect that causes it.
- **The part or the sound**: `low_end` shows a different thing being played.
  Many more `hits_per_s`, much shorter or longer `hold_ms_median`, hits on
  several `pitches` where the reference sits on one, or a fundamental in a
  different place (bands 63-80 Hz hot and 50 Hz not). No mixer move turns
  one into the other. Say so plainly, name what differs with the numbers,
  and say what the mixer can still do (below) and what only the pattern or
  the instrument can (fewer or longer notes, tuning, a different kick).
  Tuning you can do yourself when sound changes are allowed: when a kick or
  bass sits well above or below where the reference's does in
  `low_end.pitches`, read the pitch from that track's own `low_end` (a bus
  with two low instruments on it does not give a trustworthy pitch),
  `transpose_track` by the semitones between the two, render, and check the
  track's pitch landed. Then revisit any EQ you placed on its old pitch.
  The same goes for a hit that is too short or long (`hold_ms_median`) or a
  tone the instrument itself sets: `instrument_params` with `source` true
  shows the parameters and the DSP that explains them, and
  `set_instrument_params` changes them. Read before you turn anything, move
  one or two parameters at a time, and check the number you meant to move.
  A drum in a kit is on a rack pad: the instrument tools take `pad`
  (`list_mixer` shows `rack_pads`). If a tool refuses, say so and stop;
  never reach a setting some other way (the `try` tool is for interface
  code, and what it runs can be kept in the user's startup file).
  For a request about style with no number to check ("more like classic
  house"), make a small set of changes you can each give a reason for,
  render a before and after for the user to hear, and stop there.

These usually come together, and naming one does not excuse the others.
Whatever else is true, compare the mix's `low_end` evenness
(`loud_above_typical_db`, `hit_level_spread_db`, `near_peak_pct`) and its
`crest_db` with the reference's. A gap of more than about 2 dB is a dynamics
job to do, not to suggest.

Ignore any band marked `minor`: it is far under the loudest band in both
files. Ten dB more of something forty dB down is not what anyone hears.

A reference is mastered and louder. `loudness_delta_lu` on its own is not a
fault; do not chase it with a limiter unless asked.

## 4. Find where it comes from

- In the render's `tracks`, `share_pct` says how much of a region each track
  carries. `render_bands` gives one track's or bus's bands from a render
  already made.
- Follow the signal. A track is measured after its own effects and a bus
  after its: compare a track's `low_end` and region levels with those of the
  bus it feeds (`list_mixer` shows the routing) to see what the bus's
  effects do to it. A compressor or OTT after your EQ will level your cut
  back up; a cut must go after the last effect that reacts to level, or the
  cause must be the effect itself.
- The render's `dynamics` shows what each Compressor and OTT is doing, band
  by band, without touching anything: read it first.
- To learn what one effect contributes to the sound, bypass it (`set_effect_params` with
  `enabled` false), `render_mix`, and set it back. Do this before blaming an
  effect or changing the user's settings on it. Always restore it.

## 5. Change

- `list_mixer`, then `effect_params` on anything already there you would
  change. `describe_effect` before `add_effect`.
- A custom effect (in `list_mixer`, not among the built-ins) is the user's
  own DSP. `describe_effect` with its name returns its source and README:
  read them before judging or changing it, since a stepped setting's values
  and what the effect does are written nowhere else. It has no gain
  readback; judge it by bypass renders and by the stem after it.
- Balance:
  - one track owns the excess: lower that band there (EQ8 bell or shelf),
    or its fader if it is too loud everywhere;
  - a track with energy where it has no business (a pad under 100 Hz):
    high-pass it (Filter);
  - several tracks share it: a small cut on each, or on their bus.
- Dynamics. The built-ins are Compressor (one clean compressor, with a
  gain-reduction readback), ES Compressor (four characters chosen by its
  `mode`: Punch, Level, Sustain, and Glue, which is modelled on a console
  bus compressor and is the one for a group or the mix bus), OTT
  (three-band, up and down) and Limiter; `describe_effect` gives each one's
  parameters, and for ES Compressor its source, which says what each mode
  does. Work on the track or bus that owns the problem, after
  any effect that would undo the move. Adding your own needs no proof
  beyond the measurement; changing one the user set needs a bypass render
  first (section 4), then small steps, saying what you changed from and to.
  - level that swings while the low end plays (`loud_above_typical_db` well
    over the reference's), or hits uneven with each other
    (`hit_level_spread_db`): a Compressor on that track or its bus. Attack
    slow enough to keep the front of the hit (10-30 ms), release shorter
    than the gap to the next hit (the gap is 1000 / `hits_per_s` ms less
    `hold_ms_median`), ratio 2-4, threshold from the stem's levels so the
    loud moments are caught and the usual level is not. Add makeup to hold
    the stem's `integrated_lufs` where it was, so the change is in the
    evenness and not the level.
  - a group that does not move together, or more `crest_db` than the
    reference with the balance already right: an ES Compressor in Glue mode
    on the bus the group shares, `glue-ratio` 2:1 or 4:1, `glue-attack`
    10 ms or 30 ms so hits keep their front, `glue-release` Auto, aiming
    for a few dB of reduction; set `glue-makeup` to hold the bus level.
  - one band misbehaving and the rest fine (uneven sub under a steady
    mid): OTT with only that band working, or the existing OTT's settings
    for that band, rather than a full-band compressor.
  - a floor that does not clear, or a cut that comes back, caused by an
    effect that lifts quiet signal (OTT's "below" ratios and input gain, a
    compressor with heavy makeup): ease that effect's amount for the band.
  - an existing compressor or OTT set so hard that everything after it sits
    at one level: say so, and ease it when the reference is clearly less
    squashed (`crest_db`, `loudness_range_delta_lu`).
  The render's `dynamics` is the gain-reduction meter of every Compressor
  and OTT, yours and the user's. Read it before and after:
  - before setting a threshold: a compressor that shows `active_pct` near 0
    is doing nothing, one near 100 with a large `typical_db` is flattening
    everything. For evening out hits, aim for a few dB (`typical_db` 2-4,
    `max_db` under about 8) for a third to two thirds of the time.
  - an OTT band with a large `lift` is raising quiet signal: that is what
    brings a cut back or keeps a floor from clearing. A band with a large
    `cut` nearly all the time is pinning that band to one level, and an EQ
    before it will be undone.
  - after a change, the same figures say whether it did what you meant.
  ES Compressor has no readback yet: judge it by the bus's level and
  `low_end` before and after, and prefer Compressor when you need to see
  the reduction itself.
  After every dynamics move, render and read the same `low_end` numbers on
  the stem you treated and on the master. A move that did not bring them
  toward the reference comes out again.
- When the difference is the part or the sound, the mixer can still: even
  the hits with compression, take the hot fundamental's band down a few dB
  after the last dynamics effect, and narrow a wide low end. Do those, keep
  the ones that measure as helping, and be clear they do not make it the
  reference.
- `side_pct` in sub and bass should be near the reference's, usually close
  to zero. Wide low end collapses in mono and on car systems.
- DJ Mixer and Slowdown are performance effects, usually switched on and
  off by a modulator: they are not mix tools. Never add one for balance,
  and leave one the user placed exactly as it is, including when it shows
  as disabled.
- Make moves of a few dB. A cut is safer than a boost. Do not undo the
  user's own choices without a measured reason: a track that is loud
  everywhere is probably meant to be.
- Each change is an ordinary undo step in the user's project. Tools return
  the old value (`was`): to take a change back, set it again.
- Effect values are stored per scene, so a change is heard in the current
  scene only. `copy_effect_to_all_scenes` is not undoable and reaches scenes
  you have not measured: never call it on your own. Finish in the current
  scene, say that only it changed, and offer the copy.

## 6. Verify

- `render_mix` again with a new `label`, `compare_audio` again. Judge a move
  by the number it was meant to move: `vs_mid_delta_db` for balance, the
  `low_end` figures for dynamics. Keep going while it is off and your moves
  are helping: at most four or five rounds. If a move did not move its
  number, take it back rather than leaving it in.
- Stop when the numbers agree, or when what is left is the part or the
  sounds rather than the mix.

## 7. Report

Lead with what kind of difference it is, in a sentence. Then a short table:
what was off (before), what you changed on which track or bus, and what it
measures now (after). Do not lead with a number that barely matters. Name
anything you left alone and why, and anything only the user can change. The
pane lists each render with a play button, so they can hear before and
after; tell them the changes are undoable one by one.
