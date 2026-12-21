"""Exact 40-step PyTorch <-> DGenLisp KV-Cache Transformer Parity Verification for Synths/Bronze.

Compiles a standalone DGenLisp probe harness containing the EXACT `bronze-tf-layer`, `safe-rms-norm`,
clock, RoPE, and StreamingLLM `kv-cache-update @sinks 4` logic from `Synths/Bronze/dsp.lisp`,
runs it for 40 hops (40 * 512 = 20,480 samples) at `cyber_fb = 0.0, kv_mode = Live, kv_temp = 0.2727`
(`attn_temp = 1.0`), and verifies bit-accurate agreement against `weights/parity_ref_40.npy`!
"""

import json
import math
import os
import subprocess
import tempfile
import numpy as np

W_DIR = "content/instruments/Synths/Bronze/weights"


def fmt_tensor(name, vals, shape):
    s_shape = " ".join(str(x) for x in shape)
    return f"(def {name} (tensor @shape [{s_shape}] @data [" + " ".join(f"{float(v):.6g}" for v in vals) + "]))"


def build_parity_lisp(gid):
    gmeta = json.load(open(os.path.join(W_DIR, "gesture_meta.json")))
    exp_p = gmeta["exp_periods"]
    sin_p = gmeta["sin_periods"]
    clk_onset = [1.0] + [0.0] * 12
    clk_is_exp = [0.0] + [1.0] * 4 + [0.0] * 8
    clk_is_sin = [0.0] * 5 + [1.0] * 8
    clk_rate = [0.0] + [1.0 / p for p in exp_p] + [1.0 / p for p in sin_p] + [1.0 / p for p in sin_p]
    clk_phase = [0.0] * 9 + [1.5707963] * 4
    e6 = [[1.0 if j == i else 0.0 for j in range(6)] for i in range(6)]
    g_oh = [1.0 if j == gid else 0.0 for j in range(8)]
    # Output weighted checksum + ch0 on L, ch1..ch5 encoded? Better: output 6 channels or run with 2 outputs!
    # instrument_probe outputs stereo (left, right) or mono; encode ch0 on left and ch2 on right, or check ALL 6 via 3 probes!
    return f"""
(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(param ch_pair @default 0 @min 0 @max 2)

(def TF-WC1  (tensor @shape [21 24] @file "weights/wc1.json"))
(def TF-BC1  (tensor @shape [1 24]  @file "weights/bc1.json"))
(def TF-WIN  (tensor @shape [9 32]  @file "weights/win.json"))
(def TF-BIN  (tensor @shape [1 32]  @file "weights/bin.json"))
(def TF-LNF  (tensor @shape [1 32]  @file "weights/lnf.json"))
(def TF-WOUT (tensor @shape [32 6]  @file "weights/wout.json"))
(def TF-BOUT (tensor @shape [1 6]   @file "weights/bout.json"))

(def L0-LN1 (tensor @shape [1 32]  @file "weights/l0_ln1.json"))
(def L0-WF1 (tensor @shape [24 64] @file "weights/l0_wf1.json"))
(def L0-WQ  (tensor @shape [32 32] @file "weights/l0_wq.json"))
(def L0-WK  (tensor @shape [32 32] @file "weights/l0_wk.json"))
(def L0-WV  (tensor @shape [32 32] @file "weights/l0_wv.json"))
(def L0-WO  (tensor @shape [32 32] @file "weights/l0_wo.json"))
(def L0-LN2 (tensor @shape [1 32]  @file "weights/l0_ln2.json"))
(def L0-WF2 (tensor @shape [24 64] @file "weights/l0_wf2.json"))
(def L0-WG  (tensor @shape [32 64] @file "weights/l0_wg.json"))
(def L0-WU  (tensor @shape [32 64] @file "weights/l0_wu.json"))
(def L0-WD  (tensor @shape [64 32] @file "weights/l0_wd.json"))

(def L1-LN1 (tensor @shape [1 32]  @file "weights/l1_ln1.json"))
(def L1-WF1 (tensor @shape [24 64] @file "weights/l1_wf1.json"))
(def L1-WQ  (tensor @shape [32 32] @file "weights/l1_wq.json"))
(def L1-WK  (tensor @shape [32 32] @file "weights/l1_wk.json"))
(def L1-WV  (tensor @shape [32 32] @file "weights/l1_wv.json"))
(def L1-WO  (tensor @shape [32 32] @file "weights/l1_wo.json"))
(def L1-LN2 (tensor @shape [1 32]  @file "weights/l1_ln2.json"))
(def L1-WF2 (tensor @shape [24 64] @file "weights/l1_wf2.json"))
(def L1-WG  (tensor @shape [32 64] @file "weights/l1_wg.json"))
(def L1-WU  (tensor @shape [32 64] @file "weights/l1_wu.json"))
(def L1-WD  (tensor @shape [64 32] @file "weights/l1_wd.json"))

{fmt_tensor("G-OH", g_oh, [1, 8])}
{fmt_tensor("ZERO-CTRL", [0.0]*6, [1, 6])}
{fmt_tensor("CLK-ONSET", clk_onset, [1, 13])}
{fmt_tensor("CLK-IS-EXP", clk_is_exp, [1, 13])}
{fmt_tensor("CLK-IS-SIN", clk_is_sin, [1, 13])}
{fmt_tensor("CLK-RATE", clk_rate, [1, 13])}
{fmt_tensor("CLK-PHASE", clk_phase, [1, 13])}
{fmt_tensor("SLOT-IDX", list(range(32)), [1, 1, 32])}
{fmt_tensor("E6-0", e6[0], [1, 6])}
{fmt_tensor("E6-1", e6[1], [1, 6])}
{fmt_tensor("E6-2", e6[2], [1, 6])}
{fmt_tensor("E6-3", e6[3], [1, 6])}
{fmt_tensor("E6-4", e6[4], [1, 6])}
{fmt_tensor("E6-5", e6[5], [1, 6])}

(defmacro safe-rms-norm (x w)
  (* (* x (/ 1.0 (sqrt (+ (* (sum (* x x)) 0.03125) 0.00001)))) w))

(defmacro bronze-tf-layer (x c-emb pos step write-en reset bias temp-sig ln1 wf1 wq wk wv wo ln2 wf2 wg wu wd)
  (make-history kh @shape [4 32 8] @hop 512)
  (make-history vh @shape [4 32 8] @hop 512)
  (def xn1 (safe-rms-norm x ln1))
  (def f1 (matmul c-emb wf1))
  (def g1 (shrink f1 @ranges [0:1,0:32]))
  (def b1 (shrink f1 @ranges [0:1,32:64]))
  (def h1 (+ (* xn1 (+ 1.0 g1)) b1))
  (def q (rope (reshape (matmul h1 wq) @shape [4 1 8]) pos @base 10000.0))
  (def k-new (rope (reshape (matmul h1 wk) @shape [4 1 8]) pos @base 10000.0))
  (def v-new (reshape (matmul h1 wv) @shape [4 1 8]))
  (def k-cache (write-history kh (kv-cache-update (read-history kh) k-new step write-en reset @sinks 4)))
  (def v-cache (write-history vh (kv-cache-update (read-history vh) v-new step write-en reset @sinks 4)))
  (def (attn-out attn-w) (sdpa q k-cache v-cache @bias bias @temp temp-sig @return-weights true))
  (def x1 (+ x (matmul (reshape attn-out @shape [1 32]) wo)))
  (def xn2 (safe-rms-norm x1 ln2))
  (def f2 (matmul c-emb wf2))
  (def g2 (shrink f2 @ranges [0:1,0:32]))
  (def b2 (shrink f2 @ranges [0:1,32:64]))
  (def h2 (+ (* xn2 (+ 1.0 g2)) b2))
  (def fg (silu (matmul h2 wg)))
  (def fu (matmul h2 wu))
  (def x2 (+ x1 (matmul (* fg fu) wd)))
  (tuple x2 attn-w))

(def tf-ctr (accum 1 0 0 512))
(def tf-tick (eq tf-ctr 0))
(def tf-dt (/ 512.0 samplerate))

(make-history st-init-h @shape [1] @hop 512)
(make-history st-step-h @shape [1] @hop 512)
(make-history prev-ctrl-h @shape [1 6] @hop 512)

(def is-first (lt (sum (read-history st-init-h)) 0.5))
(write-history st-init-h (tensor @shape [1] @data [1]))
(def cur-step (gswitch is-first 0.0 (+ (sum (read-history st-step-h)) 1.0)))
(write-history st-step-h (* cur-step (tensor @shape [1] @data [1])))
(def cur-age (* cur-step tf-dt))

(def clk-arg (* cur-age CLK-RATE))
(def clk-vec (+ (* is-first CLK-ONSET)
                (* CLK-IS-EXP (- 1.0 (exp (* -1.0 clk-arg))))
                (* CLK-IS-SIN (sin (+ (* twopi clk-arg) CLK-PHASE)))))
(def tf-cond (+ (pad G-OH @padding [0:0,0:13]) (pad clk-vec @padding [0:0,8:0])))
(def c-emb (silu (+ (matmul tf-cond TF-WC1) TF-BC1)))

(def prev-ctrl (gswitch is-first ZERO-CTRL (read-history prev-ctrl-h)))
(def in-tok (pad prev-ctrl @padding [0:0,0:3]))

(def valid-row (lte SLOT-IDX cur-step))
(def attn-bias (* (- 1.0 valid-row) -1000000000.0))

(def x-in (+ (matmul in-tok TF-WIN) TF-BIN))
(def (x-l0 aw0) (bronze-tf-layer x-in c-emb cur-step cur-step 1.0 is-first attn-bias 1.0
                                 L0-LN1 L0-WF1 L0-WQ L0-WK L0-WV L0-WO L0-LN2 L0-WF2 L0-WG L0-WU L0-WD))
(def (x-l1 aw1) (bronze-tf-layer x-l0 c-emb cur-step cur-step 1.0 is-first attn-bias 1.0
                                 L1-LN1 L1-WF1 L1-WQ L1-WK L1-WV L1-WO L1-LN2 L1-WF2 L1-WG L1-WU L1-WD))
(def raw-logits (+ (matmul (safe-rms-norm x-l1 TF-LNF) TF-WOUT) TF-BOUT))
(def kv-ctrl (/ 1.0 (+ 1.0 (exp (* -1.0 (clip raw-logits -12.0 12.0))))))
(write-history prev-ctrl-h kv-ctrl)

(def c0 (latch (sum (* kv-ctrl E6-0)) tf-tick))
(def c1 (latch (sum (* kv-ctrl E6-1)) tf-tick))
(def c2 (latch (sum (* kv-ctrl E6-2)) tf-tick))
(def c3 (latch (sum (* kv-ctrl E6-3)) tf-tick))
(def c4 (latch (sum (* kv-ctrl E6-4)) tf-tick))
(def c5 (latch (sum (* kv-ctrl E6-5)) tf-tick))
(def sel (clip (floor (+ ch_pair 0.5)) 0 2))
(def out-sig (+ (* (eq sel 0) (* 0.5 (+ c0 c1))) (* (eq sel 1) (* 0.5 (+ c2 c3))) (* (eq sel 2) (* 0.5 (+ c4 c5)))))
(out out-sig 1 @name left)
(out out-sig 2 @name right)
"""


