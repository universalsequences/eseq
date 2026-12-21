"""Generate content/instruments/Synths/Crucible/dsp.lisp (Optimized 64+64 Dual Coupled-Form).

Crucible — 64+64-Mode Cybernetic Bronze & Overtone-Evolution KV-Cache Synthesizer:
  - Dual Orthogonal Coupled-Form (u, v normal rotation) 64-mode banks (64 Bank A + 64 Bank B
    = 128 total modes = exact 4 heads x 32 KV slots! Heads 0-1 -> Bank A, Heads 2-3 -> Bank B).
  - Top-64 energy-ranked modes per solid preserve 99.4%..100.0% of acoustic energy on Bell,
    Gong, Glock, Marimba, Triangle, and Anvil (95.5% Cymbal, 85.1% Wind Chimes).
  - Clean @hop 128 (344 Hz) hop-lifting for ALL exp/sin/cos/nodal/carve/matmul math, 6 audio-rate
    [1, 64] smoothers (smooth sx/sy envelope pitch bends + rate-scaled readout morphing),
    @hop 64 E-bow energy limiting, and exact rational Cayley Givens rotations (zero audio-rate trig!).
  - True KV rate (`gest_rate`) spectral morphing clock: fractional KV step accumulator slows
    KV cache progression down to 0.25x glacial ambient drift and scales readout smoothing
    inversely (tau = 55ms / rate) up to 4.0x hyper-kinetic Autechre slicing!
"""

import json
import math
import os
import numpy as np

INST_DIR = "content/instruments/Synths/Crucible"
D_DIR = os.path.join(INST_DIR, "data")
W_DIR = os.path.join(INST_DIR, "weights")
OUT_DSP = os.path.join(INST_DIR, "dsp.lisp")

N_BODIES = 8
N_MODES = 64        # 64 modes Bank A + 64 modes Bank B = 128 total = 4 heads x 32 KV slots!
N_MODES_SRC = 128
N_CONT = 16
N_REGIMES = 8
N_BANDS = 16
D_MODEL = 48
N_HEADS = 4
D_HEAD = 12
D_FF = 96
C_EMB = 32
T_CACHE = 32
N_SINKS = 4
OUT_DIM = 24
FB_DIM = 3
IN_DIM = 27
COND_DIM = 23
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


def build_band_to_mode_64():
    centers = np.linspace(0.0, 1.0, N_BANDS)
    mpos = np.linspace(0.0, 1.0, N_MODES)
    sigma = 0.85 / N_BANDS
    W = np.exp(-0.5 * ((mpos[None, :] - centers[:, None]) / sigma) ** 2)
    W = W / (np.sum(W, axis=0, keepdims=True) + 1e-12)
    return W.astype(np.float64)


def build_top64_body_tables():
    """Select each solid's top-64 energy-ranked modes, sorted by ascending frequency,
    preserving 99.4%..100.0% of acoustic energy on discrete solids while halving per-sample CPU!
    """
    names = [
        "body_log_ratios", "body_log_losses", "body_gains",
        "body_shimmer", "body_low_tap", "body_pan_l", "body_pan_r",
    ]
    raw = {
        nm: np.array(json.load(open(os.path.join(D_DIR, f"{nm}.json"))), dtype=np.float64).reshape(N_BODIES, N_MODES_SRC)
        for nm in names
    }
    out = {nm: np.zeros((N_BODIES, N_MODES), dtype=np.float64) for nm in names}
    lr = raw["body_log_ratios"]
    sig = np.exp(raw["body_log_losses"])
    g = np.abs(raw["body_gains"])

    for b in range(N_BODIES):
        # Rank by total radiated modal energy g^2 / (2*sigma), also keeping strong shimmer/low taps
        e = (g[b] ** 2) / (2.0 * sig[b] + 1e-4) + 0.15 * (np.abs(raw["body_shimmer"][b]) ** 2) + 0.15 * (np.abs(raw["body_low_tap"][b]) ** 2)
        top_idx = np.argsort(e)[::-1][:N_MODES]
        # Sort selected 64 modes by ascending frequency so MODE-POS / MODE-TILT / BAND-TO-MODE stay exact!
        top_idx = top_idx[np.argsort(lr[b, top_idx])]
        for nm in names:
            out[nm][b] = raw[nm][b, top_idx]
        # Normalize outlier hot modal gain tables (WindChimes L2=2.01, Anvil L2=1.93)
        # down to L2=1.00 so striking any solid has consistent headroom without clipping;
        # Bell/Gong/Cymbal/Glock/Marimba/Triangle all have L2 <= 0.97 and stay exact.
        l2 = float(np.sqrt(np.sum(out["body_gains"][b] ** 2)))
        if l2 > 1.0:
            out["body_gains"][b] = out["body_gains"][b] * (1.0 / l2)

    for nm in names:
        with open(os.path.join(D_DIR, f"{nm}_64.json"), "w") as f:
            json.dump([round(float(v), 6) for v in out[nm].ravel()], f, separators=(",", ":"))

    b2m = build_band_to_mode_64()
    with open(os.path.join(D_DIR, "band_to_mode_64.json"), "w") as f:
        json.dump([round(float(v), 6) for v in b2m.ravel()], f, separators=(",", ":"))


