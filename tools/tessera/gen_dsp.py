#!/usr/bin/env python3
"""Generate content/instruments/Synths/Tessera/dsp.lisp from tessera_core's constants and the
analysed sound list, so the instrument's tables can never drift from training/analysis.

Tessera v2 DSP architecture:
  - Exact 3-layer FiLM-conditioned StreamingLLM Causal Transformer (d=128, 4 heads x 32,
    SwiGLU d_ff=256, T=48 with 4 pinned Attack Sinks + 44 rolling slots, 265-dim tokens).
  - Clean hop->audio transition: single-latch + audio-rate asymmetric 1-pole smoothing
    (0.5 ms attack / 4.2 ms release) and pure audio-rate phase unwrap/ramp, eliminating the
    nested @hop 256 counter hazard that previously chopped every hop to zero.
  - Closed-form StreamingLLM valid mask & slot-age (eliminates kvpos-h nested counter bug
    so Recall < 0 and Recall > 0 both work with full accuracy).
  - Full Mnemosyne-class Playable KV-Cache Performance Engine:
      Note Reset / Phrase Carry, Freeze (locks both KV cache & note clock while keeping
      Position/Wander scrubbable), Focus, Recall, Scatter (0=FM wave .. 1=4-head S&H glitch),
      KV Rate (Hz), interactive 6-point GRAIN SHAPE curve editor (with live grain_phase
      playhead), live KV Attention + KV Bias overlay probes, Evolve + EV Rate, Speed
      (including reverse < 0), Position, Wander, live partial Stretch, Stereo Width
      dispersion, and Soft-Knee Neural AGC + musical loudness calibration."""
import argparse
import json
import math
import os
import sys

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tessera_core as tc  # noqa: E402


def fmt(arr, per_line=16, prec=6):
    arr = np.asarray(arr, dtype=np.float64).ravel()
    out = []
    for i in range(0, len(arr), per_line):
        out.append("  " + " ".join(f"{v:.{prec}g}" for v in arr[i:i + per_line]))
    return "\n".join(out)


def tensor(name, arr, shape):
    return f"(def {name} (tensor @shape [{' '.join(str(s) for s in shape)}] @data [\n{fmt(arr)}]))"


def slice_pad(expr, start, width):
    return f"(pad {expr} @padding [0:0,{start}:{tc.TOKEN_DIM - start - width}])"