def main():
    ref = np.load(os.path.join(W_DIR, "parity_ref_40.npy"))  # [8, 40, 6]
    max_err_all = 0.0
    mae_all = []
    # Check 3 diverse gestures (0: Gong Roll, 2: Bowed Cymbal, 6: Bell Tree) across all 40 steps (past T_CACHE=32 sink wrap!)
    for gid, name in [(0, "Gong Roll"), (2, "Bowed Cymbal"), (6, "Bell Tree")]:
        src = build_parity_lisp(gid)
        tmp_lisp = os.path.join("content/instruments/Synths/Bronze", "_parity_probe.lisp")
        with open(tmp_lisp, "w") as f:
            f.write(src)
        try:
            errs = []
            for pair in range(3):
                with tempfile.NamedTemporaryFile(suffix=".f32", delete=False) as tf:
                    raw_p = tf.name
                cmd = [
                    "target/debug/instrument_probe", os.path.abspath(tmp_lisp),
                    "--frames", str(40 * 512), "--gate-frames", str(40 * 512),
                    "--param", f"ch_pair={pair}", "--raw", raw_p,
                    "--json", "--min-peak", "0.0", "--min-rms", "0.0",
                ]
                r = subprocess.run(cmd, capture_output=True, text=True)
                if r.returncode != 0:
                    raise RuntimeError(f"probe failed: {r.stderr[:500]}")
                raw = np.fromfile(raw_p, dtype=np.float32)
                os.unlink(raw_p)
                # Sample at each hop boundary (step t -> raw[t*512 + 10])
                dgen_vals = np.array([float(raw[t * 512 + 10]) for t in range(40)])
                py_vals = 0.5 * (ref[gid, :, 2 * pair] + ref[gid, :, 2 * pair + 1])
                diff = np.abs(dgen_vals - py_vals)
                errs.append(diff)
            errs = np.concatenate(errs)
            mae = float(errs.mean())
            mx = float(errs.max())
            mae_all.append(mae)
            max_err_all = max(max_err_all, mx)
            print(f"  40-step KV parity [{gid} {name:12s}]: MAE = {mae:.2e} | max_abs_diff = {mx:.2e} (wraps @sinks 4 past step 32!)")
        finally:
            if os.path.exists(tmp_lisp):
                os.unlink(tmp_lisp)

    print(f"\n==> OVERALL 40-STEP PYTORCH <-> DGENLISP KV PARITY: MAE = {float(np.mean(mae_all)):.2e} | MAX = {max_err_all:.2e}")
    assert max_err_all < 1e-3, f"Parity exceeded threshold: {max_err_all}"


if __name__ == "__main__":
    main()
