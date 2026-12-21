"""Generate content/instruments/Synths/Fossil/dsp.lisp.

Fossil — Corpus-Native Neural-Modalys & KV-Cache Exciter Synthesizer:
  - 16 real 64-mode physical modal bodies extracted directly from VSCO-2-CE (CC0) &
    ESC-50 (CC-BY) recordings (body_ratios, body_losses, body_gains, body_pan_l/r).
  - Continuous 2-D Hero Corpus Atlas (RBF log-frequency & log-decay modal interpolation
    + smooth 3-D latent conditioning), with full Body <-> Exciter Split cross-wiring!
  - @hop 512 (86.13 Hz) 2-Layer Causal FiLM Split-Half RoPE SwiGLU StreamingLLM
    KV-Cache Transformer (`T_cache=32 @sinks 4`, `d=48, H=4, d_h=12, d_ff=96`) that
    DIRECTLY drives the 64-mode resonator bank with 24 physical channels:
      * 16-band modal excitation spectrum -> 64 modes via `BAND-TO-MODE`
      * Tonal/bow harmonic drive + micro-transient impact clusters + modal-coupled friction
      * Live damping bloom/choke, pitch-lockable corpus bend, inharmonic warp, rattle bite
  - 4-regime physical Autechre Swarm re-exciter (`Chaos / Bounce / Ratchet / Flux`),
    unilateral physical Rattle + Jawari stops, velocity-tap self-feedback, 8-line
    unitary Householder scattering chamber, and 5-slot Neural-Physical Mod Matrix.
"""

import json
import math
import os
import numpy as np

INST_DIR = "content/instruments/Synths/Fossil"
D_DIR = os.path.join(INST_DIR, "data")
W_DIR = os.path.join(INST_DIR, "weights")
OUT_DSP = os.path.join(INST_DIR, "dsp.lisp")

N_BODIES = 16
N_MODES = 64
N_BANDS = 16
EXC_DIM = 24
HOP = 512
TC = 32
D = 48
H = 4
DH = 12
DFF = 96

EXP_PERIODS = [0.04, 0.20, 0.70, 2.20]
SIN_PERIODS = [0.12, 0.38, 1.05, 2.80]
TANH_IDXS = {18, 20, 21, 22}


def fmt_tensor(name, vals, shape):
    s_shape = " ".join(str(x) for x in shape)
    lines = []
    row = []
    for v in vals:
        row.append(f"{float(v):.6g}")
        if len(row) == 12:
            lines.append("  " + " ".join(row))
            row = []
    if row:
        lines.append("  " + " ".join(row))
    return f"(def {name} (tensor @shape [{s_shape}] @data [\n" + "\n".join(lines) + "]))"