def side_w(name, lf, n):
    """Linear-interpolation weights [8, n] from the 8 stereo bands to n components at log2-freq lf."""
    sc = (tc.N_SIDE - 1) / (math.log2(tc.SIDE_FC[-1]) - math.log2(tc.SIDE_FC[0]))
    return (f"(def {name} (relu (- 1.0 (abs (- (expand (clip (* (- {lf} {math.log2(tc.SIDE_FC[0]):.9f}) {sc:.9f}) 0.0 {tc.N_SIDE - 1}.0) @shape [{tc.N_SIDE} {n}])\n"
            f"                                   (expand SIDE-BINS @shape [{tc.N_SIDE} {n}]))))))")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--meta", default=".local/research/tessera/meta.json")
    ap.add_argument("--out", default="content/instruments/Synths/Tessera/dsp.lisp")
    a = ap.parse_args()
    meta = json.load(open(a.meta))
    sounds = meta["sounds"]
    NS = len(sounds)
    note_names = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"]

    def label(s):
        m = int(round(s["midi"]))
        return f'{s["title"].replace(".wav", "").replace(chr(34), chr(39))} ({note_names[m % 12]}{m // 12 - 1})'

    names = [label(s) for s in sounds]
    B = np.array([s["B"] for s in sounds])
    LOGF0 = np.log(np.array([s["f0"] for s in sounds]))
    COND = NS + tc.N_SCALARS
    D = tc.D_MODEL
    F_ = tc.D_FF
    E = tc.COND_EMB_DIM
    TD = tc.TOKEN_DIM
    phase_keep = np.ones(TD)
    phase_keep[tc.I_COS] = 0.0
    phase_keep[tc.I_SIN] = 0.0

    # Conditioning scalar layout (train.cond_scalars): onset, 4 exp ages, 8 x (sin, cos)
    NSC = tc.N_SCALARS
    age_rate = np.zeros(NSC)
    age_phase = np.zeros(NSC)
    age_is_exp = np.zeros(NSC)
    age_is_sin = np.zeros(NSC)
    onset_sel = np.zeros(NSC)
    onset_sel[0] = 1.0
    for j, tau in enumerate(tc.AGE_TAUS):
        age_rate[1 + j] = 1.0 / tau
        age_is_exp[1 + j] = 1.0
    for j, P in enumerate(tc.FOURIER_PERIODS):
        for q in range(2):
            c = 5 + 2 * j + q
            age_rate[c] = 1.0 / P
            age_is_sin[c] = 1.0
            age_phase[c] = 0.5 * math.pi * q  # cos = sin(x + pi/2)

    k_lo = np.arange(1, tc.N_LOW + 1)
    k_up = np.arange(tc.N_LOW + 1, tc.K_RENDER + 1)
    S_nz = tc.interp_weights(tc.side_pos(tc.BAND_FC), tc.N_SIDE).T  # [8, 16]
    sil = tc.silence_token()
    log2 = math.log(2.0)
    up_scale = (tc.N_UP - 1) / (math.log2(tc.UP_HI) - math.log2(tc.UP_LO))
    band_lt800 = np.log(tc.BAND_FC / 800.0)
    opts = " ".join(f'"{n}"' for n in names)

    # Extra stereo width dispersion pattern (fundamental k=1 locked to 0.0 for mono-tight bass!)
    disp_lo = np.array([0.0] + [((-1.0 if k % 2 else 1.0) * min(1.0, 0.25 + 0.06 * k)) for k in range(1, tc.N_LOW)])
    disp_up = np.array([(-1.0 if k % 2 else 1.0) for k in range(tc.K_RENDER - tc.N_LOW)])
    free_spread = np.linspace(-0.7, 1.0, tc.N_FREE)

    layer_weights = []
    for i in range(tc.N_LAYERS):
        p = f"l{i}"
        layer_weights.append(f""";; layer {i}
(def {p}-ln1 (tensor @shape [{D}] @file "weights/{p}_ln1.json"))
(def {p}-wfilm1 (tensor @shape [{E} {2 * D}] @file "weights/{p}_wfilm1.json"))
(def {p}-wq (tensor @shape [{D} {D}] @file "weights/{p}_wq.json"))
(def {p}-wk (tensor @shape [{D} {D}] @file "weights/{p}_wk.json"))
(def {p}-wv (tensor @shape [{D} {D}] @file "weights/{p}_wv.json"))
(def {p}-wo (tensor @shape [{D} {D}] @file "weights/{p}_wo.json"))
(def {p}-ln2 (tensor @shape [{D}] @file "weights/{p}_ln2.json"))
(def {p}-wfilm2 (tensor @shape [{E} {2 * D}] @file "weights/{p}_wfilm2.json"))
(def {p}-wgate (tensor @shape [{D} {F_}] @file "weights/{p}_wgate.json"))
(def {p}-wup (tensor @shape [{D} {F_}] @file "weights/{p}_wup.json"))
(def {p}-wdown (tensor @shape [{F_} {D}] @file "weights/{p}_wdown.json"))""")

    layer_calls = []
    prev = "x0"
    for i in range(tc.N_LAYERS):
        p = f"l{i}"
        layer_calls.append(
            f"(def (x{i + 1} aw{i} ao{i}) (tessera-layer {prev} c-emb cur-pos cur-step write-en cache-reset attn-bias h-temp\n"
            f"  {p}-ln1 {p}-wfilm1 {p}-wq {p}-wk {p}-wv {p}-wo {p}-ln2 {p}-wfilm2 {p}-wgate {p}-wup {p}-wdown))")
        prev = f"x{i + 1}"
    last = tc.N_LAYERS - 1

    sl = tc
    lisp = f""";; Tessera — Phase-Coherent Neural Resynthesis Transformer with Live Playable KV Cache.
;;
;; Architecture:
;;   - {tc.N_LAYERS}-layer FiLM-conditioned causal transformer (d_model={D}, {tc.N_HEADS} heads of {tc.HEAD_DIM}, SwiGLU {F_},
;;     StreamingLLM KV cache: 4 pinned Attack Sinks + 44 rolling slots) emitting a {TD}-dim
;;     phase-coherent neural-acoustic token every 256 samples (5.805 ms @ 44.1 kHz).
;;   - Trained on {NS} CarsonBeats sounds (Sub Basses, 808s, Reeces, Rhodes, Wurlis, Guitars,
;;     Sitars, Bells, Kalimbas, Mallets, Leads, Plucks, Pads).
;;   - Live StreamingLLM KV-Cache Performance Deck:
;;       Note Reset / Phrase Carry, Freeze (locks KV cache + note clock), Focus, Recall,
;;       Scatter (0=FM wave .. 1=4-head Stepped S&H Glitch), KV Rate (Hz),
;;       Speed (-1x reverse .. 2.5x), Position, Wander, Evolve & EV Rate.
;;   - Dual Stereo Neural Modular Filters + 5-Slot Mod Matrix:
;;       Two independent Cytomic ZDF SVFs (LP/BP/HP/Notch) in Serial or Parallel routing,
;;       a dedicated 4-stage Filter ADSR, and a 5-slot modular patch matrix routing Layer 3's
;;       4 attention heads, 5 generated acoustic curves (Harmonics, Air/Noise, Inharmonics,
;;       Stereo, Pitch Dev), Filter Env, or Amp Env to F1/F2 Cutoff (±7.5 oct), Res, Drive,
;;       Bright, Stretch, Pitch (±12 st), or Amp.
;;   - Audio-rate synthesis: 64 phase-coherent harmonics + 64 upper harmonics + 8 inharmonic free
;;     partials + 16-band stereo RBJ noise bank + live partial Stretch + Soft-Knee Neural AGC.
;;
;; GENERATED by tools/tessera/gen_dsp.py — edit the generator, not this file.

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
;; Musical Parameters (centered defaults = authentic trained resynthesis)
;; ============================================================================

;; Sound & Cross-Timbral Morph ({NS} CarsonBeats sounds)
(param sound_a @group sound @default 47 @options [{opts}])
(param sound_b @group sound @default 73 @options [{opts}])
(param morph @group sound @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param tune @group sound @default 0.0 @min -24.0 @max 24.0 @unit st @mod true @mod-mode additive @mod-depth-min -12.0 @mod-depth-max 12.0 @mod-unit st)
(param bright @group sound @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; Live StreamingLLM KV-Cache Performance Deck
(param memory_mode @group memory @default 0 @options ["Note Reset" "Phrase Carry"])
(param freeze @group memory @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param focus @group memory @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param recall @group memory @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param scatter @group memory @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param rate @group memory @default 4.0 @min 0.2 @max 35.0 @unit Hz @mod true @mod-mode additive @mod-depth-min -12.0 @mod-depth-max 20.0 @mod-unit Hz)
(param evolve @group memory @default 1.0 @min 0.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param ev_rate @group memory @default 4.0 @min 0.3 @max 14.0 @unit Hz @mod true @mod-mode additive @mod-depth-min -6.0 @mod-depth-max 10.0 @mod-unit Hz)
(param warp @group memory @default 1.0 @min 0.25 @max 4.0 @unit x @mod true @mod-mode additive @mod-depth-min -2.0 @mod-depth-max 2.0)

;; Timeline (Note-Age Clock — forward, reverse, scrub, wander)
(param speed @group timeline @default 1.0 @min -1.0 @max 2.5 @unit x @mod true @mod-mode additive @mod-depth-min -1.5 @mod-depth-max 1.5)
(param position @group timeline @default 0.0 @min 0.0 @max 6.0 @unit s @mod true @mod-mode additive @mod-depth-min -3.0 @mod-depth-max 3.0 @mod-unit s)
(param wander @group timeline @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; Dual Stereo ZDF Filters + Routing + Filter ADSR
(param f1_mode @group filter @default 0 @options ["LP" "BP" "HP" "Notch"])
(param f1_cutoff @group filter @default 20000.0 @min 20.0 @max 20000.0 @unit Hz @mod true @mod-mode additive @mod-depth-min -10000.0 @mod-depth-max 10000.0 @mod-unit Hz)
(param f1_res @group filter @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param f2_mode @group filter @default 2 @options ["LP" "BP" "HP" "Notch"])
(param f2_cutoff @group filter @default 20.0 @min 20.0 @max 20000.0 @unit Hz @mod true @mod-mode additive @mod-depth-min -10000.0 @mod-depth-max 10000.0 @mod-unit Hz)
(param f2_res @group filter @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param route @group filter @default 0 @options ["Serial" "Parallel"])
(param keytrack @group filter @default 0.0 @min 0.0 @max 1.0)
(param env_attack_ms @group filter @default 5.0 @min 1.0 @max 5000.0 @unit ms @mod true @mod-mode additive @mod-depth-min -1000.0 @mod-depth-max 2000.0 @mod-unit ms)
(param env_decay_ms @group filter @default 350.0 @min 1.0 @max 5000.0 @unit ms @mod true @mod-mode additive @mod-depth-min -1000.0 @mod-depth-max 2000.0 @mod-unit ms)
(param env_sustain @group filter @default 0.25 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param env_release_ms @group filter @default 350.0 @min 1.0 @max 10000.0 @unit ms @mod true @mod-mode additive @mod-depth-min -1000.0 @mod-depth-max 2000.0 @mod-unit ms)

;; 5-Slot Neural Modular Patch Matrix (Transformer Heads + Generated Synth Curves + Envelopes -> Any Dest)
(param m1_src @group matrix @default 10 @options ["Off" "Head 1" "Head 2" "Head 3" "Head 4" "Harmonics" "Air" "Inharm" "Stereo" "Pitch" "Filter Env" "Amp Env"])
(param m1_dst @group matrix @default 0 @options ["F1 Cut" "F1 Res" "F2 Cut" "F2 Res" "F1+F2 Cut" "F1-F2 Cut" "Drive" "Bright" "Stretch" "Pitch" "Amp"])
(param m1_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m2_src @group matrix @default 1 @options ["Off" "Head 1" "Head 2" "Head 3" "Head 4" "Harmonics" "Air" "Inharm" "Stereo" "Pitch" "Filter Env" "Amp Env"])
(param m2_dst @group matrix @default 0 @options ["F1 Cut" "F1 Res" "F2 Cut" "F2 Res" "F1+F2 Cut" "F1-F2 Cut" "Drive" "Bright" "Stretch" "Pitch" "Amp"])
(param m2_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m3_src @group matrix @default 2 @options ["Off" "Head 1" "Head 2" "Head 3" "Head 4" "Harmonics" "Air" "Inharm" "Stereo" "Pitch" "Filter Env" "Amp Env"])
(param m3_dst @group matrix @default 2 @options ["F1 Cut" "F1 Res" "F2 Cut" "F2 Res" "F1+F2 Cut" "F1-F2 Cut" "Drive" "Bright" "Stretch" "Pitch" "Amp"])
(param m3_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m4_src @group matrix @default 6 @options ["Off" "Head 1" "Head 2" "Head 3" "Head 4" "Harmonics" "Air" "Inharm" "Stereo" "Pitch" "Filter Env" "Amp Env"])
(param m4_dst @group matrix @default 1 @options ["F1 Cut" "F1 Res" "F2 Cut" "F2 Res" "F1+F2 Cut" "F1-F2 Cut" "Drive" "Bright" "Stretch" "Pitch" "Amp"])
(param m4_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param m5_src @group matrix @default 9 @options ["Off" "Head 1" "Head 2" "Head 3" "Head 4" "Harmonics" "Air" "Inharm" "Stereo" "Pitch" "Filter Env" "Amp Env"])
(param m5_dst @group matrix @default 6 @options ["F1 Cut" "F1 Res" "F2 Cut" "F2 Res" "F1+F2 Cut" "F1-F2 Cut" "Drive" "Bright" "Stretch" "Pitch" "Amp"])
(param m5_amt @group matrix @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; Tone, Physics & Output Stage
(param noise_amt @group tone @default 1.0 @min 0.0 @max 2.5 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.5)
(param stretch @group tone @default 0.0 @min -0.5 @max 1.5 @mod true @mod-mode additive @mod-depth-min -0.5 @mod-depth-max 1.5)
(param width @group tone @default 1.0 @min 0.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param vel_sens @group tone @default 0.55 @min 0.0 @max 1.0)
(param level @group tone @default 0.95 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -0.95 @mod-depth-max 0.55)

;; Amplitude ADSR Envelope (ms; default A=1ms S=1.0 preserves trained transients untouched)
(param amp_attack_ms @group env @default 1.0 @min 1.0 @max 5000.0 @unit ms @mod true @mod-mode additive @mod-depth-min -1000.0 @mod-depth-max 2000.0 @mod-unit ms)
(param amp_decay_ms @group env @default 300.0 @min 1.0 @max 5000.0 @unit ms @mod true @mod-mode additive @mod-depth-min -1000.0 @mod-depth-max 2000.0 @mod-unit ms)
(param amp_sustain @group env @default 1.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param amp_release_ms @group env @default 350.0 @min 1.0 @max 10000.0 @unit ms @mod true @mod-mode additive @mod-depth-min -1000.0 @mod-depth-max 2000.0 @mod-unit ms)

;; ============================================================================
;; Trained weights (row-major y = x @ W + b, exported by tools/tessera/train.py)
;; ============================================================================

(def w-c1 (tensor @shape [{COND} {E}] @file "weights/w_c1.json"))
(def b-c1 (tensor @shape [1 {E}] @file "weights/b_c1.json"))
(def w-prev (tensor @shape [{TD} {D}] @file "weights/w_prev.json"))
(def w-cin (tensor @shape [{E} {D}] @file "weights/w_cin.json"))
(def b-in (tensor @shape [1 {D}] @file "weights/b_in.json"))
{chr(10).join(layer_weights)}
(def ln-f (tensor @shape [{D}] @file "weights/ln_f.json"))
(def w-out (tensor @shape [{D} {TD}] @file "weights/w_out.json"))
(def b-out (tensor @shape [1 {TD}] @file "weights/b_out.json"))

;; ============================================================================
;; Constant tables (from tools/tessera/tessera_core.py)
;; ============================================================================

{tensor("SILENCE-TOK", sil, [1, TD])}
{tensor("PHASE-KEEP", phase_keep, [1, TD])}
{tensor("SINK-MASK", [1.0] * 4 + [0.0] * 44, [1, 1, 48])}
{tensor("SLOT-IDX", np.arange(48), [1, 1, 48])}
(def HEAD-OFF (tensor @shape [4 1 1] @data [0.0 0.27 0.61 0.89]))
(def HEAD-HASH (tensor @shape [4 1 1] @data [12.9898 78.233 39.346 93.719]))
(def HEAD-SEED (tensor @shape [4 1 1] @data [0.13 1.71 3.29 5.47]))
{tensor("SINK-COL", [1.0] * 4 + [0.0] * 44, [48, 1])}
{tensor("ALT32-COL", [(1.0 if i % 2 == 0 else -1.0) / math.sqrt(tc.HEAD_DIM) for i in range(tc.HEAD_DIM)], [tc.HEAD_DIM, 1])}
(def CV-SUB-W (tensor @shape [1 9] @data [0.72 0.72 0.72 0.72 1.0 1.0 1.0 0.72 0.72]))
(def CV-GAIN-W (tensor @shape [1 9] @data [1.8 1.8 1.8 1.8 4.5 4.5 4.5 1.8 1.8]))
(def CV-INIT-A (tensor @shape [1 9] @data [0.4 0.4 0.4 0.4 0.0 0.0 0.0 0.4 0.4]))
(def CV-INIT-B (tensor @shape [1 9] @data [0.0 0.0 0.0 0.0 -1.05 -1.05 -1.10 0.0 0.0]))
(def CV-ZERO (tensor @shape [1 9] @data [0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0 0.0]))
{tensor("SOUND-IDX", np.arange(NS), [1, NS])}
{tensor("SOUND-B", B, [1, NS])}
{tensor("SOUND-LOGF0", LOGF0, [1, NS])}
{tensor("AGE-RATE", age_rate, [1, tc.N_SCALARS])}
{tensor("AGE-PHASE", age_phase, [1, tc.N_SCALARS])}
{tensor("AGE-IS-EXP", age_is_exp, [1, tc.N_SCALARS])}
{tensor("AGE-IS-SIN", age_is_sin, [1, tc.N_SCALARS])}
{tensor("COND-ONSET", onset_sel, [1, tc.N_SCALARS])}
{tensor("HARM-K-LO", k_lo, [1, tc.N_LOW])}
{tensor("HARM-K-UP", k_up, [1, tc.K_RENDER - tc.N_LOW])}
{tensor("SIGN-LO", tc.HARM_SIGN[:tc.N_LOW], [1, tc.N_LOW])}
{tensor("SIGN-UP", tc.HARM_SIGN[tc.N_LOW:tc.K_RENDER], [1, tc.K_RENDER - tc.N_LOW])}
{tensor("DISP-LO", disp_lo, [1, tc.N_LOW])}
{tensor("DISP-UP", disp_up, [1, tc.K_RENDER - tc.N_LOW])}
{tensor("SIGN-FREE", tc.FREE_SIGN, [1, tc.N_FREE])}
{tensor("FREE-SPREAD", free_spread, [1, tc.N_FREE])}
{tensor("UP-PHASE", tc.UP_PHASE[tc.N_LOW:tc.K_RENDER], [1, tc.K_RENDER - tc.N_LOW])}
{tensor("FREE-PHASE", tc.FREE_PHASE, [1, tc.N_FREE])}
{tensor("UP-BINS", np.arange(tc.N_UP), [tc.N_UP, 1])}
{tensor("SIDE-BINS", np.arange(tc.N_SIDE), [tc.N_SIDE, 1])}
{tensor("S-NZ", S_nz, [tc.N_SIDE, tc.N_BANDS])}
{tensor("BAND-LOGF", band_lt800, [1, tc.N_BANDS])}
(def BAND-SIGN (tensor @shape [1 16] @data [-1 1 -1 1 -1 1 -1 1 -1 1 -1 1 -1 1 -1 1]))
;; Gentle low-band leakage guard (100..350 Hz) trims harmonic-subtraction mud while keeping mid/high air crisp
(def BAND-CLEAN (tensor @shape [1 16] @data [0.18 0.28 0.44 0.65 0.85 0.95 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0]))

;; ============================================================================
;; Helpers, Curve Evaluator & FiLM Transformer Layer Macro
;; ============================================================================

(defmacro rising-edge (sig)
  (make-history prev)
  (def hi (gt sig 0.5))
  (def edge (* hi (lte (read-history prev) 0.5)))
  (write-history prev hi)
  edge)

(defmacro code2amp (u)
  (max 0.0 (- (exp (- (* (clip u -1.3 1.3) 5.0) 6.0)) 0.00001)))

(defmacro mx-src (idx c1 c2 c3 c4 c5 c6 c7 c8 c9 fe ae)
  (+ (* (eq idx 1) c1) (* (eq idx 2) c2) (* (eq idx 3) c3) (* (eq idx 4) c4)
     (* (eq idx 5) c5) (* (eq idx 6) c6) (* (eq idx 7) c7) (* (eq idx 8) c8)
     (* (eq idx 9) c9) (* (eq idx 10) fe) (* (eq idx 11) ae)))

(defmacro tessera-layer (x c-emb pos step write-en reset bias temp-sig ln1 wfilm1 wq wk wv wo ln2 wfilm2 wgate wup wdown)
  (make-history kh @shape [{tc.N_HEADS} 48 {tc.HEAD_DIM}] @hop 256)
  (make-history vh @shape [{tc.N_HEADS} 48 {tc.HEAD_DIM}] @hop 256)
  (def f1 (matmul c-emb wfilm1))
  (def g1 (shrink f1 @ranges [0:1,0:{D}]))
  (def b1 (shrink f1 @ranges [0:1,{D}:{2 * D}]))
  (def h1 (+ (* (rms-norm x ln1 @eps 1e-5) (+ 1.0 g1)) b1))
  (def q (rope (reshape (matmul h1 wq) @shape [{tc.N_HEADS} 1 {tc.HEAD_DIM}]) pos @base 10000.0))
  (def k-new (rope (reshape (matmul h1 wk) @shape [{tc.N_HEADS} 1 {tc.HEAD_DIM}]) pos @base 10000.0))
  (def v-new (reshape (matmul h1 wv) @shape [{tc.N_HEADS} 1 {tc.HEAD_DIM}]))
  (def k-cache (write-history kh (kv-cache-update (read-history kh) k-new step write-en reset @sinks 4)))
  (def v-cache (write-history vh (kv-cache-update (read-history vh) v-new step write-en reset @sinks 4)))
  (def (attn-out attn-w) (sdpa q k-cache v-cache @bias bias @temp temp-sig @return-weights true))
  (def x1 (+ x (matmul (reshape attn-out @shape [1 {D}]) wo)))
  (def f2 (matmul c-emb wfilm2))
  (def g2 (shrink f2 @ranges [0:1,0:{D}]))
  (def b2 (shrink f2 @ranges [0:1,{D}:{2 * D}]))
  (def h2 (+ (* (rms-norm x1 ln2 @eps 1e-5) (+ 1.0 g2)) b2))
  (def ffn-gate (silu (matmul h2 wgate)))
  (def ffn-up (matmul h2 wup))
  (def x2 (+ x1 (matmul (* ffn-gate ffn-up) wdown)))
  (tuple x2 attn-w attn-out))

;; ============================================================================
;; Frame-Rate Event Capture & Hop-Rate Controls
;; ============================================================================

(def hit (max (rising-edge trigger) (rising-edge gate)))
(make-history onset-cnt-h)
(def onset-cnt (+ (read-history onset-cnt-h) hit))
(write-history onset-cnt-h onset-cnt)

(def latched-pitch (latch (max pitch 20.0) (max hit (gt gate 0.5))))
(def latched-vel (latch (clip velocity 0.05 1.0) (max hit (gt gate 0.5))))
(def tune-st (clip (mod tune) -24.0 24.0))
(def f0-hz (clip (* (max latched-pitch 20.0) (exp (* tune-st 0.057762265046662105))) 16.0 (* 0.45 samplerate)))

;; Amp ADSR & Filter ADSR computed up-front so BOTH can modulate hop-rate (Morph/Bright/Stretch)
;; and audio-rate (F1/F2 Cutoff/Res, Pitch, Amp) destinations in the 5-slot Mod Matrix!
(def env-atk (clip (mod amp_attack_ms) 1.0 5000.0))
(def env-dec (clip (mod amp_decay_ms) 1.0 5000.0))
(def env-sus (clip (mod amp_sustain) 0.0 1.0))
(def env-rel (clip (mod amp_release_ms) 1.0 10000.0))
(def env (adsr gate trigger env-atk env-dec env-sus env-rel))

(def fenv-atk (clip (mod env_attack_ms) 1.0 5000.0))
(def fenv-dec (clip (mod env_decay_ms) 1.0 5000.0))
(def fenv-sus (clip (mod env_sustain) 0.0 1.0))
(def fenv-rel (clip (mod env_release_ms) 1.0 10000.0))
(def fenv (adsr gate trigger fenv-atk fenv-dec fenv-sus fenv-rel))

(def hop-ctr (accum 1 0 0 256))
(def hop-tick (eq hop-ctr 0))
(def hop-frac (/ (+ hop-ctr 1.0) 256.0))

(def h-ocnt (hop-hold onset-cnt 256))
(def h-gate (hop-hold (gt gate 0.5) 256))
(def h-f0 (hop-hold f0-hz 256))
(def h-env (hop-hold env 256))
(def h-fenv (hop-hold fenv 256))
(def h-sound-a (hop-hold (clip (floor (+ sound_a 0.5)) 0 {NS - 1}) 256))
(def h-sound-b (hop-hold (clip (floor (+ sound_b 0.5)) 0 {NS - 1}) 256))
(def h-morph (hop-hold (clip (mod morph) 0.0 1.0) 256))
(def h-bright-base (hop-hold (clip (mod bright) -1.0 1.0) 256))

(def h-phrase (hop-hold (gt memory_mode 0.5) 256))
(def h-freeze (hop-hold (gt (mod freeze) 0.5) 256))
(def h-focus (hop-hold (clip (mod focus) -1.0 1.0) 256))
(def h-recall (hop-hold (clip (mod recall) -1.0 1.0) 256))
(def h-scatter (hop-hold (clip (mod scatter) 0.0 1.0) 256))
(def h-rate (hop-hold (clip (mod rate) 0.2 35.0) 256))
(def h-evolve (hop-hold (clip (mod evolve) 0.0 2.0) 256))
(def h-ev-rate (hop-hold (clip (mod ev_rate) 0.3 14.0) 256))
(def h-warp (hop-hold (clip (mod warp) 0.25 4.0) 256))

(def h-speed (hop-hold (clip (mod speed) -1.0 2.5) 256))
(def h-position (hop-hold (clip (mod position) 0.0 6.0) 256))
(def h-wander (hop-hold (clip (mod wander) 0.0 1.0) 256))
;; Scalar (noise) is uniform [0, 1]; map cleanly to [-1, +1] for zero-mean Wander targets
(def h-wrnd (hop-hold (- (* 2.0 (noise)) 1.0) 256))

(def h-noise (hop-hold (clip (mod noise_amt) 0.0 2.5) 256))
(def h-stretch-base (hop-hold (clip (mod stretch) -0.5 1.5) 256))
(def h-width (hop-hold (clip (mod width) 0.0 2.0) 256))

;; Hop-rate Mod Matrix slot controls (drive Morph, Bright, Stretch)
(def hm1-s (hop-hold (clip (floor (+ m1_src 0.5)) 0 11) 256))
(def hm1-d (hop-hold (clip (floor (+ m1_dst 0.5)) 0 10) 256))
(def hm1-a (hop-hold (clip (mod m1_amt) -1.0 1.0) 256))
(def hm2-s (hop-hold (clip (floor (+ m2_src 0.5)) 0 11) 256))
(def hm2-d (hop-hold (clip (floor (+ m2_dst 0.5)) 0 10) 256))
(def hm2-a (hop-hold (clip (mod m2_amt) -1.0 1.0) 256))
(def hm3-s (hop-hold (clip (floor (+ m3_src 0.5)) 0 11) 256))
(def hm3-d (hop-hold (clip (floor (+ m3_dst 0.5)) 0 10) 256))
(def hm3-a (hop-hold (clip (mod m3_amt) -1.0 1.0) 256))
(def hm4-s (hop-hold (clip (floor (+ m4_src 0.5)) 0 11) 256))
(def hm4-d (hop-hold (clip (floor (+ m4_dst 0.5)) 0 10) 256))
(def hm4-a (hop-hold (clip (mod m4_amt) -1.0 1.0) 256))
(def hm5-s (hop-hold (clip (floor (+ m5_src 0.5)) 0 11) 256))
(def hm5-d (hop-hold (clip (floor (+ m5_dst 0.5)) 0 10) 256))
(def hm5-a (hop-hold (clip (mod m5_amt) -1.0 1.0) 256))

;; Centered musical tapers:
;; - focus=0 -> temp=1.0; focus=-1 -> temp=0.43 (sharp); focus=+1 -> temp=2.34 (diffuse)
(def h-temp (exp (* h-focus 0.85)))
;; - recall<=0 & scatter=0 -> mod-depth == 0.0 (100% untouched trained parity!)
;; - recall>0 / scatter>0 -> smooth C1-continuous quadratic ease-in into 4-head KV granular engine
(def mod-raw (clip (+ (max 0.0 h-recall) (* 0.70 h-scatter)) 0.0 1.0))
(def mod-depth (* mod-raw mod-raw))

;; ============================================================================
;; Hop-Rate Clocks, Timeline, Freeze & 4-Head Granular Grain Engine (@hop 256)
;; ============================================================================

(make-history st-ocnt-h @shape [1] @hop 256)
(make-history st-inited-h @shape [1] @hop 256)
(make-history st-step-h @shape [1] @hop 256)
(make-history st-pos-h @shape [1] @hop 256)
(make-history st-age-h @shape [1] @hop 256)
(def prev-ocnt (sum (read-history st-ocnt-h)))
(def prev-inited (sum (read-history st-inited-h)))
(def prev-step (sum (read-history st-step-h)))
(def prev-pos (sum (read-history st-pos-h)))
(def prev-age (sum (read-history st-age-h)))

(def hop-onset (max (gt h-ocnt prev-ocnt) (* (lt prev-inited 0.5) h-gate)))
(write-history st-ocnt-h (* h-ocnt (tensor @shape [1] @data [1])))
(write-history st-inited-h (* (max prev-inited (max hop-onset h-gate)) (tensor @shape [1] @data [1])))

(def cache-reset (max (lt prev-inited 0.5) (* hop-onset (- 1.0 h-phrase))))
(def cur-step (gswitch cache-reset 0.0 prev-step))
(def cur-pos (gswitch cache-reset 0.0 prev-pos))
(def cur-age (gswitch hop-onset 0.0 prev-age))

;; Allow the first 6 hops (~35 ms: 4 Attack Sinks + 2 early body slots) to populate on a fresh
;; note even if Freeze is pre-armed; once frozen (write-en = 0), BOTH KV cache AND cur-age pause
;; so the exact neural moment locks into a lush infinite drone (still scrubbable via Position/Wander!).
(def write-en (max (- 1.0 h-freeze) (lt cur-step 6.0)))
(def should-advance-step (max cache-reset write-en))
(def base-hop-dt (/ 256.0 samplerate))
(def rope-rate-step (* twopi (* h-rate base-hop-dt)))
(def pos-step (gswitch (lt cur-step 6.0) h-warp (+ (* (- 1.0 mod-depth) h-warp) (* mod-depth rope-rate-step))))
(write-history st-step-h (* (+ cur-step should-advance-step) (tensor @shape [1] @data [1])))
(write-history st-pos-h (* (+ cur-pos pos-step) (tensor @shape [1] @data [1])))
;; Age clock advances at h-speed (including negative = reverse!) and pauses cleanly when Frozen!
(def age-step (* (* base-hop-dt h-speed) write-en))
(write-history st-age-h (* (clip (+ cur-age age-step) (* -1.0 h-position) 30.0) (tensor @shape [1] @data [1])))

;; Wander: smooth random walk of the playhead (new target every ~1.3 s, 0.5 s glide)
(make-history st-wph-h @shape [1] @hop 256)
(make-history st-wtg-h @shape [1] @hop 256)
(make-history st-wy-h @shape [1] @hop 256)
(def prev-wph (sum (read-history st-wph-h)))
(def cur-wph (+ prev-wph (/ base-hop-dt 1.3)))
(def w-new (max hop-onset (gt (floor cur-wph) (floor prev-wph))))
(def w-tgt (gswitch w-new h-wrnd (sum (read-history st-wtg-h))))
(def w-y (+ (sum (read-history st-wy-h)) (* (/ base-hop-dt 0.5) (- w-tgt (sum (read-history st-wy-h))))))
(write-history st-wph-h (* (wrap cur-wph 0.0 1000.0) (tensor @shape [1] @data [1])))
(write-history st-wtg-h (* w-tgt (tensor @shape [1] @data [1])))
(write-history st-wy-h (* w-y (tensor @shape [1] @data [1])))

;; Real time since note-on (independent of Speed/Freeze) so Position/Wander glide in cleanly after attack
(make-history st-rt-h @shape [1] @hop 256)
(def cur-rt (gswitch hop-onset 0.0 (sum (read-history st-rt-h))))
(write-history st-rt-h (* (min 10.0 (+ cur-rt base-hop-dt)) (tensor @shape [1] @data [1])))
(def tl-in (clip (/ cur-rt 0.18) 0.0 1.0))

;; 4-Head Granular & FM Engine [4 1 1], clocked by `rate` (Hz) with raised-cosine FM + stepped S&H Scatter:
(make-history grain-ph-h @shape [1] @hop 256)
(def prev-gph (gswitch cache-reset 0.0 (sum (read-history grain-ph-h))))
(def cur-gph (+ prev-gph (* h-rate base-hop-dt)))
(write-history grain-ph-h (* cur-gph (tensor @shape [1] @data [1])))

(def h-ph (+ cur-gph (* h-scatter HEAD-OFF)))
(def h-ph-wrap (wrap h-ph 0.0 1.0))
(def smooth-y (* 0.5 (- 1.0 (cos (* twopi h-ph-wrap)))))
(def step-idx (floor h-ph))
(def sh-y (wrap (* (sin (+ (* step-idx HEAD-HASH) HEAD-SEED)) 43758.5453) 0.0 1.0))
(def step-mix (clip (/ (- h-scatter 0.20) 0.60) 0.0 1.0))
(def grain-y (+ (* (- 1.0 step-mix) smooth-y) (* step-mix sh-y)))
(def grain-mean-y (* 0.25 (sum grain-y)))

;; Note-age timeline:
;; - At default (position=0, wander=0, recall<=0, scatter=0): exact `cur-age` (100% trained parity!)
;; - Under recall>0 / scatter>0: grain-y peaks gently glance the clock back toward the attack transient
;;   in lockstep with the 4-head KV Attack-Sink strobe, so drawn curves feel unmistakably alive!
(def raw-play-age (max 0.0 (+ cur-age (* tl-in (+ h-position (* h-wander 1.5 w-y))))))
(def grain-age-scale (- 1.0 (* 0.72 (* mod-depth (* tl-in grain-mean-y)))))
(def play-age (max 0.0 (* raw-play-age grain-age-scale)))

;; Conditioning [1 {COND}]: unit-norm spherical blend of Sound A/B + onset + multi-scale age clock
(def oh-a (lt (abs (- SOUND-IDX h-sound-a)) 0.5))
(def oh-b (lt (abs (- SOUND-IDX h-sound-b)) 0.5))
(def sblend (+ (* (- 1.0 h-morph) oh-a) (* h-morph oh-b)))
(def svec (/ sblend (sqrt (+ (sum (* sblend sblend)) 1e-8))))
(def h-B-base (sum (* (+ (* (- 1.0 h-morph) oh-a) (* h-morph oh-b)) SOUND-B)))
;; Clamped transposition ratio prevents phase-noise amplification when playing basses up high!
(def h-native-f0 (exp (sum (* (+ (* (- 1.0 h-morph) oh-a) (* h-morph oh-b)) SOUND-LOGF0))))
(def h-ratio (clip (/ h-f0 h-native-f0) 0.5 2.0))
;; Smoothly relax phase lock when cross-morphing unrelated sounds or stretching into inharmonic bells
(def morph-mid (* 4.0 (* h-morph (- 1.0 h-morph))))
(def h-psi-coh-base (- 1.0 (* 0.70 morph-mid)))

(def age-arg (* play-age AGE-RATE))
(def cond-sc (+
  (* hop-onset COND-ONSET)
  (* AGE-IS-EXP (- 1.0 (exp (* -1.0 age-arg))))
  (* AGE-IS-SIN (sin (+ (* twopi age-arg) AGE-PHASE)))))
(def cond-vec (+ (pad svec @padding [0:0,0:{tc.N_SCALARS}]) (pad cond-sc @padding [0:0,{NS}:0])))
(def c-emb (silu (+ (matmul cond-vec w-c1) b-c1)))

;; Autoregressive previous token [1 {TD}] with Phrase Carry + Temporal-Innovation Evolve (at `ev_rate` Hz)
(make-history prev-tok-h @shape [1 {TD}] @hop 256)
(make-history ema-tok-h @shape [1 {TD}] @hop 256)
(def prev-tok-raw (read-history prev-tok-h))
(def tok-reset-mix (gswitch hop-onset (- 1.0 (* h-phrase 0.35)) 0.0))
(def prev-base (+ (* (- 1.0 tok-reset-mix) prev-tok-raw) (* tok-reset-mix SILENCE-TOK)))

(def ema-prev (read-history ema-tok-h))
(def ev-ema-a (clip (- 1.0 (exp (* -1.0 (* twopi (* h-ev-rate base-hop-dt))))) 0.008 0.38))
(def ema-a (gswitch (max hop-onset (lt cur-step 6.0)) 1.0 ev-ema-a))
(def ema-tok (+ ema-prev (* ema-a (- prev-base ema-prev))))
(write-history ema-tok-h ema-tok)

(def ev-over (max 0.0 (- h-evolve 1.0)))
(def ev-gain (gswitch (lte h-evolve 1.0) h-evolve (+ 1.0 (* 2.6 ev-over) (* 5.2 (* ev-over ev-over)))))
(def ev-raw (clip (+ ema-tok (* ev-gain (- prev-base ema-tok))) -1.3 1.3))
(def ev-c (shrink ev-raw @ranges [0:1,{tc.I_COS.start}:{tc.I_COS.stop}]))
(def ev-s (shrink ev-raw @ranges [0:1,{tc.I_SIN.start}:{tc.I_SIN.stop}]))
(def ev-inv (/ 1.0 (sqrt (+ (* ev-c ev-c) (* ev-s ev-s) 0.000001))))
(def prev-tok (+ (* ev-raw PHASE-KEEP)
  (pad (* ev-c ev-inv) @padding [0:0,{tc.I_COS.start}:{TD - tc.I_COS.stop}])
  (pad (* ev-s ev-inv) @padding [0:0,{tc.I_SIN.start}:{TD - tc.I_SIN.stop}])))

;; Closed-form exact StreamingLLM KV valid mask & slot-age [1 1 48] (zero nested history counters!):
;; - Slots 0..min(cur-step, 47) are valid
;; - Sinks [0..3]: age = min(48, cur-step - slot)
;; - Rolling [4..47]: w-roll = 4 + wrap(max(0, cur-step - 4), 0, 44); age = wrap(w-roll - slot + 44, 0, 44)
(def valid-row (lte SLOT-IDX cur-step))
(def w-roll (+ 4.0 (wrap (max 0.0 (- cur-step 4.0)) 0.0 44.0)))
(def roll-age (wrap (+ (- w-roll SLOT-IDX) 44.0) 0.0 44.0))
(def sink-age (min 48.0 (max 0.0 (- cur-step SLOT-IDX))))
(def slot-age (+ (* SINK-MASK sink-age) (* (- 1.0 SINK-MASK) roll-age)))

;; Base attention bias [1 1 48]: causal validity + Recall recency/nostalgia slope
(def invalid-bias (* (- 1.0 valid-row) -1000000.0))
(def recall-slope (gswitch (lt h-recall 0.0) (* h-recall 0.22) (* h-recall 0.06)))
(def recency-bias (* recall-slope slot-age))
(def base-attn-bias (+ invalid-bias recency-bias))

;; 4-Head Attack-Sink Strobe + Gaussian KV Spotlight [4 1 48] driven by GRAIN SHAPE curve:
(def sink-push (* mod-depth (+ -3.0 (* 8.5 grain-y))))
(def sink-bias (* SINK-MASK sink-push))
(def head-pos (- 31.5 (* grain-y 30.0)))
(def wide-sigma (+ 4.5 (* 18.0 (- 1.0 mod-raw))))
(def grain-sigma (max 1.2 (- wide-sigma (* step-mix 2.8))))
(def slot-dist (/ (- SLOT-IDX head-pos) grain-sigma))
(def grain-bias (* (* -9.0 mod-depth) (- 1.0 (exp (* -0.5 (* slot-dist slot-dist))))))

(def attn-bias (+ base-attn-bias sink-bias grain-bias))

;; ============================================================================
;; 3-Layer FiLM-Conditioned Causal Transformer Step (@hop 256)
;; ============================================================================

(def x0 (+ (matmul prev-tok w-prev) (matmul c-emb w-cin) b-in))
{chr(10).join(layer_calls)}
(def out-raw (+ (matmul (rms-norm x{tc.N_LAYERS} ln-f @eps 1e-5) w-out) b-out))

;; Squash exactly matching train.py Tessera.squash + normalize_phase
(def o-amp (* 1.3 (tanh (/ (shrink out-raw @ranges [0:1,{sl.I_AMP.start}:{sl.I_AMP.stop}]) 1.3))))
(def o-c (tanh (shrink out-raw @ranges [0:1,{sl.I_COS.start}:{sl.I_COS.stop}])))
(def o-s (tanh (shrink out-raw @ranges [0:1,{sl.I_SIN.start}:{sl.I_SIN.stop}])))
(def o-inv (/ 1.0 (sqrt (+ (* o-c o-c) (* o-s o-s) 0.000001))))
(def o-cn (* o-c o-inv))
(def o-sn (* o-s o-inv))
(def o-up (* 1.3 (tanh (/ (shrink out-raw @ranges [0:1,{sl.I_UP.start}:{sl.I_UP.stop}]) 1.3))))
(def o-nz (* 1.3 (tanh (/ (shrink out-raw @ranges [0:1,{sl.I_NZ.start}:{sl.I_NZ.stop}]) 1.3))))
(def o-pd (tanh (shrink out-raw @ranges [0:1,{sl.I_PDEV}:{sl.I_PDEV + 1}])))
(def o-side (/ 1.0 (+ 1.0 (exp (* -1.0 (shrink out-raw @ranges [0:1,{sl.I_SIDE.start}:{sl.I_SIDE.stop}]))))))
(def o-pan (tanh (shrink out-raw @ranges [0:1,{sl.I_PAN.start}:{sl.I_PAN.stop}])))
(def o-famp (* 1.3 (tanh (/ (shrink out-raw @ranges [0:1,{sl.I_FAMP.start}:{sl.I_FAMP.stop}]) 1.3))))
(def o-frat (tanh (shrink out-raw @ranges [0:1,{sl.I_FRAT.start}:{sl.I_FRAT.stop}])))
(def out-tok (+
  {slice_pad("o-amp", sl.I_AMP.start, 64)}
  {slice_pad("o-cn", sl.I_COS.start, 64)}
  {slice_pad("o-sn", sl.I_SIN.start, 64)}
  {slice_pad("o-up", sl.I_UP.start, tc.N_UP)}
  {slice_pad("o-nz", sl.I_NZ.start, tc.N_BANDS)}
  {slice_pad("o-pd", sl.I_PDEV, 1)}
  {slice_pad("o-side", sl.I_SIDE.start, tc.N_SIDE)}
  {slice_pad("o-pan", sl.I_PAN.start, tc.N_SIDE)}
  {slice_pad("o-famp", sl.I_FAMP.start, tc.N_FREE)}
  {slice_pad("o-frat", sl.I_FRAT.start, tc.N_FREE)}))
(write-history prev-tok-h out-tok)

;; ============================================================================
;; Neural Modular CV Extraction + Hop Decode (Bright & Stretch Matrix Live!)
;; ============================================================================

;; Live KV Attention + KV Bias Overlay Telemetry (last layer, mean over 4 heads)
(def head-mean-w (tensor @shape [1 {tc.N_HEADS}] @data [{' '.join(['0.25'] * tc.N_HEADS)}]))
(def aw-last-2d (reshape aw{last} @shape [{tc.N_HEADS} 48]))
(def hop-kv-attn (reshape (matmul head-mean-w aw-last-2d) @shape [48]))
(def hop-kv-bias (reshape (+ (reshape recency-bias @shape [1 48])
                             (matmul head-mean-w (reshape (+ sink-bias grain-bias) @shape [{tc.N_HEADS} 48])))
                          @shape [48]))

;; High-Impact Rail-to-Rail Neural Modular CV Bank [1 9] (@hop 256):
;;   0..3 = Layer 3 Attention Heads 1..4 (Sink-vs-Age attention flow + alternating 32-dim head projection)
;;   4..6 = Generated acoustic log-envelopes (Harmonics, Air/Noise, Inharmonics)
;;   7..8 = Generated Stereo decorrelation & high-gain micro-Pitch deviation
(def h-sink-4 (reshape (matmul aw-last-2d SINK-COL) @shape [1 {tc.N_HEADS}]))
(def h-age-4 (reshape (matmul aw-last-2d (reshape (/ slot-age 48.0) @shape [48 1])) @shape [1 {tc.N_HEADS}]))
(def ao-last-2d (reshape ao{last} @shape [{tc.N_HEADS} {tc.HEAD_DIM}]))
(def h-proj-4 (reshape (matmul ao-last-2d ALT32-COL) @shape [1 {tc.N_HEADS}]))
(def head-raw-4 (+ (* 1.2 (- h-sink-4 h-age-4)) (* 0.35 h-proj-4)))
(def raw-harm (* (sum (shrink o-amp @ranges [0:1,0:16])) 0.0625))
(def raw-air (* (sum o-nz) 0.0625))
(def raw-inharm (* (sum o-famp) 0.125))
(def raw-stereo (* (- (* (sum o-side) 0.125) 0.30) 3.5))
(def raw-pitch (* (sum o-pd) 5.0))
(def raw-cv-9 (+
  (pad head-raw-4 @padding [0:0,0:5])
  (* raw-harm (tensor @shape [1 9] @data [0 0 0 0 1 0 0 0 0]))
  (* raw-air (tensor @shape [1 9] @data [0 0 0 0 0 1 0 0 0]))
  (* raw-inharm (tensor @shape [1 9] @data [0 0 0 0 0 0 1 0 0]))
  (* raw-stereo (tensor @shape [1 9] @data [0 0 0 0 0 0 0 1 0]))
  (* raw-pitch (tensor @shape [1 9] @data [0 0 0 0 0 0 0 0 1]))))

;; Instant zero-history hop-rate CV for Bright (dst=7) and Stretch (dst=8) — ALL 11 sources active!
(def hc1 (tanh (* 1.5 (sum (shrink head-raw-4 @ranges [0:1,0:1])))))
(def hc2 (tanh (* 1.5 (sum (shrink head-raw-4 @ranges [0:1,1:2])))))
(def hc3 (tanh (* 1.5 (sum (shrink head-raw-4 @ranges [0:1,2:3])))))
(def hc4 (tanh (* 1.5 (sum (shrink head-raw-4 @ranges [0:1,3:4])))))
(def hc5 (tanh (* 2.5 (+ raw-harm 0.75))))
(def hc6 (tanh (* 2.5 (+ raw-air 0.85))))
(def hc7 (tanh (* 2.5 (+ raw-inharm 0.90))))
(def hc8 (tanh (* 1.5 raw-stereo)))
(def hc9 (tanh (* 1.5 raw-pitch)))
(def hmv1 (* hm1-a (mx-src hm1-s hc1 hc2 hc3 hc4 hc5 hc6 hc7 hc8 hc9 h-fenv h-env)))
(def hmv2 (* hm2-a (mx-src hm2-s hc1 hc2 hc3 hc4 hc5 hc6 hc7 hc8 hc9 h-fenv h-env)))
(def hmv3 (* hm3-a (mx-src hm3-s hc1 hc2 hc3 hc4 hc5 hc6 hc7 hc8 hc9 h-fenv h-env)))
(def hmv4 (* hm4-a (mx-src hm4-s hc1 hc2 hc3 hc4 hc5 hc6 hc7 hc8 hc9 h-fenv h-env)))
(def hmv5 (* hm5-a (mx-src hm5-s hc1 hc2 hc3 hc4 hc5 hc6 hc7 hc8 hc9 h-fenv h-env)))
(def hm-bright (+ (* (eq hm1-d 7) hmv1) (* (eq hm2-d 7) hmv2) (* (eq hm3-d 7) hmv3) (* (eq hm4-d 7) hmv4) (* (eq hm5-d 7) hmv5)))
(def hm-stretch (+ (* (eq hm1-d 8) hmv1) (* (eq hm2-d 8) hmv2) (* (eq hm3-d 8) hmv3) (* (eq hm4-d 8) hmv4) (* (eq hm5-d 8) hmv5)))
(def h-bright (clip (+ h-bright-base (* 1.5 hm-bright)) -1.5 1.5))
(def h-stretch (clip (+ h-stretch-base (* 1.2 hm-stretch)) -0.5 1.5))
(def h-psi-coh (* h-psi-coh-base (exp (* -1.4 (max 0.0 h-stretch)))))

;; Live inharmonic partial stretch: stretch=0 -> exact trained B; >0 -> bells/glass; <0 -> pure harmonic
(def st-pos (max 0.0 h-stretch))
(def st-neg (max 0.0 (* -1.0 h-stretch)))
(def h-eff-B (clip (+ (* h-B-base (- 1.0 st-neg)) (* 0.006 (* st-pos st-pos))) 0.0 0.020))

(def ks-lo (* HARM-K-LO (sqrt (+ 1.0 (* h-eff-B (* HARM-K-LO HARM-K-LO))))))
(def ks-up (* HARM-K-UP (sqrt (+ 1.0 (* h-eff-B (* HARM-K-UP HARM-K-UP))))))
(def frat-base (exp (* o-frat {tc.FRAT_SCALE * log2:.9f})))
(def frat (* frat-base (exp (* 0.18 (* h-stretch FREE-SPREAD)))))

;; Pre-apply Nyquist rolloff at hop rate (cleaner & faster than per-sample clip/div on 136 partials!)
(def nyq-hz (* {tc.NYQ_FRAC} samplerate))
(def nyq-w (* 0.04 samplerate))
(def nyq-lo (clip (/ (- nyq-hz (* ks-lo h-f0)) nyq-w) 0.0 1.0))
(def nyq-up (clip (/ (- nyq-hz (* ks-up h-f0)) nyq-w) 0.0 1.0))
(def nyq-fr (clip (/ (- nyq-hz (* frat h-f0)) nyq-w) 0.0 1.0))

(def lf-lo (/ (log (max 1.0 (* ks-lo h-f0))) {log2:.9f}))
(def lf-up (/ (log (max 1.0 (* ks-up h-f0))) {log2:.9f}))
(def lf-free (/ (log (max 1.0 (* frat h-f0))) {log2:.9f}))

;; Brightness spectral tilt: (f / 800 Hz)^(0.5 * bright)
(def tilt-lo (exp (* 0.5 (* h-bright (- (* lf-lo {log2:.9f}) {math.log(800.0):.9f})))))
(def tilt-up (exp (* 0.5 (* h-bright (- (* lf-up {log2:.9f}) {math.log(800.0):.9f})))))
(def tilt-free (exp (* 0.5 (* h-bright (- (* lf-free {log2:.9f}) {math.log(800.0):.9f})))))
(def tilt-nz (exp (* 0.5 (* h-bright BAND-LOGF))))

(def raw-lo (* (code2amp o-amp) (* tilt-lo nyq-lo)))
(def psi (/ (atan2 o-sn o-cn) twopi))
(def up-pos (clip (* (- lf-up {math.log2(tc.UP_LO):.9f}) {up_scale:.9f}) 0.0 {tc.N_UP - 1}.0))
(def w-up (relu (- 1.0 (abs (- (expand up-pos @shape [{tc.N_UP} {tc.K_RENDER - tc.N_LOW}]) (expand UP-BINS @shape [{tc.N_UP} {tc.K_RENDER - tc.N_LOW}]))))))
(def raw-up (* (code2amp (matmul o-up w-up)) (* tilt-up nyq-up)))
(def raw-fr (* (code2amp o-famp) (* tilt-free nyq-fr)))
(def raw-nz (* (code2amp o-nz) (* tilt-nz h-noise)))
(def pdev (* o-pd {tc.PDEV_MAX}))

;; Soft-Knee Neural AGC + Musical Loudness Calibration (+6 dB makeup, soft ceiling at 0.30 RMS)
;; + Graphical Grain Envelope Contour (1.000 at default; gently sculpts peaks/troughs when mod-depth > 0)
(def spec-rms (sqrt (+ (* 0.5 (+ (sum (* raw-lo raw-lo)) (sum (* raw-up raw-up)) (sum (* raw-fr raw-fr))))
                       (sum (* raw-nz raw-nz)) 1e-6)))
(def makeup 2.0)
(def lifted-rms (* spec-rms makeup))
(def agc-ceil 0.30)
(def agc-scale (* makeup (/ agc-ceil (+ agc-ceil (* 0.85 (max 0.0 (- lifted-rms agc-ceil)))))))
(def grain-env (- 1.0 (* 0.48 (* mod-depth (- 1.0 grain-mean-y)))))
(def nz-grain-env (- 1.0 (* 0.15 (* mod-depth (- 1.0 grain-mean-y)))))
(def dyn-gain (* agc-scale grain-env))

(def amp-lo (* raw-lo dyn-gain))
(def amp-up (* raw-up dyn-gain))
(def famp (* raw-fr dyn-gain))
(def nz-amp (* raw-nz (* agc-scale nz-grain-env)))

;; Stereo gains per component: trained pan(f) + sign * width(f) + organic dispersion above width=1.0
(def dec (* o-side (* {tc.SIDE_MAX} h-width)))
(def pan (* o-pan h-width))
(def extra-w (max 0.0 (- h-width 1.0)))
{side_w("s-lo", "lf-lo", tc.N_LOW)}
{side_w("s-up", "lf-up", tc.K_RENDER - tc.N_LOW)}
{side_w("s-free", "lf-free", tc.N_FREE)}
(def sg-lo (+ (matmul pan s-lo) (* SIGN-LO (matmul dec s-lo)) (* extra-w (* 0.30 DISP-LO))))
(def sg-up (+ (matmul pan s-up) (* SIGN-UP (matmul dec s-up)) (* extra-w (* 0.32 DISP-UP))))
(def sg-free (+ (matmul pan s-free) (* SIGN-FREE (matmul dec s-free))))
(def nz-pan (matmul pan S-NZ))
(def nz-dec (matmul dec S-NZ))
"""

    lisp += f"""(def p-kv-attn (probe hop-kv-attn @id "kv_attn" @view bars @hop 256 @name "KV Attention"))
(def p-kv-bias (probe hop-kv-bias @id "kv_bias" @view bars @hop 256 @name "KV Bias"))

;; ============================================================================
;; Hop -> Audio: Single-Latch + Pure Audio-Rate Smoothing (Zero Nested @hop!)
;; ============================================================================

(def t-amp-lo (latch amp-lo hop-tick))
(def t-psi (latch psi hop-tick))
(def t-sg-lo (latch sg-lo hop-tick))
(def t-amp-up (latch amp-up hop-tick))
(def t-sg-up (latch sg-up hop-tick))
(def t-famp (latch famp hop-tick))
(def t-frat (latch frat hop-tick))
(def t-sg-free (latch sg-free hop-tick))
(def t-nz-amp (latch nz-amp hop-tick))
(def t-nz-pan (latch nz-pan hop-tick))
(def t-nz-dec (latch nz-dec hop-tick))
(def t-pdev (latch pdev hop-tick))
(def t-ks-lo (latch ks-lo hop-tick))
(def t-ks-up (latch ks-up hop-tick))
(def t-ratio (latch h-ratio hop-tick))
(def t-psi-coh (latch h-psi-coh hop-tick))
(def t-raw-cv (latch raw-cv-9 hop-tick))
(def note-reset (* hop-tick (latch hop-onset hop-tick)))

;; Pure audio-rate adaptive AC-coupled baseline tracker for the 9 Neural CV channels (zero @hop histories!)
(make-tensor-history cv-ema-a-h @shape [1 9])
(def cv-ema-alpha (- 1.0 (exp (/ -1.0 (* 0.45 samplerate)))))
(def cv-ema-init (+ (* CV-INIT-A t-raw-cv) CV-INIT-B))
(def cv-ema-prev (read-tensor-history cv-ema-a-h))
(def cv-ema-next (gswitch note-reset cv-ema-init (+ cv-ema-prev (* cv-ema-alpha (- t-raw-cv cv-ema-prev)))))
(write-tensor-history cv-ema-a-h cv-ema-next)
(def t-cv-9 (tanh (* CV-GAIN-W (- t-raw-cv (* CV-SUB-W cv-ema-next)))))

;; Pure audio-rate unwrapped phase accumulator + linear hop ramp (matches tessera_core.scale_psi)
(make-tensor-history psi-prev-a @shape [1 {tc.N_LOW}])
(make-tensor-history psi-acc-a @shape [1 {tc.N_LOW}])
(make-tensor-history psi-a0-h @shape [1 {tc.N_LOW}])
(def psi-p (read-tensor-history psi-prev-a))
(def psi-ac-p (read-tensor-history psi-acc-a))
(def psi-step (* (* t-ratio t-psi-coh) (wrap (- t-psi psi-p) -0.5 0.5)))
(def psi-ac-new (gswitch note-reset (* t-psi t-psi-coh) (gswitch hop-tick (+ psi-ac-p psi-step) psi-ac-p)))
(def psi-a0-new (gswitch note-reset (* t-psi t-psi-coh) (gswitch hop-tick psi-ac-p (read-tensor-history psi-a0-h))))
(write-tensor-history psi-prev-a (gswitch hop-tick t-psi psi-p))
(write-tensor-history psi-acc-a psi-ac-new)
(write-tensor-history psi-a0-h psi-a0-new)
(def psi-acc-r (+ psi-a0-new (* (- psi-ac-new psi-a0-new) hop-frac)))

;; Asymmetric 1-pole amplitude smoother: 0.5 ms razor-sharp attack + 4.2 ms silky decay
;; Separate gentler smoother for noise excitation (1.8 ms atk / 10 ms rel) fed BEFORE the 4th-order RBJ filters!
(def atk-sm-a (- 1.0 (exp (/ -1.0 (* 0.0005 samplerate)))))
(def rel-sm-a (- 1.0 (exp (/ -1.0 (* 0.0042 samplerate)))))
(def nz-atk-a (- 1.0 (exp (/ -1.0 (* 0.0018 samplerate)))))
(def nz-rel-a (- 1.0 (exp (/ -1.0 (* 0.0100 samplerate)))))
(def ctl-sm-a (- 1.0 (exp (/ -1.0 (* 0.0045 samplerate)))))

(defmacro sm-asym (target shape)
  (make-tensor-history h @shape shape)
  (def p (read-tensor-history h))
  (def d (- target p))
  (def a (+ rel-sm-a (* (gt d 0.0) (- atk-sm-a rel-sm-a))))
  (def v (+ p (* a d)))
  (write-tensor-history h v)
  v)

(defmacro sm-nz (target shape)
  (make-tensor-history h @shape shape)
  (def p (read-tensor-history h))
  (def d (- target p))
  (def a (+ nz-rel-a (* (gt d 0.0) (- nz-atk-a nz-rel-a))))
  (def v (+ p (* a d)))
  (write-tensor-history h v)
  v)

(defmacro sm-lin (target shape)
  (make-tensor-history h @shape shape)
  (def p (read-tensor-history h))
  (def v (+ p (* ctl-sm-a (- target p))))
  (write-tensor-history h v)
  v)

(def amp-lo-r (sm-asym t-amp-lo [1 {tc.N_LOW}]))
(def sg-lo-r (sm-lin t-sg-lo [1 {tc.N_LOW}]))
(def amp-up-r (sm-asym t-amp-up [1 {tc.K_RENDER - tc.N_LOW}]))
(def sg-up-r (sm-lin t-sg-up [1 {tc.K_RENDER - tc.N_LOW}]))
(def famp-r (sm-asym t-famp [1 {tc.N_FREE}]))
(def frat-r (sm-lin t-frat [1 {tc.N_FREE}]))
(def sg-free-r (sm-lin t-sg-free [1 {tc.N_FREE}]))
(def nz-amp-r (sm-nz t-nz-amp [1 {tc.N_BANDS}]))
(def nz-pan-r (sm-lin t-nz-pan [1 {tc.N_BANDS}]))
(def nz-dec-r (sm-lin t-nz-dec [1 {tc.N_BANDS}]))
(def cv-9-r (sm-lin t-cv-9 [1 9]))

;; Audio-Rate 5-Slot Mod Matrix Evaluation (Drives Pitch, F1/F2 Cutoff ±7.5 oct, F1/F2 Res, Amp)
(def ac1 (sum (shrink cv-9-r @ranges [0:1,0:1])))
(def ac2 (sum (shrink cv-9-r @ranges [0:1,1:2])))
(def ac3 (sum (shrink cv-9-r @ranges [0:1,2:3])))
(def ac4 (sum (shrink cv-9-r @ranges [0:1,3:4])))
(def ac5 (sum (shrink cv-9-r @ranges [0:1,4:5])))
(def ac6 (sum (shrink cv-9-r @ranges [0:1,5:6])))
(def ac7 (sum (shrink cv-9-r @ranges [0:1,6:7])))
(def ac8 (sum (shrink cv-9-r @ranges [0:1,7:8])))
(def ac9 (sum (shrink cv-9-r @ranges [0:1,8:9])))

(def ms1 (clip (floor (+ m1_src 0.5)) 0 11))
(def md1 (clip (floor (+ m1_dst 0.5)) 0 10))
(def mv1 (* (clip (mod m1_amt) -1.0 1.0) (mx-src ms1 ac1 ac2 ac3 ac4 ac5 ac6 ac7 ac8 ac9 fenv env)))
(def ms2 (clip (floor (+ m2_src 0.5)) 0 11))
(def md2 (clip (floor (+ m2_dst 0.5)) 0 10))
(def mv2 (* (clip (mod m2_amt) -1.0 1.0) (mx-src ms2 ac1 ac2 ac3 ac4 ac5 ac6 ac7 ac8 ac9 fenv env)))
(def ms3 (clip (floor (+ m3_src 0.5)) 0 11))
(def md3 (clip (floor (+ m3_dst 0.5)) 0 10))
(def mv3 (* (clip (mod m3_amt) -1.0 1.0) (mx-src ms3 ac1 ac2 ac3 ac4 ac5 ac6 ac7 ac8 ac9 fenv env)))
(def ms4 (clip (floor (+ m4_src 0.5)) 0 11))
(def md4 (clip (floor (+ m4_dst 0.5)) 0 10))
(def mv4 (* (clip (mod m4_amt) -1.0 1.0) (mx-src ms4 ac1 ac2 ac3 ac4 ac5 ac6 ac7 ac8 ac9 fenv env)))
(def ms5 (clip (floor (+ m5_src 0.5)) 0 11))
(def md5 (clip (floor (+ m5_dst 0.5)) 0 10))
(def mv5 (* (clip (mod m5_amt) -1.0 1.0) (mx-src ms5 ac1 ac2 ac3 ac4 ac5 ac6 ac7 ac8 ac9 fenv env)))

(def dm-f1-cut (+ (* (+ (eq md1 0) (eq md1 4) (eq md1 5)) mv1)
                  (* (+ (eq md2 0) (eq md2 4) (eq md2 5)) mv2)
                  (* (+ (eq md3 0) (eq md3 4) (eq md3 5)) mv3)
                  (* (+ (eq md4 0) (eq md4 4) (eq md4 5)) mv4)
                  (* (+ (eq md5 0) (eq md5 4) (eq md5 5)) mv5)))
(def dm-f1-res (+ (* (eq md1 1) mv1) (* (eq md2 1) mv2) (* (eq md3 1) mv3) (* (eq md4 1) mv4) (* (eq md5 1) mv5)))
(def dm-f2-cut (+ (* (+ (eq md1 2) (eq md1 4) (* -1.0 (eq md1 5))) mv1)
                  (* (+ (eq md2 2) (eq md2 4) (* -1.0 (eq md2 5))) mv2)
                  (* (+ (eq md3 2) (eq md3 4) (* -1.0 (eq md3 5))) mv3)
                  (* (+ (eq md4 2) (eq md4 4) (* -1.0 (eq md4 5))) mv4)
                  (* (+ (eq md5 2) (eq md5 4) (* -1.0 (eq md5 5))) mv5)))
(def dm-f2-res (+ (* (eq md1 3) mv1) (* (eq md2 3) mv2) (* (eq md3 3) mv3) (* (eq md4 3) mv4) (* (eq md5 3) mv5)))
(def dm-drive (+ (* (eq md1 6) mv1) (* (eq md2 6) mv2) (* (eq md3 6) mv3) (* (eq md4 6) mv4) (* (eq md5 6) mv5)))
(def dm-pitch (+ (* (eq md1 9) mv1) (* (eq md2 9) mv2) (* (eq md3 9) mv3) (* (eq md4 9) mv4) (* (eq md5 9) mv5)))
(def dm-amp (+ (* (eq md1 10) mv1) (* (eq md2 10) mv2) (* (eq md3 10) mv3) (* (eq md4 10) mv4) (* (eq md5 10) mv5)))

(make-history pd-sm-h)
(def pdev-r (+ (read-history pd-sm-h) (* ctl-sm-a (- (sum t-pdev) (read-history pd-sm-h)))))
(write-history pd-sm-h pdev-r)

;; ============================================================================
;; Audio-Rate Synthesis (44.1 kHz)
;; ============================================================================

(def f-now (clip (* f0-hz (exp (* (+ pdev-r (* 12.0 dm-pitch)) 0.057762265046662105))) 12.0 (* 0.45 samplerate)))

;; Phase-coherent harmonics 1..64: amp * cos(2 pi (phase + psi))
(def fq-lo (* f-now t-ks-lo))
(def ph-lo (stateful-phasor fq-lo note-reset))
(def c-lo (* amp-lo-r (cos (* twopi (+ ph-lo psi-acc-r)))))

;; Upper harmonics 65..{tc.K_RENDER} from the log-envelope, fixed dispersed phases
(def fq-up (* f-now t-ks-up))
(def ph-up (stateful-phasor fq-up note-reset))
(def c-up (* amp-up-r (sin (* twopi (+ ph-up UP-PHASE)))))

;; 8 Free inharmonic partials
(def fq-fr (* f-now frat-r))
(def ph-fr (stateful-phasor fq-fr note-reset))
(def c-fr (* famp-r (sin (* twopi (+ ph-fr FREE-PHASE)))))

(def tone-mid (+ (sum c-lo) (sum c-up) (sum c-fr)))
(def tone-side (+ (sum (* c-lo sg-lo-r)) (sum (* c-up sg-up-r)) (sum (* c-fr sg-free-r))))

;; 16-band independent-source PRE-FILTER 2-stage RBJ residual noise bank (Q=1.3):
;; - 16 independent zero-mean unit-variance white channels eliminate 40.5 dB comb-filter phasing
;; - Envelopes modulate excitation BEFORE the 4th-order bandpass filters (zero post-filter AM splatter!)
(def band-fc (tensor @shape [1 16] @data [{" ".join(f"{v:.6f}" for v in tc.BAND_FC)}]))
(def band-w0 (/ (* twopi band-fc) samplerate))
(def band-alpha (/ (sin band-w0) 2.6))
(def band-b0 (/ band-alpha (+ 1.0 band-alpha)))
(def band-a1 (/ (* -2.0 (cos band-w0)) (+ 1.0 band-alpha)))
(def band-a2 (/ (- 1.0 band-alpha) (+ 1.0 band-alpha)))
(def band-norm (gswitch (lt samplerate 46050)
  (tensor @shape [1 16] @data [{" ".join(f"{v:.6f}" for v in tc.band_norms(44100, q=1.3))}])
  (gswitch (lt samplerate 68100)
    (tensor @shape [1 16] @data [{" ".join(f"{v:.6f}" for v in tc.band_norms(48000, q=1.3))}])
    (tensor @shape [1 16] @data [{" ".join(f"{v:.6f}" for v in tc.band_norms(96000, q=1.3))}]))))

(def wn16 (* 1.7320508 (reshape (noise @size 16) @shape [1 16])))
(def nz-exc (* (* wn16 (* band-norm BAND-CLEAN)) nz-amp-r))
(make-tensor-history nx1 @shape [1 16])
(make-tensor-history nx2 @shape [1 16])
(def wx1 (read-tensor-history nx1))
(def wx2 (read-tensor-history nx2))
(write-tensor-history nx2 wx1)
(write-tensor-history nx1 nz-exc)
(make-tensor-history s1y1 @shape [1 16])
(make-tensor-history s1y2 @shape [1 16])
(make-tensor-history s2y1 @shape [1 16])
(make-tensor-history s2y2 @shape [1 16])
(def s11 (read-tensor-history s1y1))
(def s12 (read-tensor-history s1y2))
(def s21 (read-tensor-history s2y1))
(def s22 (read-tensor-history s2y2))
(def st1 (- (* band-b0 (- nz-exc wx2)) (+ (* band-a1 s11) (* band-a2 s12))))
(def st2 (- (* band-b0 (- st1 s12)) (+ (* band-a1 s21) (* band-a2 s22))))
(write-tensor-history s1y2 s11)
(write-tensor-history s1y1 st1)
(write-tensor-history s2y2 s21)
(write-tensor-history s2y1 st2)

(def noise-mid (sum st2))
(def noise-side (sum (* st2 (+ nz-pan-r (* BAND-SIGN nz-dec-r)))))

;; ============================================================================
;; Dual Stereo ZDF Resonant Filters (Serial / Parallel) + VCA Output Stage
;; ============================================================================

(def mid (+ tone-mid noise-mid))
(def side (+ tone-side noise-side))
(def raw-l (+ mid side))
(def raw-r (- mid side))

;; Startup-safe 1-pole smoothers for both cutoffs (zero startup sweep, zero zipper noise)
(make-history c1-sm-h)
(make-history c2-sm-h)
(make-history c-init-h)
(def c1-raw (clip (mod f1_cutoff) 20.0 20000.0))
(def c2-raw (clip (mod f2_cutoff) 20.0 20000.0))
(def c-inited (gt (read-history c-init-h) 0.5))
(def c1-prev (gswitch c-inited (read-history c1-sm-h) c1-raw))
(def c2-prev (gswitch c-inited (read-history c2-sm-h) c2-raw))
(def f1-base-sm (+ c1-prev (* ctl-sm-a (- c1-raw c1-prev))))
(def f2-base-sm (+ c2-prev (* ctl-sm-a (- c2-raw c2-prev))))
(write-history c1-sm-h f1-base-sm)
(write-history c2-sm-h f2-base-sm)
(write-history c-init-h 1.0)

(def kt-mult (pow (/ f0-hz 261.6256) (clip keytrack 0.0 1.0)))
(def flt-max-hz (min 20000.0 (* 0.45 samplerate)))

;; ±7.5 octaves (~180x frequency sweep!) from the Neural Mod Matrix
(def f1-cut (clip (* (* f1-base-sm kt-mult) (exp (* (* 7.5 dm-f1-cut) 0.69314718056))) 20.0 flt-max-hz))
(def f1-r (clip (+ (mod f1_res) dm-f1-res) 0.0 1.0))
(def f1-q (+ 0.707 (* 7.5 (pow f1-r 2.2))))
(def f1-m (clip (floor (+ f1_mode 0.5)) 0 3))
(def f1-bpn (gswitch (eq f1-m 1) (/ 1.0 (max 1.0 (sqrt f1-q))) 1.0))

(def f2-cut (clip (* (* f2-base-sm kt-mult) (exp (* (* 7.5 dm-f2-cut) 0.69314718056))) 20.0 flt-max-hz))
(def f2-r (clip (+ (mod f2_res) dm-f2-res) 0.0 1.0))
(def f2-q (+ 0.707 (* 7.5 (pow f2-r 2.2))))
(def f2-m (clip (floor (+ f2_mode 0.5)) 0 3))
(def f2-bpn (gswitch (eq f2-m 1) (/ 1.0 (max 1.0 (sqrt f2-q))) 1.0))

(def f1-l (* (svf raw-l f1-cut f1-q f1-m) f1-bpn))
(def f1-r-sig (* (svf raw-r f1-cut f1-q f1-m) f1-bpn))
(def is-par (gt route 0.5))
(def f2-in-l (gswitch is-par raw-l f1-l))
(def f2-in-r (gswitch is-par raw-r f1-r-sig))
(def f2-l (* (svf f2-in-l f2-cut f2-q f2-m) f2-bpn))
(def f2-r-sig (* (svf f2-in-r f2-cut f2-q f2-m) f2-bpn))
(def flt-l (gswitch is-par (* 0.5 (+ f1-l f2-l)) f2-l))
(def flt-r (gswitch is-par (* 0.5 (+ f1-r-sig f2-r-sig)) f2-r-sig))

(def vs (clip vel_sens 0.0 1.0))
(def vel-gain (+ (- 1.0 vs) (* vs (pow latched-vel 1.1))))
(def amp-mod (max 0.0 (+ 1.0 dm-amp)))
(def out-gain (* env (* vel-gain (* (clip (mod level) 0.0 1.5) amp-mod))))
;; Warm soft saturation headroom + Neural Matrix Drive (dst=6)
(def sat-k (clip (* 0.78 (exp (* 1.6 dm-drive))) 0.25 4.5))
(def sat-div (+ (min sat-k 0.78) (* 0.65 (max 0.0 (- sat-k 0.78)))))
(def left (/ (tanh (* (* flt-l out-gain) sat-k)) sat-div))
(def right (/ (tanh (* (* flt-r out-gain) sat-k)) sat-div))

(def probe-keep (* 0.0 (+ (sum p-kv-attn) (sum p-kv-bias))))

(out (+ left probe-keep) 1 @name left)
(out (+ right probe-keep) 2 @name right)
(use-defmacro voice-amp)
(out (voice-amp env left right) 3 @name amp @amp true)
"""
    os.makedirs(os.path.dirname(a.out), exist_ok=True)
    with open(a.out, "w") as f:
        f.write(lisp)
    ui_path = os.path.join(os.path.dirname(a.out), "ui.lisp")
    if os.path.exists(ui_path):
        ui = open(ui_path).read()
        b0 = ui.index(";; BEGIN GENERATED SOUND LIST")
        b1 = ui.index(";; END GENERATED SOUND LIST")
        body = "\n".join(f'    "{n}"' for n in names)
        ui = ui[:b0] + ";; BEGIN GENERATED SOUND LIST (tools/tessera/gen_dsp.py)\n(def ts-sound-options ()\n  '(\n" + body + "))\n" + ui[b1:]
        open(ui_path, "w").write(ui)
    print(f"wrote {a.out} ({len(lisp.splitlines())} lines, {NS} sounds)")


if __name__ == "__main__":
    main()
