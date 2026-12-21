"""Verify 40-step PyTorch <-> DGenLisp StreamingLLM KV-Cache parity for Synths/Crucible.

Compiles a minimal DGenLisp harness that runs the EXACT Crucible 2-layer d=48 H=4 d_h=12
KV-cache transformer (including @sinks 4 wrap past step 32!) via target/debug/instrument_probe
and checks max_abs_diff against PyTorch CrucibleOvertoneKV.step_kv over 40 @hop 512 steps!
"""

import json
import math
import os
import subprocess
import tempfile

import numpy as np
import torch
import torch.nn.functional as F

import sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from train_kv_overtone import (
    COND_DIM, C_EMB, D_FF, D_HEAD, D_MODEL, DT, EXP_PERIODS, FB_DIM, HOP, IN_DIM,
    N_HEADS, N_REGIMES, N_SINKS, OUT_DIM, SIN_PERIODS, T_CACHE, CrucibleOvertoneKV, make_clock_vec,
)

PROBE = "target/debug/instrument_probe"
DATA_DIR = ".local/datasets/crucible_overtone"
W_DIR = os.path.abspath("content/instruments/Synths/Crucible/weights")


def build_parity_dsp(regime_id: int, sx: float, sy: float) -> str:
    half_d = D_HEAD // 2
    rope_inv = [10000.0 ** (-2.0 * i / D_HEAD) for i in range(half_d)]
    clk_onset = [1.0] + [0.0] * 12
    clk_is_exp = [0.0] + [1.0] * 4 + [0.0] * 8
    clk_is_sin = [0.0] * 5 + [1.0] * 8
    clk_rate = [0.0] + [1.0 / p for p in EXP_PERIODS] + [1.0 / p for p in SIN_PERIODS] + [1.0 / p for p in SIN_PERIODS]
    clk_phase = [0.0] * 9 + [1.5707963] * 4
    reg_oh = [1.0 if i == regime_id else 0.0 for i in range(N_REGIMES)]
    slot_idx = list(range(T_CACHE))
    e_s0 = [1.0 if i == 0 else 0.0 for i in range(OUT_DIM)]
    e_s8 = [1.0 if i == 8 else 0.0 for i in range(OUT_DIM)]
    e_rt = [1.0 if i == 16 else 0.0 for i in range(OUT_DIM)]
    e_bl = [1.0 if i == 23 else 0.0 for i in range(OUT_DIM)]
    inv_d = 1.0 / D_MODEL
    inv_sq = 1.0 / math.sqrt(D_HEAD)

    def ft(name, vals, shape):
        ss = " ".join(str(x) for x in shape)
        vv = " ".join(f"{float(v):.8g}" for v in vals)
        return f"(def {name} (tensor @shape [{ss}] @data [{vv}]))"

    return f"""
(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))

(def TF-WC1  (tensor @shape [{COND_DIM} {C_EMB}]    @file "{W_DIR}/wc1.json"))
(def TF-BC1  (tensor @shape [1 {C_EMB}]             @file "{W_DIR}/bc1.json"))
(def TF-WIN  (tensor @shape [{IN_DIM} {D_MODEL}]    @file "{W_DIR}/win.json"))
(def TF-BIN  (tensor @shape [1 {D_MODEL}]           @file "{W_DIR}/bin.json"))
(def TF-LNF  (tensor @shape [1 {D_MODEL}]           @file "{W_DIR}/lnf.json"))
(def TF-WOUT (tensor @shape [{D_MODEL} {OUT_DIM}]   @file "{W_DIR}/wout.json"))
(def TF-BOUT (tensor @shape [1 {OUT_DIM}]           @file "{W_DIR}/bout.json"))

(def L0-LN1  (tensor @shape [1 {D_MODEL}]           @file "{W_DIR}/l0_ln1.json"))
(def L0-WF1  (tensor @shape [{C_EMB} {2 * D_MODEL}] @file "{W_DIR}/l0_wf1.json"))
(def L0-WQ   (tensor @shape [{D_MODEL} {D_MODEL}]   @file "{W_DIR}/l0_wq.json"))
(def L0-WK   (tensor @shape [{D_MODEL} {D_MODEL}]   @file "{W_DIR}/l0_wk.json"))
(def L0-WV   (tensor @shape [{D_MODEL} {D_MODEL}]   @file "{W_DIR}/l0_wv.json"))
(def L0-WO   (tensor @shape [{D_MODEL} {D_MODEL}]   @file "{W_DIR}/l0_wo.json"))
(def L0-LN2  (tensor @shape [1 {D_MODEL}]           @file "{W_DIR}/l0_ln2.json"))
(def L0-WF2  (tensor @shape [{C_EMB} {2 * D_MODEL}] @file "{W_DIR}/l0_wf2.json"))
(def L0-WG   (tensor @shape [{D_MODEL} {D_FF}]      @file "{W_DIR}/l0_wg.json"))
(def L0-WU   (tensor @shape [{D_MODEL} {D_FF}]      @file "{W_DIR}/l0_wu.json"))
(def L0-WD   (tensor @shape [{D_FF} {D_MODEL}]      @file "{W_DIR}/l0_wd.json"))

(def L1-LN1  (tensor @shape [1 {D_MODEL}]           @file "{W_DIR}/l1_ln1.json"))
(def L1-WF1  (tensor @shape [{C_EMB} {2 * D_MODEL}] @file "{W_DIR}/l1_wf1.json"))
(def L1-WQ   (tensor @shape [{D_MODEL} {D_MODEL}]   @file "{W_DIR}/l1_wq.json"))
(def L1-WK   (tensor @shape [{D_MODEL} {D_MODEL}]   @file "{W_DIR}/l1_wk.json"))
(def L1-WV   (tensor @shape [{D_MODEL} {D_MODEL}]   @file "{W_DIR}/l1_wv.json"))
(def L1-WO   (tensor @shape [{D_MODEL} {D_MODEL}]   @file "{W_DIR}/l1_wo.json"))
(def L1-LN2  (tensor @shape [1 {D_MODEL}]           @file "{W_DIR}/l1_ln2.json"))
(def L1-WF2  (tensor @shape [{C_EMB} {2 * D_MODEL}] @file "{W_DIR}/l1_wf2.json"))
(def L1-WG   (tensor @shape [{D_MODEL} {D_FF}]      @file "{W_DIR}/l1_wg.json"))
(def L1-WU   (tensor @shape [{D_MODEL} {D_FF}]      @file "{W_DIR}/l1_wu.json"))
(def L1-WD   (tensor @shape [{D_FF} {D_MODEL}]      @file "{W_DIR}/l1_wd.json"))

{ft("ROPE-INV", rope_inv, [1, 1, half_d])}
{ft("SLOT-IDX", slot_idx, [1, 1, T_CACHE])}
{ft("REG-OH", reg_oh, [1, N_REGIMES])}
{ft("SXY-VEC", [sx, sy], [1, 2])}
{ft("CLK-ONSET", clk_onset, [1, 13])}
{ft("CLK-IS-EXP", clk_is_exp, [1, 13])}
{ft("CLK-IS-SIN", clk_is_sin, [1, 13])}
{ft("CLK-RATE", clk_rate, [1, 13])}
{ft("CLK-PHASE", clk_phase, [1, 13])}
{ft("ZERO-OUT", [0.0] * OUT_DIM, [1, OUT_DIM])}
{ft("E-S0", e_s0, [1, OUT_DIM])}
{ft("E-S8", e_s8, [1, OUT_DIM])}
{ft("E-RT", e_rt, [1, OUT_DIM])}
{ft("E-BL", e_bl, [1, OUT_DIM])}

(defmacro safe-rms-norm (x w)
  (* (* x (/ 1.0 (sqrt (+ (* (sum (* x x)) {inv_d:.12f}) 0.00001)))) w))

(defmacro split-rope (t pos)
  (def t0 (shrink t @ranges [0:{N_HEADS},0:1,0:{half_d}]))
  (def t1 (shrink t @ranges [0:{N_HEADS},0:1,{half_d}:{D_HEAD}]))
  (def ang (* pos ROPE-INV))
  (def rc (cos ang))
  (def rs (sin ang))
  (def r0 (- (* t0 rc) (* t1 rs)))
  (def r1 (+ (* t0 rs) (* t1 rc)))
  (+ (pad r0 @padding [0:0,0:0,0:{half_d}]) (pad r1 @padding [0:0,0:0,{half_d}:0])))

(defmacro tf-layer (x c-emb pos-i onset-f attn-bias ln1 wf1 wq wk wv wo ln2 wf2 wg wu wd)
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
  (def k-cache (write-history kh (kv-cache-update (read-history kh) k-new pos-i 1.0 onset-f @sinks {N_SINKS})))
  (def v-cache (write-history vh (kv-cache-update (read-history vh) v-new pos-i 1.0 onset-f @sinks {N_SINKS})))
  (def (attn-out attn-w) (sdpa q k-cache v-cache @bias attn-bias @temp 1.0 @return-weights true))
  (def x1 (+ x (matmul (reshape attn-out @shape [1 {D_MODEL}]) wo)))
  (def xn2 (safe-rms-norm x1 ln2))
  (def f2 (matmul c-emb wf2))
  (def g2 (shrink f2 @ranges [0:1,0:{D_MODEL}]))
  (def b2 (shrink f2 @ranges [0:1,{D_MODEL}:{2 * D_MODEL}]))
  (def h2 (+ (* xn2 (+ 1.0 g2)) b2))
  (+ x1 (matmul (* (silu (matmul h2 wg)) (matmul h2 wu)) wd)))

(def tf-ctr (accum 1 0 0 512))
(def tf-tick (eq tf-ctr 0))
(make-history st-step-h @shape [1] @hop 512)
(make-history prev-out-h @shape [1 {OUT_DIM}] @hop 512)
(def cur-step (sum (read-history st-step-h)))
(def tf-onset (lt cur-step 0.5))
(write-history st-step-h (* (+ cur-step 1.0) (tensor @shape [1] @data [1])))

(def cur-age (* cur-step (/ 512.0 samplerate)))
(def clk-arg (* cur-age CLK-RATE))
(def clk-vec (+ (* tf-onset CLK-ONSET)
                (* CLK-IS-EXP (- 1.0 (exp (* -1.0 clk-arg))))
                (* CLK-IS-SIN (sin (+ (* twopi clk-arg) CLK-PHASE)))))
(def tf-cond (+ (pad REG-OH @padding [0:0,0:15])
                (pad SXY-VEC @padding [0:0,8:13])
                (pad clk-vec @padding [0:0,10:0])))
(def c-emb (silu (+ (matmul tf-cond TF-WC1) TF-BC1)))
(def prev-out (gswitch tf-onset ZERO-OUT (read-history prev-out-h)))
(def in-tok (pad prev-out @padding [0:0,0:3]))
(def valid-row (lte SLOT-IDX cur-step))
(def attn-bias (* (- 1.0 valid-row) -1000000000.0))

(def x0 (+ (matmul in-tok TF-WIN) TF-BIN))
(def x1 (tf-layer x0 c-emb cur-step tf-onset attn-bias L0-LN1 L0-WF1 L0-WQ L0-WK L0-WV L0-WO L0-LN2 L0-WF2 L0-WG L0-WU L0-WD))
(def x2 (tf-layer x1 c-emb cur-step tf-onset attn-bias L1-LN1 L1-WF1 L1-WQ L1-WK L1-WV L1-WO L1-LN2 L1-WF2 L1-WG L1-WU L1-WD))
(def kv-out (/ 1.0 (+ 1.0 (exp (* -1.0 (clip (+ (matmul (safe-rms-norm x2 TF-LNF) TF-WOUT) TF-BOUT) -12.0 12.0))))))
(write-history prev-out-h kv-out)

;; Pack 4 distinct channels across 4 consecutive samples inside each 512-sample hop!
(def y0 (latch (sum (* kv-out E-S0)) tf-tick))
(def y1 (latch (sum (* kv-out E-S8)) tf-tick))
(def y2 (latch (sum (* kv-out E-RT)) tf-tick))
(def y3 (latch (sum (* kv-out E-BL)) tf-tick))
(def sig (gswitch (eq tf-ctr 0) y0 (gswitch (eq tf-ctr 1) y1 (gswitch (eq tf-ctr 2) y2 y3))))
(out sig 1 @name left)
(out sig 2 @name right)
"""