def main():
    manifest = json.load(open(os.path.join(D_DIR, "atlas_manifest.json")))
    landmarks = manifest["landmarks"]
    body_opts = " ".join(f'"{lm["short_name"]}"' for lm in landmarks)

    # Precompute log(ratios) and log(losses) for smooth log-domain RBF modal interpolation across the Atlas!
    ratios = np.array(json.load(open(os.path.join(D_DIR, "body_ratios.json"))), dtype=np.float64).reshape(N_BODIES, N_MODES)
    losses = np.array(json.load(open(os.path.join(D_DIR, "body_losses.json"))), dtype=np.float64).reshape(N_BODIES, N_MODES)
    log_ratios = np.log(np.maximum(1.0, ratios))
    log_losses = np.log(np.maximum(0.25, losses))
    with open(os.path.join(D_DIR, "body_log_ratios.json"), "w") as f:
        json.dump([round(float(x), 6) for x in log_ratios.ravel()], f, separators=(",", ":"))
    with open(os.path.join(D_DIR, "body_log_losses.json"), "w") as f:
        json.dump([round(float(x), 6) for x in log_losses.ravel()], f, separators=(",", ":"))

    atlas_xy = np.array(json.load(open(os.path.join(D_DIR, "atlas_xy.json"))), dtype=np.float64).reshape(N_BODIES, 2)
    ax_vec = atlas_xy[:, 0].tolist()
    ay_vec = atlas_xy[:, 1].tolist()

    # Default to Church Bell (2) — unmistakably resonant real-corpus anchor
    def_id = 2

    # Clock constant vectors [1 13]
    clk_rate = [0.0] + [1.0 / p for p in EXP_PERIODS] + [1.0 / p for p in SIN_PERIODS] + [1.0 / p for p in SIN_PERIODS]
    clk_phase = [0.0] * (1 + len(EXP_PERIODS) + len(SIN_PERIODS)) + [1.5707963] * len(SIN_PERIODS)
    clk_is_exp = [0.0] + [1.0] * len(EXP_PERIODS) + [0.0] * (2 * len(SIN_PERIODS))
    clk_is_sin = [0.0] * (1 + len(EXP_PERIODS)) + [1.0] * (2 * len(SIN_PERIODS))
    clk_onset = [1.0] + [0.0] * 12

    slot_idx = list(range(TC))
    sink_mask = [1.0 if i < 4 else 0.0 for i in range(TC)]
    past_mask = [0.0 if i < 4 or i >= 24 else 1.0 for i in range(TC)]
    sig_mask = [0.0 if i in TANH_IDXS else 1.0 for i in range(EXC_DIM)]
    tan_mask = [1.0 if i in TANH_IDXS else 0.0 for i in range(EXC_DIM)]
    mode_nz = [0.0] + [1.0] * (N_MODES - 1)
    # Spectral tilt ramps [-1 .. +1] across 64 modes for the user's `bright` knob
    mode_tilt = np.linspace(-1.0, 1.0, N_MODES).tolist()
    # Physical coupling shape for unilateral rattle/jawari/feedback tap across 64 modes
    cpl_phi = [round(math.sin((k + 1) * 0.73) * (1.0 / ((k + 1) ** 0.35)), 5) for k in range(N_MODES)]
    fb_tap = [round(math.cos((k + 1) * 0.59) * (1.0 / ((k + 1) ** 0.30)), 5) for k in range(N_MODES)]
    fb_drv = [round(math.sin((k + 1) * 1.13) * (1.0 / ((k + 1) ** 0.32)), 5) for k in range(N_MODES)]
    # Corpus-native harmonic bow/blade mask [1 16]: ONLY genuinely bowed/continuous-harmonic families
    # (Cello Arco [0], Violin Trem [1], Hand Saw [14]) drive the harmonic sawtooth by default;
    # struck/plucked/metallic/foley anchors have ZERO 261 Hz drone hum even on the raw Hero Atlas!
    body_tonal_mask = [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.65, 0.0]
    # Chaos jitter scale [1 24] for KV Temp / Glitch exploration
    jit_sc = [0.65] * 16 + [0.75, 0.85, 0.70, 0.75, 0.60, 0.45, 0.65, 0.80]

    dsp = f""";; Fossil — Corpus-Native Neural-Modalys & KV-Cache Exciter Synthesizer.
;;
;; GENERATED by tools/fossil/gen_dsp.py — edit the generator, not this file.

(use-defmacro modal-coefs)
(use-defmacro modal-predict)
(use-defmacro modal-point)
(use-defmacro modal-advance)
(use-defmacro mallet-predict)
(use-defmacro mallet-advance)
(use-defmacro felt-contact)

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

;; ============================================================================
;; Parameters
;; ============================================================================

;; Hero 2-D Corpus Latent Atlas + Body <-> Exciter Split Cross-Wiring
;; (atlas_x, atlas_y) are continuous [-1..+1] offsets from the selected `body` landmark on the 2-D Atlas!
(param atlas_x @group atlas @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param atlas_y @group atlas @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param body @group atlas @default {def_id} @options [{body_opts}])
(param exciter @group atlas @default {def_id} @options [{body_opts}])
(param split @group atlas @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; Neural Physical Exciters + 4-Regime Autechre Swarm
(param tonal @group exciter @default 1.0 @min 0.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.5)
(param imp @group exciter @default 1.0 @min 0.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.5)
(param fric @group exciter @default 1.0 @min 0.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.5)
(param swarm_mode @group exciter @default 0 @options ["Chaos" "Bounce" "Ratchet" "Flux"])
(param swarm @group exciter @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param swarm_rate @group exciter @default 14.0 @min 0.5 @max 120.0 @unit Hz @mod true @mod-mode additive @mod-depth-min -40.0 @mod-depth-max 60.0 @mod-unit Hz)
(param swarm_scat @group exciter @default 0.60 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; Corpus 64-Mode Resonator Mutation
(param inharm @group body @default 0.0 @min -0.85 @max 0.85 @mod true @mod-mode additive @mod-depth-min -0.85 @mod-depth-max 0.85)
(param damp @group body @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param bright @group body @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param pitch_lock @group body @default 1.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param spread @group body @default 0.75 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param tune @group body @default 0.0 @min -24.0 @max 24.0 @unit st @mod true @mod-mode additive @mod-depth-min -12.0 @mod-depth-max 12.0 @mod-unit st)

;; Physical Unilateral Contact Stops (Rattle / Jawari / Self-Feedback)
(param rattle @group mutate @default 0.15 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param rattle_gap @group mutate @default 0.35 @min -0.25 @max 1.0 @mod true @mod-mode additive @mod-depth-min -0.8 @mod-depth-max 0.8)
(param jawari @group mutate @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param air_mix @group mutate @default 0.35 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param fb_amt @group mutate @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param fb_delay @group mutate @default 0.22 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -0.8 @mod-depth-max 0.8)

;; KV-Cache Neural Exciter Brain (@hop 512 = 86.13 Hz)
(param kv_mode @group brain @default 0 @options ["Live" "Freeze" "Reverse" "Glitch"])
(param rate @group brain @default 1.0 @min 0.15 @max 5.0 @unit x @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 3.0)
(param z_x @group brain @default 0.0 @min -2.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -2.0 @mod-depth-max 2.0)
(param z_y @group brain @default 0.0 @min -2.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -2.0 @mod-depth-max 2.0)
(param temp @group brain @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param recall @group brain @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param scatter @group brain @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param cyber_fb @group brain @default 0.65 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.5)

;; 8-Line Unitary Scattering Space & Output
(param space_mix @group space @default 0.22 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param space_size @group space @default 0.36 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param space_decay @group space @default 0.48 @min 0.0 @max 0.96 @mod true @mod-mode additive @mod-depth-min -0.9 @mod-depth-max 0.9)
(param vel_sens @group space @default 0.70 @min 0.0 @max 1.0)
(param level @group space @default 0.95 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -0.95 @mod-depth-max 0.55)

;; Amp ADSR
(param amp_attack_ms @group env @default 1.0 @min 1.0 @max 5000.0 @unit ms)
(param amp_decay_ms @group env @default 650.0 @min 1.0 @max 5000.0 @unit ms)
(param amp_sustain @group env @default 1.0 @min 0.0 @max 1.0)
(param amp_release_ms @group env @default 2200.0 @min 1.0 @max 10000.0 @unit ms)

;; 5-Slot Neural-Physical Mod Matrix
(param m1_src @group matrix @default 1 @options ["Off" "Sink" "Past" "KV Chaos" "Exc Flux" "Energy" "Rattle F" "Flux" "Velocity"])
(param m1_dst @group matrix @default 0 @options ["Atlas X" "Atlas Y" "Split" "Inharm" "Damp" "Bright" "Rattle Gap" "Swarm" "Swarm Hz" "KV Temp" "KV Scat" "Tonal" "Friction" "Z X" "Z Y"])
(param m1_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m2_src @group matrix @default 2 @options ["Off" "Sink" "Past" "KV Chaos" "Exc Flux" "Energy" "Rattle F" "Flux" "Velocity"])
(param m2_dst @group matrix @default 3 @options ["Atlas X" "Atlas Y" "Split" "Inharm" "Damp" "Bright" "Rattle Gap" "Swarm" "Swarm Hz" "KV Temp" "KV Scat" "Tonal" "Friction" "Z X" "Z Y"])
(param m2_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m3_src @group matrix @default 3 @options ["Off" "Sink" "Past" "KV Chaos" "Exc Flux" "Energy" "Rattle F" "Flux" "Velocity"])
(param m3_dst @group matrix @default 7 @options ["Atlas X" "Atlas Y" "Split" "Inharm" "Damp" "Bright" "Rattle Gap" "Swarm" "Swarm Hz" "KV Temp" "KV Scat" "Tonal" "Friction" "Z X" "Z Y"])
(param m3_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m4_src @group matrix @default 6 @options ["Off" "Sink" "Past" "KV Chaos" "Exc Flux" "Energy" "Rattle F" "Flux" "Velocity"])
(param m4_dst @group matrix @default 5 @options ["Atlas X" "Atlas Y" "Split" "Inharm" "Damp" "Bright" "Rattle Gap" "Swarm" "Swarm Hz" "KV Temp" "KV Scat" "Tonal" "Friction" "Z X" "Z Y"])
(param m4_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m5_src @group matrix @default 7 @options ["Off" "Sink" "Past" "KV Chaos" "Exc Flux" "Energy" "Rattle F" "Flux" "Velocity"])
(param m5_dst @group matrix @default 10 @options ["Atlas X" "Atlas Y" "Split" "Inharm" "Damp" "Bright" "Rattle Gap" "Swarm" "Swarm Hz" "KV Temp" "KV Scat" "Tonal" "Friction" "Z X" "Z Y"])
(param m5_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; ============================================================================
;; Corpus-Extracted 64-Mode Bodies & Trained KV-Cache Exciter Weights
;; ============================================================================

(def BODY-LOG-R (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_log_ratios.json"))
(def BODY-LOG-L (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_log_losses.json"))
(def BODY-GAINS (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_gains.json"))
(def BODY-PAN-L (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_pan_l.json"))
(def BODY-PAN-R (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_pan_r.json"))
(def BAND-TO-MODE (tensor @shape [{N_BANDS} {N_MODES}] @file "data/band_to_mode.json"))
(def ATLAS-COORDS (tensor @shape [{N_BODIES} 3] @file "data/atlas_coords.json"))

;; 2-Layer FiLM Split-Half RoPE SwiGLU KV-Cache Exciter Weights
(def tf-wc1  (tensor @shape [16 32] @file "weights/tf_w_c1.json"))
(def tf-bc1  (tensor @shape [1 32]  @file "weights/tf_b_c1.json"))
(def tf-win  (tensor @shape [27 48] @file "weights/tf_w_in.json"))
(def tf-wcin (tensor @shape [32 48] @file "weights/tf_w_cin.json"))
(def tf-bin  (tensor @shape [1 48]  @file "weights/tf_b_in.json"))

(def l0-ln1 (tensor @shape [1 48]  @file "weights/tf_l0_ln1.json"))
(def l0-wf1 (tensor @shape [32 96] @file "weights/tf_l0_wfilm1.json"))
(def l0-wq  (tensor @shape [48 48] @file "weights/tf_l0_wq.json"))
(def l0-wk  (tensor @shape [48 48] @file "weights/tf_l0_wk.json"))
(def l0-wv  (tensor @shape [48 48] @file "weights/tf_l0_wv.json"))
(def l0-wo  (tensor @shape [48 48] @file "weights/tf_l0_wo.json"))
(def l0-ln2 (tensor @shape [1 48]  @file "weights/tf_l0_ln2.json"))
(def l0-wf2 (tensor @shape [32 96] @file "weights/tf_l0_wfilm2.json"))
(def l0-wg  (tensor @shape [48 96] @file "weights/tf_l0_wgate.json"))
(def l0-wu  (tensor @shape [48 96] @file "weights/tf_l0_wup.json"))
(def l0-wd  (tensor @shape [96 48] @file "weights/tf_l0_wdown.json"))

(def l1-ln1 (tensor @shape [1 48]  @file "weights/tf_l1_ln1.json"))
(def l1-wf1 (tensor @shape [32 96] @file "weights/tf_l1_wfilm1.json"))
(def l1-wq  (tensor @shape [48 48] @file "weights/tf_l1_wq.json"))
(def l1-wk  (tensor @shape [48 48] @file "weights/tf_l1_wk.json"))
(def l1-wv  (tensor @shape [48 48] @file "weights/tf_l1_wv.json"))
(def l1-wo  (tensor @shape [48 48] @file "weights/tf_l1_wo.json"))
(def l1-ln2 (tensor @shape [1 48]  @file "weights/tf_l1_ln2.json"))
(def l1-wf2 (tensor @shape [32 96] @file "weights/tf_l1_wfilm2.json"))
(def l1-wg  (tensor @shape [48 96] @file "weights/tf_l1_wgate.json"))
(def l1-wu  (tensor @shape [48 96] @file "weights/tf_l1_wup.json"))
(def l1-wd  (tensor @shape [96 48] @file "weights/tf_l1_wdown.json"))

(def tf-lnf  (tensor @shape [1 48]  @file "weights/tf_ln_f.json"))
(def tf-wout (tensor @shape [48 24] @file "weights/tf_w_out.json"))
(def tf-bout (tensor @shape [1 24]  @file "weights/tf_b_out.json"))

;; Constant Tables
{fmt_tensor("BODY-IDX", list(range(N_BODIES)), [1, N_BODIES])}
{fmt_tensor("ATLAS-X-TAB", ax_vec, [1, N_BODIES])}
{fmt_tensor("ATLAS-Y-TAB", ay_vec, [1, N_BODIES])}
{fmt_tensor("MODE-NZ", mode_nz, [1, N_MODES])}
{fmt_tensor("MODE-TILT", mode_tilt, [1, N_MODES])}
{fmt_tensor("CPL-PHI", cpl_phi, [1, N_MODES])}
{fmt_tensor("FB-TAP-PHI", fb_tap, [1, N_MODES])}
{fmt_tensor("FB-DRV-PHI", fb_drv, [1, N_MODES])}
{fmt_tensor("BODY-TONAL-MASK", body_tonal_mask, [1, N_BODIES])}
{fmt_tensor("CLK-RATE", clk_rate, [1, 13])}
{fmt_tensor("CLK-PHASE", clk_phase, [1, 13])}
{fmt_tensor("CLK-IS-EXP", clk_is_exp, [1, 13])}
{fmt_tensor("CLK-IS-SIN", clk_is_sin, [1, 13])}
{fmt_tensor("CLK-ONSET", clk_onset, [1, 13])}
{fmt_tensor("SLOT-IDX", slot_idx, [1, 1, TC])}
{fmt_tensor("SINK-MASK", sink_mask, [1, 1, TC])}
{fmt_tensor("PAST-MASK", past_mask, [1, 1, TC])}
{fmt_tensor("SIG-MASK", sig_mask, [1, EXC_DIM])}
{fmt_tensor("TAN-MASK", tan_mask, [1, EXC_DIM])}
{fmt_tensor("JIT-SC", jit_sc, [1, EXC_DIM])}
(def HEAD-OFF  (tensor @shape [4 1 1] @data [0.0 0.27 0.53 0.79]))
(def HEAD-HASH (tensor @shape [4 1 1] @data [12.9898 78.233 37.719 93.989]))
(def HEAD-SEED (tensor @shape [4 1 1] @data [1.1 2.7 4.3 6.9]))
(def HEAD-MEAN (tensor @shape [1 4]   @data [0.25 0.25 0.25 0.25]))
(def ZERO-EXC  (tensor @shape [1 24]  @data [0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0]))
(def TEL-E0    (tensor @shape [1 3]   @data [1 0 0]))
(def TEL-E1    (tensor @shape [1 3]   @data [0 1 0]))
(def TEL-E2    (tensor @shape [1 3]   @data [0 0 1]))

;; ============================================================================
;; Helpers & Exact Bit-for-Bit FiLM Split-Half RoPE SwiGLU KV-Cache Layer
;; ============================================================================

(defmacro rising-edge (sig)
  (make-history prev)
  (def hi (gt sig 0.5))
  (def edge (* hi (lte (read-history prev) 0.5)))
  (write-history prev hi)
  edge)

(defmacro fmx-src (idx h0 h1 h2 h3 en rf fl ve)
  (+ (* (eq idx 1) h0) (* (eq idx 2) h1) (* (eq idx 3) h2) (* (eq idx 4) h3)
     (* (eq idx 5) en) (* (eq idx 6) rf) (* (eq idx 7) fl) (* (eq idx 8) ve)))

(defmacro dc-block (x)
  (make-history x1)
  (make-history y1)
  (def y (+ (- x (read-history x1)) (* 0.996 (read-history y1))))
  (write-history x1 x)
  (write-history y1 y)
  y)

(defmacro lp1 (x a)
  (make-history h)
  (def p (read-history h))
  (def y (+ p (* a (- x p))))
  (write-history h y)
  y)

;; Smooth 2-D RBF softmax weights over the 16 real corpus landmarks on the Hero Atlas [1 16]
(defmacro atlas-weights (px py)
  (def dx (- ATLAS-X-TAB px))
  (def dy (- ATLAS-Y-TAB py))
  (def d2 (+ (* dx dx) (* dy dy)))
  ;; Sigma^2 = 0.0045: on a landmark => ~98% pure real body; between landmarks => silky morph!
  (def logits (clip (* d2 -222.0) -30.0 0.0))
  (def ex (exp logits))
  (/ ex (+ (sum ex) 0.000001)))

;; Explicit exact RMSNorm for [1 48] (immune to DGenLisp meanAxis store-elision after matmul)
(defmacro safe-rms-norm (x w)
  (* (* x (/ 1.0 (sqrt (+ (* (sum (* x x)) {1.0 / D:.10f}) 0.00001)))) w))

(defmacro fossil-tf-layer (x c-emb pos step write-en reset bias temp-sig ln1 wf1 wq wk wv wo ln2 wf2 wg wu wd)
  (make-history kh @shape [{H} {TC} {DH}] @hop {HOP})
  (make-history vh @shape [{H} {TC} {DH}] @hop {HOP})
  (def xn1 (safe-rms-norm x ln1))
  (def f1 (matmul c-emb wf1))
  (def g1 (shrink f1 @ranges [0:1,0:{D}]))
  (def b1 (shrink f1 @ranges [0:1,{D}:{2 * D}]))
  (def h1 (+ (* xn1 (+ 1.0 g1)) b1))
  (def q (rope (reshape (matmul h1 wq) @shape [{H} 1 {DH}]) pos @base 10000.0))
  (def k-new (rope (reshape (matmul h1 wk) @shape [{H} 1 {DH}]) pos @base 10000.0))
  (def v-new (reshape (matmul h1 wv) @shape [{H} 1 {DH}]))
  (def k-cache (write-history kh (kv-cache-update (read-history kh) k-new step write-en reset @sinks 4)))
  (def v-cache (write-history vh (kv-cache-update (read-history vh) v-new step write-en reset @sinks 4)))
  (def (attn-out attn-w) (sdpa q k-cache v-cache @bias bias @temp temp-sig @return-weights true))
  (def x1 (+ x (matmul (reshape attn-out @shape [1 {D}]) wo)))
  (def xn2 (safe-rms-norm x1 ln2))
  (def f2 (matmul c-emb wf2))
  (def g2 (shrink f2 @ranges [0:1,0:{D}]))
  (def b2 (shrink f2 @ranges [0:1,{D}:{2 * D}]))
  (def h2 (+ (* xn2 (+ 1.0 g2)) b2))
  (def fg (silu (matmul h2 wg)))
  (def fu (matmul h2 wu))
  (def x2 (+ x1 (matmul (* fg fu) wd)))
  (tuple x2 attn-w))

;; ============================================================================
;; Voice Control, Ambient Lorenz Micro-Chaos, Sensors & 5-Slot Mod Matrix
;; ============================================================================

(def hit (max (rising-edge trigger) (rising-edge gate)))
(make-history onset-cnt-h)
(def onset-cnt (+ (read-history onset-cnt-h) hit))
(write-history onset-cnt-h onset-cnt)

(def latched-pitch (latch (max pitch 20.0) (max hit (gt gate 0.5))))
(def latched-vel (latch (clip velocity 0.05 1.0) (max hit (gt gate 0.5))))
(def vel-g (+ (- 1.0 (clip vel_sens 0.0 1.0)) (* (clip vel_sens 0.0 1.0) latched-vel)))
(def f0-base (clip (* latched-pitch (exp (* (clip (mod tune) -24.0 24.0) 0.057762265046662105))) 24.0 (* 0.36 samplerate)))

(def aenv (adsr gate trigger
  (clip amp_attack_ms 1.0 5000.0)
  (clip amp_decay_ms 1.0 5000.0)
  (clip amp_sustain 0.0 1.0)
  (clip amp_release_ms 1.0 10000.0)))

;; Background Lorenz micro-chaos for organic micro-impact jitter & Swarm Chaos
(make-history lrz-x-h) (make-history lrz-y-h) (make-history lrz-z-h) (make-history lrz-init-h)
(def lrz-ok (gt (read-history lrz-init-h) 0.5))
(def lx0 (gswitch lrz-ok (read-history lrz-x-h) (+ 0.30 (* 1.4 latched-vel))))
(def ly0 (gswitch lrz-ok (read-history lrz-y-h) (* 0.5 (- latched-vel 0.5))))
(def lz0 (gswitch lrz-ok (read-history lrz-z-h) 18.0))
(def lrz-dt (clip (/ (* 2.4 0.22) samplerate) 0.000001 0.0045))
(def lx1 (clip (+ lx0 (* lrz-dt (* 10.0 (- ly0 lx0)))) -26.0 26.0))
(def ly1 (clip (+ ly0 (* lrz-dt (- (* lx0 (- 28.0 lz0)) ly0))) -32.0 32.0))
(def lz1 (clip (+ lz0 (* lrz-dt (- (* lx0 ly0) (* 2.666667 lz0)))) 0.0 52.0))
(write-history lrz-x-h lx1) (write-history lrz-y-h ly1) (write-history lrz-z-h lz1) (write-history lrz-init-h 1.0)
(def chaos-x (tanh (/ lx1 14.0)))
(def chaos-y (tanh (/ ly1 18.0)))
(def chaos-z (tanh (/ (- lz1 24.0) 12.0)))

;; 1-sample-delayed Physical Sensors & Attention Head CVs
(make-history fb-en-h) (make-history fb-rat-h) (make-history fb-flx-h)
(make-history fb-h0-h) (make-history fb-h1-h) (make-history fb-h2-h) (make-history fb-h3-h)
(def phys-en  (read-history fb-en-h))
(def phys-rat (read-history fb-rat-h))
(def phys-flx (read-history fb-flx-h))
(def cv-h0 (read-history fb-h0-h))
(def cv-h1 (read-history fb-h1-h))
(def cv-h2 (read-history fb-h2-h))
(def cv-h3 (read-history fb-h3-h))

;; 5-Slot Neural-Physical Mod Matrix (15 destinations)
(def ms1 (clip (floor (+ m1_src 0.5)) 0 8)) (def md1 (clip (floor (+ m1_dst 0.5)) 0 14))
(def mv1 (* (clip (mod m1_amt) -1.0 1.0) (fmx-src ms1 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-rat phys-flx latched-vel)))
(def ms2 (clip (floor (+ m2_src 0.5)) 0 8)) (def md2 (clip (floor (+ m2_dst 0.5)) 0 14))
(def mv2 (* (clip (mod m2_amt) -1.0 1.0) (fmx-src ms2 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-rat phys-flx latched-vel)))
(def ms3 (clip (floor (+ m3_src 0.5)) 0 8)) (def md3 (clip (floor (+ m3_dst 0.5)) 0 14))
(def mv3 (* (clip (mod m3_amt) -1.0 1.0) (fmx-src ms3 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-rat phys-flx latched-vel)))
(def ms4 (clip (floor (+ m4_src 0.5)) 0 8)) (def md4 (clip (floor (+ m4_dst 0.5)) 0 14))
(def mv4 (* (clip (mod m4_amt) -1.0 1.0) (fmx-src ms4 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-rat phys-flx latched-vel)))
(def ms5 (clip (floor (+ m5_src 0.5)) 0 8)) (def md5 (clip (floor (+ m5_dst 0.5)) 0 14))
(def mv5 (* (clip (mod m5_amt) -1.0 1.0) (fmx-src ms5 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-rat phys-flx latched-vel)))

(def dm-ax     (+ (* (eq md1 0) mv1)  (* (eq md2 0) mv2)  (* (eq md3 0) mv3)  (* (eq md4 0) mv4)  (* (eq md5 0) mv5)))
(def dm-ay     (+ (* (eq md1 1) mv1)  (* (eq md2 1) mv2)  (* (eq md3 1) mv3)  (* (eq md4 1) mv4)  (* (eq md5 1) mv5)))
(def dm-split  (+ (* (eq md1 2) mv1)  (* (eq md2 2) mv2)  (* (eq md3 2) mv3)  (* (eq md4 2) mv4)  (* (eq md5 2) mv5)))
(def dm-inh    (+ (* (eq md1 3) mv1)  (* (eq md2 3) mv2)  (* (eq md3 3) mv3)  (* (eq md4 3) mv4)  (* (eq md5 3) mv5)))
(def dm-dmp    (+ (* (eq md1 4) mv1)  (* (eq md2 4) mv2)  (* (eq md3 4) mv3)  (* (eq md4 4) mv4)  (* (eq md5 4) mv5)))
(def dm-brt    (+ (* (eq md1 5) mv1)  (* (eq md2 5) mv2)  (* (eq md3 5) mv3)  (* (eq md4 5) mv4)  (* (eq md5 5) mv5)))
(def dm-rgap   (+ (* (eq md1 6) mv1)  (* (eq md2 6) mv2)  (* (eq md3 6) mv3)  (* (eq md4 6) mv4)  (* (eq md5 6) mv5)))
(def dm-sw     (+ (* (eq md1 7) mv1)  (* (eq md2 7) mv2)  (* (eq md3 7) mv3)  (* (eq md4 7) mv4)  (* (eq md5 7) mv5)))
(def dm-swhz   (+ (* (eq md1 8) mv1)  (* (eq md2 8) mv2)  (* (eq md3 8) mv3)  (* (eq md4 8) mv4)  (* (eq md5 8) mv5)))
(def dm-temp   (+ (* (eq md1 9) mv1)  (* (eq md2 9) mv2)  (* (eq md3 9) mv3)  (* (eq md4 9) mv4)  (* (eq md5 9) mv5)))
(def dm-scat   (+ (* (eq md1 10) mv1) (* (eq md2 10) mv2) (* (eq md3 10) mv3) (* (eq md4 10) mv4) (* (eq md5 10) mv5)))
(def dm-ton    (+ (* (eq md1 11) mv1) (* (eq md2 11) mv2) (* (eq md3 11) mv3) (* (eq md4 11) mv4) (* (eq md5 11) mv5)))
(def dm-frc    (+ (* (eq md1 12) mv1) (* (eq md2 12) mv2) (* (eq md3 12) mv3) (* (eq md4 12) mv4) (* (eq md5 12) mv5)))
(def dm-zx     (+ (* (eq md1 13) mv1) (* (eq md2 13) mv2) (* (eq md3 13) mv3) (* (eq md4 13) mv4) (* (eq md5 13) mv5)))
(def dm-zy     (+ (* (eq md1 14) mv1) (* (eq md2 14) mv2) (* (eq md3 14) mv3) (* (eq md4 14) mv4) (* (eq md5 14) mv5)))

;; ============================================================================
;; Closed-Loop Corpus-Native KV-Cache Neural Exciter (@hop 512 = 86.13 Hz)
;; ============================================================================

(def tf-ctr (accum 1 0 0 {HOP}))
(def tf-tick (eq tf-ctr 0))
(def tf-dt (/ {float(HOP):.1f} samplerate))

(def th-ocnt   (hop-hold onset-cnt {HOP}))
(def th-body   (hop-hold (clip (floor (+ body 0.5)) 0 {N_BODIES - 1}) {HOP}))
(def th-ax-off (hop-hold (clip (+ (mod atlas_x) (* 0.45 dm-ax)) -1.0 1.0) {HOP}))
(def th-ay-off (hop-hold (clip (+ (mod atlas_y) (* 0.45 dm-ay)) -1.0 1.0) {HOP}))
(def th-exc    (hop-hold (clip (floor (+ exciter 0.5)) 0 {N_BODIES - 1}) {HOP}))
(def th-split  (hop-hold (clip (+ (mod split) dm-split) 0.0 1.0) {HOP}))
(def th-zx     (hop-hold (clip (+ (mod z_x) (* 1.6 dm-zx)) -2.2 2.2) {HOP}))
(def th-zy     (hop-hold (clip (+ (mod z_y) (* 1.6 dm-zy)) -2.2 2.2) {HOP}))
(def th-kvmode (hop-hold (clip (floor (+ kv_mode 0.5)) 0 3) {HOP}))
(def th-temp   (hop-hold (clip (+ (mod temp) (* 0.85 dm-temp)) 0.0 1.0) {HOP}))
(def th-recall (hop-hold (clip (mod recall) -1.0 1.0) {HOP}))
(def th-scat   (hop-hold (clip (+ (mod scatter) (* 0.85 dm-scat)) 0.0 1.0) {HOP}))
(def th-cfb    (hop-hold (clip (mod cyber_fb) 0.0 1.5) {HOP}))
(def th-rate   (hop-hold (clip (mod rate) 0.15 5.0) {HOP}))
(def th-en     (hop-hold phys-en {HOP}))
(def th-fl     (hop-hold phys-flx {HOP}))
(def th-rat    (hop-hold phys-rat {HOP}))
(def th-rnd    (hop-hold (- (* 2.0 (noise)) 1.0) {HOP}))

(make-history st-ocnt-h @shape [1] @hop {HOP})
(make-history st-step-h @shape [1] @hop {HOP})
(make-history st-age-h  @shape [1] @hop {HOP})
(make-history st-gph-h  @shape [1] @hop {HOP})
(make-history prev-exc-h @shape [1 {EXC_DIM}] @hop {HOP})

(def prev-ocnt (sum (read-history st-ocnt-h)))
(def tf-onset (gt th-ocnt prev-ocnt))
(write-history st-ocnt-h (* th-ocnt (tensor @shape [1] @data [1])))

(def is-freeze (eq th-kvmode 1))
(def is-rev    (eq th-kvmode 2))
(def is-glitch (eq th-kvmode 3))

(def prev-step (gswitch tf-onset 0.0 (sum (read-history st-step-h))))
(def freeze-active (* is-freeze (gte prev-step 14.0)))
(def write-en (- 1.0 freeze-active))
(def cur-step (gswitch tf-onset 0.0 (+ prev-step write-en)))
(write-history st-step-h (* cur-step (tensor @shape [1] @data [1])))

(def prev-age (gswitch tf-onset 0.0 (sum (read-history st-age-h))))
(def age-dir (gswitch is-rev -1.0 1.0))
(def raw-age (+ prev-age (* (* tf-dt th-rate) age-dir)))
(def cur-age (gswitch tf-onset 0.0 (gswitch is-rev (wrap (+ raw-age 1.486) 0.0 1.486) (min raw-age 600.0))))
(write-history st-age-h (* cur-age (tensor @shape [1] @data [1])))

;; 4-Head Chaos / Glitch Spotlight Clock [4 1 1]
(def prev-gph (gswitch tf-onset 0.0 (sum (read-history st-gph-h))))
(def gph-hz (+ 1.1 (* 11.0 (+ th-scat (* is-glitch 0.65)))))
(def cur-gph (+ prev-gph (* (* gph-hz th-rate) tf-dt)))
(write-history st-gph-h (* cur-gph (tensor @shape [1] @data [1])))
(def h-ph (+ cur-gph (* (+ th-scat (* is-glitch 0.7)) HEAD-OFF)))
(def h-step (floor h-ph))
(def h-hash (wrap (* (sin (+ (* h-step HEAD-HASH) (* HEAD-SEED (+ 1.0 (* 2.5 (+ (abs th-fl) th-rat)))))) 43758.5453) 0.0 1.0))
(def h-cos (* 0.5 (- 1.0 (cos (* twopi (wrap h-ph 0.0 1.0))))))
(def glitch-mix (clip (+ (* is-glitch 0.85) (* th-scat 0.75)) 0.0 1.0))
(def head-y (+ (* (- 1.0 glitch-mix) h-cos) (* glitch-mix h-hash)))

;; Continuous Hero Atlas Latent Conditioning + Body <-> Exciter Split Cross-Wire [1 3]
(def t-ohb (lt (abs (- BODY-IDX th-body)) 0.5))
(def th-ax (clip (+ (sum (* t-ohb ATLAS-X-TAB)) th-ax-off) 0.0 1.0))
(def th-ay (clip (+ (sum (* t-ohb ATLAS-Y-TAB)) th-ay-off) 0.0 1.0))
(def tf-aw (atlas-weights th-ax th-ay))
(def z-atlas (matmul tf-aw ATLAS-COORDS))
(def t-ohe (lt (abs (- BODY-IDX th-exc)) 0.5))
(def z-exc-anchor (matmul t-ohe ATLAS-COORDS))
(def z-base (+ (* (- 1.0 th-split) z-atlas) (* th-split z-exc-anchor)))
(def z-off (+ (* th-zx TEL-E0) (* th-zy TEL-E1)))
(def tf-coords (clip (+ z-base z-off) -2.5 2.5))

(def clk-arg (* cur-age CLK-RATE))
(def clk-vec (+
  (* tf-onset CLK-ONSET)
  (* CLK-IS-EXP (- 1.0 (exp (* -1.0 clk-arg))))
  (* CLK-IS-SIN (sin (+ (* twopi clk-arg) CLK-PHASE)))))
(def tf-cond (+ (pad tf-coords @padding [0:0,0:13]) (pad clk-vec @padding [0:0,3:0])))
(def c-emb (silu (+ (matmul tf-cond tf-wc1) tf-bc1)))

;; Autoregressive previous 24-dim exciter + live 44.1 kHz [Energy, Flux, Rattle] telemetry [1 27]
(def prev-exc (gswitch tf-onset ZERO-EXC (read-history prev-exc-h)))
(def tel-vec (* th-cfb (+ (* th-en TEL-E0) (* th-fl TEL-E1) (* th-rat TEL-E2))))
(def in-tok (+ (pad prev-exc @padding [0:0,0:3]) (pad tel-vec @padding [0:0,{EXC_DIM}:0])))

;; StreamingLLM 32-slot KV Valid Mask & Slot Age [1 1 32]
(def valid-row (lte SLOT-IDX cur-step))
(def w-roll (+ 4.0 (wrap (max 0.0 (- cur-step 4.0)) 0.0 28.0)))
(def roll-age (wrap (+ (- w-roll SLOT-IDX) 28.0) 0.0 28.0))
(def sink-age (min 32.0 (max 0.0 (- cur-step SLOT-IDX))))
(def slot-age (+ (* SINK-MASK sink-age) (* (- 1.0 SINK-MASK) roll-age)))

;; Playable & Breakable KV Attention Bias [4 1 32]
(def invalid-bias (* (- 1.0 valid-row) -1000000.0))
(def eff-recall (clip (+ th-recall (* is-rev 0.85)) -1.0 1.0))
(def recall-bias (* (* eff-recall 0.16) slot-age))
(def mod-chaos (clip (+ th-scat (* is-glitch 0.80) (* th-temp 0.45)) 0.0 1.0))
(def head-pos (- 30.0 (* head-y 29.0)))
(def head-sig (max 1.1 (- 10.0 (* 8.2 mod-chaos))))
(def s-dist (/ (- SLOT-IDX head-pos) head-sig))
(def spot-bias (* (* -8.5 mod-chaos) (- 1.0 (exp (* -0.5 (* s-dist s-dist))))))
(def sink-strobe (* SINK-MASK (* mod-chaos (+ -2.5 (* 8.0 head-y)))))
(def attn-bias (+ invalid-bias recall-bias spot-bias sink-strobe))
(def attn-temp (clip (+ 1.0 (* th-temp 3.4) (* is-glitch 1.5)) 0.35 6.0))
(def cur-pos (gswitch is-glitch (* (sum head-y) 8.0) cur-step))

;; Run 2-Layer FiLM Split-Half RoPE SwiGLU KV-Cache Exciter Transformer
(def x0 (+ (matmul in-tok tf-win) (matmul c-emb tf-wcin) tf-bin))
(def (x1 aw0) (fossil-tf-layer x0 c-emb cur-pos cur-step write-en tf-onset attn-bias attn-temp
  l0-ln1 l0-wf1 l0-wq l0-wk l0-wv l0-wo l0-ln2 l0-wf2 l0-wg l0-wu l0-wd))
(def (x2 aw1) (fossil-tf-layer x1 c-emb cur-pos cur-step write-en tf-onset attn-bias attn-temp
  l1-ln1 l1-wf1 l1-wq l1-wk l1-wv l1-wo l1-ln2 l1-wf2 l1-wg l1-wu l1-wd))
(def out-raw (+ (matmul (safe-rms-norm x2 tf-lnf) tf-wout) tf-bout))
(def chaos-jit (* (* (+ (* th-temp 0.55) (* is-glitch 0.45)) th-rnd) JIT-SC))
(def raw-j (+ out-raw chaos-jit))
(def out-sig (/ 1.0 (+ 1.0 (exp (* -1.0 (clip raw-j -18.0 18.0))))))
(def out-tan (tanh raw-j))
(def out-exc (+ (* SIG-MASK out-sig) (* TAN-MASK out-tan)))
(write-history prev-exc-h out-exc)

;; Extract 16-Band -> 64-Mode Spectral Excitation Profile + 8 Physical Exciter/Modal Channels
(def hop-bands     (shrink out-exc @ranges [0:1,0:16]))
(def hop-mode-spec (matmul hop-bands BAND-TO-MODE))
(def hop-tonal     (sum (shrink out-exc @ranges [0:1,16:17])))
(def hop-imp       (sum (shrink out-exc @ranges [0:1,17:18])))
(def hop-irate     (sum (shrink out-exc @ranges [0:1,18:19])))
(def hop-fric      (sum (shrink out-exc @ranges [0:1,19:20])))
(def hop-damp-m    (sum (shrink out-exc @ranges [0:1,20:21])))
(def hop-pbend     (sum (shrink out-exc @ranges [0:1,21:22])))
(def hop-inh-m     (sum (shrink out-exc @ranges [0:1,22:23])))
(def hop-rat-m     (sum (shrink out-exc @ranges [0:1,23:24])))

;; Live GPU KV Attention Probes + 4 Neural Head CVs
(def aw-2d (reshape aw1 @shape [4 {TC}]))
(def hop-kv-attn (reshape (matmul HEAD-MEAN aw-2d) @shape [{TC}]))
(def bias-2d (reshape (max -12.0 attn-bias) @shape [4 {TC}]))
(def bias-mean (reshape (matmul HEAD-MEAN bias-2d) @shape [{TC}]))
(def hop-kv-bias (clip (/ (+ bias-mean 8.0) 10.0) 0.0 1.0))

(def hop-h0-cv (tanh (* 2.6 (- (* 0.25 (sum (* aw1 SINK-MASK))) 0.35))))
(def hop-h1-cv (tanh (* 2.6 (- (* 0.25 (sum (* aw1 PAST-MASK))) 0.25))))
(def aw-sq (* 0.25 (sum (* aw1 aw1))))
(def hop-h2-cv (tanh (* 2.8 (- 0.55 (* 2.2 aw-sq)))))
(def exc-diff (- out-exc prev-exc))
(def hop-h3-cv (tanh (* 1.6 (- (sqrt (+ (sum (* exc-diff exc-diff)) 0.0001)) 0.35))))

(def p-kv-attn (probe hop-kv-attn @id "kv_attn" @view bars @hop {HOP} @name "KV Attention"))
(def p-kv-bias (probe hop-kv-bias @id "kv_bias" @view bars @hop {HOP} @name "KV Bias"))

;; C1-smooth 2-pole cascade for @hop 512 scalar exciter controls (7 ms — crisp transients, zero zipper!)
(def tf-sm-a (- 1.0 (exp (/ -1.0 (* 0.0065 samplerate)))))
(make-history tf-sminit-h)
(def tf-smok (gt (read-history tf-sminit-h) 0.5))
(write-history tf-sminit-h 1.0)
(defmacro sm-tf (target)
  (make-history h1)
  (make-history h2)
  (def p1 (gswitch tf-smok (read-history h1) target))
  (def v1 (+ p1 (* tf-sm-a (- target p1))))
  (def p2 (gswitch tf-smok (read-history h2) v1))
  (def v2 (+ p2 (* tf-sm-a (- v1 p2))))
  (write-history h1 v1)
  (write-history h2 v2)
  v2)

(def a-tonal  (sm-tf (latch hop-tonal  tf-tick)))
(def a-imp    (sm-tf (latch hop-imp    tf-tick)))
(def a-irate  (sm-tf (latch hop-irate  tf-tick)))
(def a-fric   (sm-tf (latch hop-fric   tf-tick)))
(def a-damp-m (sm-tf (latch hop-damp-m tf-tick)))
(def a-pbend  (sm-tf (latch hop-pbend  tf-tick)))
(def a-inh-m  (sm-tf (latch hop-inh-m  tf-tick)))
(def a-rat-m  (sm-tf (latch hop-rat-m  tf-tick)))
(write-history fb-h0-h (sm-tf (latch hop-h0-cv tf-tick)))
(write-history fb-h1-h (sm-tf (latch hop-h1-cv tf-tick)))
(write-history fb-h2-h (sm-tf (latch hop-h2-cv tf-tick)))
(write-history fb-h3-h (sm-tf (latch hop-h3-cv tf-tick)))

;; ============================================================================
;; Fast Hop Corpus Modal Setup (@hop 32 = 1,378 Hz — Log-Domain RBF Interpolation!)
;; ============================================================================

(def hop-ctr (accum 1 0 0 32))
(def hop-tick (eq hop-ctr 0))

(def h-body   (hop-hold (clip (floor (+ body 0.5)) 0 {N_BODIES - 1}) 32))
(def h-ax-off (hop-hold (clip (+ (mod atlas_x) (* 0.45 dm-ax)) -1.0 1.0) 32))
(def h-ay-off (hop-hold (clip (+ (mod atlas_y) (* 0.45 dm-ay)) -1.0 1.0) 32))
(def h-ohb    (lt (abs (- BODY-IDX h-body)) 0.5))
(def h-ax     (clip (+ (sum (* h-ohb ATLAS-X-TAB)) h-ax-off) 0.0 1.0))
(def h-ay     (clip (+ (sum (* h-ohb ATLAS-Y-TAB)) h-ay-off) 0.0 1.0))
;; Modal frequencies stay physically rock-solid (no rubber-band a-inh-m Doppler wobble!)
;; Only user `inharm` knob + Mod Matrix warp the partial ladder.
(def h-inh    (hop-hold (clip (+ (mod inharm) (* 0.85 dm-inh)) -0.85 0.85) 32))
(def h-dmp    (hop-hold (clip (+ (mod damp) dm-dmp) -1.0 1.0) 32))
(def h-dmp-m  (hop-hold a-damp-m 32))
(def h-brt    (hop-hold (clip (+ (mod bright) dm-brt) -1.0 1.0) 32))
(def h-spr    (hop-hold (clip (mod spread) 0.0 1.0) 32))
(def h-plock  (hop-hold (clip (mod pitch_lock) 0.0 1.0) 32))
(def h-pbend  (hop-hold a-pbend 32))
(def h-f0b    (hop-hold f0-base 32))

;; Smooth RBF weights over all 16 real corpus-extracted 64-mode bodies
(def bw (atlas-weights h-ax h-ay))
(def h-exc   (hop-hold (clip (floor (+ exciter 0.5)) 0 {N_BODIES - 1}) 32))
(def h-split (hop-hold (clip (+ (mod split) dm-split) 0.0 1.0) 32))
(def h-ohe   (lt (abs (- BODY-IDX h-exc)) 0.5))
(def exc-w   (+ (* (- 1.0 h-split) bw) (* h-split h-ohe)))
(def hop-tmask (sum (* exc-w BODY-TONAL-MASK)))
(def log-r-b (matmul bw BODY-LOG-R))
(def log-l-b (matmul bw BODY-LOG-L))
(def g-body  (matmul bw BODY-GAINS))
(def panl-b  (matmul bw BODY-PAN-L))
(def panr-b  (matmul bw BODY-PAN-R))

;; Pitch-lockable corpus pitch contour (1.0 = rock-solid quantized pitch; 0.0 = organic corpus bend)
(def f0-eff (clip (* h-f0b (exp (* (* (- 1.0 h-plock) 0.065) h-pbend))) 24.0 (* 0.38 samplerate)))
(def rho (clip (+ 1.0 (* 0.85 h-inh)) 0.22 2.15))
(def r-eff (exp (* (* log-r-b rho) MODE-NZ)))
(def freqs-A (clip (* f0-eff r-eff) 24.0 (* 0.44 samplerate)))
(def nyq-A (clip (/ (- (* 0.44 samplerate) (* f0-eff r-eff)) (* 0.08 samplerate)) 0.0 1.0))

;; Gentle ultrasonic air guard (real corpus decay is already inside body_losses!) + user damp knob
;; Positive damp => MORE damping (shorter decay); negative damp => LESS damping (longer bloom/ring!)
(def air-loss (* (* freqs-A freqs-A) 0.000000025))
(def sigma-A (clip (+ (* (exp log-l-b) (exp (+ (* 2.2 h-dmp) (* -0.22 (+ h-dmp-m 0.85))))) air-loss) 0.16 260.0))
(def (hop-aA hop-bA) (modal-coefs freqs-A sigma-A))
(def hop-wref (min (* twopi (/ f0-eff samplerate)) 2.8))
(def hop-GA (* hop-wref hop-wref))
;; Exact per-mode sin(w_k) normalization: cancels the 1/sin(w_k) attenuation of discrete 2nd-order
;; modal resonators so high-frequency Wind Chimes / Glass Shatter / Snare Wire modes ring at full truth!
(def hop-wk (min (* twopi (/ freqs-A samplerate)) 2.75))
(def hop-sinw (max 0.003 (sin hop-wk)))
;; Finite-bandwidth rosin-bow damping compensation (~sqrt(sigma_k)):
;; balances Cello Arco (low loss) and Violin Tremolo (higher loss) with warm upper harmonic presence!
(def hop-bow-norm (* (clip (sqrt (/ sigma-A 4.0)) 0.45 1.75) (+ 0.55 (* 0.85 MODE-NZ))))

;; Spectral brightness tilt + exact amplitude-true modal coupling & stereo pickup
(def brt-curve (exp (* (* 0.95 h-brt) MODE-TILT)))
(def hop-phi-body (* (* (* g-body brt-curve) hop-sinw) nyq-A))
(def hop-phi-bow  (* hop-phi-body hop-bow-norm))
(def hop-phi-cpl  (* CPL-PHI nyq-A))
(def hop-phi-ml (* (+ (* (- 1.0 h-spr) 1.0) (* h-spr panl-b)) nyq-A))
(def hop-phi-mr (* (+ (* (- 1.0 h-spr) 1.0) (* h-spr panr-b)) nyq-A))

;; Per-sample 4.5 ms convex tensor smoothing (eliminates all @hop-32 & @hop-512 stairstepping!)
(def coef-sm-a (- 1.0 (exp (/ -1.0 (* 0.0045 samplerate)))))
(def ctrl-sm-a (- 1.0 (exp (/ -1.0 (* 0.018 samplerate)))))
(make-history coef-sminit-h)
(def coef-smok (gt (read-history coef-sminit-h) 0.5))
(write-history coef-sminit-h 1.0)

(defmacro sm-t64 (target)
  (make-tensor-history h @shape [1 {N_MODES}])
  (def p (gswitch coef-smok (read-tensor-history h) target))
  (def v (+ p (* coef-sm-a (- target p))))
  (write-tensor-history h v)
  v)

(defmacro sm-sc (target)
  (make-history h)
  (def p (gswitch coef-smok (read-history h) target))
  (def v (+ p (* coef-sm-a (- target p))))
  (write-history h v)
  v)

(defmacro sm-ctrl (target)
  (make-history h)
  (def p (gswitch coef-smok (read-history h) target))
  (def v (+ p (* ctrl-sm-a (- target p))))
  (write-history h v)
  v)

(def a-A       (sm-t64 (latch hop-aA hop-tick)))
(def b-A       (sm-t64 (latch hop-bA hop-tick)))
(def G-A       (sm-sc  (latch hop-GA hop-tick)))
(def wref-A    (sm-sc  (latch hop-wref hop-tick)))
(def exc-tmask (sm-sc  (latch hop-tmask hop-tick)))
(def phi-body  (sm-t64 (latch hop-phi-body hop-tick)))
(def phi-bow   (sm-t64 (latch hop-phi-bow hop-tick)))
(def phi-cpl   (sm-t64 (latch hop-phi-cpl  hop-tick)))
(def phi-ml    (sm-t64 (latch hop-phi-ml hop-tick)))
(def phi-mr    (sm-t64 (latch hop-phi-mr hop-tick)))
(def mode-spec (sm-t64 (latch hop-mode-spec tf-tick)))
;; Exact per-mode neural excitation coupling: KV 16-band spectrum x sin(w_k)-normalized real body gains
(def spec-w    (+ 0.14 (* 3.20 mode-spec)))
(def phi-exc   (* spec-w phi-body))
(def phi-exc-bow (* spec-w phi-bow))

;; ============================================================================
;; 3 Corpus-Driven Physical Exciters + 4-Regime Autechre Swarm
;; ============================================================================

(def gate-sm (lp1 (gt gate 0.5) (- 1.0 (exp (/ -1.0 (* 0.020 samplerate))))))
(def p-tonal (sm-ctrl (clip (+ (mod tonal) dm-ton) 0.0 2.0)))
(def p-imp   (sm-ctrl (clip (mod imp) 0.0 2.0)))
(def p-fric  (sm-ctrl (clip (+ (mod fric) dm-frc) 0.0 2.0)))
(def exc-headroom (- 1.0 (* 0.45 (max 0.0 (- phys-en 0.48)))))
(def ton-headroom (max 0.10 (- 1.0 (* 1.15 (max 0.0 (- phys-en 0.30))))))

;; 1. Full-Bandwidth Anti-Aliased Rosin-Textured Bow / Blade Exciter
;; Active for bowed/blade corpus exciters (or when user pushes `tonal > 1.0`); ZERO 261 Hz hum on chimes/bell/foley!
(def f0-aud (sm-sc (latch f0-eff hop-tick)))
(make-history ton-ph-h)
(def ton-ph (wrap (+ (read-history ton-ph-h) (/ f0-aud samplerate)) 0.0 1.0))
(write-history ton-ph-h ton-ph)
(def bow-saw-raw (svf (polyblep_saw ton-ph f0-aud) (clip (* f0-aud 14.0) 1400.0 9000.0) 0.65 0))
;; Physical bow-velocity pre-emphasis (+6 dB upper harmonic presence) + horsehair rosin slip-stick AM!
(def bow-vel (+ (* 0.35 bow-saw-raw) (* 0.85 (svf bow-saw-raw (clip (* f0-aud 2.2) 380.0 1800.0) 0.70 2))))
(def bow-rosin (+ (* bow-vel (+ 0.72 (* 0.38 (svf (noise) 480.0 0.70 0))))
                  (* 0.18 (svf (noise) (clip (* f0-aud 5.0) 700.0 5200.0) 0.75 1))))
(def bow-ramp (lp1 (gt gate 0.5) (- 1.0 (exp (/ -1.0 (* 0.035 samplerate))))))
(def eff-tmask (max exc-tmask (max 0.0 (- p-tonal 1.0))))
(def tonal-env (* (sqrt (max 0.0 a-tonal)) eff-tmask))
(def exc-tonal (* (* (* (* (* bow-rosin tonal-env) p-tonal) bow-ramp) (* vel-g ton-headroom)) 0.0020))

;; 2. Broadband Physical Micro-Transient Impact Exciter (0.11 ms crisp contact + independent chime/shard clusters!)
(make-history hit-t-h)
(def hit-t (gswitch hit 1.0 (max 0.0 (- (read-history hit-t-h) (/ 1.0 (* 0.00011 samplerate))))))
(write-history hit-t-h hit-t)
(def hit-pulse (* (sin (* 3.14159265 hit-t)) (gt hit-t 0.001)))

;; KV-driven micro-impact burst clock: each micro-impact strikes an independent random region of the 64 modes!
(make-history mimp-ph-h) (make-history mimp-t-h) (make-history mimp-amp-h) (make-history mimp-band-h)
(def mimp-hz (clip (* (* 14.0 (exp (* 1.55 a-irate))) (exp (* 0.65 chaos-x))) 2.0 95.0))
(def mimp-on (* (gt (* a-imp p-imp) 0.014) (gt gate-sm 0.02)))
(def mimp-ph-raw (gswitch hit 0.0 (+ (read-history mimp-ph-h) (* mimp-on (/ mimp-hz samplerate)))))
(def mimp-trig (* mimp-on (gte mimp-ph-raw 1.0)))
(write-history mimp-ph-h (gswitch mimp-trig (- mimp-ph-raw 1.0) mimp-ph-raw))
(def mimp-t (gswitch mimp-trig 1.0 (max 0.0 (- (read-history mimp-t-h) (/ 1.0 (* 0.00012 samplerate))))))
(write-history mimp-t-h mimp-t)
(def mimp-rnd-a (gswitch mimp-trig (+ 0.30 (* 0.70 (abs (noise)))) (read-history mimp-amp-h)))
(write-history mimp-amp-h mimp-rnd-a)
;; Independent stochastic spectral strike zone [-1..+1] per micro-impact (distinct chime tubes / shards / embers!)
(def mimp-band (gswitch mimp-trig (clip (noise) -1.0 1.0) (read-history mimp-band-h)))
(write-history mimp-band-h mimp-band)
(def mimp-win (exp (* -10.0 (* (- MODE-TILT mimp-band) (- MODE-TILT mimp-band)))))
(def mimp-pulse (* (* (sin (* 3.14159265 mimp-t)) (gt mimp-t 0.001)) mimp-rnd-a))

(def onset-imp (* (* hit-pulse (+ 0.65 (* 2.50 a-imp))) (* p-imp vel-g)))
(def burst-imp (* (* (* mimp-pulse (max 0.0 (- a-imp 0.012))) p-imp) (* vel-g exc-headroom)))
(def exc-imp-onset (* onset-imp 0.030))
(def exc-imp-burst (* burst-imp 0.095))

;; 3. Modal-Coupled Broadband Friction / Turbulence Exciter (feeds INTO all 64 modes — zero flat white noise!)
(def fric-col (svf (noise) 9200.0 0.65 0))
(def fric-env (max 0.0 (- a-fric 0.006)))
(def exc-fric (* (* (* (* (* fric-col fric-env) p-fric) gate-sm) (* vel-g exc-headroom)) 0.026))

;; 4. 4-Regime Physical Autechre Swarm Re-Exciter (Chaos / Bounce / Ratchet / Flux)
(def sw-mode (clip (floor (+ swarm_mode 0.5)) 0 3))
(def sw-amt (clip (+ (mod swarm) dm-sw) 0.0 1.0))
(def sw-base-hz (clip (* (mod swarm_rate) (exp (* dm-swhz 1.4))) 0.5 140.0))
(make-history bnc-mul-h) (make-history sw-ph-h) (make-history sw-cnt-h) (make-history sw-t-h) (make-history sw-band-h)
(def bnc-prev (max 1.0 (read-history bnc-mul-h)))
(def sw-cnt-prev (read-history sw-cnt-h))
(def hz-chaos (* sw-base-hz (exp (* (+ (* 0.55 chaos-x) (* 0.45 cv-h2)) 0.85))))
(def hz-bounce (* sw-base-hz bnc-prev))
(def rat-idx (wrap (floor (+ sw-cnt-prev (* 4.0 (abs (+ (* 0.5 chaos-y) (* 0.5 cv-h3)))))) 0.0 4.0))
(def rat-mul (+ (* (lt rat-idx 1.0) 1.0) (* (* (gte rat-idx 1.0) (lt rat-idx 2.0)) 1.5)
                (* (* (gte rat-idx 2.0) (lt rat-idx 3.0)) 2.333) (* (gte rat-idx 3.0) 3.5)))
(def hz-ratch (* sw-base-hz rat-mul))
(def hz-flux (* sw-base-hz (+ 0.25 (* 4.0 (max 0.0 (+ phys-en (abs phys-flx) phys-rat))))))
(def sw-hz (clip (+ (* (eq sw-mode 0) hz-chaos) (* (eq sw-mode 1) hz-bounce)
                    (* (eq sw-mode 2) hz-ratch) (* (eq sw-mode 3) hz-flux)) 0.4 150.0))
(def sw-active (* (gt sw-amt 0.01) (gt (+ gate-sm (* (eq sw-mode 3) phys-en)) 0.03)))
(def sw-ph-raw (gswitch hit 0.0 (+ (read-history sw-ph-h) (* sw-active (/ sw-hz samplerate)))))
(def sw-hit (* sw-active (gte sw-ph-raw 1.0)))
(write-history sw-ph-h (gswitch sw-hit (- sw-ph-raw 1.0) sw-ph-raw))
(def bnc-next (gswitch hit 1.0 (gswitch sw-hit (gswitch (gt (* bnc-prev 1.28) 18.0) 1.0 (* bnc-prev 1.28)) bnc-prev)))
(write-history bnc-mul-h bnc-next)
(write-history sw-cnt-h (gswitch hit 0.0 (+ sw-cnt-prev sw-hit)))
(def sw-t (gswitch sw-hit 1.0 (max 0.0 (- (read-history sw-t-h) (/ 1.0 (* 0.00012 samplerate))))))
(write-history sw-t-h sw-t)
(def sw-band (gswitch sw-hit (* (clip (mod swarm_scat) 0.0 1.0) (clip (noise) -1.0 1.0)) (read-history sw-band-h)))
(write-history sw-band-h sw-band)
(def sw-win (exp (* -12.0 (* (- MODE-TILT sw-band) (- MODE-TILT sw-band)))))
(def sw-pulse (* (* (sin (* 3.14159265 sw-t)) (gt sw-t 0.001)) (+ 0.35 (* 0.65 (abs (noise))))))
(def exc-sw (* (* (* sw-pulse sw-amt) (* vel-g exc-headroom)) 0.052))

;; ============================================================================
;; 44.1 kHz 64-Mode Physical Resonator Bank + Unilateral Rattle / Jawari / Self-FB
;; ============================================================================

(make-tensor-history s1-A-h @shape [1 {N_MODES}])
(make-tensor-history s2-A-h @shape [1 {N_MODES}])
(def s1-A (read-tensor-history s1-A-h))
(def s2-A (read-tensor-history s2-A-h))
(def free-A (modal-predict s1-A s2-A a-A b-A))

;; Apply damping-compensated bow + broadband/localized micro-impact neural excitation directly into 64 modes
(def exc-vec (+ (* exc-tonal phi-exc-bow)
                (* (+ exc-imp-onset exc-fric) phi-exc)
                (* (* exc-imp-burst phi-exc) mimp-win)
                (* (* exc-sw phi-exc) sw-win)))
(def A-exc (+ free-A exc-vec))

;; Unilateral Physical Rattle Stop (driven by user `rattle` + KV Transformer `a-rat-m`)
(def eff-rat (sm-ctrl (clip (+ (mod rattle) (* 0.85 a-rat-m)) 0.0 1.0)))
(def rat-stiff (* (* eff-rat eff-rat) 110.0))
(def eff-rgap (sm-ctrl (* (clip (+ (mod rattle_gap) (* 0.70 dm-rgap) (* -0.55 a-rat-m)) -0.25 1.0) 0.012)))
(def (yA-r CA-r) (modal-point A-exc phi-cpl 0.02))
(def F-rat (* (gt eff-rat 0.01) (felt-contact (+ yA-r eff-rgap) CA-r rat-stiff)))

;; Unilateral Jawari Buzz Stop
(def eff-jaw (sm-ctrl (clip (mod jawari) 0.0 1.0)))
(def jaw-h (* -0.012 (max 0.03 (- 1.04 eff-jaw))))
(def A-ar (- A-exc (* (* 0.02 F-rat) phi-cpl)))
(def (yA-j CA-j) (modal-point A-ar phi-cpl 0.02))
(def F-jaw (* (gt eff-jaw 0.01) (felt-contact (- yA-j jaw-h) CA-j (* 180.0 eff-jaw))))

;; Modal Velocity-Tap Self-Feedback Loop
(def eff-fb (sm-ctrl (clip (mod fb_amt) 0.0 1.0)))
(def fb-del-smp (sm-ctrl (clip (* (+ 0.0005 (* 0.045 (* (clip (mod fb_delay) 0.0 1.0) (clip (mod fb_delay) 0.0 1.0)))) samplerate) 2.0 2200.0)))
(def v-fbt (sum (* s1-A FB-TAP-PHI)))
(def v-fbt-del (delay v-fbt fb-del-smp @max 4096))
(def F-fb (* (* gate-sm (* (* eff-fb eff-fb) 0.022)) (tanh (* 1.8 v-fbt-del))))

;; Commit 64-mode state
(def push-A (+ exc-vec
               (* (* -0.02 (+ F-rat F-jaw)) phi-cpl)
               (* F-fb (* FB-DRV-PHI phi-body))))
(def next-A (modal-advance free-A push-A))
(write-tensor-history s2-A-h s1-A)
(write-tensor-history s1-A-h next-A)

;; Exact Amplitude-True Modal Displacement Stereo Pickup (zero 1/w_k rolloff, zero derivative click!)
(def vA-l (* (sum (* next-A phi-ml)) 0.52))
(def vA-r (* (sum (* next-A phi-mr)) 0.52))

;; Subtle bandpassed contact air/wire sizzle (strictly shaped 3.2 kHz BP, zero raw white noise!)
(def p-air (sm-ctrl (clip (mod air_mix) 0.0 1.0)))
(def air-bp (svf (noise) 3800.0 0.85 1))
(def air-sig (* (* (* (* air-bp p-air) (+ (* 0.16 (* fric-env p-fric)) (* 0.14 a-rat-m))) gate-sm) (* vel-g 0.45)))
(def rat-snap (svf (* -1.0 F-rat) 2800.0 0.85 1))

(def body-l (dc-block (+ vA-l air-sig (* (* eff-rat 0.30) rat-snap))))
(def body-r (dc-block (+ vA-r (* -0.85 air-sig) (* (* eff-rat 0.30) (* -1.0 rat-snap)))))

;; Live 44.1 kHz Physical Sensors -> Feed BOTH Mod Matrix & Closed-Loop KV-Cache Exciter!
(def inst-en (tanh (* 1.8 (sqrt (+ (* body-l body-l) (* body-r body-r) 0.00001)))))
(def sm-en (lp1 inst-en (- 1.0 (exp (/ -1.0 (* 0.012 samplerate))))))
(def slow-en (lp1 inst-en (- 1.0 (exp (/ -1.0 (* 0.12 samplerate))))))
(def flx-cv (tanh (* 5.0 (- sm-en slow-en))))
(def rat-cv (lp1 (tanh (* 2.5 (+ (abs rat-snap) (* 0.5 a-rat-m)))) (- 1.0 (exp (/ -1.0 (* 0.012 samplerate))))))
(write-history fb-en-h sm-en)
(write-history fb-flx-h flx-cv)
(write-history fb-rat-h rat-cv)

;; ============================================================================
;; 8-Line Unitary Householder Scattering Space & Output Stage
;; ============================================================================

(def sp-size (sm-ctrl (clip (mod space_size) 0.0 1.0)))
(def sp-dec  (sm-ctrl (clip (mod space_decay) 0.0 0.96)))
(def sp-mix  (sm-ctrl (clip (mod space_mix) 0.0 1.0)))
(def sp-s (+ 0.25 (* 2.15 sp-size)))
(def sp-g (* 0.94 (pow (max sp-dec 0.001) 0.52)))
(def sp-da (- 1.0 (exp (/ -1.0 (* 0.00045 samplerate)))))

(make-history r1) (make-history r2) (make-history r3) (make-history r4)
(make-history r5) (make-history r6) (make-history r7) (make-history r8)

(def t1 (lp1 (delay (read-history r1) (* 419.0 sp-s) @max 4200) sp-da))
(def t2 (lp1 (delay (read-history r2) (* 547.0 sp-s) @max 4200) sp-da))
(def t3 (lp1 (delay (read-history r3) (* 691.0 sp-s) @max 4200) sp-da))
(def t4 (lp1 (delay (read-history r4) (* 839.0 sp-s) @max 4200) sp-da))
(def t5 (lp1 (delay (read-history r5) (* 1013.0 sp-s) @max 4200) sp-da))
(def t6 (lp1 (delay (read-history r6) (* 1223.0 sp-s) @max 4200) sp-da))
(def t7 (lp1 (delay (read-history r7) (* 1451.0 sp-s) @max 4200) sp-da))
(def t8 (lp1 (delay (read-history r8) (* 1709.0 sp-s) @max 4200) sp-da))

(def rsum (* 0.25 (+ t1 t2 t3 t4 t5 t6 t7 t8)))
(def il (* body-l 0.35)) (def ir (* body-r 0.35))
(write-history r1 (* sp-g (+ (- t1 rsum) il)))
(write-history r2 (* sp-g (+ (- t2 rsum) ir)))
(write-history r3 (* sp-g (+ (- t3 rsum) il)))
(write-history r4 (* sp-g (+ (- t4 rsum) ir)))
(write-history r5 (* sp-g (+ (- t5 rsum) (* -1.0 il))))
(write-history r6 (* sp-g (+ (- t6 rsum) (* -1.0 ir))))
(write-history r7 (* sp-g (+ (- t7 rsum) (* -1.0 il))))
(write-history r8 (* sp-g (+ (- t8 rsum) (* -1.0 ir))))

(def wet-l (* 0.45 (+ t1 t3 (* -1.0 t5) (* -1.0 t7))))
(def wet-r (* 0.45 (+ t2 t4 (* -1.0 t6) (* -1.0 t8))))

(def dry-g (- 1.0 (* 0.40 sp-mix)))
(def lvl (sm-ctrl (clip (mod level) 0.0 1.5)))
(def out-l (* 1.20 (tanh (* (* (* (+ (* body-l dry-g) (* wet-l sp-mix)) aenv) lvl) 0.72))))
(def out-r (* 1.20 (tanh (* (* (* (+ (* body-r dry-g) (* wet-r sp-mix)) aenv) lvl) 0.72))))

(out out-l 1 @name left)
(out out-r 2 @name right)
"""

    os.makedirs(INST_DIR, exist_ok=True)
    with open(OUT_DSP, "w") as f:
        f.write(dsp)
    print(f"wrote {OUT_DSP} ({len(dsp.splitlines())} lines, {N_BODIES} real corpus 64-mode bodies + @hop {HOP} 24-dim KV Exciter)")


if __name__ == "__main__":
    main()
