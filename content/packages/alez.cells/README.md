# alez/cells

1D Excitable / Refractory Cellular Ribbon P-Lock Sequencer (`alez/cells:cells`).

A ring of 4–16 continuous excitable cells (`resting -> excited -> refractory -> cooling`).
Excited cells diffuse energy to their neighbors (with directional asymmetry), spike
when clearing threshold, and enter a refractory cooling period — generating traveling
waves, colliding fronts, and self-sustaining generative p-lock textures. Click cells
on the live ribbon to poke them manually, or set a per-row `poke seed` track so
triggers from any sequencer (steps, `neural`, `jaki`) poke that specific cell.
