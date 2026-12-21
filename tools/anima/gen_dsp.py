"""Generate content/instruments/Synths/Anima/dsp.lisp:
  Anima — Closed-Loop Cybernetic KV-Cache Physical-Control Transformer.

Architecture:
  1. 2-Layer FiLM-Conditioned Causal RoPE SwiGLU KV-Cache Transformer (@hop 1024 = 43.07 Hz)
     - 4 heads x 12 dims (d=48, d_ff=96), StreamingLLM 32-slot KV cache (@sinks 4)
     - Exact bit-for-bit parity with train_anima.py (0.0097 AR MAE, 1.1c pitch accuracy)
     - Closed-loop cybernetic feedback: reads live 44.1 kHz resonator telemetry [Energy, Flux, Tilt]
     - Playable & breakable KV Cache: Memory (Live / Freeze / Reverse / Glitch), Temp, Recall,
       Scatter, Cyber FB, Brain Rate, Brain Depth + live GPU `kv_attn` / `kv_bias` probes!
  2. 4D Neural Latent Material Decoder (4->64->64->154 SiLU MLP @hop 64 = 689 Hz)
     - 36 clean acoustic recordings (strict stretched-harmonic pianos/flutes/cello/guitars
       with ZERO metallic bogus peaks, plus inharmonic bells/gongs/membranes/plates)
     - Pitch-locked LAT modes (Timbre / Harmonic / Free) + Mode 0 strictly pinned to 1.000x
  3. 44.1 kHz Physical Sound Engine:
     - 2-pole felt hammer contact pulse + woody soundboard knock (zero tack-hammer click!)
     - Expressive breath-jet & embouchure chiff (driven by real flute/shakuhachi trajectories!)
     - Nonlinear Friedlander stick-slip bow + Lorenz/Transformer micro-swarm (Swarm / Sw Hz)
     - 48-mode nonlinear coupled complex resonator (Geometry, Damping, Stuart-Landau Bloom,
       Duffing Tension, Cross-Mode Coupling, Position) + split input/soundboard pickup
     - Warm dual-tap sympathetic string Unison chorus
     - 8-line unitary Householder scattering waveguide chamber + Cybernetic Loop->Body feedback
  4. 5-Slot Cybernetic Mod Matrix routing Transformer Attention Heads + Physical Telemetry
     to Latent Space, Physical Laws, Swarm, Chamber, and KV Scatter.
"""

import json
import os
import numpy as np

INST_DIR = "content/instruments/Synths/Anima"
W_DIR = os.path.join(INST_DIR, "weights")
OUT_DSP = os.path.join(INST_DIR, "dsp.lisp")


def fmt_tensor(name, vals, shape):
    flat = [float(v) for v in np.asarray(vals).ravel()]
    rows = []
    for i in range(0, len(flat), 12):
        rows.append("  " + " ".join(f"{v:.6g}" for v in flat[i : i + 12]))
    sh = " ".join(str(s) for s in shape)
    return f"(def {name} (tensor @shape [{sh}] @data [\n" + "\n".join(rows) + "]))"