def main():
    model = CrucibleOvertoneKV().eval()
    model.load_state_dict(torch.load(os.path.join(DATA_DIR, "crucible_kv.pt"), map_location="cpu", weights_only=True))
    sxy_meta = json.load(open("content/instruments/Synths/Crucible/data/solid_xy.json"))

    n_steps = 40
    tests = [
        (0, 1, "Strike Bloom / Tam-Tam"),
        (2, 2, "Bowed Halo / Cymbal"),
        (4, 7, "Edge Scrape / Anvil"),
    ]
    all_diffs = []
    for rid, sid, label in tests:
        sx, sy = sxy_meta["solids"][sid]["xy"]
        with tempfile.NamedTemporaryFile(suffix=".lisp", mode="w", delete=False) as tf_src:
            tf_src.write(build_parity_dsp(rid, sx, sy))
            src_path = os.path.abspath(tf_src.name)
        with tempfile.NamedTemporaryFile(suffix=".f32", delete=False) as tf_raw:
            raw_path = os.path.abspath(tf_raw.name)
        try:
            cmd = [PROBE, src_path, "--frames", str(n_steps * int(HOP)), "--raw", raw_path, "--min-peak", "0.0", "--min-rms", "0.0"]
            subprocess.run(cmd, capture_output=True, text=True, check=True)
            raw = np.fromfile(raw_path, dtype=np.float32)
        finally:
            os.unlink(src_path)
            os.unlink(raw_path)

        dgen_4 = np.stack([raw[t * int(HOP): t * int(HOP) + 4] for t in range(n_steps)], axis=0)

        with torch.no_grad():
            prev = torch.zeros(1, OUT_DIM)
            zfb = torch.zeros(1, FB_DIM)
            st = tuple(torch.zeros(1, N_HEADS, T_CACHE, D_HEAD) for _ in range(4))
            pt_4 = []
            for t in range(n_steps):
                age = torch.tensor([t * DT])
                ons = torch.tensor([1.0 if t == 0 else 0.0])
                clk = make_clock_vec(age, ons)
                r_oh = F.one_hot(torch.tensor([rid]), N_REGIMES).float()
                sxy_t = torch.tensor([[sx, sy]], dtype=torch.float32)
                cond = torch.cat([r_oh, sxy_t, clk], dim=-1)
                ot, st, _ = model.step_kv(torch.cat([prev, zfb], dim=-1), cond, t, st)
                pt_4.append([float(ot[0, 0]), float(ot[0, 8]), float(ot[0, 16]), float(ot[0, 23])])
                prev = ot
            pt_4 = np.array(pt_4, dtype=np.float64)

        diff = np.abs(dgen_4.astype(np.float64) - pt_4)
        all_diffs.append(diff)
        print(f"  40-step KV parity [{label:24s}]: MAE = {diff.mean():.2e} | max_abs_diff = {diff.max():.2e}")

    cat = np.concatenate(all_diffs, axis=0)
    print(f"\n==> CRUCIBLE 40-STEP PYTORCH <-> DGENLISP KV PARITY: MAE = {cat.mean():.2e} | MAX = {cat.max():.2e}")
    assert cat.max() < 1e-4, f"Parity exceeded 1e-4: {cat.max()}"


if __name__ == "__main__":
    main()