def main():
    build_top64_body_tables()
    meta = json.load(open(os.path.join(D_DIR, "body_meta.json")))
    sxy_meta = json.load(open(os.path.join(D_DIR, "solid_xy.json")))
    wmeta = json.load(open(os.path.join(W_DIR, "overtone_meta.json")))

    bodies = meta["bodies"]
    regimes = wmeta["regimes"]
    body_opts = " ".join(f'"{b["short_name"]}"' for b in bodies)
    regime_opts = " ".join(f'"{r["label"]}"' for r in regimes)

    c_freqs = np.array(json.load(open(os.path.join(D_DIR, "cont_freqs.json"))), dtype=np.float64)
    c_sigma = np.array(json.load(open(os.path.join(D_DIR, "cont_sigma.json"))), dtype=np.float64)
    c_gains = np.array(json.load(open(os.path.join(D_DIR, "cont_gains.json"))), dtype=np.float64)
    c_r = np.exp(-c_sigma / SR_REF)
    c_w = 2.0 * math.pi * c_freqs / SR_REF
    c_a1 = (2.0 * c_r * np.cos(c_w)).tolist()
    c_b2 = (-(c_r * c_r)).tolist()

    solid_x_tab = [float(s["xy"][0]) for s in sxy_meta["solids"]]
    solid_y_tab = [float(s["xy"][1]) for s in sxy_meta["solids"]]
    body_dom_log_r = [
        math.log(5.607),   # 0 Bronze Bell
        math.log(4.305),   # 1 Tam-Tam Gong
        math.log(1.188),   # 2 Crash Cymbal
        math.log(25.195),  # 3 Wind Chimes
        math.log(1.007),   # 4 Glockenspiel
        math.log(1.000),   # 5 Marimba Bar
        math.log(5.370),   # 6 Steel Triangle
        math.log(3.991),   # 7 Anvil & Brake
    ]
    mode_nodal_ord = (math.pi * np.linspace(1.0, 18.0, N_MODES)).tolist()
    mode_pos = np.linspace(0.0, 1.0, N_MODES).tolist()
    mode_tilt = np.linspace(-1.0, 1.0, N_MODES).tolist()
    dbl_sign = [1.0 if (k % 2 == 0) else -1.0 for k in range(N_MODES)]
    zero_64 = [0.0] * N_MODES
    one_16 = [1.0] * N_CONT
    zero_16 = [0.0] * N_CONT
    c_pan_l = [1.08 if (b % 2 == 0) else 0.92 for b in range(N_CONT)]
    c_pan_r = [0.92 if (b % 2 == 0) else 1.08 for b in range(N_CONT)]

    exp_p = wmeta["exp_periods"]
    sin_p = wmeta["sin_periods"]
    clk_onset = [1.0] + [0.0] * 12
    clk_is_exp = [0.0] + [1.0] * 4 + [0.0] * 8
    clk_is_sin = [0.0] * 5 + [1.0] * 8
    clk_rate = [0.0] + [1.0 / p for p in exp_p] + [1.0 / p for p in sin_p] + [1.0 / p for p in sin_p]
    clk_phase = [0.0] * 9 + [1.5707963] * 4

    slot_idx = list(range(T_CACHE))
    sink_mask = [1.0 if i < N_SINKS else 0.0 for i in range(T_CACHE)]
    e8_tail = [[1.0 if j == (16 + i) else 0.0 for j in range(OUT_DIM)] for i in range(8)]
    e3 = [[1.0 if j == i else 0.0 for j in range(FB_DIM)] for i in range(FB_DIM)]
    head_off = [0.0, 0.23, 0.51, 0.79]
    head_hash = [12.9898, 78.233, 37.719, 93.989]
    head_seed = [1.13, 2.47, 3.81, 5.19]
    head_sel = [[1.0 if h == i else 0.0 for h in range(N_HEADS)] for i in range(N_HEADS)]
    inv_d_model = 1.0 / D_MODEL
    inv_n_modes = 1.0 / N_MODES

    dsp = f""";; Crucible — 64+64-Mode Cybernetic Bronze & Overtone-Evolution KV-Cache Synthesizer.
;;
;; GENERATED by tools/crucible/gen_dsp.py — edit the generator, not this file.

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
;; Parameters
;; ============================================================================

;; 2D 8-Solid Acoustic Material Manifold & Body Geometry
(param body @group solid @default 0 @options [{body_opts}])
(param body_b @group solid @default 1 @options [{body_opts}])
(param morph @group solid @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param solid_x @group solid @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param solid_y @group solid @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param inharm @group solid @default 0.0 @min -0.75 @max 0.75 @mod true @mod-mode additive @mod-depth-min -0.75 @mod-depth-max 0.75)
(param damp @group solid @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param bright @group solid @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param doublet @group solid @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param tune @group solid @default 0.0 @min -24.0 @max 24.0 @unit st @mod true @mod-mode additive @mod-depth-min -12.0 @mod-depth-max 12.0 @mod-unit st)

;; Physical Mallet Collision & Discrete Wind-Gust Chime Cascade
(param hardness @group mallet @default 1.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param strike_lvl @group mallet @default 1.0 @min 0.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param contact @group mallet @default 1.0 @min 0.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param chime @group mallet @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param chime_hz @group mallet @default 34.0 @min 1.0 @max 80.0 @unit Hz @mod true @mod-mode additive @mod-depth-min -20.0 @mod-depth-max 40.0 @mod-unit Hz)

;; Nonlinear von Karman Plate Coupling, Dispersive Bronze Plate FDN & Stereo Spread
(param nl_swell @group plate @default 0.0 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param shimmer @group plate @default 0.65 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param plate_mix @group plate @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param plate_size @group plate @default 0.35 @min 0.05 @max 1.0 @mod true @mod-mode additive @mod-depth-min -0.5 @mod-depth-max 0.5)
(param plate_decay @group plate @default 0.78 @min 0.05 @max 0.99 @mod true @mod-mode additive @mod-depth-min -0.5 @mod-depth-max 0.5)
(param plate_damp @group plate @default 0.35 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -0.5 @mod-depth-max 0.5)
(param plate_lo @group plate @default 0.25 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -0.5 @mod-depth-max 0.5)
(param spread @group plate @default 0.65 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; Closed-Loop Overtone-Evolution & 4x32->64+64 Attention KV-Cache Engine
(param regime @group kv @default 0 @options [{regime_opts}])
(param kv_mode @group kv @default 0 @options ["Live" "Pendulum" "Reverse" "Glitch"])
(param kv_warp @group kv @default 0.55 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param gest_amt @group kv @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param gest_rate @group kv @default 1.0 @min 0.02 @max 4.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 2.5)
(param cyber_fb @group kv @default 0.75 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param kv_temp @group kv @default 0.30 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param kv_chaos @group kv @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; Acoustic Studio Chamber & Output
(param space_mix @group space @default 0.14 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param space_size @group space @default 0.48 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param space_decay @group space @default 0.58 @min 0.0 @max 0.96 @mod true @mod-mode additive @mod-depth-min -0.9 @mod-depth-max 0.9)
(param vel_sens @group space @default 0.65 @min 0.0 @max 1.0)
(param level @group space @default 1.0 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 0.5)

;; Amp ADSR
(param amp_attack_ms @group env @default 1.0 @min 1.0 @max 3000.0 @unit ms)
(param amp_decay_ms @group env @default 800.0 @min 1.0 @max 5000.0 @unit ms)
(param amp_sustain @group env @default 1.0 @min 0.0 @max 1.0)
(param amp_release_ms @group env @default 4200.0 @min 1.0 @max 10000.0 @unit ms)
(param kv_freeze @group kv @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; ============================================================================
;; Top-64 Physical Tables, 16->64 Overtone Projection & d=48 KV Weights
;; ============================================================================

(def BODY-LOG-R   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_log_ratios_64.json"))
(def BODY-LOG-L   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_log_losses_64.json"))
(def BODY-GAINS   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_gains_64.json"))
(def BODY-SHIMMER (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_shimmer_64.json"))
(def BODY-LOW-TAP (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_low_tap_64.json"))
(def BODY-PAN-L   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_pan_l_64.json"))
(def BODY-PAN-R   (tensor @shape [{N_BODIES} {N_MODES}] @file "data/body_pan_r_64.json"))
(def BODY-CONT-A  (tensor @shape [{N_BODIES} {N_CONT}]  @file "data/body_cont_a.json"))
(def BODY-CONT-D  (tensor @shape [{N_BODIES} {N_CONT}]  @file "data/body_cont_d.json"))
(def BODY-CONT-R  (tensor @shape [{N_BODIES} {N_CONT}]  @file "data/body_cont_r.json"))
(def BAND-TO-MODE (tensor @shape [{N_BANDS} {N_MODES}]  @file "data/band_to_mode_64.json"))

(def TF-WC1    (tensor @shape [{COND_DIM} {C_EMB}]     @file "weights/wc1.json"))
(def TF-BC1    (tensor @shape [1 {C_EMB}]              @file "weights/bc1.json"))
(def TF-WIN    (tensor @shape [{IN_DIM} {D_MODEL}]     @file "weights/win.json"))
(def TF-BIN    (tensor @shape [1 {D_MODEL}]            @file "weights/bin.json"))
(def TF-LNF    (tensor @shape [1 {D_MODEL}]            @file "weights/lnf.json"))
(def TF-WOUT   (tensor @shape [{D_MODEL} {OUT_DIM}]    @file "weights/wout.json"))
(def TF-BOUT   (tensor @shape [1 {OUT_DIM}]            @file "weights/bout.json"))

(def L0-LN1    (tensor @shape [1 {D_MODEL}]            @file "weights/l0_ln1.json"))
(def L0-WF1    (tensor @shape [{C_EMB} {2 * D_MODEL}]  @file "weights/l0_wf1.json"))
(def L0-WQ     (tensor @shape [{D_MODEL} {D_MODEL}]    @file "weights/l0_wq.json"))
(def L0-WK     (tensor @shape [{D_MODEL} {D_MODEL}]    @file "weights/l0_wk.json"))
(def L0-WV     (tensor @shape [{D_MODEL} {D_MODEL}]    @file "weights/l0_wv.json"))
(def L0-WO     (tensor @shape [{D_MODEL} {D_MODEL}]    @file "weights/l0_wo.json"))
(def L0-LN2    (tensor @shape [1 {D_MODEL}]            @file "weights/l0_ln2.json"))
(def L0-WF2    (tensor @shape [{C_EMB} {2 * D_MODEL}]  @file "weights/l0_wf2.json"))
(def L0-WG     (tensor @shape [{D_MODEL} {D_FF}]       @file "weights/l0_wg.json"))
(def L0-WU     (tensor @shape [{D_MODEL} {D_FF}]       @file "weights/l0_wu.json"))
(def L0-WD     (tensor @shape [{D_FF} {D_MODEL}]       @file "weights/l0_wd.json"))

(def L1-LN1    (tensor @shape [1 {D_MODEL}]            @file "weights/l1_ln1.json"))
(def L1-WF1    (tensor @shape [{C_EMB} {2 * D_MODEL}]  @file "weights/l1_wf1.json"))
(def L1-WQ     (tensor @shape [{D_MODEL} {D_MODEL}]    @file "weights/l1_wq.json"))
(def L1-WK     (tensor @shape [{D_MODEL} {D_MODEL}]    @file "weights/l1_wk.json"))
(def L1-WV     (tensor @shape [{D_MODEL} {D_MODEL}]    @file "weights/l1_wv.json"))
(def L1-WO     (tensor @shape [{D_MODEL} {D_MODEL}]    @file "weights/l1_wo.json"))
(def L1-LN2    (tensor @shape [1 {D_MODEL}]            @file "weights/l1_ln2.json"))
(def L1-WF2    (tensor @shape [{C_EMB} {2 * D_MODEL}]  @file "weights/l1_wf2.json"))
(def L1-WG     (tensor @shape [{D_MODEL} {D_FF}]       @file "weights/l1_wg.json"))
(def L1-WU     (tensor @shape [{D_MODEL} {D_FF}]       @file "weights/l1_wu.json"))
(def L1-WD     (tensor @shape [{D_FF} {D_MODEL}]       @file "weights/l1_wd.json"))

{fmt_tensor("BODY-IDX", list(range(N_BODIES)), [1, N_BODIES])}
{fmt_tensor("REG-IDX", list(range(N_REGIMES)), [1, N_REGIMES])}
{fmt_tensor("SOLID-X-TAB", solid_x_tab, [1, N_BODIES])}
{fmt_tensor("SOLID-Y-TAB", solid_y_tab, [1, N_BODIES])}
{fmt_tensor("BODY-DOM-LR", body_dom_log_r, [1, N_BODIES])}
{fmt_tensor("MODE-ORD", mode_nodal_ord, [1, N_MODES])}
{fmt_tensor("MODE-POS", mode_pos, [1, N_MODES])}
{fmt_tensor("MODE-TILT", mode_tilt, [1, N_MODES])}
{fmt_tensor("DBL-SIGN", dbl_sign, [1, N_MODES])}
{fmt_tensor("ZERO-64", zero_64, [1, N_MODES])}
{fmt_tensor("C-A", c_a1, [1, N_CONT])}
{fmt_tensor("C-B", c_b2, [1, N_CONT])}
{fmt_tensor("C-GAINS", c_gains.tolist(), [1, N_CONT])}
{fmt_tensor("C-PAN-L", c_pan_l, [1, N_CONT])}
{fmt_tensor("C-PAN-R", c_pan_r, [1, N_CONT])}
{fmt_tensor("ONE-16", one_16, [1, N_CONT])}
{fmt_tensor("ZERO-16", zero_16, [1, N_CONT])}

{fmt_tensor("SLOT-IDX", slot_idx, [1, 1, T_CACHE])}
{fmt_tensor("SINK-MASK", sink_mask, [1, 1, T_CACHE])}
{fmt_tensor("HEAD-OFF", head_off, [N_HEADS, 1, 1])}
{fmt_tensor("HEAD-HASH", head_hash, [N_HEADS, 1, 1])}
{fmt_tensor("HEAD-SEED", head_seed, [N_HEADS, 1, 1])}
{fmt_tensor("HEAD-MEAN", [0.25, 0.25, 0.25, 0.25], [1, N_HEADS])}
{fmt_tensor("HSEL-0", head_sel[0], [1, N_HEADS])}
{fmt_tensor("HSEL-1", head_sel[1], [1, N_HEADS])}
{fmt_tensor("HSEL-2", head_sel[2], [1, N_HEADS])}
{fmt_tensor("HSEL-3", head_sel[3], [1, N_HEADS])}
{fmt_tensor("CLK-ONSET", clk_onset, [1, 13])}
{fmt_tensor("CLK-IS-EXP", clk_is_exp, [1, 13])}
{fmt_tensor("CLK-IS-SIN", clk_is_sin, [1, 13])}
{fmt_tensor("CLK-RATE", clk_rate, [1, 13])}
{fmt_tensor("CLK-PHASE", clk_phase, [1, 13])}
{fmt_tensor("ZERO-OUT", [0.0] * OUT_DIM, [1, OUT_DIM])}
{fmt_tensor("SXY-E0", [1.0, 0.0], [1, 2])}
{fmt_tensor("SXY-E1", [0.0, 1.0], [1, 2])}
{fmt_tensor("E-RATE", e8_tail[0], [1, OUT_DIM])}
{fmt_tensor("E-VEL",  e8_tail[1], [1, OUT_DIM])}
{fmt_tensor("E-BOW",  e8_tail[2], [1, OUT_DIM])}
{fmt_tensor("E-POS",  e8_tail[3], [1, OUT_DIM])}
{fmt_tensor("E-WASH", e8_tail[4], [1, OUT_DIM])}
{fmt_tensor("E-BRT",  e8_tail[5], [1, OUT_DIM])}
{fmt_tensor("E-FLUX", e8_tail[6], [1, OUT_DIM])}
{fmt_tensor("E-BLOM", e8_tail[7], [1, OUT_DIM])}
{fmt_tensor("FB-E0", e3[0], [1, FB_DIM])}
{fmt_tensor("FB-E1", e3[1], [1, FB_DIM])}
{fmt_tensor("FB-E2", e3[2], [1, FB_DIM])}

;; ============================================================================
;; Helpers: rising-edge, dc-block, 1-pole LP, Allpass, Safe RMSNorm & KV Block
;; ============================================================================

(defmacro rising-edge (sig)
  (make-history prev)
  (def hi (gt sig 0.5))
  (def edge (* hi (lte (read-history prev) 0.5)))
  (write-history prev hi)
  edge)

(defmacro dc-block (x)
  (make-history x1)
  (make-history y1)
  (def y (+ (- x (read-history x1)) (* 0.996 (read-history y1))))
  (write-history x1 x)
  (write-history y1 y)
  y)

(defmacro lp1 (x a)
  (make-history s)
  (def y (+ (read-history s) (* a (- x (read-history s)))))
  (write-history s y)
  y)

(defmacro allpass-diff (x dlen g)
  (make-history buf)
  (def d (delay (read-history buf) dlen @max 1024))
  (def v (+ x (* (* -1.0 g) d)))
  (write-history buf v)
  (+ d (* g v)))

(defmacro safe-rms-norm (x w)
  (* (* x (/ 1.0 (sqrt (+ (* (sum (* x x)) {inv_d_model:.12f}) 0.00001)))) w))

(defmacro crucible-tf-layer (x c-emb pos-i cur-step write-en onset-f attn-bias attn-temp
                             ln1 wf1 wq wk wv wo ln2 wf2 wg wu wd)
  (make-history kh @shape [{N_HEADS} {T_CACHE} {D_HEAD}] @hop 512)
  (make-history vh @shape [{N_HEADS} {T_CACHE} {D_HEAD}] @hop 512)
  (def xn1 (safe-rms-norm x ln1))
  (def f1 (matmul c-emb wf1))
  (def g1 (shrink f1 @ranges [0:1,0:{D_MODEL}]))
  (def b1 (shrink f1 @ranges [0:1,{D_MODEL}:{2 * D_MODEL}]))
  (def h1 (+ (* xn1 (+ 1.0 g1)) b1))
  (def q (rope (reshape (matmul h1 wq) @shape [{N_HEADS} 1 {D_HEAD}]) pos-i @base 10000.0))
  (def k-new (rope (reshape (matmul h1 wk) @shape [{N_HEADS} 1 {D_HEAD}]) pos-i @base 10000.0))
  (def v-new (reshape (matmul h1 wv) @shape [{N_HEADS} 1 {D_HEAD}]))
  (def k-cache (write-history kh (kv-cache-update (read-history kh) k-new cur-step write-en onset-f @sinks {N_SINKS})))
  (def v-cache (write-history vh (kv-cache-update (read-history vh) v-new cur-step write-en onset-f @sinks {N_SINKS})))
  (def (attn-out attn-w) (sdpa q k-cache v-cache @bias attn-bias @temp attn-temp @return-weights true))
  (def x1 (+ x (matmul (reshape attn-out @shape [1 {D_MODEL}]) wo)))
  (def xn2 (safe-rms-norm x1 ln2))
  (def f2 (matmul c-emb wf2))
  (def g2 (shrink f2 @ranges [0:1,0:{D_MODEL}]))
  (def b2 (shrink f2 @ranges [0:1,{D_MODEL}:{2 * D_MODEL}]))
  (def h2 (+ (* xn2 (+ 1.0 g2)) b2))
  (def fg (silu (matmul h2 wg)))
  (def fu (matmul h2 wu))
  (def x2 (+ x1 (matmul (* fg fu) wd)))
  (tuple x2 attn-w))

;; ============================================================================
;; Voice Control, Live Plate Telemetry & @hop 512 Overtone KV-Cache Transformer
;; ============================================================================

(def hit (max (rising-edge trigger) (rising-edge gate)))
(make-history onset-cnt-h)
(def onset-cnt (+ (read-history onset-cnt-h) hit))
(write-history onset-cnt-h onset-cnt)

(def latched-pitch (latch (max pitch 20.0) (max hit (gt gate 0.5))))
(def latched-vel (latch (clip velocity 0.05 1.0) (max hit (gt gate 0.5))))
(def vel-g (+ (- 1.0 (clip vel_sens 0.0 1.0)) (* (clip vel_sens 0.0 1.0) latched-vel)))
(def f0-base (clip (* latched-pitch (exp (* (clip (mod tune) -24.0 24.0) 0.057762265046662105))) 20.0 (* 0.40 samplerate)))

(def aenv (adsr gate trigger
  (clip amp_attack_ms 1.0 3000.0)
  (clip amp_decay_ms 1.0 5000.0)
  (clip amp_sustain 0.0 1.0)
  (clip amp_release_ms 1.0 10000.0)))

(make-history fb-rms-h) (make-history fb-brt-h) (make-history fb-low-h)
(def phys-rms (read-history fb-rms-h))
(def phys-brt (read-history fb-brt-h))
(def phys-low (read-history fb-low-h))

;; ---- Closed-Loop @hop 512 2-Layer Overtone KV-Cache Transformer with TRUE Rate Clock ----
(def tf-dt (/ 512.0 samplerate))

(def th-ocnt   (hop-hold onset-cnt 512))
(def th-reg    (hop-hold (clip (floor (+ regime 0.5)) 0 {N_REGIMES - 1}) 512))
(def th-ba     (hop-hold (clip (floor (+ body 0.5)) 0 {N_BODIES - 1}) 512))
(def th-bb     (hop-hold (clip (floor (+ body_b 0.5)) 0 {N_BODIES - 1}) 512))
(def th-mrp    (hop-hold (clip (mod morph) 0.0 1.0) 512))
(def th-sx     (hop-hold (clip (mod solid_x) -1.0 1.0) 512))
(def th-sy     (hop-hold (clip (mod solid_y) -1.0 1.0) 512))
(def th-grate  (hop-hold (clip (mod gest_rate) 0.02 4.0) 512))
(def th-cfb    (hop-hold (clip (mod cyber_fb) 0.0 1.5) 512))
(def th-kvmode (hop-hold (clip (floor (+ kv_mode 0.5)) 0 3) 512))
(def th-kvt    (hop-hold (clip (mod kv_temp) 0.0 1.0) 512))
(def th-kvc    (hop-hold (clip (mod kv_chaos) 0.0 1.0) 512))
(def th-kwarp  (hop-hold (clip (mod kv_warp) 0.0 1.0) 512))
(def th-kvfrz  (hop-hold (clip (mod kv_freeze) 0.0 1.0) 512))
(def th-rms    (hop-hold phys-rms 512))
(def th-brt    (hop-hold phys-brt 512))
(def th-low    (hop-hold phys-low 512))

(make-history st-ocnt-h @shape [1] @hop 512)
(make-history st-step-h @shape [1] @hop 512)
(make-history st-acc-h  @shape [1] @hop 512)
(make-history st-age-h  @shape [1] @hop 512)
(make-history st-gph-h  @shape [1] @hop 512)
(make-history prev-out-h @shape [1 {OUT_DIM}] @hop 512)

(def prev-ocnt (sum (read-history st-ocnt-h)))
(def tf-onset  (gt th-ocnt prev-ocnt))
(write-history st-ocnt-h (* th-ocnt (tensor @shape [1] @data [1])))

;; 4 Pure KV Memory-Traversal Modes (decoupled from drone sustain!):
;;   0 = Live (forward), 1 = Pendulum (bidirectional breathing), 2 = Reverse, 3 = Glitch
(def is-pend   (eq th-kvmode 1))
(def is-rev    (eq th-kvmode 2))
(def is-glitch (eq th-kvmode 3))

;; Continuous KV-Cache Freeze / Super-Unfreeze (kv_freeze 0.0 -> 1.0):
;;   - First 14 steps capture the note's attack & bloom cleanly into the 32-slot KV cache.
;;   - Afterwards, thaw = (1 - freeze)^3 smoothly dials KV token writes from full rate (0.0),
;;     through glacial breathing (0.75 = 64x slower, 0.88 = 580x slower!), to hard lock (1.0),
;;     while drone sustain (E-bow + seed + plate) stays 100% active above freeze ~0.68 across ALL 4 modes!
(def prev-step (gswitch tf-onset 0.0 (sum (read-history st-step-h))))
(def warmup    (lt prev-step 14.0))
(def u-frz     (- 1.0 th-kvfrz))
(def thaw      (* (* u-frz u-frz) u-frz))
(def step-inc  (gswitch warmup (min 1.0 th-grate) (* (min 1.0 th-grate) thaw)))
(def acc-raw   (gswitch tf-onset 1.0 (+ (sum (read-history st-acc-h)) step-inc)))
(def kv-fire   (gte acc-raw 0.999))
(def acc-next  (gswitch kv-fire (max 0.0 (- acc-raw 1.0)) acc-raw))
(write-history st-acc-h (* acc-next (tensor @shape [1] @data [1])))

(def write-en  kv-fire)
(def cur-step  (gswitch tf-onset 0.0 (+ prev-step write-en)))
(write-history st-step-h (* cur-step (tensor @shape [1] @data [1])))

;; Age clock slows smoothly with thaw so FiLM temporal conditioning breathes at glacial speed too!
(def age-scale (gswitch warmup 1.0 (+ (* 0.04 (* u-frz (gt u-frz 0.005))) (* 0.96 thaw))))
(def prev-age  (gswitch tf-onset 0.0 (sum (read-history st-age-h))))
(def age-dir   (gswitch is-rev -1.0 1.0))
(def raw-age   (+ prev-age (* (* (* tf-dt th-grate) age-scale) age-dir)))
(def cur-age   (gswitch tf-onset 0.0 (gswitch is-rev (wrap (+ raw-age 1.486) 0.0 1.486) (min raw-age 600.0))))
(write-history st-age-h (* cur-age (tensor @shape [1] @data [1])))

;; 4-Head Rate & Thaw-Controlled Attention Spotlight Clock [4 1 1]
;; At freeze=1.0 -> completely locked; at freeze=0.80..0.95 -> ultra-slow hypnotic breathing across
;; the 32 frozen KV slots (in Live, Pendulum, Reverse, or Glitch) while keeping the full drone halo!
(def prev-gph (gswitch tf-onset 0.0 (sum (read-history st-gph-h))))
(def cfb-dyn  (* th-cfb (+ (* 1.6 th-rms) (* 0.9 th-brt))))
(def mot-sc   (gswitch warmup 1.0 (* u-frz (- 1.0 (* 0.65 th-kvfrz)))))
(def gph-hz   (* (+ 0.42 (* 3.6 (+ th-kvc (* is-glitch 0.85) (* 0.30 th-kwarp) (* 0.40 cfb-dyn)))) mot-sc))
(def cur-gph  (+ prev-gph (* (* gph-hz th-grate) tf-dt)))
(write-history st-gph-h (* cur-gph (tensor @shape [1] @data [1])))
(def h-ph     (+ cur-gph (* (+ 0.35 (* is-pend 0.25) th-kvc (* is-glitch 0.78) (* 0.35 (* th-cfb th-brt))) HEAD-OFF)))
(def h-step   (floor h-ph))
(def h-hash   (wrap (* (sin (+ (* h-step HEAD-HASH) (* HEAD-SEED (+ 1.0 (* 2.0 (+ th-rms th-brt)))))) 43758.5453) 0.0 1.0))
(def h-cos    (* 0.5 (- 1.0 (cos (* twopi (wrap h-ph 0.0 1.0))))))
(def glitch-m (clip (+ (* is-glitch 0.88) (* th-kvc 0.78)) 0.0 1.0))
(def spot-m   (clip (+ glitch-m (* (+ 0.35 (* 0.42 th-cfb) (* 0.35 is-pend)) (* th-kwarp (gt u-frz 0.005)))) 0.0 1.0))
(def cfb-pull (* (* 0.38 (* th-cfb mot-sc)) (- th-brt th-low)))
(def head-y   (clip (+ (* (- 1.0 glitch-m) h-cos) (* glitch-m h-hash) cfb-pull) 0.02 0.98))
(def pend-pos (* 31.0 (* 0.5 (- 1.0 (cos (* twopi (wrap (* cur-gph 0.5) 0.0 1.0)))))))

;; 2D Solid Material Map position for Transformer FiLM conditioning
(def th-oha   (lt (abs (- BODY-IDX th-ba)) 0.5))
(def th-ohb   (lt (abs (- BODY-IDX th-bb)) 0.5))
(def th-ax0   (+ (* (- 1.0 th-mrp) (sum (* th-oha SOLID-X-TAB))) (* th-mrp (sum (* th-ohb SOLID-X-TAB)))))
(def th-ay0   (+ (* (- 1.0 th-mrp) (sum (* th-oha SOLID-Y-TAB))) (* th-mrp (sum (* th-ohb SOLID-Y-TAB)))))
(def tf-sx    (clip (+ th-ax0 th-sx) -1.0 1.0))
(def tf-sy    (clip (+ th-ay0 th-sy) -1.0 1.0))
(def sxy-vec  (+ (* tf-sx SXY-E0) (* tf-sy SXY-E1)))

(def reg-oh   (lt (abs (- REG-IDX th-reg)) 0.5))
(def clk-arg  (* cur-age CLK-RATE))
(def clk-vec  (+ (* tf-onset CLK-ONSET)
                 (* CLK-IS-EXP (- 1.0 (exp (* -1.0 clk-arg))))
                 (* CLK-IS-SIN (sin (+ (* twopi clk-arg) CLK-PHASE)))))
(def tf-cond  (+ (pad reg-oh @padding [0:0,0:15])
                 (pad sxy-vec @padding [0:0,8:13])
                 (pad clk-vec @padding [0:0,10:0])))
(def c-emb    (silu (+ (matmul tf-cond TF-WC1) TF-BC1)))

(def prev-out (gswitch tf-onset ZERO-OUT (read-history prev-out-h)))
(def fb-vec   (* (tanh (* th-cfb 1.8)) (+ (* (* 1.6 th-rms) FB-E0) (* (* 1.6 th-brt) FB-E1) (* (* 1.6 th-low) FB-E2))))
(def in-tok   (+ (pad prev-out @padding [0:0,0:3]) (pad fb-vec @padding [0:0,24:0])))

(def valid-row (lte SLOT-IDX cur-step))
(def w-roll    (+ 4.0 (wrap (max 0.0 (- cur-step 4.0)) 0.0 28.0)))
(def roll-age  (wrap (+ (- w-roll SLOT-IDX) 28.0) 0.0 28.0))
(def sink-age  (min 32.0 (max 0.0 (- cur-step SLOT-IDX))))
(def slot-age  (+ (* SINK-MASK sink-age) (* (- 1.0 SINK-MASK) roll-age)))
(def max-age   (max 1.0 (min 31.0 cur-step)))
(def age-norm  (/ slot-age max-age))

(def rev-bias   (* is-rev (* (- age-norm 0.5) 5.5)))
(def spot-d     (- age-norm head-y))
(def chaos-bias (* spot-m (* (* -10.5 (* spot-d spot-d)) (+ 0.25 (* 0.30 is-pend) th-kvc (* 0.35 is-glitch) (* 0.55 (* th-cfb (+ 0.35 th-rms)))))))
(def attn-bias  (+ (* (- 1.0 valid-row) -1000000000.0) rev-bias chaos-bias))
(def attn-temp  (clip (+ 0.40 (* 2.00 th-kvt) (* -0.25 (* th-cfb th-rms))) 0.20 2.8))
(def tf-pos     (gswitch is-rev (max 0.0 (- 31.0 (wrap cur-step 0.0 32.0))) (gswitch is-pend pend-pos cur-step)))

(def x-in       (+ (matmul in-tok TF-WIN) TF-BIN))
(def (x-l0 aw0) (crucible-tf-layer x-in c-emb tf-pos cur-step write-en tf-onset attn-bias attn-temp
                                   L0-LN1 L0-WF1 L0-WQ L0-WK L0-WV L0-WO L0-LN2 L0-WF2 L0-WG L0-WU L0-WD))
(def (x-l1 aw1) (crucible-tf-layer x-l0 c-emb tf-pos cur-step write-en tf-onset attn-bias attn-temp
                                   L1-LN1 L1-WF1 L1-WQ L1-WK L1-WV L1-WO L1-LN2 L1-WF2 L1-WG L1-WU L1-WD))
(def raw-logits (+ (matmul (safe-rms-norm x-l1 TF-LNF) TF-WOUT) TF-BOUT))
(def kv-out-new (/ 1.0 (+ 1.0 (exp (* -1.0 (clip raw-logits -12.0 12.0))))))
;; Advance autoregressive state on kv-fire, while allowing thawed attention reads to smoothly melt kv-out!
(def out-blend  (gswitch kv-fire 1.0 (* 0.14 mot-sc)))
(def kv-out     (+ (* (- 1.0 out-blend) prev-out) (* out-blend kv-out-new)))
(write-history prev-out-h kv-out)

;; ---- Extract 16->64 Overtone Evolution + Independent 2x32=64 Attention per Bank! ----
(def hop-spec16  (shrink kv-out @ranges [0:1,0:{N_BANDS}]))
(def hop-spec64  (matmul hop-spec16 BAND-TO-MODE))
;; Heads 0..1 (64 slots) sculpt Bank A; Heads 2..3 (64 slots) sculpt Bank B independently!
(def aw-A-raw    (shrink aw1 @ranges [0:2,0:1,0:{T_CACHE}]))
(def aw-B-raw    (shrink aw1 @ranges [2:4,0:1,0:{T_CACHE}]))
(def hop-attnA64 (tanh (* 0.65 (* 32.0 (reshape aw-A-raw @shape [1 {N_MODES}])))))
(def hop-attnB64 (tanh (* 0.65 (* 32.0 (reshape aw-B-raw @shape [1 {N_MODES}])))))

(def aw-2d       (reshape aw1 @shape [4 32]))
(def slot-col    (reshape SLOT-IDX @shape [32 1]))
(def h-com-4     (/ (matmul aw-2d slot-col) 31.0))
(def hop-h0-com  (sum (matmul HSEL-0 h-com-4)))
(def hop-h1-com  (sum (matmul HSEL-1 h-com-4)))
(def hop-h2-com  (sum (matmul HSEL-2 h-com-4)))
(def hop-h3-com  (sum (matmul HSEL-3 h-com-4)))

(def hop-kv-attn (reshape (matmul HEAD-MEAN aw-2d) @shape [32]))
(def bias-2d     (reshape (max -12.0 attn-bias) @shape [4 32]))
(def bias-mean   (reshape (matmul HEAD-MEAN bias-2d) @shape [32]))
(def hop-kv-bias (clip (/ (+ bias-mean 8.0) 10.0) 0.0 1.0))
(def p-kv-attn   (probe hop-kv-attn @id "kv_attn" @view bars @hop 512 @name "KV Attention"))
(def p-kv-bias   (probe hop-kv-bias @id "kv_bias" @view bars @hop 512 @name "KV Bias"))

;; Scalar KV signals extracted cleanly in @hop 512
(def hop-rate    (sum (* kv-out E-RATE)))
(def hop-vel     (sum (* kv-out E-VEL)))
(def hop-bow     (sum (* kv-out E-BOW)))
(def hop-pos     (sum (* kv-out E-POS)))
(def hop-wash    (sum (* kv-out E-WASH)))
(def hop-brt     (sum (* kv-out E-BRT)))
(def hop-flux    (sum (* kv-out E-FLUX)))
(def hop-bloom   (sum (* kv-out E-BLOM)))
(def hop-h0      (- (* 2.0 hop-h0-com) 1.0))
(def hop-h1      (- (* 2.0 hop-h1-com) 1.0))
;; Rate-controlled virtual pickup wave (synced to the 4-head KV clock -> direct KV rate control!)
(def hop-pick-osc (sin (* twopi (wrap cur-gph 0.0 1.0))))
(def hop-mat-osc  (cos (* twopi (wrap (* 0.62 cur-gph) 0.0 1.0))))

;; ============================================================================
;; Clean @hop 128 (344 Hz) 64+64 Dual-Material Physics Block!
;; EVERY input here is a pure hop-hold -> DGenLisp lifts ALL exp/sin/cos/matmul
;; out of the 44.1 kHz audio loop (128x fewer transcendental evaluations!)
;; ============================================================================

(def p-kwarp-raw (clip (mod kv_warp) 0.0 1.0))
(def p-gamt-raw  (clip (mod gest_amt) 0.0 1.0))
(def p-kvc-raw   (clip (mod kv_chaos) 0.0 1.0))
(def p-cfb-raw   (clip (mod cyber_fb) 0.0 1.5))
(def p-grate-raw (clip (mod gest_rate) 0.02 4.0))
(def p-kvfrz-raw (clip (mod kv_freeze) 0.0 1.0))

(def h-ba    (hop-hold (clip (floor (+ body 0.5)) 0 {N_BODIES - 1}) 128))
(def h-bb    (hop-hold (clip (floor (+ body_b 0.5)) 0 {N_BODIES - 1}) 128))
(def h-mrp   (hop-hold (clip (mod morph) 0.0 1.0) 128))
(def h-usx   (hop-hold (clip (mod solid_x) -1.2 1.2) 128))
(def h-usy   (hop-hold (clip (mod solid_y) -1.2 1.2) 128))
(def h-inh   (hop-hold (clip (mod inharm) -0.75 0.75) 128))
(def h-dmp   (hop-hold (clip (mod damp) -1.0 1.0) 128))
(def h-brt-p (hop-hold (clip (mod bright) -1.0 1.0) 128))
(def h-dbl   (hop-hold (clip (mod doublet) -1.0 1.0) 128))
(def h-spr   (hop-hold (clip (mod spread) 0.0 1.0) 128))
(def h-f0    (hop-hold f0-base 128))
(def h-kwarp (hop-hold p-kwarp-raw 128))
(def h-gamt  (hop-hold p-gamt-raw 128))
(def h-kvc   (hop-hold p-kvc-raw 128))
(def h-kvfrz (hop-hold p-kvfrz-raw 128))
;; Continuous drone sustain from kv_freeze: hits full lush infinite halo by freeze ~0.68 across ALL 4 modes!
(def h-frf   (clip (* h-kvfrz 1.48) 0.0 1.0))
(def h-mot   (* (- 1.0 h-kvfrz) (- 1.0 (* 0.65 h-kvfrz))))

;; Bridge @hop 512 KV tensors & scalars cleanly into @hop 128 via latch -> hop-hold
;; so ALL exp/sin/cos/nodal/carve/sigma/rc/rs/matmul execute at 344 Hz instead of 44.1 kHz!
(def tf-ctr     (accum 1 0 0 512))
(def tf-tick    (eq tf-ctr 0))
(def a-spec64   (latch hop-spec64  tf-tick))
(def a-attnA64  (latch hop-attnA64 tf-tick))
(def a-attnB64  (latch hop-attnB64 tf-tick))
(def a-rate     (latch hop-rate    tf-tick))
(def a-vel      (latch hop-vel     tf-tick))
(def a-bow      (latch hop-bow     tf-tick))
(def a-pos      (latch hop-pos     tf-tick))
(def a-wash     (latch hop-wash    tf-tick))
(def a-brt      (latch hop-brt     tf-tick))
(def a-flux     (latch hop-flux    tf-tick))
(def a-bloom    (latch hop-bloom   tf-tick))
(def a-h0       (latch hop-h0      tf-tick))
(def a-h1       (latch hop-h1      tf-tick))
(def a-h2       (latch (- (* 2.0 hop-h2-com) 1.0) tf-tick))
(def a-posc     (latch hop-pick-osc tf-tick))
(def a-mosc     (latch hop-mat-osc  tf-tick))
(def a-glf      (latch is-glitch   tf-tick))
(def a-pnd      (latch is-pend     tf-tick))
(def a-rvf      (latch is-rev      tf-tick))

(def h-spec64   (hop-hold a-spec64  128))
(def h-attnA64  (hop-hold a-attnA64 128))
(def h-attnB64  (hop-hold a-attnB64 128))
(def h-h0       (hop-hold a-h0      128))
(def h-h1       (hop-hold a-h1      128))
(def h-h2       (hop-hold a-h2      128))
(def h-posc     (hop-hold a-posc    128))
(def h-mosc     (hop-hold a-mosc    128))
(def h-kpos     (hop-hold a-pos     128))
(def h-kbrt     (hop-hold a-brt     128))
(def h-kblm     (hop-hold a-bloom   128))
(def h-glf      (hop-hold a-glf     128))
(def h-pnd      (hop-hold a-pnd     128))
(def h-rvf      (hop-hold a-rvf     128))

(def h-brt     (clip (+ h-brt-p (* h-gamt (* 0.35 (- h-kbrt 0.5))) (* h-kwarp (* 0.55 (- h-kblm 0.5)))) -1.0 1.0))

;; 2D 8-Solid Material Manifold RBF Interpolation (Bank A keeps envelope pitch-bend morph intact!)
(def oh-a     (lt (abs (- BODY-IDX h-ba)) 0.5))
(def oh-b     (lt (abs (- BODY-IDX h-bb)) 0.5))
(def bw-lin   (+ (* (- 1.0 h-mrp) oh-a) (* h-mrp oh-b)))
(def s-ax0    (sum (* bw-lin SOLID-X-TAB)))
(def s-ay0    (sum (* bw-lin SOLID-Y-TAB)))
(def sp-px    (clip (+ s-ax0 h-usx) -1.1 1.1))
(def sp-py    (clip (+ s-ay0 h-usy) -1.1 1.1))
(def sp-d2    (+ (* (- SOLID-X-TAB sp-px) (- SOLID-X-TAB sp-px)) (* (- SOLID-Y-TAB sp-py) (- SOLID-Y-TAB sp-py))))
(def sp-ex    (exp (clip (* sp-d2 -6.8) -30.0 0.0)))
(def sp-rbf   (/ sp-ex (+ (sum sp-ex) 0.000001)))
(def sp-act   (clip (* 4.5 (+ (abs h-usx) (abs h-usy))) 0.0 1.0))
(def bw-pitch (+ (* (- 1.0 sp-act) bw-lin) (* sp-act sp-rbf)))

;; Blend 16-band learned overtone evolution with independent Bank A (Heads 0-1) & Bank B (Heads 2-3) attention!
(def attn-mix   (clip (+ 0.25 (* 0.65 h-kvc) (* 0.45 h-glf) (* 0.35 h-frf) (* 0.25 h-pnd)) 0.0 1.0))
(def sculpt-A   (+ (* (- 1.0 attn-mix) h-spec64) (* attn-mix h-attnA64)))
(def sculpt-B   (+ (* (- 1.0 attn-mix) h-spec64) (* attn-mix h-attnB64)))
(def scA-c      (- sculpt-A 0.5))
(def scB-c      (- sculpt-B 0.5))

(def hop-ctr  (accum 1 0 0 128))
(def hop-tick (eq hop-ctr 0))

;; Bank A & Pitch-Normalized Parallel Bank B Tables (64 modes each!)
(def log-r-A      (matmul bw-pitch BODY-LOG-R))
(def log-l-A      (matmul bw-pitch BODY-LOG-L))
(def g-hit-A      (matmul bw-pitch BODY-GAINS))
(def g-shim-A     (matmul bw-pitch BODY-SHIMMER))
(def g-low-A      (matmul bw-pitch BODY-LOW-TAP))
(def panl-A       (matmul bw-pitch BODY-PAN-L))
(def panr-A       (matmul bw-pitch BODY-PAN-R))
(def hop-cont-a16 (matmul bw-pitch BODY-CONT-A))
(def hop-cont-d16 (matmul bw-pitch BODY-CONT-D))
(def hop-cont-r16 (matmul bw-pitch BODY-CONT-R))

(def dom-lr-A (sum (* bw-pitch BODY-DOM-LR)))
(def dom-lr-B (sum (* oh-b     BODY-DOM-LR)))
(def log-r-B  (+ (matmul oh-b BODY-LOG-R) (- dom-lr-A dom-lr-B)))
(def log-l-B  (matmul oh-b BODY-LOG-L))
(def g-hit-B  (matmul oh-b BODY-GAINS))
(def panl-B   (matmul oh-b BODY-PAN-L))
(def panr-B   (matmul oh-b BODY-PAN-R))

(def rho       (clip (+ 1.0 (* 0.75 h-inh)) 0.25 2.0))
(def dbl-off   (* (* h-dbl 0.0045) DBL-SIGN))
(def raw-frq-A (* (* h-f0 (exp (* log-r-A rho))) (+ 1.0 dbl-off)))
(def nyq-A     (clip (/ (- (* 0.455 samplerate) raw-frq-A) (* 0.055 samplerate)) 0.0 1.0))
(def freqs-A   (clip raw-frq-A 22.0 (* 0.46 samplerate)))

(def raw-frq-B (* (* h-f0 (exp (* log-r-B rho))) (+ 1.0 dbl-off)))
(def nyq-B     (clip (/ (- (* 0.455 samplerate) raw-frq-B) (* 0.055 samplerate)) 0.0 1.0))
(def freqs-B   (clip raw-frq-B 22.0 (* 0.46 samplerate)))

;; MECHANISM 3: Extreme Material Loss-Slope Morphing (Wood <-> Bronze <-> Inverted Glass!)
;; Live cyber_fb tilts loss-slope dynamically with the resonator's brightness vs low-end energy!
(def h128-cfb   (hop-hold p-cfb-raw 128))
(def h128-brt   (hop-hold phys-brt 128))
(def h128-low   (hop-hold phys-low 128))
(def cfb-tilt   (* (* h128-cfb h-kwarp) (* 2.4 (- h128-low h128-brt))))
(def loss-slope (+ (* h-kwarp (+ (* 2.2 (- 0.5 h-kblm)) (* 1.35 h-h2) (* -1.75 h-rvf))) cfb-tilt))
(def sigma-A    (clip (* (exp log-l-A) (exp (clip (- (+ (* 2.2 h-dmp) (* loss-slope MODE-TILT)) (* (* 2.8 h-kwarp) scA-c)) -2.6 3.2))) 0.14 240.0))
(def sigma-B    (clip (* (exp log-l-B) (exp (clip (- (+ (* 2.2 h-dmp) (* (* -0.85 loss-slope) MODE-TILT)) (* (* 2.6 h-kwarp) scB-c)) -2.6 3.2))) 0.14 240.0))

;; Modal state & RMS histories declared here so @hop 128 orthogonal radial E-bow
;; can limit per-mode energy cleanly without breaking coupled-form orthogonality.
(make-tensor-history u-A-h @shape [1 {N_MODES}])
(make-tensor-history v-A-h @shape [1 {N_MODES}])
(make-tensor-history u-B-h @shape [1 {N_MODES}])
(make-tensor-history v-B-h @shape [1 {N_MODES}])
(make-history agc-rms-h)
(def prev-body-rms (read-history agc-rms-h))
(def gate-sm       (lp1 (gt gate 0.5) (- 1.0 (exp (/ -1.0 (* 0.015 samplerate))))))

;; Orthogonal Coupled-Form Coefficients (@hop 128 = 344 Hz -> 128x cheaper than 44.1 kHz!)
;; Radial E-bow energy limiting folded straight into hop-rA/B with warm musical bandpass (65..3200 Hz):
;;   - At c_fb=0 (Live): strictly passive decay (zero E-bow lift)
;;   - As c_fb rises 0.5 -> 1.5: lush warm cybernetic sympathetic sustain & bloom on KV-spotlighted modes
;;     (bounded by tight per-mode saturation + global RMS AGC -> dramatic sustain, zero shrill screech or clipping!)
(def symp-hp-A   (clip (/ (- freqs-A 65.0) 85.0) 0.0 1.0))
(def symp-hp-B   (clip (/ (- freqs-B 65.0) 85.0) 0.0 1.0))
(def symp-lp-A   (clip (/ (- 4200.0 freqs-A) 2200.0) 0.12 1.0))
(def symp-lp-B   (clip (/ (- 4200.0 freqs-B) 2200.0) 0.12 1.0))
(def hop-symp-mA (* (* (* (clip (* 2.6 (max 0.0 (- sculpt-A 0.48))) 0.0 1.0) symp-hp-A) symp-lp-A) nyq-A))
(def hop-symp-mB (* (* (* (clip (* 2.6 (max 0.0 (- sculpt-B 0.48))) 0.0 1.0) symp-hp-B) symp-lp-B) nyq-B))
(def h128-uA     (hop-hold (read-tensor-history u-A-h) 128))
(def h128-vA     (hop-hold (read-tensor-history v-A-h) 128))
(def h128-uB     (hop-hold (read-tensor-history u-B-h) 128))
(def h128-vB     (hop-hold (read-tensor-history v-B-h) 128))
(def h128-gsm    (hop-hold gate-sm 128))
(def h128-sagc   (hop-hold (clip (- 1.0 (* 7.5 prev-body-rms)) 0.0 1.0) 128))
(def h-sus-mode  (clip (+ h-frf h-rvf h-glf) 0.0 1.0))
(def h-cfb-bloom (clip (* (- h128-cfb 0.15) 0.78) 0.0 1.0))
(def h-symp-mode (clip (+ (* 0.72 (* h128-cfb h-kwarp)) (* 0.75 h-frf) (* 0.45 h-rvf) (* 0.35 h-glf)) 0.0 1.25))
(def h128-sdrv   (* (* (* (* h-kwarp h128-gsm) h-symp-mode) h128-sagc) 0.00046))
(def hop-symp-kA (* (* hop-symp-mA (/ 1.0 (+ 1.0 (* 2400.0 (+ (* h128-uA h128-uA) (* h128-vA h128-vA)))))) h128-sdrv))
(def hop-symp-kB (* (* hop-symp-mB (/ 1.0 (+ 1.0 (* 2400.0 (+ (* h128-uB h128-uB) (* h128-vB h128-vB)))))) h128-sdrv))
(def hop-r-cap   (+ 0.99990 (* 0.00018 (max h-sus-mode (* 0.65 (* h-cfb-bloom h-kwarp))))))

(def hop-wkA    (min (* twopi (/ freqs-A samplerate)) 2.85))
(def hop-rA     (min hop-r-cap (+ (exp (/ (* -1.0 sigma-A) samplerate)) hop-symp-kA)))
(def hop-rcA    (* hop-rA (cos hop-wkA)))
(def hop-rsA    (* hop-rA (sin hop-wkA)))

(def hop-wkB    (min (* twopi (/ freqs-B samplerate)) 2.85))
(def hop-rB     (min hop-r-cap (+ (exp (/ (* -1.0 sigma-B) samplerate)) hop-symp-kB)))
(def hop-rcB    (* hop-rB (cos hop-wkB)))
(def hop-rsB    (* hop-rB (sin hop-wkB)))

(def brt-c      (exp (* (* 0.90 h-brt) MODE-TILT)))

;; MECHANISM 2: Deep -32 dB Nodal-Line Moving Pickup + Independent Bank A/B Attention Carving!
;; Pickup & material crossfade combine KV head center-of-mass + thaw-scaled phase -> silky glacial drift!
(def pick-x     (clip (+ 0.24 (* 0.34 (+ 0.5 (* 0.5 h-h1))) (* 0.22 (* h-mot h-posc)) (* 0.14 h-kpos)) 0.06 0.92))
(def nodal-l    (+ 0.06 (* 0.94 (abs (sin (* MODE-ORD pick-x))))))
(def nodal-r    (+ 0.06 (* 0.94 (abs (sin (* MODE-ORD (+ pick-x 0.13)))))))
(def pick-amt   (* h-kwarp 0.85))
(def pick-l     (+ (- 1.0 pick-amt) (* pick-amt nodal-l)))
(def pick-r     (+ (- 1.0 pick-amt) (* pick-amt nodal-r)))

(def raw-carveA (exp (clip (* h-kwarp (- (* 3.6 scA-c) 0.65)) -3.6 0.40)))
(def carve-A    (* raw-carveA (min 1.38 (/ 1.0 (sqrt (+ (* (sum (* raw-carveA raw-carveA)) {inv_n_modes:.10f}) 0.12))))))
(def raw-carveB (exp (clip (* h-kwarp (- (* 3.6 scB-c) 0.65)) -3.6 0.40)))
(def carve-B    (* raw-carveB (min 1.38 (/ 1.0 (sqrt (+ (* (sum (* raw-carveB raw-carveB)) {inv_n_modes:.10f}) 0.12))))))
(def pan-scA    (* (* 0.45 h-kwarp) scA-c))
(def pan-scB    (* (* 0.45 h-kwarp) scB-c))

;; MECHANISM 1: Per-Mode Parallel Material Crossfade (Bank A <-> Pitch-Normalized Bank B!)
(def mat-xf     (* h-kwarp (clip (+ 0.44 (* 0.48 h-h0) (* 0.30 (* h-mot h-mosc)) (* 1.05 scA-c)) 0.0 1.0)))
(def mat-wA     (- 1.0 mat-xf))
(def mat-wB     mat-xf)

(def hop-phi-hit-A  (* (* g-hit-A brt-c) nyq-A))
(def hop-phi-hit-B  (* (* g-hit-B brt-c) nyq-B))
(def hop-phi-shim   (* (* (* g-shim-A brt-c) (gte freqs-A 1450.0)) nyq-A))
(def hop-phi-low    (* (* g-low-A (lt freqs-A 1100.0)) nyq-A))

(def hop-phi-ml-A (* (* (* (* (clip (+ (+ (* (- 1.0 h-spr) 1.0) (* h-spr panl-A)) pan-scA) 0.12 1.25) pick-l) carve-A) mat-wA) nyq-A))
(def hop-phi-mr-A (* (* (* (* (clip (- (+ (* (- 1.0 h-spr) 1.0) (* h-spr panr-A)) pan-scA) 0.12 1.25) pick-r) carve-A) mat-wA) nyq-A))
(def hop-phi-ml-B (* (* (* (* (clip (+ (+ (* (- 1.0 h-spr) 1.0) (* h-spr panl-B)) (* -1.0 pan-scB)) 0.12 1.25) pick-r) carve-B) mat-wB) nyq-B))
(def hop-phi-mr-B (* (* (* (* (clip (- (+ (* (- 1.0 h-spr) 1.0) (* h-spr panr-B)) (* -1.0 pan-scB)) 0.12 1.25) pick-l) carve-B) mat-wB) nyq-B))

(def hop-riv-mA   (* (* (clip (/ (- freqs-A 900.0) 900.0) 0.0 1.0) g-hit-A) nyq-A))
(def hop-riv-mB   (* (* (clip (/ (- freqs-B 900.0) 900.0) 0.0 1.0) g-hit-B) nyq-B))

;; ---- Lean 6x [1, 64] Audio-Rate Smoothers + Latch Boundary (@hop 128 -> 44.1 kHz) ----
(def pitch-sm-a (- 1.0 (exp (/ -1.0 (* 0.0045 samplerate)))))
(def ctrl-sm-a  (- 1.0 (exp (/ -1.0 (* 0.015 samplerate)))))
(def p-grate    (lp1 p-grate-raw ctrl-sm-a))
(def p-kvfrz    (lp1 p-kvfrz-raw ctrl-sm-a))
(def kv-freeze-f (clip (* p-kvfrz 1.48) 0.0 1.0))
;; Spectral readout smoothing stretches smoothly up to 0.95s as kv_freeze rises -> liquid glacial melting!
(def read-sp    (max 0.055 (* p-grate (+ 0.08 (* 0.92 (* (- 1.0 p-kvfrz) (- 1.0 p-kvfrz)))))))
(def read-tau   (clip (/ 0.055 read-sp) 0.008 0.95))
(def read-sm-a  (min 0.25 (/ 1.0 (* read-tau samplerate))))

(make-history coef-sminit-h)
(def coef-smok (gt (read-history coef-sminit-h) 0.5))
(write-history coef-sminit-h 1.0)

(defmacro sm-t64 (target alpha)
  (make-tensor-history h @shape [1 {N_MODES}])
  (def p (gswitch coef-smok (read-tensor-history h) target))
  (def v (+ p (* alpha (- target p))))
  (write-tensor-history h v)
  v)

(defmacro sm-ctrl (target)
  (make-history h)
  (def p (gswitch coef-smok (read-history h) target))
  (def v (+ p (* ctrl-sm-a (- target p))))
  (write-history h v)
  v)

;; Only smooth Bank A rc/rs (silky sx/sy envelope pitch bends) + 4 live readout gains!
(def rc-A      (sm-t64 (latch hop-rcA      hop-tick) pitch-sm-a))
(def rs-A      (sm-t64 (latch hop-rsA      hop-tick) pitch-sm-a))
(def rc-B      (latch hop-rcB       hop-tick))
(def rs-B      (latch hop-rsB       hop-tick))
(def phi-hit-A (latch hop-phi-hit-A hop-tick))
(def phi-hit-B (latch hop-phi-hit-B hop-tick))
(def phi-shim  (latch hop-phi-shim  hop-tick))
(def phi-low   (latch hop-phi-low   hop-tick))
(def phi-ml-A  (sm-t64 (latch hop-phi-ml-A hop-tick) read-sm-a))
(def phi-mr-A  (sm-t64 (latch hop-phi-mr-A hop-tick) read-sm-a))
(def phi-ml-B  (sm-t64 (latch hop-phi-ml-B hop-tick) read-sm-a))
(def phi-mr-B  (sm-t64 (latch hop-phi-mr-B hop-tick) read-sm-a))
(def symp-mA   (latch hop-symp-mA   hop-tick))
(def symp-mB   (latch hop-symp-mB   hop-tick))
(def riv-mA    (latch hop-riv-mA    hop-tick))
(def riv-mB    (latch hop-riv-mB    hop-tick))
(def cont-a16  (latch hop-cont-a16  hop-tick))
(def cont-d16  (latch hop-cont-d16  hop-tick))
(def cont-r16  (latch hop-cont-r16  hop-tick))

;; Rate-smoothed scalar KV controls for exciter & boundary
(def kv-rate     (lp1 a-rate  read-sm-a))
(def kv-vel      (lp1 a-vel   read-sm-a))
(def kv-bow      (lp1 a-bow   read-sm-a))
(def kv-pos      (lp1 a-pos   read-sm-a))
(def kv-wash     (lp1 a-wash  read-sm-a))
(def kv-brt      (lp1 a-brt   read-sm-a))
(def kv-flux     (lp1 a-flux  read-sm-a))
(def kv-bloom    (lp1 a-bloom read-sm-a))
(def kv-h0       (lp1 a-h0    read-sm-a))
(def kv-h1       (lp1 a-h1    read-sm-a))
(def kv-rev-f    (lp1 a-rvf   ctrl-sm-a))
(def kv-glitch-f (lp1 a-glf   ctrl-sm-a))

;; ============================================================================
;; 1. Mallet Collision + 16-Band Contact + Chime Cascade + KV Exciters
;; ============================================================================

(def p-hard  (sm-ctrl (clip (mod hardness) 0.0 1.0)))
(def p-slvl  (sm-ctrl (clip (mod strike_lvl) 0.0 2.0)))
(def p-cont  (sm-ctrl (clip (mod contact) 0.0 2.0)))
(def p-chime (sm-ctrl (clip (mod chime) 0.0 1.0)))
(def p-chhz  (sm-ctrl (clip (mod chime_hz) 1.0 80.0)))
(def p-kwarp (sm-ctrl p-kwarp-raw))
(def p-gamt  (sm-ctrl p-gamt-raw))
(def p-kvc   (sm-ctrl p-kvc-raw))
(def p-cfb   (sm-ctrl p-cfb-raw))

(def mal-fc   (clip (* 420.0 (exp (* p-hard 3.70))) 380.0 18500.0))
(def mal-a    (- 1.0 (exp (/ (* -1.0 (* twopi mal-fc)) samplerate))))
(def mal-lp   (lp1 hit mal-a))
(def mal-hard-blend (clip (/ (- p-hard 0.88) 0.12) 0.0 1.0))
(def mal-imp  (+ (* (- 1.0 mal-hard-blend) mal-lp) (* mal-hard-blend hit)))
(def f-mallet (* mal-imp (* p-slvl vel-g)))

;; 16-band Q=3.2 Schroeder-allpass-diffused mallet contact shockwave (0..35 ms)
(make-tensor-history ce-dec-h @shape [1 {N_CONT}])
(make-tensor-history ce-atk-h @shape [1 {N_CONT}])
(def ce-dec (gswitch hit ONE-16 (* (read-tensor-history ce-dec-h) cont-d16)))
(def ce-atk (gswitch hit ONE-16 (* (read-tensor-history ce-atk-h) cont-r16)))
(write-tensor-history ce-dec-h ce-dec)
(write-tensor-history ce-atk-h ce-atk)
(def ce-env (max 0.0 (- ce-dec ce-atk)))

(def c-wn   (* 1.7320508 (clip (noise) -1.0 1.0)))
(def c-ap1  (allpass-diff c-wn  113.0 0.68))
(def c-ap2  (allpass-diff c-ap1 179.0 0.68))
(def c-ap3  (allpass-diff c-ap2 263.0 0.68))
(def c-ap4  (allpass-diff c-ap3 389.0 0.68))

(make-tensor-history cs1-h @shape [1 {N_CONT}])
(make-tensor-history cs2-h @shape [1 {N_CONT}])
(def cs1    (gswitch hit ZERO-16 (read-tensor-history cs1-h)))
(def cs2    (gswitch hit ZERO-16 (read-tensor-history cs2-h)))
(def c-next (+ (modal-predict cs1 cs2 C-A C-B) (* c-ap4 C-GAINS)))
(write-tensor-history cs2-h cs1)
(write-tensor-history cs1-h c-next)
(def c-w16  (* (* c-next ce-env) (* cont-a16 (* p-cont vel-g))))
(def cont-l (sum (* c-w16 C-PAN-L)))
(def cont-r (sum (* c-w16 C-PAN-R)))

;; Organic Stereo Wind-Gust Discrete Chime Rod Cascade
(make-history ch-ph-h) (make-history ch-pos-h) (make-history ch-amp-h) (make-history ch-jit-h) (make-history gust-ph-h)
(def ch-on   (* (gt p-chime 0.01) (gt gate-sm 0.02)))
(def gust-ph (gswitch hit 0.0 (wrap (+ (read-history gust-ph-h) (/ 1.15 samplerate)) 0.0 1.0)))
(write-history gust-ph-h gust-ph)
(def gust-e  (+ 0.25 (* 0.75 (* 0.5 (+ 1.0 (sin (* twopi gust-ph)))))))
(def ch-jit  (max 0.30 (read-history ch-jit-h)))
(def ch-ph-r (gswitch hit 0.94 (+ (read-history ch-ph-h) (* ch-on (/ (* (* p-chhz gust-e) ch-jit) samplerate)))))
(def ch-trig (* ch-on (gte ch-ph-r 1.0)))
(write-history ch-ph-h  (gswitch ch-trig (- ch-ph-r 1.0) ch-ph-r))
(write-history ch-jit-h (gswitch ch-trig (+ 0.35 (* 1.45 (abs (noise)))) (gswitch hit 1.0 ch-jit)))
(def ch-pos-prev (gswitch hit 0.48 (read-history ch-pos-h)))
(def ch-pos  (gswitch ch-trig (wrap (+ ch-pos-prev (* 0.24 (clip (noise) -1.0 1.0))) 0.14 0.98) ch-pos-prev))
(write-history ch-pos-h ch-pos)
(def ch-amp  (gswitch ch-trig (* gust-e (+ 0.32 (* 0.68 (abs (noise))))) (read-history ch-amp-h)))
(write-history ch-amp-h ch-amp)
;; Chime window lifted to @hop 128 -> saves 2.8 MILLION exp() calls/sec when chime=0!
(def h-ch-pos   (hop-hold ch-pos 128))
(def hop-ch-win (exp (* -180.0 (* (- MODE-POS h-ch-pos) (- MODE-POS h-ch-pos)))))
(def ch-win     (latch hop-ch-win hop-tick))
(def ch-f       (* (* ch-trig ch-amp) (* (* p-chime vel-g) 0.72)))

;; ---- Continuous Physical Roll, Bow & Scrape Exciter (Orthogonal to mutate!) ----
(def g-active (* (gt p-gamt 0.005) gate-sm))
(def body-agc (clip (- 1.0 (* 4.2 prev-body-rms)) 0.0 1.0))

(make-history rl-ph-h) (make-history rl-jit-h) (make-history rl-amp-h) (make-history rl-pos-h)
(def rl-hz    (clip (* (+ 6.5 (* 38.0 kv-rate)) p-grate) 1.5 92.0))
(def rl-jit   (max 0.45 (read-history rl-jit-h)))
(def rl-ph-r  (gswitch hit 0.85 (+ (read-history rl-ph-h) (* g-active (/ (* rl-hz rl-jit) samplerate)))))
(def rl-trig  (* g-active (gte rl-ph-r 1.0)))
(write-history rl-ph-h  (gswitch rl-trig (- rl-ph-r 1.0) rl-ph-r))
(write-history rl-jit-h (gswitch rl-trig (+ 0.62 (* 0.76 (abs (noise)))) (gswitch hit 1.0 rl-jit)))
(def rl-amp   (gswitch rl-trig (* (+ 0.28 (* 0.72 kv-vel)) (+ 0.55 (* 0.45 (abs (noise))))) (read-history rl-amp-h)))
(write-history rl-amp-h rl-amp)
(def rl-pos   (gswitch rl-trig (clip (+ (* 0.72 kv-pos) 0.14 (* 0.14 (clip (noise) -1.0 1.0))) 0.06 0.94) (gswitch hit 0.35 (read-history rl-pos-h))))
(write-history rl-pos-h rl-pos)
(def rl-fc    (clip (* 420.0 (exp (* kv-brt 3.45))) 380.0 16500.0))
(def rl-a     (- 1.0 (exp (/ (* -1.0 (* twopi rl-fc)) samplerate))))
(def rl-norm  (min 1.85 (/ 1.0 (max 0.22 (sqrt rl-a)))))
(def rl-imp   (* (lp1 (* rl-trig rl-amp) rl-a) rl-norm))
;; Roll window lifted to @hop 128 (changes only on strikes!) -> saves 64 exp/sample!
(def h-rl-pos   (hop-hold rl-pos 128))
(def h-rl-brt   (hop-hold kv-brt 128))
(def rl-sharp   (+ 3.5 (* 24.0 (* h-rl-brt h-rl-brt))))
(def rl-floor   (* 0.20 (* (- 1.0 h-rl-brt) (- 1.0 h-rl-brt))))
(def hop-rl-win (+ rl-floor (* (- 1.0 rl-floor) (exp (* (* -1.0 rl-sharp) (* (- MODE-POS h-rl-pos) (- MODE-POS h-rl-pos)))))))
(def rl-win     (latch hop-rl-win hop-tick))
(def rl-supp  (clip (- 1.0 (* 2.2 kv-bow)) 0.06 1.0))
(def roll-f   (* (* (* rl-imp rl-supp) body-agc) (* (* p-gamt vel-g) 0.72)))

(make-history bow-m1-h)
(def prev-mod (read-history bow-m1-h))
(def bow-v    (tanh (* 3.5 (- (lp1 prev-mod (- 1.0 (exp (/ (* -1.0 (* twopi 2200.0)) samplerate))))
                              (lp1 prev-mod (- 1.0 (exp (/ (* -1.0 (* twopi 80.0)) samplerate))))))))
(def bow-agc  (clip (- 1.0 (* 4.6 prev-body-rms)) 0.0 1.0))
(def bow-env  (* (* p-gamt g-active) (clip (* 1.65 (max 0.0 (- kv-bow 0.08))) 0.0 1.0)))
(def bow-vel  (* 0.24 (+ 0.40 kv-vel)))
(def bow-dv   (- bow-vel (* 0.85 bow-v)))
(def bow-s0   (/ (* 2.4 bow-vel) (+ 1.0 (* 16.0 (* bow-vel bow-vel)))))
(def bow-slip (- (/ (* 2.4 bow-dv) (+ 1.0 (* 16.0 (* bow-dv bow-dv)))) bow-s0))
(make-history scr-ph-h) (make-history scr-jit-h)
(def scr-hz   (clip (* (* (+ 38.0 (* 165.0 kv-brt)) (+ 0.60 (* 0.70 kv-vel))) p-grate) 22.0 260.0))
(def scr-jit  (max 0.45 (read-history scr-jit-h)))
(def scr-ph-r (gswitch hit 0.0 (+ (read-history scr-ph-h) (* (gt bow-env 0.01) (/ (* scr-hz scr-jit) samplerate)))))
(def scr-trig (* (gt bow-env 0.01) (gte scr-ph-r 1.0)))
(write-history scr-ph-h  (gswitch scr-trig (- scr-ph-r 1.0) scr-ph-r))
(write-history scr-jit-h (gswitch scr-trig (+ 0.55 (* 0.90 (abs (noise)))) (gswitch hit 1.0 scr-jit)))
(def scr-fc   (clip (* 480.0 (exp (* kv-brt 2.95))) 380.0 11500.0))
(def scr-a    (- 1.0 (exp (/ (* -1.0 (* twopi scr-fc)) samplerate))))
(def scr-tick (* (lp1 (* scr-trig (+ 0.45 (* 0.55 (abs (noise))))) scr-a) (min 1.75 (/ 1.0 (max 0.25 (sqrt scr-a))))))
(def rosin-n  (svf (* (clip (noise) -1.0 1.0) (+ 0.25 (* 0.75 kv-brt))) (clip (+ 620.0 (* 4800.0 kv-pos)) 420.0 8200.0) 6.5 1))
(def scr-amt  (+ 0.18 (* 0.82 kv-brt)))
(def bow-f    (* (* (+ (* 0.012 bow-slip) (* 0.0065 rosin-n)) (* bow-env bow-agc)) vel-g))
(def scr-f    (* (* (* 0.15 scr-tick) (* scr-amt (* bow-env bow-agc))) vel-g))
;; Bow window lifted to @hop 128!
(def hop-bow-win (+ 0.10 (* 0.90 (exp (* -18.0 (* (- MODE-POS h-kpos) (- MODE-POS h-kpos)))))))
(def bow-win     (latch hop-bow-win hop-tick))

;; ============================================================================
;; 2. Dual Pitch-Normalized 64+64 Coupled-Form Banks + Physical Contact + Plate
;; ============================================================================

(def p-nl   (sm-ctrl (clip (+ (mod nl_swell) (* p-gamt (* 0.55 kv-wash))) 0.0 1.5)))
(def p-shim (sm-ctrl (clip (mod shimmer) 0.0 1.0)))
(def p-pmix (sm-ctrl (clip (mod plate_mix) 0.0 1.0)))

(def u-A (gswitch hit ZERO-64 (read-tensor-history u-A-h)))
(def v-A (gswitch hit ZERO-64 (read-tensor-history v-A-h)))
(def u-B (gswitch hit ZERO-64 (read-tensor-history u-B-h)))
(def v-B (gswitch hit ZERO-64 (read-tensor-history v-B-h)))

(make-history vk-casc-h)
(def vk-casc-d (exp (/ -1.0 (* 0.18 samplerate))))
(def vk-casc-e (gswitch hit 1.0 (* (read-history vk-casc-h) vk-casc-d)))
(write-history vk-casc-h vk-casc-e)
(def vk-ramp (- 1.0 vk-casc-e))

(def y-low   (sum (* u-A phi-low)))
(def yl-s    (tanh (* 42.0 y-low)))
(def yl-nl   (+ (* (* yl-s yl-s) yl-s) (* 0.35 (* yl-s yl-s))))
(def vk-hp   (svf yl-nl 1450.0 0.65 2))
(def ap-g    (* 0.68 p-shim))
(def vk-d1   (allpass-diff vk-hp 113.0 ap-g))
(def vk-d2   (allpass-diff vk-d1 179.0 ap-g))
(def vk-d3   (allpass-diff vk-d2 263.0 ap-g))
(def vk-d4   (allpass-diff vk-d3 389.0 ap-g))
(def vk-drv  (* (* (* vk-d4 vk-ramp) (- 1.0 p-pmix)) (* (* p-nl p-nl) 0.12)))

;; MECHANISM 4: Physical Bouncing Loose-Rivet & Resonant Jawari Bridge Contact!
;; Strictly driven by explicit kv_chaos / Glitch mode so clean kv_chaos=0 patches stay crystal clean.
(make-history riv-y-h) (make-history riv-v-h)
(def ct-amt   (* p-kwarp (clip (+ (* 0.85 p-kvc) (* 0.55 kv-glitch-f) (* 0.12 (* p-kvc kv-flux))) 0.0 1.0)))
(def ct-gap   (clip (- 0.24 (* 0.16 ct-amt)) 0.045 0.28))
(def ct-agc   (clip (- 1.0 (* 5.5 prev-body-rms)) 0.0 1.0))
(def riv-yp   (gswitch hit 0.08 (read-history riv-y-h)))
(def riv-vp   (gswitch hit 0.0 (read-history riv-v-h)))
(def riv-grav (+ 0.000018 (* 0.000045 (+ 0.3 kv-flux))))
(def riv-v0   (- (* 0.9992 riv-vp) riv-grav))
(def riv-y0   (+ riv-yp riv-v0))
(def surf-d   (max 0.0 (- (abs prev-mod) ct-gap)))
(def riv-hit  (* (gt ct-amt 0.02) (lte riv-y0 surf-d)))
(def riv-kvel (+ (* 0.68 (abs riv-v0)) (* 0.085 (* ct-amt surf-d))))
(def riv-v1   (gswitch riv-hit (min 0.040 riv-kvel) riv-v0))
(def riv-y1   (gswitch riv-hit (+ surf-d 0.0005) (min 0.35 riv-y0)))
(write-history riv-y-h riv-y1)
(write-history riv-v-h riv-v1)
(def riv-raw  (* (* riv-hit (min 1.0 (* 28.0 riv-kvel))) (* ct-amt ct-agc)))
(def riv-imp  (* (svf (* riv-raw (+ 0.55 (* 0.45 (clip (noise) -1.0 1.0)))) (clip (+ 2200.0 (* 5500.0 kv-brt)) 1200.0 11000.0) 1.4 2) 0.35))

(def symp-agc  (clip (- 1.0 (* 7.5 prev-body-rms)) 0.0 1.0))
(def symp-seed (* (* (* (* (* p-kwarp gate-sm) (+ (* 0.50 kv-freeze-f) (* 0.30 kv-glitch-f) (* 0.25 (max 0.0 (- p-cfb 0.30))))) symp-agc) vel-g) (* 0.0009 (clip (noise) -1.0 1.0))))

;; Cross-Bank Cybernetic Acoustic Bridge (Bank A <-> Bank B sympathetic energy exchange!)
;; Energy from Bank A physically drives Bank B's KV-selected partials and vice versa,
;; band-limited (120..3600 Hz) and AGC-bounded so c_fb=0 -> 1.5 sweeps smoothly with no dead zone
;; from dry independent solids to a lush, shimmering, pitch-locked coupled resonance web!
(make-history xbk-A-h) (make-history xbk-B-h)
(def xbk-a-raw (gswitch hit 0.0 (read-history xbk-A-h)))
(def xbk-b-raw (gswitch hit 0.0 (read-history xbk-B-h)))
(def xbk-g     (* (* (* (* p-cfb (+ 0.35 (* 0.65 p-cfb))) p-kwarp) symp-agc) 0.032))
(def xbk-toB   (* (svf (tanh (* 2.8 xbk-a-raw)) (clip (+ 950.0 (* 1900.0 kv-brt)) 420.0 3400.0) 1.2 1) xbk-g))
(def xbk-toA   (* (svf (tanh (* 2.8 xbk-b-raw)) (clip (+ 1150.0 (* 1900.0 kv-bloom)) 420.0 3600.0) 1.2 1) xbk-g))

;; Collapse modal excitation sums cleanly before multiplying by phi-hit-A/B!
(def exc-common (+ f-mallet (* ch-f ch-win) (* roll-f rl-win) (* (+ bow-f scr-f) bow-win)))
(def push-A     (+ (* (+ exc-common (* (+ symp-seed xbk-toA) symp-mA)) phi-hit-A) (* vk-drv phi-shim) (* riv-imp riv-mA)))
(def push-B     (* (gt p-kwarp 0.005) (+ (* (+ exc-common (* (+ symp-seed xbk-toB) symp-mB)) phi-hit-B) (* riv-imp riv-mB))))

;; Orthogonal Coupled-Form Step for Bank A (64) & Pitch-Normalized Bank B (64)
;; Radial E-bow is already folded orthogonally into rc-A/rs-A and rc-B/rs-B at @hop 128!
(def u-next-A (+ (* rc-A u-A) (* rs-A v-A)))
(def v-next-A (+ (- (* rc-A v-A) (* rs-A u-A)) push-A))
(write-tensor-history u-A-h u-next-A)
(write-tensor-history v-A-h v-next-A)

(def u-next-B (+ (* rc-B u-B) (* rs-B v-B)))
(def v-next-B (+ (- (* rc-B v-B) (* rs-B u-B)) push-B))
(write-tensor-history u-B-h u-next-B)
(write-tensor-history v-B-h v-next-B)

(def modA-l    (sum (* u-next-A phi-ml-A)))
(def modA-r    (sum (* u-next-A phi-mr-A)))
(def modB-l    (sum (* u-next-B phi-ml-B)))
(def modB-r    (sum (* u-next-B phi-mr-B)))
(write-history xbk-A-h (* 0.5 (+ modA-l modA-r)))
(write-history xbk-B-h (* 0.5 (+ modB-l modB-r)))
(def mod-l-raw (+ modA-l modB-l))
(def mod-r-raw (+ modA-r modB-r))

;; MECHANISM 4B: Band-Limited Resonant Acoustic Jawari Bridge Buzz (never broadband fuzz!)
(def dl-jaw  (- (abs mod-l-raw) ct-gap))
(def dr-jaw  (- (abs mod-r-raw) ct-gap))
(def pen-l   (* 0.5 (+ dl-jaw (sqrt (+ (* dl-jaw dl-jaw) 0.0006)))))
(def pen-r   (* 0.5 (+ dr-jaw (sqrt (+ (* dr-jaw dr-jaw) 0.0006)))))
(def jaw-fc  (clip (+ 2100.0 (* 2600.0 kv-brt)) 1400.0 5400.0))
(def jaw-xl  (* (* (/ pen-l (+ 0.18 pen-l)) (tanh (* 2.5 mod-l-raw))) (* ct-amt ct-agc)))
(def jaw-xr  (* (* (/ pen-r (+ 0.18 pen-r)) (tanh (* 2.5 mod-r-raw))) (* ct-amt ct-agc)))
(def jaw-l   (* (svf jaw-xl jaw-fc 1.4 1) 0.22))
(def jaw-r   (* (svf jaw-xr jaw-fc 1.4 1) 0.22))
(def mod-l   (+ mod-l-raw jaw-l))
(def mod-r   (+ mod-r-raw jaw-r))
(write-history bow-m1-h (* 0.5 (+ mod-l-raw mod-r-raw)))

;; ============================================================================
;; 2B. 8-Line Energy-Conserving Nonlinear Dispersive Bronze Plate FDN
;;     (Exact rational Cayley Givens rotations -> ZERO audio-rate sin/cos!)
;; ============================================================================

(def kv-dmp-mod (* p-kwarp (+ (* -0.35 (- kv-bloom 0.5)) (* (* 0.25 p-kvc) kv-h1))))
(def kv-plo-mod (* p-kwarp (+ (* 0.30 (- kv-flux 0.45)) (* 0.22 (* kv-rev-f kv-h0)))))
(def p-psz   (sm-ctrl (clip (mod plate_size) 0.05 1.0)))
(def p-pdec  (sm-ctrl (clip (+ (mod plate_decay) (* (* 0.14 p-kwarp) kv-freeze-f)) 0.05 0.99)))
(def p-pdmp  (sm-ctrl (clip (+ (mod plate_damp) kv-dmp-mod) 0.0 1.0)))
(def p-plo   (sm-ctrl (clip (+ (mod plate_lo) kv-plo-mod) 0.0 1.0)))

(def pl-sc   (+ 0.50 (* 1.35 p-psz)))
(def pl-t60  (+ 0.40 (* 11.6 (* p-pdec p-pdec))))
(def pl-g    (clip (exp (/ (* -6.908 (* 342.0 pl-sc)) (* pl-t60 samplerate))) 0.50 0.9965))
(def pl-lp-fc (clip (* 15500.0 (exp (* -2.5 p-pdmp))) 1100.0 16000.0))
(def pl-lp-a  (- 1.0 (exp (/ (* -1.0 (* twopi pl-lp-fc)) samplerate))))
(def pl-hf-w  (* 0.65 (* p-pdmp p-pdmp)))
(def pl-dc-a  (- 1.0 (exp (/ (* -1.0 (* twopi 32.0)) samplerate))))

(make-history pl-imp-h) (make-history pl-atk-h)
(def pl-imp-e (gswitch hit 1.0 (* (read-history pl-imp-h) (exp (/ -1.0 (* 0.058 samplerate))))))
(def pl-atk-e (gswitch hit 1.0 (* (read-history pl-atk-h) (exp (/ -1.0 (* 0.016 samplerate))))))
(write-history pl-imp-h pl-imp-e)
(write-history pl-atk-h pl-atk-e)
(def pl-clash-env (max 0.0 (- pl-imp-e pl-atk-e)))
(def pl-stick (* (* (+ (* 0.08 hit) (* 0.95 (* (clip (noise) -1.0 1.0) pl-clash-env))) (* p-hard p-hard)) (* vel-g 0.72)))
(def pl-kv-exc (* p-gamt (+ (* 0.85 roll-f) (* 0.25 bow-f) (* 0.45 scr-f))))
(def pl-feed-l (+ (* 0.60 mod-l) (* (* 2.4 y-low) (- 1.05 (* 0.85 p-hard))) pl-kv-exc))
(def pl-feed-r (+ (* 0.60 mod-r) (* (* -2.4 y-low) (- 1.05 (* 0.85 p-hard))) (* -0.90 pl-kv-exc)))
(def pl-in-a  (* p-pmix (+ pl-stick (* 0.22 pl-feed-l))))
(def pl-in-b  (* p-pmix (+ (* -0.92 pl-stick) (* 0.22 pl-feed-r))))

(make-history p1) (make-history p2) (make-history p3) (make-history p4)
(make-history p5) (make-history p6) (make-history p7) (make-history p8)

(def pl-thin (clip (- 1.0 (* 1.45 p-pdmp)) 0.0 1.0))
(def pm-amt  (* (* p-nl pl-thin) 1.35))
(def p1-p (read-history p1)) (def p2-p (read-history p2))
(def p3-p (read-history p3)) (def p4-p (read-history p4))
(def p5-p (read-history p5)) (def p6-p (read-history p6))
(def p7-p (read-history p7)) (def p8-p (read-history p8))

(def pd1 (gswitch hit 0.0 (delay p1-p (clip (+ (* 131.0 pl-sc) (* pm-amt (tanh (* 14.0 p4-p)))) 16.0 1980.0) @max 2048)))
(def pd2 (gswitch hit 0.0 (delay p2-p (clip (+ (* 179.0 pl-sc) (* pm-amt (tanh (* 14.0 p5-p)))) 20.0 1980.0) @max 2048)))
(def pd3 (gswitch hit 0.0 (delay p3-p (clip (+ (* 233.0 pl-sc) (* pm-amt (tanh (* 14.0 p6-p)))) 24.0 1980.0) @max 2048)))
(def pd4 (gswitch hit 0.0 (delay p4-p (clip (+ (* 293.0 pl-sc) (* pm-amt (tanh (* 14.0 p7-p)))) 30.0 1980.0) @max 2048)))
(def pd5 (gswitch hit 0.0 (delay p5-p (clip (+ (* 359.0 pl-sc) (* pm-amt (tanh (* 14.0 p8-p)))) 36.0 1980.0) @max 2048)))
(def pd6 (gswitch hit 0.0 (delay p6-p (clip (+ (* 431.0 pl-sc) (* pm-amt (tanh (* 14.0 p1-p)))) 44.0 1980.0) @max 2048)))
(def pd7 (gswitch hit 0.0 (delay p7-p (clip (+ (* 509.0 pl-sc) (* pm-amt (tanh (* 14.0 p2-p)))) 52.0 1980.0) @max 2048)))
(def pd8 (gswitch hit 0.0 (delay p8-p (clip (+ (* 599.0 pl-sc) (* pm-amt (tanh (* 14.0 p3-p)))) 62.0 1980.0) @max 2048)))

(def p-apg (* 0.66 p-shim))
(def ap-m  (* 0.14 (* (min p-nl 1.2) pl-thin)))
(def px1 (allpass-diff pd1 29.0  (clip (+ p-apg (* ap-m (tanh (* 14.0 pd5)))) -0.82 0.82)))
(def px2 (allpass-diff pd2 41.0  (clip (+ p-apg (* ap-m (tanh (* 14.0 pd6)))) -0.82 0.82)))
(def px3 (allpass-diff pd3 53.0  (clip (+ p-apg (* ap-m (tanh (* 14.0 pd7)))) -0.82 0.82)))
(def px4 (allpass-diff pd4 67.0  (clip (+ p-apg (* ap-m (tanh (* 14.0 pd8)))) -0.82 0.82)))
(def px5 (allpass-diff pd5 79.0  (clip (+ p-apg (* ap-m (tanh (* 14.0 pd1)))) -0.82 0.82)))
(def px6 (allpass-diff pd6 97.0  (clip (+ p-apg (* ap-m (tanh (* 14.0 pd2)))) -0.82 0.82)))
(def px7 (allpass-diff pd7 113.0 (clip (+ p-apg (* ap-m (tanh (* 14.0 pd3)))) -0.82 0.82)))
(def px8 (allpass-diff pd8 137.0 (clip (+ p-apg (* ap-m (tanh (* 14.0 pd4)))) -0.82 0.82)))

(def psum (* 0.25 (+ px1 px2 px3 px4 px5 px6 px7 px8)))
(def pu1 (- px1 psum)) (def pu2 (- px2 psum)) (def pu3 (- px3 psum)) (def pu4 (- px4 psum))
(def pu5 (- px5 psum)) (def pu6 (- px6 psum)) (def pu7 (- px7 psum)) (def pu8 (- px8 psum))

;; Exact rational Cayley unitary Givens rotations (c^2 + s^2 = 1.000000, zero sin/cos!)
(def nl-ang (* p-nl 0.68))
(def t1g (* nl-ang (tanh (* 6.5 pu3)))) (def d1g (/ 1.0 (+ 1.0 (* t1g t1g))))
(def t2g (* nl-ang (tanh (* 6.5 pu5)))) (def d2g (/ 1.0 (+ 1.0 (* t2g t2g))))
(def t3g (* nl-ang (tanh (* 6.5 pu7)))) (def d3g (/ 1.0 (+ 1.0 (* t3g t3g))))
(def t4g (* nl-ang (tanh (* 6.5 pu1)))) (def d4g (/ 1.0 (+ 1.0 (* t4g t4g))))
(def c1 (* (- 1.0 (* t1g t1g)) d1g)) (def s1 (* (* 2.0 t1g) d1g))
(def c2 (* (- 1.0 (* t2g t2g)) d2g)) (def s2 (* (* 2.0 t2g) d2g))
(def c3 (* (- 1.0 (* t3g t3g)) d3g)) (def s3 (* (* 2.0 t3g) d3g))
(def c4 (* (- 1.0 (* t4g t4g)) d4g)) (def s4 (* (* 2.0 t4g) d4g))

(def pv1 (- (* c1 pu1) (* s1 pu2))) (def pv2 (+ (* s1 pu1) (* c1 pu2)))
(def pv3 (- (* c2 pu3) (* s2 pu4))) (def pv4 (+ (* s2 pu3) (* c2 pu4)))
(def pv5 (- (* c3 pu5) (* s3 pu6))) (def pv6 (+ (* s3 pu5) (* c3 pu6)))
(def pv7 (- (* c4 pu7) (* s4 pu8))) (def pv8 (+ (* s4 pu7) (* c4 pu8)))

(defmacro pl-damp (x)
  (def hf-s (+ (* (- 1.0 pl-hf-w) x) (* pl-hf-w (lp1 x pl-lp-a))))
  (- hf-s (* 0.08 (lp1 hf-s pl-dc-a))))

(write-history p1 (* pl-g (pl-damp (+ pv1 pl-in-a))))
(write-history p2 (* pl-g (pl-damp (+ pv2 pl-in-b))))
(write-history p3 (* pl-g (pl-damp (+ pv3 (* 0.78 pl-in-a)))))
(write-history p4 (* pl-g (pl-damp (+ pv4 (* -0.78 pl-in-b)))))
(write-history p5 (* pl-g (pl-damp (+ pv5 (* -0.70 pl-in-a)))))
(write-history p6 (* pl-g (pl-damp (+ pv6 (* 0.70 pl-in-b)))))
(write-history p7 (* pl-g (pl-damp (+ pv7 (* 0.62 pl-in-b)))))
(write-history p8 (* pl-g (pl-damp (+ pv8 (* -0.62 pl-in-a)))))

(def pl-rad-fc (clip (* 18500.0 (exp (* -2.8 (* p-pdmp p-pdmp)))) 1250.0 19000.0))
(def pl-rad-a  (- 1.0 (exp (/ (* -1.0 (* twopi pl-rad-fc)) samplerate))))
(def pl-out-hp (clip (* 45.0 (exp (* 3.2 p-plo))) 40.0 1200.0))
(def pl-raw-l0 (lp1 (* p-pmix (* 0.95 (+ pv1 pv3 (* -1.0 pv5) pv7))) pl-rad-a))
(def pl-raw-r0 (lp1 (* p-pmix (* 0.95 (+ pv2 (* -1.0 pv4) pv6 pv8))) pl-rad-a))
(def pl-raw-l  (+ (* (- 1.0 p-plo) pl-raw-l0) (* p-plo (svf pl-raw-l0 pl-out-hp 0.65 2))))
(def pl-raw-r  (+ (* (- 1.0 p-plo) pl-raw-r0) (* p-plo (svf pl-raw-r0 pl-out-hp 0.65 2))))
(def plate-l   (allpass-diff (allpass-diff pl-raw-l 47.0 0.64) 83.0 0.60))
(def plate-r   (allpass-diff (allpass-diff pl-raw-r 59.0 0.64) 97.0 0.60))

(def body-l  (dc-block (* 0.48 (+ mod-l cont-l plate-l))))
(def body-r  (dc-block (* 0.48 (+ mod-r cont-r plate-r))))

(def fb-a     (- 1.0 (exp (/ -1.0 (* 0.035 samplerate)))))
(def mono-b   (* 0.5 (+ body-l body-r)))
(def hi-b     (svf mono-b 2400.0 0.65 2))
(def rms-cur  (clip (sqrt (lp1 (* mono-b mono-b) fb-a)) 0.0 2.0))
(write-history agc-rms-h (gswitch hit 0.0 rms-cur))
(def hi-cur   (sqrt (lp1 (* hi-b hi-b) fb-a)))
(def lo-cur   (clip (sqrt (lp1 (* (* 6.0 y-low) (* 6.0 y-low)) fb-a)) 0.0 1.0))
(write-history fb-rms-h (clip (* 3.2 rms-cur) 0.0 1.0))
(write-history fb-brt-h (clip (/ hi-cur (+ rms-cur 0.015)) 0.0 1.0))
(write-history fb-low-h lo-cur)

;; ============================================================================
;; 3. 8-Line Unitary Householder Acoustic Chamber (@max 4200) & Output
;; ============================================================================

(def sp-size (sm-ctrl (clip (mod space_size) 0.0 1.0)))
(def sp-dec  (sm-ctrl (clip (mod space_decay) 0.0 0.96)))
(def sp-mix  (sm-ctrl (clip (mod space_mix) 0.0 1.0)))
(def sp-s    (+ 0.25 (* 2.15 sp-size)))
(def sp-g    (* 0.94 (pow (max sp-dec 0.001) 0.52)))
(def sp-da   (- 1.0 (exp (/ -1.0 (* 0.00045 samplerate)))))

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

(def dry-g     (- 1.0 (* 0.35 sp-mix)))
(def lvl       (sm-ctrl (clip (mod level) 0.0 1.5)))
(def out-pre-l (* (* (+ (* body-l dry-g) (* wet-l sp-mix)) aenv) lvl))
(def out-pre-r (* (* (+ (* body-r dry-g) (* wet-r sp-mix)) aenv) lvl))
;; Unity-slope transparent headroom ceiling (exact 1.0x gain near 0, strictly < 0.90 = -0.9 dBFS!)
(def out-l     (* 0.90 (tanh (* out-pre-l 1.1111111))))
(def out-r     (* 0.90 (tanh (* out-pre-r 1.1111111))))

(out out-l 1 @name left)
(out out-r 2 @name right)
"""

    os.makedirs(INST_DIR, exist_ok=True)
    with open(OUT_DSP, "w") as f:
        f.write(dsp)
    print(f"wrote {OUT_DSP} ({len(dsp.splitlines())} lines, optimized 64+64 dual coupled-form @hop 128)")


if __name__ == "__main__":
    main()