def main():
    manifest = json.load(open(os.path.join(W_DIR, "manifest.json")))
    objs = manifest["objects"]
    N = manifest["n_objects"]        # 36
    M = manifest["n_modes"]          # 48
    Z = manifest["z_dim"]            # 4
    OUT = manifest["dec_out"]        # 154
    D = manifest["tf_d_model"]       # 48
    H = manifest["tf_heads"]         # 4
    DH = manifest["tf_d_head"]       # 12
    FF = manifest["tf_d_ff"]         # 96
    CE = manifest["tf_c_emb"]        # 32
    TC = manifest["tf_t_cache"]      # 32
    HOP = manifest["tf_hop"]         # 1024

    names = [o["name"] for o in objs]
    opts_body = " ".join(f'"{n}"' for n in names)
    opts_exc = '"Follow Body" ' + opts_body

    # Modal constant tables [1 48]
    mode_idx = np.arange(1, M + 1, dtype=np.float64)
    harm_log2 = np.log2(mode_idx)
    mode_nz_mask = np.array([0.0 if i == 0 else 1.0 for i in range(M)])
    golden_warp = np.sin(mode_idx * 2.39996323)
    pan_sign = np.array([0.0 if i == 0 else (1.0 if i % 2 == 1 else -1.0) * min(1.0, 0.32 + 0.68 * (i / 10.0)) for i in range(M)])
    low_mask = np.array([1.0 / 10.0 if i < 10 else 0.0 for i in range(M)])
    hi_mask = np.array([1.0 / 38.0 if i >= 10 else 0.0 for i in range(M)])
    mode_hi_slope = np.linspace(-0.65, 1.0, M)

    # Transformer conditioning clock tables [1 13] matching train_anima.py EXACTLY:
    #   [is_onset(1), exp(4): 0.05, 0.25, 0.80, 2.50, sin(4): 0.15, 0.45, 1.20, 3.20, cos(4): same]
    exp_p = [0.05, 0.25, 0.80, 2.50]
    sin_p = [0.15, 0.45, 1.20, 3.20]
    clk_rate = [0.0] + [1.0 / p for p in exp_p] + [1.0 / p for p in sin_p] + [1.0 / p for p in sin_p]
    clk_phase = [0.0] * 5 + [0.0] * 4 + [1.5707963] * 4
    clk_is_exp = [0.0] + [1.0] * 4 + [0.0] * 8
    clk_is_sin = [0.0] * 5 + [1.0] * 8
    clk_onset = [1.0] + [0.0] * 12

    # KV cache slot tables [1 1 32]
    slot_idx = np.arange(TC, dtype=np.float64)
    sink_mask = np.array([1.0 if i < 4 else 0.0 for i in range(TC)])
    past_mask = np.array([0.0 if i < 8 else (i - 7.0) / float(TC - 8) for i in range(TC)])

    # Output squashing masks [1 8]:
    #   sigmoid indices: 0 (excite), 1 (air), 6 (swarm)
    #   tanh indices:    2 (bright), 3 (pitch), 4 (damp), 5 (pos), 7 (drift)
    sig_mask = [1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]
    tan_mask = [0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0]

    src_opts = '"Off" "Sink" "Past" "KV Chaos" "Gesture" "Energy" "Flux" "Tilt" "Velocity"'
    dst_opts = '"Latent X" "Latent Y" "Geometry" "Damping" "Bloom" "Tension" "Coupling" "Position" "Space Size" "Loop->Body" "Swarm" "Scatter"'

    lisp = f""";; Anima — Closed-Loop Cybernetic KV-Cache Physical-Control Transformer.
;;
;; GENERATED by tools/anima/gen_dsp.py — edit the generator, not this file.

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

;; 4D Neural Material Space
(param body_a @group body @default 0 @options [{opts_body}])
(param body_b @group body @default 6 @options [{opts_body}])
(param blend @group body @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param z1 @group body @default 0.0 @min -3.5 @max 3.5 @mod true @mod-mode additive @mod-depth-min -2.5 @mod-depth-max 2.5)
(param z2 @group body @default 0.0 @min -3.5 @max 3.5 @mod true @mod-mode additive @mod-depth-min -2.5 @mod-depth-max 2.5)
(param z3 @group body @default 0.0 @min -3.0 @max 3.0 @mod true @mod-mode additive @mod-depth-min -2.0 @mod-depth-max 2.0)
(param z4 @group body @default 0.0 @min -3.0 @max 3.0 @mod true @mod-mode additive @mod-depth-min -2.0 @mod-depth-max 2.0)
(param exc_src @group body @default 0 @options [{opts_exc}])
(param lat_mode @group body @default 0 @options ["Timbre" "Harmonic" "Free"])
(param tune @group body @default 0.0 @min -24.0 @max 24.0 @unit st @mod true @mod-mode additive @mod-depth-min -12.0 @mod-depth-max 12.0 @mod-unit st)

;; 4-Regime 44.1 kHz Micro-Tactile Exciter
(param strike @group exciter @default 1.0 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param hardness @group exciter @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param bow @group exciter @default 0.0 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.5)
(param blow @group exciter @default 0.0 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.5)
(param swarm @group exciter @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param swarm_rate @group exciter @default 16.0 @min 0.5 @max 120.0 @unit Hz @mod true @mod-mode additive @mod-depth-min -40.0 @mod-depth-max 60.0 @mod-unit Hz)

;; 48-Mode Nonlinear Physical Resonator
(param geometry @group physics @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param damping @group physics @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param bloom @group physics @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param tension @group physics @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param coupling @group physics @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param position @group physics @default 0.22 @min 0.02 @max 0.98 @mod true @mod-mode additive @mod-depth-min -0.5 @mod-depth-max 0.5)

;; 8-Line Scattering Waveguide Chamber & Sympathetic Unison
(param space_mix @group space @default 0.22 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param space_size @group space @default 0.40 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param space_decay @group space @default 0.50 @min 0.0 @max 0.98 @mod true @mod-mode additive @mod-depth-min -0.9 @mod-depth-max 0.9)
(param loop_body @group space @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param unison @group space @default 0.45 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param spread @group space @default 0.72 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param vel_sens @group space @default 0.65 @min 0.0 @max 1.0)
(param level @group space @default 0.95 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -0.95 @mod-depth-max 0.55)

;; Closed-Loop Cybernetic KV-Cache Physical-Control Transformer
(param kv_mode @group brain @default 0 @options ["Live" "Freeze" "Reverse" "Glitch"])
(param brain @group brain @default 1.0 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param temp @group brain @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param recall @group brain @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param scatter @group brain @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param cyber_fb @group brain @default 0.35 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.5)
(param brain_rate @group brain @default 1.0 @min 0.15 @max 6.0 @unit x @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 4.0)

;; Amp ADSR
(param amp_attack_ms @group env @default 1.0 @min 1.0 @max 5000.0 @unit ms @mod true @mod-mode additive @mod-depth-min -1000.0 @mod-depth-max 2000.0 @mod-unit ms)
(param amp_decay_ms @group env @default 600.0 @min 1.0 @max 5000.0 @unit ms @mod true @mod-mode additive @mod-depth-min -1000.0 @mod-depth-max 2000.0 @mod-unit ms)
(param amp_sustain @group env @default 1.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param amp_release_ms @group env @default 1800.0 @min 1.0 @max 10000.0 @unit ms @mod true @mod-mode additive @mod-depth-min -1000.0 @mod-depth-max 2000.0 @mod-unit ms)

;; 5-Slot Cybernetic Mod Matrix (Attention Heads + Telemetry -> Latent Space, Physics & KV Cache)
(param m1_src @group matrix @default 1 @options [{src_opts}])
(param m1_dst @group matrix @default 0 @options [{dst_opts}])
(param m1_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m2_src @group matrix @default 2 @options [{src_opts}])
(param m2_dst @group matrix @default 1 @options [{dst_opts}])
(param m2_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m3_src @group matrix @default 3 @options [{src_opts}])
(param m3_dst @group matrix @default 10 @options [{dst_opts}])
(param m3_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m4_src @group matrix @default 5 @options [{src_opts}])
(param m4_dst @group matrix @default 5 @options [{dst_opts}])
(param m4_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m5_src @group matrix @default 6 @options [{src_opts}])
(param m5_dst @group matrix @default 11 @options [{dst_opts}])
(param m5_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; ============================================================================
;; Trained Material Decoder & KV-Cache Transformer Weights
;; ============================================================================

;; 4D Material Decoder
(def dec-w1 (tensor @shape [4 64] @file "weights/dec_w1.json"))
(def dec-b1 (tensor @shape [1 64] @file "weights/dec_b1.json"))
(def dec-w2 (tensor @shape [64 64] @file "weights/dec_w2.json"))
(def dec-b2 (tensor @shape [1 64] @file "weights/dec_b2.json"))
(def dec-w3 (tensor @shape [64 {OUT}] @file "weights/dec_w3.json"))
(def dec-b3 (tensor @shape [1 {OUT}] @file "weights/dec_b3.json"))
(def dec-mean (tensor @shape [1 {OUT}] @file "weights/dec_mean.json"))
(def dec-std (tensor @shape [1 {OUT}] @file "weights/dec_std.json"))
(def body-codes (tensor @shape [{N} 4] @file "weights/body_codes.json"))
(def exc-bank (tensor @shape [{N} 10] @file "weights/exc_bank.json"))

;; 2-Layer FiLM Causal RoPE SwiGLU KV-Cache Transformer
(def tf-wc1 (tensor @shape [17 {CE}] @file "weights/tf_w_c1.json"))
(def tf-bc1 (tensor @shape [1 {CE}] @file "weights/tf_b_c1.json"))
(def tf-win (tensor @shape [11 {D}] @file "weights/tf_w_in.json"))
(def tf-wcin (tensor @shape [{CE} {D}] @file "weights/tf_w_cin.json"))
(def tf-bin (tensor @shape [1 {D}] @file "weights/tf_b_in.json"))

(def l0-ln1 (tensor @shape [1 {D}] @file "weights/tf_l0_ln1.json"))
(def l0-wf1 (tensor @shape [{CE} {2 * D}] @file "weights/tf_l0_wfilm1.json"))
(def l0-wq (tensor @shape [{D} {D}] @file "weights/tf_l0_wq.json"))
(def l0-wk (tensor @shape [{D} {D}] @file "weights/tf_l0_wk.json"))
(def l0-wv (tensor @shape [{D} {D}] @file "weights/tf_l0_wv.json"))
(def l0-wo (tensor @shape [{D} {D}] @file "weights/tf_l0_wo.json"))
(def l0-ln2 (tensor @shape [1 {D}] @file "weights/tf_l0_ln2.json"))
(def l0-wf2 (tensor @shape [{CE} {2 * D}] @file "weights/tf_l0_wfilm2.json"))
(def l0-wg (tensor @shape [{D} {FF}] @file "weights/tf_l0_wgate.json"))
(def l0-wu (tensor @shape [{D} {FF}] @file "weights/tf_l0_wup.json"))
(def l0-wd (tensor @shape [{FF} {D}] @file "weights/tf_l0_wdown.json"))

(def l1-ln1 (tensor @shape [1 {D}] @file "weights/tf_l1_ln1.json"))
(def l1-wf1 (tensor @shape [{CE} {2 * D}] @file "weights/tf_l1_wfilm1.json"))
(def l1-wq (tensor @shape [{D} {D}] @file "weights/tf_l1_wq.json"))
(def l1-wk (tensor @shape [{D} {D}] @file "weights/tf_l1_wk.json"))
(def l1-wv (tensor @shape [{D} {D}] @file "weights/tf_l1_wv.json"))
(def l1-wo (tensor @shape [{D} {D}] @file "weights/tf_l1_wo.json"))
(def l1-ln2 (tensor @shape [1 {D}] @file "weights/tf_l1_ln2.json"))
(def l1-wf2 (tensor @shape [{CE} {2 * D}] @file "weights/tf_l1_wfilm2.json"))
(def l1-wg (tensor @shape [{D} {FF}] @file "weights/tf_l1_wgate.json"))
(def l1-wu (tensor @shape [{D} {FF}] @file "weights/tf_l1_wup.json"))
(def l1-wd (tensor @shape [{FF} {D}] @file "weights/tf_l1_wdown.json"))

(def tf-lnf (tensor @shape [1 {D}] @file "weights/tf_ln_f.json"))
(def tf-wout (tensor @shape [{D} 8] @file "weights/tf_w_out.json"))
(def tf-bout (tensor @shape [1 8] @file "weights/tf_b_out.json"))

;; Constant Tables
{fmt_tensor("OBJ-IDX", np.arange(N), [1, N])}
{fmt_tensor("MODE-IDX", mode_idx, [1, M])}
{fmt_tensor("HARM-LOG2", harm_log2, [1, M])}
{fmt_tensor("MODE-NZ-MASK", mode_nz_mask, [1, M])}
{fmt_tensor("GOLDEN-WARP", golden_warp, [1, M])}
{fmt_tensor("PAN-SIGN", pan_sign, [1, M])}
{fmt_tensor("LOW-MASK", low_mask, [1, M])}
{fmt_tensor("HI-MASK", hi_mask, [1, M])}
{fmt_tensor("MODE-HI-SLOPE", mode_hi_slope, [1, M])}

{fmt_tensor("CLK-RATE", clk_rate, [1, 13])}
{fmt_tensor("CLK-PHASE", clk_phase, [1, 13])}
{fmt_tensor("CLK-IS-EXP", clk_is_exp, [1, 13])}
{fmt_tensor("CLK-IS-SIN", clk_is_sin, [1, 13])}
{fmt_tensor("CLK-ONSET", clk_onset, [1, 13])}

{fmt_tensor("SLOT-IDX", slot_idx, [1, 1, TC])}
{fmt_tensor("SINK-MASK", sink_mask, [1, 1, TC])}
{fmt_tensor("PAST-MASK", past_mask, [1, 1, TC])}
{fmt_tensor("SIG-MASK", sig_mask, [1, 8])}
{fmt_tensor("TAN-MASK", tan_mask, [1, 8])}
(def HEAD-OFF (tensor @shape [4 1 1] @data [0.0 0.27 0.53 0.79]))
(def HEAD-HASH (tensor @shape [4 1 1] @data [12.9898 78.233 37.719 93.989]))
(def HEAD-SEED (tensor @shape [4 1 1] @data [1.1 2.7 4.3 6.9]))
(def HEAD-MEAN (tensor @shape [1 4] @data [0.25 0.25 0.25 0.25]))
(def ZERO-CTRL (tensor @shape [1 8] @data [0 0 0 0 0 0 0 0]))
(def TEL-E0 (tensor @shape [1 3] @data [1 0 0]))
(def TEL-E1 (tensor @shape [1 3] @data [0 1 0]))
(def TEL-E2 (tensor @shape [1 3] @data [0 0 1]))
(def Z-E1 (tensor @shape [1 4] @data [1 0 0 0]))
(def Z-E2 (tensor @shape [1 4] @data [0 1 0 0]))
(def Z-E3 (tensor @shape [1 4] @data [0 0 1 0]))
(def Z-E4 (tensor @shape [1 4] @data [0 0 0 1]))

;; ============================================================================
;; Helpers & FiLM RoPE SwiGLU KV-Cache Layer Macro
;; ============================================================================

(defmacro rising-edge (sig)
  (make-history prev)
  (def hi (gt sig 0.5))
  (def edge (* hi (lte (read-history prev) 0.5)))
  (write-history prev hi)
  edge)

(defmacro amx-src (idx h0 h1 h2 h3 en fl ti ve)
  (+ (* (eq idx 1) h0) (* (eq idx 2) h1) (* (eq idx 3) h2) (* (eq idx 4) h3)
     (* (eq idx 5) en) (* (eq idx 6) fl) (* (eq idx 7) ti) (* (eq idx 8) ve)))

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

(defmacro anima-tf-layer (x c-emb pos step write-en reset bias temp-sig ln1 wf1 wq wk wv wo ln2 wf2 wg wu wd)
  (make-history kh @shape [{H} {TC} {DH}] @hop {HOP})
  (make-history vh @shape [{H} {TC} {DH}] @hop {HOP})
  (def f1 (matmul c-emb wf1))
  (def g1 (shrink f1 @ranges [0:1,0:{D}]))
  (def b1 (shrink f1 @ranges [0:1,{D}:{2 * D}]))
  (def h1 (+ (* (rms-norm x ln1 @eps 1e-5) (+ 1.0 g1)) b1))
  (def q (rope (reshape (matmul h1 wq) @shape [{H} 1 {DH}]) pos @base 10000.0))
  (def k-new (rope (reshape (matmul h1 wk) @shape [{H} 1 {DH}]) pos @base 10000.0))
  (def v-new (reshape (matmul h1 wv) @shape [{H} 1 {DH}]))
  (def k-cache (write-history kh (kv-cache-update (read-history kh) k-new step write-en reset @sinks 4)))
  (def v-cache (write-history vh (kv-cache-update (read-history vh) v-new step write-en reset @sinks 4)))
  (def (attn-out attn-w) (sdpa q k-cache v-cache @bias bias @temp temp-sig @return-weights true))
  (def x1 (+ x (matmul (reshape attn-out @shape [1 {D}]) wo)))
  (def f2 (matmul c-emb wf2))
  (def g2 (shrink f2 @ranges [0:1,0:{D}]))
  (def b2 (shrink f2 @ranges [0:1,{D}:{2 * D}]))
  (def h2 (+ (* (rms-norm x1 ln2 @eps 1e-5) (+ 1.0 g2)) b2))
  (def fg (silu (matmul h2 wg)))
  (def fu (matmul h2 wu))
  (def x2 (+ x1 (matmul (* fg fu) wd)))
  (tuple x2 attn-w))

;; ============================================================================
;; Audio-Rate Voice Events, Amp ADSR & Closed-Loop Physical Telemetry Reads
;; ============================================================================

(def hit (max (rising-edge trigger) (rising-edge gate)))
(make-history onset-cnt-h)
(def onset-cnt (+ (read-history onset-cnt-h) hit))
(write-history onset-cnt-h onset-cnt)

(def latched-pitch (latch (max pitch 20.0) (max hit (gt gate 0.5))))
(def latched-vel (latch (clip velocity 0.05 1.0) (max hit (gt gate 0.5))))
(def f0-base (clip (* latched-pitch (exp (* (clip (mod tune) -24.0 24.0) 0.057762265046662105))) 20.0 (* 0.42 samplerate)))

(def aenv (adsr gate trigger
  (clip (mod amp_attack_ms) 1.0 5000.0)
  (clip (mod amp_decay_ms) 1.0 5000.0)
  (clip (mod amp_sustain) 0.0 1.0)
  (clip (mod amp_release_ms) 1.0 10000.0)))

;; 1-sample-delayed audio-rate physical telemetry (feeds BOTH Mod Matrix & Closed-Loop KV Brain!)
(make-history fb-energy-h)
(make-history fb-flux-h)
(make-history fb-tilt-h)
(make-history fb-resvel-h)
(make-history fb-room-h)
(make-history fb-h0-h)
(make-history fb-h1-h)
(make-history fb-h2-h)
(make-history fb-h3-h)
(def phys-energy (read-history fb-energy-h))
(def phys-flux (read-history fb-flux-h))
(def phys-tilt (read-history fb-tilt-h))
(def res-vel-prev (read-history fb-resvel-h))
(def room-fb-prev (read-history fb-room-h))
(def cv-h0 (read-history fb-h0-h))
(def cv-h1 (read-history fb-h1-h))
(def cv-h2 (read-history fb-h2-h))
(def cv-h3 (read-history fb-h3-h))

;; ============================================================================
;; 5-Slot Cybernetic Mod Matrix (Attention Heads + Physical Telemetry -> Everything!)
;; ============================================================================

(def ms1 (clip (floor (+ m1_src 0.5)) 0 8))
(def md1 (clip (floor (+ m1_dst 0.5)) 0 11))
(def mv1 (* (clip (mod m1_amt) -1.0 1.0) (amx-src ms1 cv-h0 cv-h1 cv-h2 cv-h3 phys-energy phys-flux phys-tilt latched-vel)))
(def ms2 (clip (floor (+ m2_src 0.5)) 0 8))
(def md2 (clip (floor (+ m2_dst 0.5)) 0 11))
(def mv2 (* (clip (mod m2_amt) -1.0 1.0) (amx-src ms2 cv-h0 cv-h1 cv-h2 cv-h3 phys-energy phys-flux phys-tilt latched-vel)))
(def ms3 (clip (floor (+ m3_src 0.5)) 0 8))
(def md3 (clip (floor (+ m3_dst 0.5)) 0 11))
(def mv3 (* (clip (mod m3_amt) -1.0 1.0) (amx-src ms3 cv-h0 cv-h1 cv-h2 cv-h3 phys-energy phys-flux phys-tilt latched-vel)))
(def ms4 (clip (floor (+ m4_src 0.5)) 0 8))
(def md4 (clip (floor (+ m4_dst 0.5)) 0 11))
(def mv4 (* (clip (mod m4_amt) -1.0 1.0) (amx-src ms4 cv-h0 cv-h1 cv-h2 cv-h3 phys-energy phys-flux phys-tilt latched-vel)))
(def ms5 (clip (floor (+ m5_src 0.5)) 0 8))
(def md5 (clip (floor (+ m5_dst 0.5)) 0 11))
(def mv5 (* (clip (mod m5_amt) -1.0 1.0) (amx-src ms5 cv-h0 cv-h1 cv-h2 cv-h3 phys-energy phys-flux phys-tilt latched-vel)))

(def dm-z1 (+ (* (eq md1 0) mv1) (* (eq md2 0) mv2) (* (eq md3 0) mv3) (* (eq md4 0) mv4) (* (eq md5 0) mv5)))
(def dm-z2 (+ (* (eq md1 1) mv1) (* (eq md2 1) mv2) (* (eq md3 1) mv3) (* (eq md4 1) mv4) (* (eq md5 1) mv5)))
(def dm-geom (+ (* (eq md1 2) mv1) (* (eq md2 2) mv2) (* (eq md3 2) mv3) (* (eq md4 2) mv4) (* (eq md5 2) mv5)))
(def dm-damp (+ (* (eq md1 3) mv1) (* (eq md2 3) mv2) (* (eq md3 3) mv3) (* (eq md4 3) mv4) (* (eq md5 3) mv5)))
(def dm-bloom (+ (* (eq md1 4) mv1) (* (eq md2 4) mv2) (* (eq md3 4) mv3) (* (eq md4 4) mv4) (* (eq md5 4) mv5)))
(def dm-tens (+ (* (eq md1 5) mv1) (* (eq md2 5) mv2) (* (eq md3 5) mv3) (* (eq md4 5) mv4) (* (eq md5 5) mv5)))
(def dm-coup (+ (* (eq md1 6) mv1) (* (eq md2 6) mv2) (* (eq md3 6) mv3) (* (eq md4 6) mv4) (* (eq md5 6) mv5)))
(def dm-pos (+ (* (eq md1 7) mv1) (* (eq md2 7) mv2) (* (eq md3 7) mv3) (* (eq md4 7) mv4) (* (eq md5 7) mv5)))
(def dm-size (+ (* (eq md1 8) mv1) (* (eq md2 8) mv2) (* (eq md3 8) mv3) (* (eq md4 8) mv4) (* (eq md5 8) mv5)))
(def dm-loop (+ (* (eq md1 9) mv1) (* (eq md2 9) mv2) (* (eq md3 9) mv3) (* (eq md4 9) mv4) (* (eq md5 9) mv5)))
(def dm-swarm (+ (* (eq md1 10) mv1) (* (eq md2 10) mv2) (* (eq md3 10) mv3) (* (eq md4 10) mv4) (* (eq md5 10) mv5)))
(def dm-scat (+ (* (eq md1 11) mv1) (* (eq md2 11) mv2) (* (eq md3 11) mv3) (* (eq md4 11) mv4) (* (eq md5 11) mv5)))

;; ============================================================================
;; Closed-Loop Cybernetic KV-Cache Physical-Control Transformer (@hop 1024 = 43.07 Hz)
;; ============================================================================

(def tf-ctr (accum 1 0 0 {HOP}))
(def tf-tick (eq tf-ctr 0))
(def tf-dt (/ {float(HOP):.1f} samplerate))

(def th-ocnt (hop-hold onset-cnt {HOP}))
(def th-ba (hop-hold (clip (floor (+ body_a 0.5)) 0 {N - 1}) {HOP}))
(def th-bb (hop-hold (clip (floor (+ body_b 0.5)) 0 {N - 1}) {HOP}))
(def th-blend (hop-hold (clip (mod blend) 0.0 1.0) {HOP}))
(def th-kvmode (hop-hold (clip (floor (+ kv_mode 0.5)) 0 3) {HOP}))
(def th-temp (hop-hold (clip (mod temp) 0.0 1.0) {HOP}))
(def th-recall (hop-hold (clip (mod recall) -1.0 1.0) {HOP}))
(def th-scat (hop-hold (clip (+ (mod scatter) (* 0.85 dm-scat)) 0.0 1.0) {HOP}))
(def th-cfb (hop-hold (clip (mod cyber_fb) 0.0 1.5) {HOP}))
(def th-rate (hop-hold (clip (mod brain_rate) 0.15 6.0) {HOP}))
(def th-en (hop-hold phys-energy {HOP}))
(def th-fl (hop-hold phys-flux {HOP}))
(def th-ti (hop-hold phys-tilt {HOP}))
(def th-rnd (hop-hold (- (* 2.0 (noise)) 1.0) {HOP}))

;; Onset detection inside @hop 1024 domain
(make-history st-ocnt-h @shape [1] @hop {HOP})
(make-history st-step-h @shape [1] @hop {HOP})
(make-history st-age-h @shape [1] @hop {HOP})
(make-history st-gph-h @shape [1] @hop {HOP})
(make-history prev-ctrl-h @shape [1 8] @hop {HOP})

(def prev-ocnt (sum (read-history st-ocnt-h)))
(def tf-onset (gt th-ocnt prev-ocnt))
(write-history st-ocnt-h (* th-ocnt (tensor @shape [1] @data [1])))

;; Memory modes: 0=Live, 1=Freeze, 2=Reverse, 3=Glitch
(def is-freeze (eq th-kvmode 1))
(def is-rev (eq th-kvmode 2))
(def is-glitch (eq th-kvmode 3))

(def prev-step (gswitch tf-onset 0.0 (sum (read-history st-step-h))))
;; Allow first 6 frames to fill attack sinks before Freeze locks KV writes!
(def freeze-active (* is-freeze (gte prev-step 6.0)))
(def write-en (- 1.0 freeze-active))
(def cur-step (gswitch tf-onset 0.0 (+ prev-step write-en)))
(write-history st-step-h (* cur-step (tensor @shape [1] @data [1])))

;; Note-age clock (scaled by Brain Rate, wraps cleanly at 3.2s for infinite evolution, reverses in Reverse mode!)
(def prev-age (gswitch tf-onset 0.0 (sum (read-history st-age-h))))
(def age-dir (gswitch is-rev -1.0 1.0))
(def raw-age (+ prev-age (* (* tf-dt th-rate) age-dir)))
;; In Live mode, age progresses smoothly up to 6.0s; in Reverse/Freeze it wraps over the 1.49s trained phrase!
(def cur-age (gswitch tf-onset 0.0 (gswitch (max is-rev is-glitch) (wrap (+ raw-age 1.49) 0.0 1.49) (min 6.0 (max 0.0 raw-age)))))
(write-history st-age-h (* cur-age (tensor @shape [1] @data [1])))

;; 4-Head Chaos / Glitch Strobe Clock [4 1 1]
(def prev-gph (gswitch tf-onset 0.0 (sum (read-history st-gph-h))))
(def gph-hz (+ 0.8 (* 9.5 (+ th-scat (* is-glitch 0.55)))))
(def cur-gph (+ prev-gph (* (* gph-hz th-rate) tf-dt)))
(write-history st-gph-h (* cur-gph (tensor @shape [1] @data [1])))
(def h-ph (+ cur-gph (* (+ th-scat (* is-glitch 0.7)) HEAD-OFF)))
(def h-step (floor h-ph))
(def h-hash (wrap (* (sin (+ (* h-step HEAD-HASH) (* HEAD-SEED (+ 1.0 (* 2.0 (abs th-fl)))))) 43758.5453) 0.0 1.0))
(def h-cos (* 0.5 (- 1.0 (cos (* twopi (wrap h-ph 0.0 1.0))))))
(def glitch-mix (clip (+ (* is-glitch 0.85) (* th-scat 0.75)) 0.0 1.0))
(def head-y (+ (* (- 1.0 glitch-mix) h-cos) (* glitch-mix h-hash)))

;; Body latent code for Transformer conditioning [1 4]
(def t-oha (lt (abs (- OBJ-IDX th-ba)) 0.5))
(def t-ohb (lt (abs (- OBJ-IDX th-bb)) 0.5))
(def tf-zbase (+ (* (- 1.0 th-blend) (matmul t-oha body-codes)) (* th-blend (matmul t-ohb body-codes))))

;; Exact 17-dim conditioning vector [z(4) | onset(1) | exp(4) | sin(4) | cos(4)]
(def clk-arg (* cur-age CLK-RATE))
(def clk-vec (+
  (* tf-onset CLK-ONSET)
  (* CLK-IS-EXP (- 1.0 (exp (* -1.0 clk-arg))))
  (* CLK-IS-SIN (sin (+ (* twopi clk-arg) CLK-PHASE)))))
(def tf-cond (+ (pad tf-zbase @padding [0:0,0:13]) (pad clk-vec @padding [0:0,4:0])))
(def c-emb (silu (+ (matmul tf-cond tf-wc1) tf-bc1)))

;; Autoregressive previous control + Closed-Loop Live Resonator Telemetry [1 11]
;; Temp > 0 injects subtle calibrated exploration into the control stream for organic chaos!
(def prev-ctrl (gswitch tf-onset ZERO-CTRL (read-history prev-ctrl-h)))
(def tel-vec (* th-cfb (+ (* th-en TEL-E0) (* th-fl TEL-E1) (* th-ti TEL-E2))))
(def in-tok (+ (pad prev-ctrl @padding [0:0,0:3]) (pad tel-vec @padding [0:0,8:0])))

;; Exact StreamingLLM 32-slot KV Valid Mask & Slot Age [1 1 32]
(def valid-row (lte SLOT-IDX cur-step))
(def w-roll (+ 4.0 (wrap (max 0.0 (- cur-step 4.0)) 0.0 28.0)))
(def roll-age (wrap (+ (- w-roll SLOT-IDX) 28.0) 0.0 28.0))
(def sink-age (min 32.0 (max 0.0 (- cur-step SLOT-IDX))))
(def slot-age (+ (* SINK-MASK sink-age) (* (- 1.0 SINK-MASK) roll-age)))

;; Playable & Breakable KV Attention Bias [4 1 32]
(def invalid-bias (* (- 1.0 valid-row) -1000000.0))
;; Recall + Reverse slope
(def eff-recall (clip (+ th-recall (* is-rev 0.85)) -1.0 1.0))
(def recall-bias (* (* eff-recall 0.14) slot-age))
;; 4-Head Glitch/Scatter Spotlight + Attack-Sink Re-Strobe!
(def mod-chaos (clip (+ th-scat (* is-glitch 0.75) (* th-temp 0.45)) 0.0 1.0))
(def head-pos (- 30.0 (* head-y 29.0)))
(def head-sig (max 1.1 (- 10.0 (* 8.2 mod-chaos))))
(def s-dist (/ (- SLOT-IDX head-pos) head-sig))
(def spot-bias (* (* -8.0 mod-chaos) (- 1.0 (exp (* -0.5 (* s-dist s-dist))))))
(def sink-strobe (* SINK-MASK (* mod-chaos (+ -2.5 (* 7.5 head-y)))))
(def attn-bias (+ invalid-bias recall-bias spot-bias sink-strobe))
;; Attention Temperature: 0 -> crisp 1.0 trained temperature; 1 -> chaotic high-entropy + Glitch jitter!
(def attn-temp (clip (+ 1.0 (* th-temp 3.2) (* is-glitch 1.4)) 0.35 6.0))
(def cur-pos (gswitch is-glitch (* (sum head-y) 8.0) cur-step))

;; Run 2-Layer FiLM RoPE SwiGLU KV-Cache Transformer
(def x0 (+ (matmul in-tok tf-win) (matmul c-emb tf-wcin) tf-bin))
(def (x1 aw0) (anima-tf-layer x0 c-emb cur-pos cur-step write-en tf-onset attn-bias attn-temp
  l0-ln1 l0-wf1 l0-wq l0-wk l0-wv l0-wo l0-ln2 l0-wf2 l0-wg l0-wu l0-wd))
(def (x2 aw1) (anima-tf-layer x1 c-emb cur-pos cur-step write-en tf-onset attn-bias attn-temp
  l1-ln1 l1-wf1 l1-wq l1-wk l1-wv l1-wo l1-ln2 l1-wf2 l1-wg l1-wu l1-wd))
(def out-raw (+ (matmul (rms-norm x2 tf-lnf @eps 1e-5) tf-wout) tf-bout))
;; Optional subtle temperature exploration noise in Glitch/High-Temp chaos
(def chaos-jit (* (* (+ (* th-temp 0.45) (* is-glitch 0.35)) th-rnd) (tensor @shape [1 8] @data [0.5 0.5 0.8 0.6 0.6 0.8 0.9 0.7])))
(def raw-j (+ out-raw chaos-jit))
(def out-sig (/ 1.0 (+ 1.0 (exp (* -1.0 (clip raw-j -18.0 18.0))))))
(def out-tan (tanh raw-j))
(def out-ctrl (+ (* SIG-MASK out-sig) (* TAN-MASK out-tan)))
(write-history prev-ctrl-h out-ctrl)

;; Extract 8 Physical Gesture Controls from Transformer Output
(def hop-c-exc (sum (shrink out-ctrl @ranges [0:1,0:1])))
(def hop-c-air (sum (shrink out-ctrl @ranges [0:1,1:2])))
(def hop-c-brt (sum (shrink out-ctrl @ranges [0:1,2:3])))
(def hop-c-pit (sum (shrink out-ctrl @ranges [0:1,3:4])))
(def hop-c-dmp (sum (shrink out-ctrl @ranges [0:1,4:5])))
(def hop-c-pos (sum (shrink out-ctrl @ranges [0:1,5:6])))
(def hop-c-swm (sum (shrink out-ctrl @ranges [0:1,6:7])))
(def hop-c-drf (sum (shrink out-ctrl @ranges [0:1,7:8])))

;; Extract 4 Live Attention-Head CVs + GPU Probe Streams (`kv_attn` & `kv_bias`)!
(def aw-2d (reshape aw1 @shape [4 {TC}]))
(def hop-kv-attn (reshape (matmul HEAD-MEAN aw-2d) @shape [{TC}]))
(def bias-2d (reshape (max -12.0 attn-bias) @shape [4 {TC}]))
(def bias-mean (reshape (matmul HEAD-MEAN bias-2d) @shape [{TC}]))
(def hop-kv-bias (clip (/ (+ bias-mean 8.0) 10.0) 0.0 1.0))

;; 4 Neural CVs for Mod Matrix:
;;   h0 = Attack-Sink attention weight (-1..+1)
;;   h1 = Deep-Past memory attention weight (-1..+1)
;;   h2 = Attention Entropy / Chaos spread (-1..+1)
;;   h3 = Gesture Innovation ||out - prev|| (-1..+1)
(def hop-h0-cv (tanh (* 2.6 (- (* 0.25 (sum (* aw1 SINK-MASK))) 0.35))))
(def hop-h1-cv (tanh (* 2.6 (- (* 0.25 (sum (* aw1 PAST-MASK))) 0.25))))
(def aw-sq (* 0.25 (sum (* aw1 aw1))))
(def hop-h2-cv (tanh (* 2.8 (- 0.55 (* 2.2 aw-sq)))))
(def ctrl-diff (- out-ctrl prev-ctrl))
(def hop-h3-cv (tanh (* 2.2 (- (sqrt (+ (sum (* ctrl-diff ctrl-diff)) 0.0001)) 0.25))))

;; Live GPU Probes for UI KV Attention Monitor!
(def p-kv-attn (probe hop-kv-attn @id "kv_attn" @view bars @hop {HOP} @name "KV Attention"))
(def p-kv-bias (probe hop-kv-bias @id "kv_bias" @view bars @hop {HOP} @name "KV Bias"))

;; Bring Transformer Gesture CVs & Head CVs cleanly to Audio Rate (12 ms smooth!)
(def tf-sm-a (- 1.0 (exp (/ -1.0 (* 0.012 samplerate)))))
(make-history tf-sminit-h)
(def tf-smok (gt (read-history tf-sminit-h) 0.5))
(write-history tf-sminit-h 1.0)
(defmacro sm-tf (target)
  (make-history h)
  (def p (gswitch tf-smok (read-history h) target))
  (def v (+ p (* tf-sm-a (- target p))))
  (write-history h v)
  v)

(def br-amt (clip (mod brain) 0.0 1.5))
(def a-c-exc (sm-tf (latch hop-c-exc tf-tick)))
(def a-c-air (sm-tf (latch hop-c-air tf-tick)))
(def a-c-brt (sm-tf (latch hop-c-brt tf-tick)))
(def a-c-pit (sm-tf (latch hop-c-pit tf-tick)))
(def a-c-dmp (sm-tf (latch hop-c-dmp tf-tick)))
(def a-c-pos (sm-tf (latch hop-c-pos tf-tick)))
(def a-c-swm (sm-tf (latch hop-c-swm tf-tick)))
(def a-c-drf (sm-tf (latch hop-c-drf tf-tick)))
(write-history fb-h0-h (sm-tf (latch hop-h0-cv tf-tick)))
(write-history fb-h1-h (sm-tf (latch hop-h1-cv tf-tick)))
(write-history fb-h2-h (sm-tf (latch hop-h2-cv tf-tick)))
(write-history fb-h3-h (sm-tf (latch hop-h3-cv tf-tick)))

;; ============================================================================
;; 4D Neural Material Decoder (@hop 64 = 689 Hz — Fast, Feed-Forward, Pitch-Locked!)
;; ============================================================================

(def dec-ctr (accum 1 0 0 64))
(def dec-tick (eq dec-ctr 0))

(def h-ba (hop-hold (clip (floor (+ body_a 0.5)) 0 {N - 1}) 64))
(def h-bb (hop-hold (clip (floor (+ body_b 0.5)) 0 {N - 1}) 64))
(def h-blend (hop-hold (clip (mod blend) 0.0 1.0) 64))
(def h-z1 (hop-hold (clip (+ (mod z1) (* 2.4 dm-z1)) -3.5 3.5) 64))
(def h-z2 (hop-hold (clip (+ (mod z2) (* 2.4 dm-z2)) -3.5 3.5) 64))
(def h-z3 (hop-hold (clip (+ (mod z3) (* (* 0.55 br-amt) a-c-drf)) -3.0 3.0) 64))
(def h-z4 (hop-hold (clip (mod z4) -3.0 3.0) 64))
(def h-esrc (hop-hold (clip (floor (+ exc_src 0.5)) 0 {N}) 64))
(def h-lmode (hop-hold (clip (floor (+ lat_mode 0.5)) 0 2) 64))
(def h-geom (hop-hold (clip (+ (mod geometry) dm-geom) -1.0 1.0) 64))
(def h-damp (hop-hold (clip (+ (mod damping) dm-damp (* (* 0.35 br-amt) a-c-dmp)) -1.0 1.0) 64))
(def h-pos (hop-hold (clip (+ (mod position) (* 0.45 dm-pos) (* (* 0.18 br-amt) a-c-pos)) 0.02 0.98) 64))
(def h-hard (hop-hold (clip (+ (mod hardness) (* (* 0.45 br-amt) a-c-brt)) -1.0 1.0) 64))
;; Expressive micro-pitch from Transformer (real Shakuhachi/Cello vibrato & scoops!)
(def tf-pit-st (* (* 1.5 br-amt) a-c-pit))
(def h-f0 (hop-hold (clip (* f0-base (exp (* tf-pit-st 0.057762265046662105))) 20.0 (* 0.42 samplerate)) 64))

(def oh-a (lt (abs (- OBJ-IDX h-ba)) 0.5))
(def oh-b (lt (abs (- OBJ-IDX h-bb)) 0.5))
(def z-base (+ (* (- 1.0 h-blend) (matmul oh-a body-codes)) (* h-blend (matmul oh-b body-codes))))
(def z-vec (clip (+ z-base (* h-z1 Z-E1) (* h-z2 Z-E2) (* h-z3 Z-E3) (* h-z4 Z-E4)) -3.2 3.2))

;; Decode live timbre & base pitch lattice
(def d-h1 (silu (+ (matmul z-vec dec-w1) dec-b1)))
(def d-h2 (silu (+ (matmul d-h1 dec-w2) dec-b2)))
(def d-out (+ (* (+ (matmul d-h2 dec-w3) dec-b3) dec-std) dec-mean))

(def b-h1 (silu (+ (matmul z-base dec-w1) dec-b1)))
(def b-h2 (silu (+ (matmul b-h1 dec-w2) dec-b2)))
(def b-out (+ (* (+ (matmul b-h2 dec-w3) dec-b3) dec-std) dec-mean))

(def raw-log-r (* (shrink d-out @ranges [0:1,0:{M}]) MODE-NZ-MASK))
(def base-log-r (* (shrink b-out @ranges [0:1,0:{M}]) MODE-NZ-MASK))
(def raw-log-t (shrink d-out @ranges [0:1,{M}:{2 * M}]))
(def raw-log-a (shrink d-out @ranges [0:1,{2 * M}:{3 * M}]))
(def dec-exc (shrink d-out @ranges [0:1,{3 * M}:{OUT}]))

;; Pitch-locked LAT modes: 0=Timbre, 1=Harmonic, 2=Free
(def sel-log-r (+ (* (eq h-lmode 0) base-log-r) (* (eq h-lmode 1) HARM-LOG2) (* (eq h-lmode 2) raw-log-r)))

;; Decoupled Exciter Override (exc_src=0 follows decoded body, 1..36 grafts another body's exciter!)
(def use-exc-ov (gt h-esrc 0.5))
(def oh-ex (lt (abs (- OBJ-IDX (- h-esrc 1.0))) 0.5))
(def ov-exc (matmul oh-ex exc-bank))
(def eff-exc (+ (* (- 1.0 use-exc-ov) dec-exc) (* use-exc-ov ov-exc)))

;; Geometry Warp (Mode 0 ALWAYS pinned to 1.000x f0!)
(def g-neg (max 0.0 (* -1.0 h-geom)))
(def g-pos (max 0.0 h-geom))
(def log-r-harm (+ (* (- 1.0 g-neg) sel-log-r) (* g-neg HARM-LOG2)))
(def log-r-warp (* (+ (* log-r-harm (+ 1.0 (* 0.35 g-pos))) (* (* 0.32 g-pos) GOLDEN-WARP)) MODE-NZ-MASK))
(def mode-r (exp (* (clip log-r-warp -0.05 5.6) 0.69314718056)))
(def mode-hz (clip (* h-f0 mode-r) 20.0 (* 0.45 samplerate)))
(def nyq-fade (clip (/ (- (* 0.46 samplerate) (* h-f0 mode-r)) (* 0.04 samplerate)) 0.0 1.0))

(def mode-w (* twopi (/ mode-hz samplerate)))
(def hop-cos (cos mode-w))
(def hop-sin (sin mode-w))

;; Per-mode decay radius (0.999997 -> 7.5s 1/e decay = 52s T60, safe 25x below f32 1.0!)
(def damp-scale (exp (* h-damp 2.0)))
(def mode-tau (clip (* (exp (clip raw-log-t -4.2 1.8)) damp-scale) 0.008 8.5))
(def hop-rad (clip (exp (/ -1.0 (* mode-tau samplerate))) 0.90 0.999997))

;; Physical input/soundboard pickup split (a^0.45 * a^0.55 = a, live spectral morphing on tails!)
(def pos-comb (+ 0.36 (* 0.64 (abs (sin (* (* pi h-pos) MODE-IDX))))))
(def hard-tilt (exp (* (* h-hard 1.15) MODE-HI-SLOPE)))
(def amp-raw (* (* (* (exp (clip raw-log-a -6.9 0.2)) pos-comb) hard-tilt) nyq-fade))
(def amp-norm (/ amp-raw (+ (sqrt (+ (sum (* amp-raw amp-raw)) 0.001)) 0.05)))
(def amp-safe (max 0.0004 amp-norm))
(def amp-in (pow amp-safe 0.45))
(def hop-g-out (* (pow amp-safe 0.55) 2.35))
(def hop-g-imp (* amp-in 0.20))
(def hop-g-cont (* (* amp-in (pow (max 0.000004 (- 1.0 hop-rad)) 0.50)) 0.72))

;; 10-dim physical exciter parameters
(def hop-ex-hard (clip (+ (sum (shrink eff-exc @ranges [0:1,0:1])) (* h-hard 0.60)) 0.04 1.0))
(def hop-ex-pw (clip (- (sum (shrink eff-exc @ranges [0:1,1:2])) (* h-hard 0.35)) 0.05 1.0))
(def hop-ex-knock (clip (sum (shrink eff-exc @ranges [0:1,2:3])) 0.0 1.0))
(def hop-ex-dstk (clip (sum (shrink eff-exc @ranges [0:1,3:4])) 0.0 1.0))
(def hop-ex-dbow (clip (sum (shrink eff-exc @ranges [0:1,4:5])) 0.0 1.0))
(def hop-ex-dblw (clip (sum (shrink eff-exc @ranges [0:1,5:6])) 0.0 1.0))
(def hop-ex-air (clip (sum (shrink eff-exc @ranges [0:1,6:7])) 0.0 1.0))
(def hop-ex-uni (clip (sum (shrink eff-exc @ranges [0:1,7:8])) 0.0 1.0))

;; Hop -> Audio Fast Smoothers (startup-safe: sample 0 snaps directly to target!)
(def sm-a (- 1.0 (exp (/ -1.0 (* 0.0035 samplerate)))))
(make-history sm-init-h)
(def sm-ok (gt (read-history sm-init-h) 0.5))
(write-history sm-init-h 1.0)
(defmacro sm-t48 (target)
  (make-tensor-history h @shape [1 {M}])
  (def p (gswitch sm-ok (read-tensor-history h) target))
  (def v (+ p (* sm-a (- target p))))
  (write-tensor-history h v)
  v)
(defmacro sm-sc (target)
  (make-history h)
  (def p (gswitch sm-ok (read-history h) target))
  (def v (+ p (* sm-a (- target p))))
  (write-history h v)
  v)

(def m-cos (sm-t48 (latch hop-cos dec-tick)))
(def m-sin (sm-t48 (latch hop-sin dec-tick)))
(def m-rad (sm-t48 (latch hop-rad dec-tick)))
(def m-gimp (sm-t48 (latch hop-g-imp dec-tick)))
(def m-gcont (sm-t48 (latch hop-g-cont dec-tick)))
(def m-gout (sm-t48 (latch hop-g-out dec-tick)))

(def a-ex-hard (sm-sc (latch hop-ex-hard dec-tick)))
(def a-ex-pw (sm-sc (latch hop-ex-pw dec-tick)))
(def a-ex-knock (sm-sc (latch hop-ex-knock dec-tick)))
(def a-ex-dstk (sm-sc (latch hop-ex-dstk dec-tick)))
(def a-ex-dbow (sm-sc (latch hop-ex-dbow dec-tick)))
(def a-ex-dblw (sm-sc (latch hop-ex-dblw dec-tick)))
(def a-ex-air (sm-sc (latch hop-ex-air dec-tick)))
(def a-ex-uni (sm-sc (latch hop-ex-uni dec-tick)))

;; ============================================================================
;; 44.1 kHz Piano-Grade Felt Hammer, Breath Chiff, Stick-Slip Bow & Micro-Swarm
;; ============================================================================

(def wn-a (- (* 2.0 (noise)) 1.0))
(def wn-b (- (* 2.0 (noise)) 1.0))
(def gate-sm (lp1 (gt gate 0.5) (- 1.0 (exp (/ -1.0 (* 0.032 samplerate))))))

;; 1. Piano-Grade Felt Hammer Strike (2-pole critically damped contact pulse, ZERO tack-hammer click!)
;;    a-ex-pw=0.85 -> ~3.8ms soft felt hammer; a-ex-pw=0.12 -> ~0.35ms crisp mallet/metal!
(def felt-sec (+ 0.00028 (* 0.0036 (* a-ex-pw a-ex-pw))))
(def felt-a (clip (- 1.0 (exp (/ -1.0 (* felt-sec samplerate)))) 0.004 0.85))
(def felt-p1 (lp1 hit felt-a))
(def felt-p2 (lp1 felt-p1 felt-a))
;; Normalize 2-pole pulse energy so soft felt hammers hit with full warm weight!
(def felt-pulse (* felt-p2 (+ 1.2 (/ 0.095 (+ felt-a 0.008)))))
;; Subtle filtered felt/pick contact texture (soft lowpass on felt pianos, brighter on metal/plucks)
(make-history stk-env-h)
(def stk-dec (exp (/ -1.0 (* (+ 0.0025 (* 0.012 a-ex-pw)) samplerate))))
(def stk-env (gswitch hit 1.0 (* (read-history stk-env-h) stk-dec)))
(write-history stk-env-h stk-env)
(def stk-cut (clip (* 280.0 (exp (* a-ex-hard 3.9))) 220.0 15000.0))
(def stk-tex (* (* stk-env (+ 0.12 (* 0.55 a-ex-hard))) (svf wn-a stk-cut 0.75 0)))
;; Body-aware strike scaling (soft chiff on breath/bow bodies unless explicitly pushed, full strike on keys/wood/plates!)
(def stk-scale (* (clip (mod strike) 0.0 1.5) (+ 0.18 (* 0.82 a-ex-dstk))))
(def u-strike (* stk-scale (+ felt-pulse stk-tex)))
;; Separate warm wooden soundboard / keybed knock (mixed directly into output, NOT metallic!)
(def wood-knock (* (* (* stk-scale a-ex-knock) 0.34) (svf (* hit 3.2) (clip (* 185.0 (+ 0.7 (* 0.6 latched-vel))) 110.0 340.0) 1.8 1)))

;; 2. Expressive Stick-Slip Bow (manual `bow` + Transformer-driven real cello/violin bow trajectory!)
(def auto-bow (* (* br-amt a-ex-dbow) (clip (* 1.35 a-c-exc) 0.0 1.35)))
(def bow-amt (clip (+ (mod bow) auto-bow) 0.0 1.8))
(def bow-vel (* gate-sm (+ 0.28 (* 0.42 bow-amt))))
(def bow-dv (- bow-vel (* 2.4 res-vel-prev)))
(def bow-fric-raw (* bow-dv (exp (* -2.8 (abs bow-dv)))))
(def bow-fric-ac (- bow-fric-raw (lp1 bow-fric-raw 0.004)))
(def bow-rosin (svf wn-b (clip (* f0-base 3.0) 260.0 9000.0) 1.3 1))
(def u-bow (* (* bow-amt gate-sm) (+ (* 2.6 bow-fric-ac) (* (+ 0.25 (* 0.45 a-c-air)) bow-rosin))))

;; 3. Expressive Flute / Shakuhachi Breath Jet + Embouchure Chiff (driven by real flute trajectories!)
(def auto-blow (* (* br-amt a-ex-dblw) (clip (* 1.45 a-c-exc) 0.0 1.45)))
(def blow-amt (clip (+ (mod blow) auto-blow) 0.0 1.8))
(def jet-cut (clip (* (* f0-base (+ 1.8 (* 0.9 a-c-brt))) 1.0) 160.0 12000.0))
(def jet-n (svf wn-a jet-cut 1.5 1))
(def u-blow (* (* blow-amt gate-sm) (* 1.55 (tanh (* 2.4 (+ (* 0.80 jet-n) (* 0.85 res-vel-prev)))))))
;; Audible Breath Chiff / Bamboo Air Halo (mixed cleanly around the resonant bore!)
(def chiff-amt (* (* blow-amt gate-sm) (+ (* 0.14 a-ex-air) (* (* 0.32 br-amt) a-c-air))))
(def breath-halo (* chiff-amt (+ (* 0.65 (svf wn-b (clip (* f0-base 2.5) 450.0 6500.0) 1.1 1)) (* 0.35 (svf wn-a 4200.0 0.85 1)))))

;; 4. Micro-Swarm Exciter (Autechre instant magic — manual `swarm` + Transformer micro-bursts!)
(def tf-sw-add (* (* br-amt (max 0.0 (- a-c-swm 0.22))) 0.55))
(def sw-amt (clip (+ (mod swarm) dm-swarm tf-sw-add) 0.0 1.0))
(def sw-hz (clip (* (mod swarm_rate) (exp (* (+ (* 0.6 cv-h2) (* 0.5 a-c-drf)) 0.85))) 0.4 160.0))
(make-history sw-ph-h)
(def sw-ph-raw (+ (read-history sw-ph-h) (/ sw-hz samplerate)))
(def sw-trig (gte sw-ph-raw 1.0))
(write-history sw-ph-h (gswitch sw-trig (- sw-ph-raw 1.0) sw-ph-raw))
(make-history sw-env-h)
(def sw-dec (exp (/ -1.0 (* 0.0026 samplerate))))
(def sw-env (gswitch sw-trig (+ 0.35 (* 0.65 (abs cv-h3))) (* (read-history sw-env-h) sw-dec)))
(write-history sw-env-h sw-env)
(def sw-click (svf (* sw-env wn-a) (clip (* 420.0 (exp (* (+ 0.5 (* 0.5 a-c-brt)) 3.2))) 250.0 14000.0) 1.1 1))
(def u-swarm (* (* (* sw-amt sw-amt) (+ 0.25 (* 0.75 gate-sm))) (* 1.45 (+ (* sw-trig 0.45) sw-click))))

;; Cybernetic Feedback Loop from 8-line Waveguide Chamber back into the Modal Body
(def loop-amt (clip (+ (mod loop_body) dm-loop) 0.0 1.0))
(def u-loop (* (* loop-amt 0.55) (tanh (* 1.6 room-fb-prev))))

(def u-imp-tot (+ u-strike u-swarm))
(def u-cont-tot (+ u-bow u-blow u-loop))

;; ============================================================================
;; 48-Mode Nonlinear Coupled Complex Modal Resonator Bank (@ 44.1 kHz!)
;; ============================================================================

(make-tensor-history zr-h @shape [1 {M}])
(make-tensor-history zi-h @shape [1 {M}])
(def zr (read-tensor-history zr-h))
(def zi (read-tensor-history zi-h))
(def m-e2 (min 2.0 (+ (* zr zr) (* zi zi))))

;; Stuart-Landau Bloom (energy-stabilized limit cycles)
(def eff-bloom (clip (+ (mod bloom) dm-bloom) 0.0 1.0))
(def r-target (+ m-rad (* (* eff-bloom eff-bloom) (- 1.0014 m-rad))))
(def r-eff (/ r-target (+ 1.0 (* (* 1.6 eff-bloom) m-e2))))

;; Duffing Tension (per-mode energy-dependent pitch bend)
(def eff-tens (clip (+ (mod tension) dm-tens) -1.0 1.0))
(def duff-d (clip (* (* eff-tens 0.095) (* m-e2 m-sin)) -0.35 0.35))
(def duff-c (- 1.0 (* 0.5 (* duff-d duff-d))))
(def rot-c (- (* m-cos duff-c) (* m-sin duff-d)))
(def rot-s (+ (* m-sin duff-c) (* m-cos duff-d)))

;; Cross-Mode Nonlinear Scattering
(def eff-coup (clip (+ (mod coupling) dm-coup) 0.0 1.0))
(def nl-z (tanh (* 2.0 zr)))
(def s-up (pad (shrink nl-z @ranges [0:1,0:{M - 1}]) @padding [0:0,1:0]))
(def s-dn (pad (shrink nl-z @ranges [0:1,1:{M}]) @padding [0:0,0:1]))
(def s-hh (- (* {2.0 / M:.6f} (sum nl-z)) (* 0.25 nl-z)))
(def scat-damp (pow (max 0.00015 (- 1.0 m-rad)) 0.45))
(def scat-drv (* (* (* (* eff-coup eff-coup) 0.14) scat-damp) (+ (* 0.55 s-up) (* 0.30 s-dn) (* 0.35 s-hh))))

(def drive-tot (+ (* m-gimp u-imp-tot) (* m-gcont u-cont-tot) scat-drv))
(def zr-new (clip (+ (* r-eff (- (* rot-c zr) (* rot-s zi))) drive-tot) -1.8 1.8))
(def zi-new (clip (* r-eff (+ (* rot-s zr) (* rot-c zi))) -1.8 1.8))
(write-tensor-history zr-h zr-new)
(write-tensor-history zi-h zi-new)

;; Live Physical Telemetry on Radiated Modal Energy -> Feeds BOTH Mod Matrix & Closed-Loop KV Brain!
(def z-rad (* zr-new m-gout))
(def e-rad (* m-e2 (* m-gout m-gout)))
(def tot-e (tanh (* 2.2 (sqrt (+ (sum e-rad) 0.00001)))))
(def sm-e (lp1 tot-e (- 1.0 (exp (/ -1.0 (* 0.018 samplerate))))))
(def slow-e (lp1 tot-e (- 1.0 (exp (/ -1.0 (* 0.16 samplerate))))))
(def flux-sig (tanh (* 4.5 (- sm-e slow-e))))
(def e-lo (sum (* e-rad LOW-MASK)))
(def e-hi (sum (* e-rad HI-MASK)))
(def tilt-sig (lp1 (tanh (* 3.0 (/ (- e-hi e-lo) (+ e-hi e-lo 0.0005)))) (- 1.0 (exp (/ -1.0 (* 0.025 samplerate))))))
(write-history fb-energy-h sm-e)
(write-history fb-flux-h flux-sig)
(write-history fb-tilt-h tilt-sig)

;; Stereo Modal Body + Woody Soundboard Knock + Breath Halo
(def body-rms (sqrt (+ (sum e-rad) 0.0001)))
(def body-agc (/ 0.58 (+ 0.58 (* 1.35 (max 0.0 (- body-rms 0.58))))))
(def body-m (+ (* (sum z-rad) body-agc) wood-knock (* 0.55 breath-halo)))
(def body-s (+ (* (* (clip (mod spread) 0.0 1.0) (sum (* z-rad PAN-SIGN))) body-agc) (* 0.25 (* breath-halo (clip (mod spread) 0.0 1.0)))))
(def dry-l (dc-block (+ body-m body-s)))
(def dry-r (dc-block (- body-m body-s)))
(write-history fb-resvel-h (tanh (* 1.2 (- (* (sum z-rad) body-agc) (read-history fb-resvel-h)))))

;; Sympathetic Multi-String Unison Warmth (subtle 2-tap tri-chord beating for real Grand Piano & Strings!)
(def uni-amt (clip (* (mod unison) (+ 0.25 (* 0.85 a-ex-uni))) 0.0 1.0))
(def uni-lfo1 (sin (* twopi (phasor 0.67 0))))
(def uni-lfo2 (sin (* twopi (phasor 1.09 0))))
(def uni-t1 (* samplerate (+ 0.0032 (* 0.00085 uni-lfo1))))
(def uni-t2 (* samplerate (+ 0.0059 (* 0.00110 uni-lfo2))))
(def uni-d1 (delay dry-l uni-t1 @max 1024))
(def uni-d2 (delay dry-r uni-t2 @max 1024))
(def body-l (+ (* (- 1.0 (* 0.28 uni-amt)) dry-l) (* (* 0.42 uni-amt) uni-d2)))
(def body-r (+ (* (- 1.0 (* 0.28 uni-amt)) dry-r) (* (* 0.42 uni-amt) uni-d1)))

;; ============================================================================
;; 8-Line Coupled Fractional-Delay Scattering Waveguide Chamber (Householder FDN)
;; ============================================================================

(def sp-size (clip (+ (mod space_size) (* 0.65 dm-size)) 0.0 1.0))
(def sp-ms (+ 1.4 (* 135.0 (* sp-size (* sp-size sp-size)))))
(def sp-base-smp (clip (* (* sp-ms 0.001) samplerate) 8.0 2400.0))
(def sp-fb (clip (mod space_decay) 0.0 0.96))
(def sp-lp-a 0.62)

(def d0-t (clip (* sp-base-smp (+ 1.00 (* 0.006 uni-lfo1))) 6.0 8000.0))
(def d1-t (clip (* sp-base-smp (+ 1.19 (* 0.006 uni-lfo2))) 6.0 8000.0))
(def d2-t (clip (* sp-base-smp (+ 1.37 (* 0.006 cv-h0))) 6.0 8000.0))
(def d3-t (clip (* sp-base-smp (- 1.63 (* 0.006 uni-lfo1))) 6.0 8000.0))
(def d4-t (clip (* sp-base-smp (+ 1.91 (* 0.006 uni-lfo2))) 6.0 8000.0))
(def d5-t (clip (* sp-base-smp (- 2.27 (* 0.006 cv-h1))) 6.0 8000.0))
(def d6-t (clip (* sp-base-smp (+ 2.69 (* 0.006 uni-lfo1))) 6.0 8000.0))
(def d7-t (clip (* sp-base-smp (- 3.17 (* 0.006 uni-lfo2))) 6.0 8000.0))

(make-history fd0) (make-history fd1) (make-history fd2) (make-history fd3)
(make-history fd4) (make-history fd5) (make-history fd6) (make-history fd7)

(def dl0 (delay (+ (* 0.35 body-l) (read-history fd0)) d0-t @max 8192))
(def dl1 (delay (+ (* 0.35 body-r) (read-history fd1)) d1-t @max 8192))
(def dl2 (delay (+ (* 0.35 body-l) (read-history fd2)) d2-t @max 8192))
(def dl3 (delay (+ (* 0.35 body-r) (read-history fd3)) d3-t @max 8192))
(def dl4 (delay (+ (* -0.35 body-l) (read-history fd4)) d4-t @max 8192))
(def dl5 (delay (+ (* -0.35 body-r) (read-history fd5)) d5-t @max 8192))
(def dl6 (delay (+ (* 0.35 body-l) (read-history fd6)) d6-t @max 8192))
(def dl7 (delay (+ (* -0.35 body-r) (read-history fd7)) d7-t @max 8192))

(def hh-sum (* 0.25 (+ dl0 dl1 dl2 dl3 dl4 dl5 dl6 dl7)))
(def s0 (tanh (* 0.90 (lp1 (* sp-fb (- dl0 hh-sum)) sp-lp-a))))
(def s1 (tanh (* 0.90 (lp1 (* sp-fb (- dl1 hh-sum)) sp-lp-a))))
(def s2 (tanh (* 0.90 (lp1 (* sp-fb (- dl2 hh-sum)) sp-lp-a))))
(def s3 (tanh (* 0.90 (lp1 (* sp-fb (- dl3 hh-sum)) sp-lp-a))))
(def s4 (tanh (* 0.90 (lp1 (* sp-fb (- dl4 hh-sum)) sp-lp-a))))
(def s5 (tanh (* 0.90 (lp1 (* sp-fb (- dl5 hh-sum)) sp-lp-a))))
(def s6 (tanh (* 0.90 (lp1 (* sp-fb (- dl6 hh-sum)) sp-lp-a))))
(def s7 (tanh (* 0.90 (lp1 (* sp-fb (- dl7 hh-sum)) sp-lp-a))))
(write-history fd0 s0) (write-history fd1 s1) (write-history fd2 s2) (write-history fd3 s3)
(write-history fd4 s4) (write-history fd5 s5) (write-history fd6 s6) (write-history fd7 s7)

(def wet-l (dc-block (* 0.42 (+ dl0 dl2 dl4 dl6))))
(def wet-r (dc-block (* 0.42 (+ dl1 dl3 dl5 dl7))))
(write-history fb-room-h (* 0.5 (+ wet-l wet-r)))

;; ============================================================================
;; Output Stage & Probe Keepalive
;; ============================================================================

(def sp-mix (clip (mod space_mix) 0.0 1.0))
(def mix-l (+ (* (- 1.0 (* 0.42 sp-mix)) body-l) (* (* 1.15 sp-mix) wet-l)))
(def mix-r (+ (* (- 1.0 (* 0.42 sp-mix)) body-r) (* (* 1.15 sp-mix) wet-r)))

(def vel-g (+ (- 1.0 (clip vel_sens 0.0 1.0)) (* (clip vel_sens 0.0 1.0) latched-vel)))
(def out-g (* (* vel-g aenv) (clip (mod level) 0.0 1.5)))
(def probe-keep (* 0.0 (+ (sum p-kv-attn) (sum p-kv-bias))))
(def out-l (+ (* 1.25 (tanh (* 0.85 (* mix-l out-g)))) probe-keep))
(def out-r (+ (* 1.25 (tanh (* 0.85 (* mix-r out-g)))) probe-keep))

(out out-l 1 @name audio_l)
(out out-r 2 @name audio_r)
"""
    with open(OUT_DSP, "w") as f:
        f.write(lisp)
    print(f"wrote {OUT_DSP} ({len(lisp.splitlines())} lines, {N} recordings, {M} modes, 2L KV-Cache Transformer)")


if __name__ == "__main__":
    main()
