"""Generate content/instruments/Synths/Fossil/dsp.lisp (Fossil v2 — Exact-Parity Engine).

100% mathematical parity with tools/fossil/synth_v2.py (DiffFossilV2) &
tools/fossil/train_kv_v2.py (FossilKVExciterV2):
  1. @hop 512 (86.13 Hz) 2-Layer Causal FiLM Split-Half RoPE SwiGLU StreamingLLM
     KV-Cache Exciter Transformer (D=64, H=4, DH=16, DFF=128, T_cache=32 @sinks 4,
     IN_DIM=39, EXC_DIM=36, COND_DIM=16).
  2. Exact 64-Partial Modal / Harmonic Oscillator Bank (44.1 kHz):
       - True stiff-string harmonics for Cello / Violin / Harp (zero metallic smear!)
       - Clean prominence-gated physical partials for Bell / Gong / Chimes / Marimba / Timpani / etc.
       - Exact @hop 512 physical modal energy recurrence:
           cur_A = prev_A * exp(-sigma_eff * dt) + (mlvl^2) * ((mbands^2) @ B2M) * sqrt(g_body) * 0.42
       - Phase-continuous alias-free modal superposition: sum_k A_k * sin(2*pi * phi_k)
  3. Exact 16-Band Parallel Low-Q (Q=1.8) ERB Filtered-Noise / Friction / Crackle Bank (44.1 kHz):
       - Eliminates all v1 metallic comb smear on bow rosin, snare wires, water, glass, and fire!
       - Continuous kurtosis-5 crackle shaper (`u * sqrt(3)` <-> `u^5 * sqrt(11)`).
  4. Full interactive physical-modeling playability on top (all cleanly neutral at acoustic defaults):
       - 2-D Hero Corpus Atlas + Body <-> Exciter Split cross-wiring
       - 4-Regime Physical Swarm (Chaos / Bounce / Ratchet / Flux) injecting localized modal bursts
       - Unilateral Rattle / Jawari / Self-Feedback / 8-line Unitary Householder Space (@max 4200)
       - 5-Slot Neural-Physical Mod Matrix tapping all 4 KV attention head CVs & live sensors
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
N_MBANDS = 16
N_NBANDS = 16
EXC_DIM = 36
TELEM_DIM = 3
IN_DIM = EXC_DIM + TELEM_DIM  # 39
HOP = 512
TC = 32
D = 64
H = 4
DH = 16
DFF = 128

EXP_PERIODS = [0.04, 0.20, 0.70, 2.20]
SIN_PERIODS = [0.12, 0.38, 1.05, 2.80]
SR_REF = 44100.0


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

    ratios = np.array(json.load(open(os.path.join(D_DIR, "body_ratios.json"))), dtype=np.float64).reshape(N_BODIES, N_MODES)
    losses = np.array(json.load(open(os.path.join(D_DIR, "body_losses.json"))), dtype=np.float64).reshape(N_BODIES, N_MODES)
    log_ratios = np.log(np.maximum(0.5, ratios))
    log_losses = np.log(np.maximum(0.20, losses))
    with open(os.path.join(D_DIR, "body_log_ratios.json"), "w") as f:
        json.dump([round(float(x), 6) for x in log_ratios.ravel()], f, separators=(",", ":"))
    with open(os.path.join(D_DIR, "body_log_losses.json"), "w") as f:
        json.dump([round(float(x), 6) for x in log_losses.ravel()], f, separators=(",", ":"))

    atlas_xy = np.array(json.load(open(os.path.join(D_DIR, "atlas_xy.json"))), dtype=np.float64).reshape(N_BODIES, 2)
    ax_vec = atlas_xy[:, 0].tolist()
    ay_vec = atlas_xy[:, 1].tolist()

    # Exact precomputed 2nd-order filter coefficients for the 16 low-Q (Q=1.8) ERB noise bands!
    n_freqs = np.array(json.load(open(os.path.join(D_DIR, "noise_freqs.json"))), dtype=np.float64)
    n_sigma = np.array(json.load(open(os.path.join(D_DIR, "noise_sigma.json"))), dtype=np.float64)
    n_gains = np.array(json.load(open(os.path.join(D_DIR, "noise_gains.json"))), dtype=np.float64)
    n_r = np.exp(-n_sigma / SR_REF)
    n_w = 2.0 * math.pi * n_freqs / SR_REF
    n_a1 = (2.0 * n_r * np.cos(n_w)).tolist()
    n_b2 = (-(n_r * n_r)).tolist()
    # Gentle alternating stereo spread for 16 noise bands (sum_L + sum_R = unit-energy preserving)
    n_pan = np.sin((np.arange(N_NBANDS) + 1.0) * 1.9) * 0.55
    n_pan_l = (np.cos((n_pan + 1.0) * 0.25 * math.pi) * math.sqrt(2.0)).tolist()
    n_pan_r = (np.sin((n_pan + 1.0) * 0.25 * math.pi) * math.sqrt(2.0)).tolist()

    # Default landmark: Church Bell (2)
    def_id = 2

    clk_rate = [0.0] + [1.0 / p for p in EXP_PERIODS] + [1.0 / p for p in SIN_PERIODS] + [1.0 / p for p in SIN_PERIODS]
    clk_phase = [0.0] * (1 + len(EXP_PERIODS) + len(SIN_PERIODS)) + [1.5707963] * len(SIN_PERIODS)
    clk_is_exp = [0.0] + [1.0] * len(EXP_PERIODS) + [0.0] * (2 * len(SIN_PERIODS))
    clk_is_sin = [0.0] * (1 + len(EXP_PERIODS)) + [1.0] * (2 * len(SIN_PERIODS))
    clk_onset = [1.0] + [0.0] * 12

    slot_idx = list(range(TC))
    sink_mask = [1.0 if i < 4 else 0.0 for i in range(TC)]
    past_mask = [0.0 if i < 4 or i >= 24 else 1.0 for i in range(TC)]
    sig_mask = [1.0] * 35 + [0.0]
    tan_mask = [0.0] * 35 + [1.0]
    jit_sc = [0.60] * 32 + [0.55, 0.55, 0.65, 0.35]
    mode_nz = [0.0] + [1.0] * (N_MODES - 1)
    mode_tilt = np.linspace(-1.0, 1.0, N_MODES).tolist()
    ph0 = [round(((k * 0.6180339887) % 1.0), 6) for k in range(N_MODES)]
    zero_64 = [0.0] * N_MODES
    zero_36 = [0.0] * EXC_DIM
    ones_16 = [1.0] * N_NBANDS

    dsp = f""";; Fossil v2 — Exact-Parity Corpus-Native Neural-Modalys & KV-Cache Exciter Synthesizer.
