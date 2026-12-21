# Spores push moves

Rev 1, 2026-12-19. Replaces the DJ-mixer FX section of
`docs/spores-dj-fx-spec.md` (its strip, Color bar and g/h/j b/n/m keys are
gone; its bus layout, reconciler, measurements and the `alez.fx.catalog`
Beat/Color entries remain as a library).

## Idea

A keyboard and mouse are not a DJ mixer. A **move** is an opinionated effect
setup played from the orb, Teenage Engineering push-effect style: a row of
symbol-only buttons above the cards (drawn `defwidget`s that animate while
engaged, no text).

- **Push:** hold the move's key; it is on while held. Hold 1/2/3 as well to
  aim it at those cards (default: every stem). The aim is forgotten on
  release.
- **Latch:** click its button (or Shift + key). It stays on until clicked
  again or Esc. While latched, click cards (or press 1/2/3) to aim it.
- **Engaged**, the move owns the orb: its X/Y (0…1, centre 0.5, y up) drive
  the move's channels, the orb's quadrant FX rest, and the corner labels show
  the move's axis ends. Aimed cards get a green border.
- **Released**, each channel goes to its `:rest`, or holds (nil) so a delay's
  tail does not glide, over `:release` seconds.

## Data (`alez.fx.moves`)

A move: `:id :label :icon :key :x-labels :y-labels :strip :return :channels`.
A channel is one owned macro per card (`spores/<id>/mv-<move>-<ch>-<card>`):
`:value |x y|`, `:rest`, `:release`, `:targets ((tag param lo hi curve) …)`;
lo/hi and device `:init` values may be `(:beats n)`, the enum option nearest
n beats. Retune with `override` on `move-entries`.

Every move's devices stay loaded at rest on every card (adding a device costs
18–31 ms and can click): strip moves on "<Group> Strip" (≤ 8 devices for the
whole bank), the return move on "<Group> FX" behind a Utility input gate (one
return move per bank). Card tracks send at unity to the return only while the
bank has a return move; the gate also closes when the card is muted or another
soloed (sends tap the tracks before the card bus).

## Factory bank

| Key | Symbol | Move | X | Y | Devices |
| --- | --- | --- | --- | --- | --- |
| t | drop (drips on the beat) | Drip: echo throw, tail rings on release | echo time 1/16 → 1/4, held | feedback, held | return: Utility gate, Space Echo (tape age 0: no hiss, sleeps idle) |
| g | stick figure (dances on the beat) | Dance: transport-locked beat repeat | slice 1/32, 1/16, 1/8 | upper half: trance-gate chop | strip: Spore Roll (continuous), Spore Gate |
| b | whirlpool (spins) | Wash: dissolve | LP ← clean → HP | reverb depth (mix ≤ 48 %, +18 dB wet gain), surfaces over 1.2 s | strip: Filter LP, Filter HP, Reverb |

Dance first used the DJ Mixer's roll: it loops the last N beats from the
press (off the grid) and its length smooths, so dragging X smeared it. Spore
Roll records a slice on each quarter-note beat and repeats it to the next.

## Verified

`crates/sequencer/src/ui/host_kinds/tests/spores_dj_fx.rs`: chains and
mappings resolve; push, aim, latch, card-click aim, release glides; mute/solo
close the return gate; audio: every move's tail at full pad vs rest, strip dry
at rest, return silent at rest, Dance output periodic at a 1/16 (0.78 vs 0.00).

## Next

- Up to 8 moves and a way to define your own (and a library of banks).
- Per-move tuning by ear.