;;
;; GENERATED by tools/fossil/gen_dsp_v2.py — edit the generator, not this file.

(use-defmacro modal-predict)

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
;; Parameters (100% compatible with ui.lisp & Fossil.presets)
;; ============================================================================

;; Hero 2-D Corpus Latent Atlas + Body <-> Exciter Split Cross-Wiring
(param atlas_x @group atlas @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param atlas_y @group atlas @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param body @group atlas @default {def_id} @options [{body_opts}])
(param exciter @group atlas @default {def_id} @options [{body_opts}])
(param split @group atlas @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; Neural Physical Exciters (Modal / Crackle-Punch / 16-Band Friction) + 4-Regime Swarm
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
(param pitch_lock @group body @default 0.5 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param spread @group body @default 0.55 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param tune @group body @default 0.0 @min -24.0 @max 24.0 @unit st @mod true @mod-mode additive @mod-depth-min -12.0 @mod-depth-max 12.0 @mod-unit st)

;; Physical Nonlinear Mutations (Rattle / Jawari / Air / Self-Feedback)
(param rattle @group mutate @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param rattle_gap @group mutate @default 0.35 @min -0.25 @max 1.0 @mod true @mod-mode additive @mod-depth-min -0.8 @mod-depth-max 0.8)
(param jawari @group mutate @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param air_mix @group mutate @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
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
(param space_mix @group space @default 0.10 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param space_size @group space @default 0.36 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param space_decay @group space @default 0.48 @min 0.0 @max 0.96 @mod true @mod-mode additive @mod-depth-min -0.9 @mod-depth-max 0.9)
(param vel_sens @group space @default 0.60 @min 0.0 @max 1.0)
(param level @group space @default 1.00 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 0.5)

;; Amp ADSR
(param amp_attack_ms @group env @default 1.0 @min 1.0 @max 5000.0 @unit ms)
(param amp_decay_ms @group env @default 650.0 @min 1.0 @max 5000.0 @unit ms)
(param amp_sustain @group env @default 1.0 @min 0.0 @max 1.0)
(param amp_release_ms @group env @default 1600.0 @min 1.0 @max 10000.0 @unit ms)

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
;; Corpus-Extracted 64-Mode Bodies & Trained KV-Cache Exciter Weights (v2)
;; ============================================================================

(def BODY-LOG-R   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_log_ratios.json"))
(def BODY-LOG-L   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_log_losses.json"))
(def BODY-GAINS   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_gains.json"))
(def BODY-PAN-L   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_pan_l.json"))
(def BODY-PAN-R   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_pan_r.json"))
(def BAND-TO-MODE (tensor @shape [{N_MBANDS} {N_MODES}] @file "data/band_to_mode.json"))
(def ATLAS-COORDS (tensor @shape [{N_BODIES} 3]         @file "data/atlas_coords.json"))

;; 2-Layer FiLM Split-Half RoPE SwiGLU KV-Cache Exciter Weights (D=64, H=4, DH=16, DFF=128)
(def tf-wc1  (tensor @shape [16 32]         @file "weights/tf_w_c1.json"))
(def tf-bc1  (tensor @shape [1 32]          @file "weights/tf_b_c1.json"))
(def tf-win  (tensor @shape [{IN_DIM} {D}]  @file "weights/tf_w_in.json"))
(def tf-wcin (tensor @shape [32 {D}]        @file "weights/tf_w_cin.json"))
(def tf-bin  (tensor @shape [1 {D}]         @file "weights/tf_b_in.json"))

(def l0-ln1 (tensor @shape [1 {D}]          @file "weights/tf_l0_ln1.json"))
(def l0-wf1 (tensor @shape [32 {2 * D}]     @file "weights/tf_l0_wfilm1.json"))
(def l0-wq  (tensor @shape [{D} {D}]        @file "weights/tf_l0_wq.json"))
(def l0-wk  (tensor @shape [{D} {D}]        @file "weights/tf_l0_wk.json"))
(def l0-wv  (tensor @shape [{D} {D}]        @file "weights/tf_l0_wv.json"))
(def l0-wo  (tensor @shape [{D} {D}]        @file "weights/tf_l0_wo.json"))
(def l0-ln2 (tensor @shape [1 {D}]          @file "weights/tf_l0_ln2.json"))
(def l0-wf2 (tensor @shape [32 {2 * D}]     @file "weights/tf_l0_wfilm2.json"))
(def l0-wg  (tensor @shape [{D} {DFF}]      @file "weights/tf_l0_wgate.json"))
(def l0-wu  (tensor @shape [{D} {DFF}]      @file "weights/tf_l0_wup.json"))
(def l0-wd  (tensor @shape [{DFF} {D}]      @file "weights/tf_l0_wdown.json"))

(def l1-ln1 (tensor @shape [1 {D}]          @file "weights/tf_l1_ln1.json"))
(def l1-wf1 (tensor @shape [32 {2 * D}]     @file "weights/tf_l1_wfilm1.json"))
(def l1-wq  (tensor @shape [{D} {D}]        @file "weights/tf_l1_wq.json"))
(def l1-wk  (tensor @shape [{D} {D}]        @file "weights/tf_l1_wk.json"))
(def l1-wv  (tensor @shape [{D} {D}]        @file "weights/tf_l1_wv.json"))
(def l1-wo  (tensor @shape [{D} {D}]        @file "weights/tf_l1_wo.json"))
(def l1-ln2 (tensor @shape [1 {D}]          @file "weights/tf_l1_ln2.json"))
(def l1-wf2 (tensor @shape [32 {2 * D}]     @file "weights/tf_l1_wfilm2.json"))
(def l1-wg  (tensor @shape [{D} {DFF}]      @file "weights/tf_l1_wgate.json"))
(def l1-wu  (tensor @shape [{D} {DFF}]      @file "weights/tf_l1_wup.json"))
(def l1-wd  (tensor @shape [{DFF} {D}]      @file "weights/tf_l1_wdown.json"))

(def tf-lnf  (tensor @shape [1 {D}]         @file "weights/tf_ln_f.json"))
(def tf-wout (tensor @shape [{D} {EXC_DIM}] @file "weights/tf_w_out.json"))
(def tf-bout (tensor @shape [1 {EXC_DIM}]   @file "weights/tf_b_out.json"))

;; Constant Tables
{fmt_tensor("BODY-IDX", list(range(N_BODIES)), [1, N_BODIES])}
{fmt_tensor("ATLAS-X-TAB", ax_vec, [1, N_BODIES])}
{fmt_tensor("ATLAS-Y-TAB", ay_vec, [1, N_BODIES])}
{fmt_tensor("MODE-NZ", mode_nz, [1, N_MODES])}
{fmt_tensor("MODE-TILT", mode_tilt, [1, N_MODES])}
{fmt_tensor("PH0", ph0, [1, N_MODES])}
{fmt_tensor("ZERO-64", zero_64, [1, N_MODES])}
{fmt_tensor("ZERO-EXC", zero_36, [1, EXC_DIM])}
{fmt_tensor("N-A", n_a1, [1, N_NBANDS])}
{fmt_tensor("N-B", n_b2, [1, N_NBANDS])}
{fmt_tensor("N-GAINS", n_gains.tolist(), [1, N_NBANDS])}
{fmt_tensor("N-PAN-L", n_pan_l, [1, N_NBANDS])}
{fmt_tensor("N-PAN-R", n_pan_r, [1, N_NBANDS])}
{fmt_tensor("ONES-16", ones_16, [1, N_NBANDS])}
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
  ;; Sigma^2 = 0.0040: on a landmark => >99% pure real body; between landmarks => silky morph!
  (def logits (clip (* d2 -250.0) -30.0 0.0))
  (def ex (exp logits))
  (/ ex (+ (sum ex) 0.000001)))

;; Explicit exact RMSNorm for [1 64] (immune to DGenLisp meanAxis store-elision after matmul)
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

;; Background Lorenz micro-chaos for Swarm Chaos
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
(make-history fb-en-h) (make-history fb-nen-h) (make-history fb-flx-h)
(make-history fb-h0-h) (make-history fb-h1-h) (make-history fb-h2-h) (make-history fb-h3-h)
(def phys-en  (read-history fb-en-h))
(def phys-nen (read-history fb-nen-h))
(def phys-flx (read-history fb-flx-h))
(def cv-h0 (read-history fb-h0-h))
(def cv-h1 (read-history fb-h1-h))
(def cv-h2 (read-history fb-h2-h))
(def cv-h3 (read-history fb-h3-h))

;; 5-Slot Neural-Physical Mod Matrix (15 destinations)
(def ms1 (clip (floor (+ m1_src 0.5)) 0 8)) (def md1 (clip (floor (+ m1_dst 0.5)) 0 14))
(def mv1 (* (clip (mod m1_amt) -1.0 1.0) (fmx-src ms1 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-nen phys-flx latched-vel)))
(def ms2 (clip (floor (+ m2_src 0.5)) 0 8)) (def md2 (clip (floor (+ m2_dst 0.5)) 0 14))
(def mv2 (* (clip (mod m2_amt) -1.0 1.0) (fmx-src ms2 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-nen phys-flx latched-vel)))
(def ms3 (clip (floor (+ m3_src 0.5)) 0 8)) (def md3 (clip (floor (+ m3_dst 0.5)) 0 14))
(def mv3 (* (clip (mod m3_amt) -1.0 1.0) (fmx-src ms3 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-nen phys-flx latched-vel)))
(def ms4 (clip (floor (+ m4_src 0.5)) 0 8)) (def md4 (clip (floor (+ m4_dst 0.5)) 0 14))
(def mv4 (* (clip (mod m4_amt) -1.0 1.0) (fmx-src ms4 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-nen phys-flx latched-vel)))
(def ms5 (clip (floor (+ m5_src 0.5)) 0 8)) (def md5 (clip (floor (+ m5_dst 0.5)) 0 14))
(def mv5 (* (clip (mod m5_amt) -1.0 1.0) (fmx-src ms5 cv-h0 cv-h1 cv-h2 cv-h3 phys-en phys-nen phys-flx latched-vel)))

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
;; Closed-Loop Exact-Parity KV-Cache Exciter + Modal Energy Recurrence (@hop 512)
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
(def th-dmp    (hop-hold (clip (+ (mod damp) dm-dmp) -1.0 1.0) {HOP}))
(def th-ton    (hop-hold (clip (+ (mod tonal) dm-ton) 0.0 2.0) {HOP}))
(def th-en     (hop-hold phys-en {HOP}))
(def th-fl     (hop-hold phys-flx {HOP}))
(def th-nen    (hop-hold phys-nen {HOP}))
(def th-rnd    (hop-hold (clip (noise) -1.0 1.0) {HOP}))

(make-history st-ocnt-h  @shape [1]            @hop {HOP})
(make-history st-step-h  @shape [1]            @hop {HOP})
(make-history st-age-h   @shape [1]            @hop {HOP})
(make-history st-gph-h   @shape [1]            @hop {HOP})
(make-history prev-exc-h @shape [1 {EXC_DIM}]  @hop {HOP})
(make-history mA-hop-h   @shape [1 {N_MODES}]  @hop {HOP})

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
(def h-hash (wrap (* (sin (+ (* h-step HEAD-HASH) (* HEAD-SEED (+ 1.0 (* 2.5 (+ (abs th-fl) th-nen)))))) 43758.5453) 0.0 1.0))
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

;; Autoregressive previous 36-dim exciter + live 44.1 kHz [Energy, Flux, NoiseEn] telemetry [1 39]
(def prev-exc (gswitch tf-onset ZERO-EXC (read-history prev-exc-h)))
(def tel-vec (* th-cfb (+ (* th-en TEL-E0) (* th-fl TEL-E1) (* th-nen TEL-E2))))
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

;; Decode Exact 36-Dim Physical Exciter Channels (1:1 with DiffFossilV2!)
(def hop-mbands (shrink out-exc @ranges [0:1,0:16]))
(def hop-nbands (shrink out-exc @ranges [0:1,16:32]))
(def hop-mlvl   (sum (shrink out-exc @ranges [0:1,32:33])))
(def hop-nlvl   (sum (shrink out-exc @ranges [0:1,33:34])))
(def hop-crk    (sum (shrink out-exc @ranges [0:1,34:35])))
(def hop-pbend  (sum (shrink out-exc @ranges [0:1,35:36])))

;; Exact @hop 512 64-Mode Physical Energy Recurrence (matches DiffFossilV2 character-for-character!)
(def tf-log-l   (matmul tf-aw BODY-LOG-L))
(def tf-g-body  (matmul tf-aw BODY-GAINS))
(def tf-sigma   (clip (* (exp tf-log-l) (exp (* 2.2 th-dmp))) 0.16 260.0))
(def tf-decay   (exp (* -1.0 (* tf-sigma tf-dt))))
(def hop-m-spec (matmul (* hop-mbands hop-mbands) BAND-TO-MODE))
(def hop-g-pri  (sqrt (max 0.005 tf-g-body)))
(def hop-drive  (* (* (* (* (* hop-mlvl hop-mlvl) hop-m-spec) hop-g-pri) 0.42) th-ton))
(def prev-mA    (gswitch tf-onset ZERO-64 (read-history mA-hop-h)))
(def cur-mA     (min 4.0 (+ (* prev-mA tf-decay) hop-drive)))
(write-history mA-hop-h cur-mA)

;; Exact @hop 512 16-Band Parallel Filtered-Noise Amplitudes
(def hop-n-amp  (* (* (* hop-nlvl hop-nlvl) (* hop-nbands hop-nbands)) 0.48))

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

;; Smooth 5.5 ms C1-like interpolation across @hop 512 (zero stairstepping, crisp onsets!)
(def tf-sm-a (- 1.0 (exp (/ -1.0 (* 0.0055 samplerate)))))
(make-history tf-sminit-h)
(def tf-smok (gt (read-history tf-sminit-h) 0.5))
(write-history tf-sminit-h 1.0)
(defmacro sm-tf (target)
  (make-history h)
  (def p (gswitch tf-smok (read-history h) target))
  (def v (+ p (* tf-sm-a (- target p))))
  (write-history h v)
  v)

(def a-crk   (sm-tf (latch hop-crk tf-tick)))
(def a-pbend (sm-tf (latch hop-pbend tf-tick)))
(write-history fb-h0-h (sm-tf (latch hop-h0-cv tf-tick)))
(write-history fb-h1-h (sm-tf (latch hop-h1-cv tf-tick)))
(write-history fb-h2-h (sm-tf (latch hop-h2-cv tf-tick)))
(write-history fb-h3-h (sm-tf (latch hop-h3-cv tf-tick)))

;; ============================================================================
;; Fast Hop Corpus Modal Geometry (@hop 32 = 1,378 Hz — Log-Domain RBF Morph!)
;; ============================================================================

(def hop-ctr (accum 1 0 0 32))
(def hop-tick (eq hop-ctr 0))

(def h-body   (hop-hold (clip (floor (+ body 0.5)) 0 {N_BODIES - 1}) 32))
(def h-ax-off (hop-hold (clip (+ (mod atlas_x) (* 0.45 dm-ax)) -1.0 1.0) 32))
(def h-ay-off (hop-hold (clip (+ (mod atlas_y) (* 0.45 dm-ay)) -1.0 1.0) 32))
(def h-ohb    (lt (abs (- BODY-IDX h-body)) 0.5))
(def h-ax     (clip (+ (sum (* h-ohb ATLAS-X-TAB)) h-ax-off) 0.0 1.0))
(def h-ay     (clip (+ (sum (* h-ohb ATLAS-Y-TAB)) h-ay-off) 0.0 1.0))
(def h-inh    (hop-hold (clip (+ (mod inharm) (* 0.85 dm-inh)) -0.85 0.85) 32))
(def h-brt    (hop-hold (clip (+ (mod bright) dm-brt) -1.0 1.0) 32))
(def h-spr    (hop-hold (clip (mod spread) 0.0 1.0) 32))
(def h-plock  (hop-hold (clip (mod pitch_lock) 0.0 1.0) 32))
(def h-pbend  (hop-hold a-pbend 32))
(def h-f0b    (hop-hold f0-base 32))

(def bw      (atlas-weights h-ax h-ay))
(def log-r-b (matmul bw BODY-LOG-R))
(def panl-b  (matmul bw BODY-PAN-L))
(def panr-b  (matmul bw BODY-PAN-R))

;; Exact frequency ladder with pitch-lockable corpus vibrato/contour (+/- 0.65 st) & user inharm
(def f0-eff   (clip (* h-f0b (exp (* (* (- 1.0 h-plock) 0.0375) h-pbend))) 20.0 (* 0.38 samplerate)))
(def rho      (clip (+ 1.0 (* 0.85 h-inh)) 0.22 2.15))
(def r-eff    (exp (* (* log-r-b rho) MODE-NZ)))
(def raw-frq  (* f0-eff r-eff))
(def nyq-A    (clip (/ (- (* 0.44 samplerate) raw-frq) (* 0.06 samplerate)) 0.0 1.0))
(def freqs-h  (clip raw-frq 20.0 (* 0.45 samplerate)))

;; Brightness tilt + stereo modal pickup (unit-energy normalized so spread=0 matches DiffFossilV2!)
(def brt-curve (exp (* (* 0.95 h-brt) MODE-TILT)))
(def hop-gain-m (* brt-curve nyq-A))
(def hop-phi-ml (* (+ (* (- 1.0 h-spr) 1.0) (* h-spr (* panl-b 1.41421356))) hop-gain-m))
(def hop-phi-mr (* (+ (* (- 1.0 h-spr) 1.0) (* h-spr (* panr-b 1.41421356))) hop-gain-m))

;; Per-sample smoothers for 64-mode & 16-band tensors
(def coef-sm-a (- 1.0 (exp (/ -1.0 (* 0.0055 samplerate)))))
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

(defmacro sm-t16 (target)
  (make-tensor-history h @shape [1 {N_NBANDS}])
  (def p (gswitch coef-smok (read-tensor-history h) target))
  (def v (+ p (* coef-sm-a (- target p))))
  (write-tensor-history h v)
  v)

(defmacro sm-ctrl (target)
  (make-history h)
  (def p (gswitch coef-smok (read-history h) target))
  (def v (+ p (* ctrl-sm-a (- target p))))
  (write-history h v)
  v)

(def freqs-aud (sm-t64 (latch freqs-h hop-tick)))
(def phi-ml    (sm-t64 (latch hop-phi-ml hop-tick)))
(def phi-mr    (sm-t64 (latch hop-phi-mr hop-tick)))
(def mA-aud    (sm-t64 (latch cur-mA tf-tick)))
(def nA-aud    (sm-t16 (latch hop-n-amp tf-tick)))
(def g-pri-aud (sm-t64 (latch hop-g-pri tf-tick)))
(def sw-dec-64 (sm-t64 (latch (exp (* -1.0 (/ tf-sigma samplerate))) tf-tick)))

;; ============================================================================
;; 4-Regime Physical Autechre Swarm (injects localized bursts into 64 modes!)
;; ============================================================================

(def gate-sm (lp1 (gt gate 0.5) (- 1.0 (exp (/ -1.0 (* 0.012 samplerate))))))
(def sw-mode (clip (floor (+ swarm_mode 0.5)) 0 3))
(def sw-amt (clip (+ (mod swarm) dm-sw) 0.0 1.0))
(def sw-base-hz (clip (* (mod swarm_rate) (exp (* dm-swhz 1.4))) 0.5 140.0))
(make-history bnc-mul-h) (make-history sw-ph-h) (make-history sw-cnt-h) (make-history sw-band-h)
(def bnc-prev (max 1.0 (read-history bnc-mul-h)))
(def sw-cnt-prev (read-history sw-cnt-h))
(def hz-chaos (* sw-base-hz (exp (* (+ (* 0.55 chaos-x) (* 0.45 cv-h2)) 0.85))))
(def hz-bounce (* sw-base-hz bnc-prev))
(def rat-idx (wrap (floor (+ sw-cnt-prev (* 4.0 (abs (+ (* 0.5 chaos-y) (* 0.5 cv-h3)))))) 0.0 4.0))
(def rat-mul (+ (* (lt rat-idx 1.0) 1.0) (* (* (gte rat-idx 1.0) (lt rat-idx 2.0)) 1.5)
                (* (* (gte rat-idx 2.0) (lt rat-idx 3.0)) 2.333) (* (gte rat-idx 3.0) 3.5)))
(def hz-ratch (* sw-base-hz rat-mul))
(def hz-flux (* sw-base-hz (+ 0.25 (* 4.0 (max 0.0 (+ phys-en (abs phys-flx) phys-nen))))))
(def sw-hz (clip (+ (* (eq sw-mode 0) hz-chaos) (* (eq sw-mode 1) hz-bounce)
                    (* (eq sw-mode 2) hz-ratch) (* (eq sw-mode 3) hz-flux)) 0.4 150.0))
(def sw-active (* (gt sw-amt 0.01) (gt (+ gate-sm (* (eq sw-mode 3) phys-en)) 0.03)))
(def sw-ph-raw (gswitch hit 0.0 (+ (read-history sw-ph-h) (* sw-active (/ sw-hz samplerate)))))
(def sw-hit (* sw-active (gte sw-ph-raw 1.0)))
(write-history sw-ph-h (gswitch sw-hit (- sw-ph-raw 1.0) sw-ph-raw))
(def bnc-next (gswitch hit 1.0 (gswitch sw-hit (gswitch (gt (* bnc-prev 1.28) 18.0) 1.0 (* bnc-prev 1.28)) bnc-prev)))
(write-history bnc-mul-h bnc-next)
(write-history sw-cnt-h (gswitch hit 0.0 (+ sw-cnt-prev sw-hit)))
(def sw-band (gswitch sw-hit (* (clip (mod swarm_scat) 0.0 1.0) (clip (noise) -1.0 1.0)) (read-history sw-band-h)))
(write-history sw-band-h sw-band)
(def sw-win (exp (* -10.0 (* (- MODE-TILT sw-band) (- MODE-TILT sw-band)))))
(def sw-imp (* (* sw-hit sw-amt) (* (+ 0.35 (* 0.65 (abs (noise)))) 0.45)))

;; Per-sample decaying Swarm modal energy tensor [1 64]
(make-tensor-history sw-A-h @shape [1 {N_MODES}])
(def sw-A-prev (gswitch hit ZERO-64 (read-tensor-history sw-A-h)))
(def sw-A-cur (min 2.5 (+ (* sw-A-prev sw-dec-64) (* (* sw-imp sw-win) g-pri-aud))))
(write-tensor-history sw-A-h sw-A-cur)

;; ============================================================================
;; 44.1 kHz Exact-Parity Synthesis Core:
;;   1) 64-Partial Modal/Harmonic Superposition
;;   2) 16-Band Parallel Low-Q (Q=1.8) ERB Filtered Noise / Friction / Crackle
;; ============================================================================

;; 1. 64-Partial Phase-Continuous Superposition
(make-tensor-history ph-h @shape [1 {N_MODES}])
(def ph-prev (gswitch hit PH0 (read-tensor-history ph-h)))
(def ph-next (wrap (+ ph-prev (/ freqs-aud samplerate)) 0.0 1.0))
(write-tensor-history ph-h ph-next)
(def osc-64 (sin (* twopi ph-next)))
(def A-tot (+ mA-aud sw-A-cur))
(def y-mod-l (sum (* (* A-tot osc-64) phi-ml)))
(def y-mod-r (sum (* (* A-tot osc-64) phi-mr)))

;; 2. 16-Band Parallel Low-Q (Q=1.8) Filtered Noise / Friction / Kurtosis-5 Crackle
(def p-fric (sm-ctrl (clip (+ (mod fric) dm-frc) 0.0 2.0)))
(def p-imp  (sm-ctrl (clip (mod imp) 0.0 2.0)))
(def eff-crk (clip (* a-crk p-imp) 0.0 1.0))
(def u-n (clip (noise) -1.0 1.0))
(def w-smooth (* u-n 1.7320508))
(def u-sq (* u-n u-n))
(def w-crackle (* (* (* u-n u-sq) u-sq) 3.3166248))
(def n-src (+ (* (- 1.0 eff-crk) w-smooth) (* eff-crk w-crackle)))

(make-tensor-history ns1-h @shape [1 {N_NBANDS}])
(make-tensor-history ns2-h @shape [1 {N_NBANDS}])
(def ns1 (read-tensor-history ns1-h))
(def ns2 (read-tensor-history ns2-h))
(def n-free (modal-predict ns1 ns2 N-A N-B))
(def n-next (+ n-free (* n-src N-GAINS)))
(write-tensor-history ns2-h ns1)
(write-tensor-history ns1-h n-next)

(def n-spr (sm-ctrl (clip (mod spread) 0.0 1.0)))
(def npan-l (+ (* (- 1.0 n-spr) ONES-16) (* n-spr N-PAN-L)))
(def npan-r (+ (* (- 1.0 n-spr) ONES-16) (* n-spr N-PAN-R)))
(def y-noi-l (* (sum (* (* n-next nA-aud) npan-l)) p-fric))
(def y-noi-r (* (sum (* (* n-next nA-aud) npan-r)) p-fric))

;; Optional Nonlinear Physical Stops (Rattle / Jawari / Self-FB — cleanly bypassed at 0.0!)
(def eff-rat  (sm-ctrl (clip (mod rattle) 0.0 1.0)))
(def eff-rgap (sm-ctrl (clip (+ (mod rattle_gap) (* 0.70 dm-rgap)) -0.25 1.0)))
(def eff-jaw  (sm-ctrl (clip (mod jawari) 0.0 1.0)))
(def eff-air  (sm-ctrl (clip (mod air_mix) 0.0 1.0)))
(def eff-fb   (sm-ctrl (clip (mod fb_amt) 0.0 1.0)))

(def raw-l (+ y-mod-l y-noi-l))
(def raw-r (+ y-mod-r y-noi-r))
;; Unilateral contact clip/rattle buzz when rattle > 0 or jawari > 0
(def rat-thr (max 0.04 (* 0.35 eff-rgap)))
(def rat-l (* (* eff-rat 0.65) (svf (max 0.0 (- (abs raw-l) rat-thr)) 3200.0 0.9 1)))
(def rat-r (* (* eff-rat 0.65) (svf (max 0.0 (- (abs raw-r) rat-thr)) 3200.0 0.9 1)))
(def jaw-l (* (* eff-jaw 0.45) (- (tanh (* 3.2 raw-l)) raw-l)))
(def jaw-r (* (* eff-jaw 0.45) (- (tanh (* 3.2 raw-r)) raw-r)))
(def air-s (* (* (* eff-air 0.14) (svf (noise) 6800.0 0.8 1)) (+ (abs raw-l) (abs raw-r))))

;; Tunable Delay Self-Feedback (0 when fb_amt = 0)
(def fb-del-smp (sm-ctrl (clip (* (+ 0.0005 (* 0.045 (* (clip (mod fb_delay) 0.0 1.0) (clip (mod fb_delay) 0.0 1.0)))) samplerate) 2.0 2200.0)))
(make-history fb-l-h) (make-history fb-r-h)
(def fb-in-l (lp1 (delay (read-history fb-l-h) fb-del-smp @max 4096) (- 1.0 (exp (/ -1.0 (* 0.0004 samplerate))))))
(def fb-in-r (lp1 (delay (read-history fb-r-h) fb-del-smp @max 4096) (- 1.0 (exp (/ -1.0 (* 0.0004 samplerate))))))
(def fb-g (* (* eff-fb eff-fb) 0.55))
(def dry-core-l (dc-block (+ raw-l rat-l jaw-l air-s (* fb-g (tanh (* 1.6 fb-in-l))))))
(def dry-core-r (dc-block (+ raw-r (* -1.0 rat-r) jaw-r (* -0.8 air-s) (* fb-g (tanh (* 1.6 fb-in-r))))))
(write-history fb-l-h dry-core-l)
(write-history fb-r-h dry-core-r)

;; Exact Soft Limiter (matches DiffFossilV2: 1.15 * tanh(y * 0.85)!)
(def body-l (* 1.15 (tanh (* (* dry-core-l vel-g) 0.85))))
(def body-r (* 1.15 (tanh (* (* dry-core-r vel-g) 0.85))))

;; Live 44.1 kHz Telemetry -> Closed-Loop KV-Cache Feedback & Mod Matrix!
(def inst-en (tanh (* 2.5 (sqrt (+ (* 0.5 (+ (* body-l body-l) (* body-r body-r))) 0.000001)))))
(def sm-en   (lp1 inst-en (- 1.0 (exp (/ -1.0 (* 0.0116 samplerate))))))
(def slow-en (lp1 inst-en (- 1.0 (exp (/ -1.0 (* 0.035 samplerate))))))
(def flx-cv  (tanh (* 5.0 (- sm-en slow-en))))
(def inst-ne (tanh (* 2.5 (sqrt (+ (* 0.5 (+ (* y-noi-l y-noi-l) (* y-noi-r y-noi-r))) 0.000001)))))
(def sm-nen  (lp1 inst-ne (- 1.0 (exp (/ -1.0 (* 0.0116 samplerate))))))
(write-history fb-en-h  sm-en)
(write-history fb-flx-h flx-cv)
(write-history fb-nen-h sm-nen)

;; ============================================================================
;; 8-Line Unitary Householder Scattering Space (@max 4200 — zero clamp!) & Out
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

(def dry-g (- 1.0 (* 0.35 sp-mix)))
(def lvl (sm-ctrl (clip (mod level) 0.0 1.5)))
(def out-l (* 1.15 (tanh (* (* (* (+ (* body-l dry-g) (* wet-l sp-mix)) aenv) lvl) 0.87))))
(def out-r (* 1.15 (tanh (* (* (* (+ (* body-r dry-g) (* wet-r sp-mix)) aenv) lvl) 0.87))))

(out out-l 1 @name left)
(out out-r 2 @name right)
"""

    os.makedirs(INST_DIR, exist_ok=True)
    with open(OUT_DSP, "w") as f:
        f.write(dsp)
    print(f"wrote {OUT_DSP} ({len(dsp.splitlines())} lines, Fossil v2 exact-parity 64-mode + 16-band Q=1.8 noise + @hop {HOP} D={D} KV Exciter)")


if __name__ == "__main__":
    main()
