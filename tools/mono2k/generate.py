#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""The Mono 2K factory instruments: writes each one's dsp.lisp, ui.lisp and preset bank.

  python3 tools/mono2k/generate.py

Sixteen instruments, one per sound machine of MONO2K, a firmware for the
M-VAVE FM-1 by Sequencist (https://github.com/InigoHernandez/mono2k,
GPL-3.0-only): firmware/src/m2k_dsp.c's machines and the track chain after
them (filters, envelopes, distortion, EQ, rate and bit reduction), with the
laws of tools/gen_tables.py. MONO2K's machines are clean-room designs after
what is published about the Elektron Monomachine's machine families, measured
against one; its DRM- drums follow the voice design of the Erica Synths LXR
(GPL-3.0-only). The sounds in data/ are MONO2K's own factory sounds, copied
by extract.py so this script runs without a firmware checkout.

Written in floats from the firmware's integer DSP: same laws and break
points, the firmware's 16-sample control blocks run per sample.
"""
import json
import math
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DATA = Path(__file__).resolve().parent / "data"
SYNTHS = ROOT / "content/instruments/Synths"
GROUP = "Mono 2K"


def num(x):
    """A number as a DGenLisp literal (no exponent)."""
    if float(x) == int(x) and abs(x) < 1e15:
        return str(int(x))
    text = f"{x:.9f}".rstrip("0")
    return text + "0" if text.endswith(".") else text


def tensor(name, values):
    return f"(def {name} (tensor @shape [{len(values)}] @data [{' '.join(f'{v:.7g}' for v in values)}]))"


def interp(pts, x, log=False):
    for (x0, y0), (x1, y1) in zip(pts, pts[1:]):
        if x0 <= x <= x1:
            t = (x - x0) / (x1 - x0)
            return math.exp(math.log(y0) + t * (math.log(y1) - math.log(y0))) if log else y0 + t * (y1 - y0)
    return pts[0][1] if x < pts[0][0] else pts[-1][1]


# ------------------------------------------------- the firmware's laws (tools/gen_tables.py)
# the chain's filter: each resonance's Q and how far its two-pole sits off the cutoff
LPQ = [(0, .74), (8, .95), (16, 1.6), (24, 2.6), (32, 4.5), (40, 7.5), (48, 12.5), (56, 19), (64, 27.5), (72, 45),
       (80, 68), (88, 130), (96, 210), (104, 300), (112, 500), (120, 750), (127, 1000)]
LPC = [(0, 1.35), (8, 1.22), (16, 1.10), (24, 1.06), (32, 1.03), (40, 1.02), (48, 1.0), (64, 1.0), (80, 0.998),
       (96, 0.9982)]
HPQ = [(0, .80), (8, 1.03), (16, 1.43), (24, 1.9), (32, 3.5), (40, 5.6), (48, 8.7), (56, 15.6), (64, 30), (72, 50),
       (80, 85), (88, 140), (96, 190), (104, 340), (112, 486), (120, 800), (127, 1200)]
HPC = [(0, 1.24), (16, 1.26), (32, 1.114), (48, 1.0), (64, 0.994), (80, 0.999), (96, 0.9982)]
F_LP2 = 2 ** (round(96 * math.log2(1.55)) / 96)
F_HP1 = 2 ** (round(96 * math.log2(1.75)) / 96)


def dist_h(d):
    if d < 64:
        return -1.35 * (64 - d) + 0.34
    if d >= 88:
        return 10.55 + (d - 88) * 0.62
    return interp([(64, 0), (72, 0), (76, 1.95), (80, 4.58), (84, 7.78), (88, 10.55)], d)


def dist_c(d):
    return 0.6 + interp([(64, 5.79), (68, 3.94), (72, 0.0), (76, -2.27), (80, -3.24)], d)


EQC = [(16, 65), (20, 75), (24, 105), (28, 132), (32, 172), (36, 191), (40, 223), (44, 301), (48, 353), (52, 468),
       (56, 544), (60, 630), (64, 829), (68, 991), (72, 1141), (76, 1556), (80, 1898), (84, 2336), (88, 2719),
       (92, 3488), (96, 3957), (100, 5370), (104, 6097), (108, 7749), (112, 9881), (116, 10882)]
_n = len(EQC)
_sx = sum(v for v, _ in EQC)
_sy = sum(math.log2(f) for _, f in EQC)
_sxx = sum(v * v for v, _ in EQC)
_sxy = sum(v * math.log2(f) for v, f in EQC)
EQ_B = (_n * _sxy - _sx * _sy) / (_n * _sxx - _sx * _sx)
EQ_A = (_sy - EQ_B * _sx) / _n
EQUP = [(0, 0), (8, 7.1), (16, 12.0), (24, 16.8), (32, 21.3), (40, 24.7), (48, 29.1), (56, 32.6), (63, 36.1)]
EQDN = [(0, 0), (8, 5.3), (16, 8.6), (24, 12.5), (32, 16.0), (40, 19.8), (48, 24.6), (56, 26.9), (64, 31.1)]
SRRP = [(0, 1.0), (16, 2.823), (24, 3.765), (32, 4.706), (40, 5.647), (48, 6.589), (56, 7.467), (64, 8.471),
        (72, 9.290), (80, 10.182), (88, 11.078), (96, 12.003), (104, 13.001), (112, 14.0), (120, 15.0),
        (127, 15.677)]
FATK = [(0, 1.0), (32, 5.9), (36, 15.7), (40, 20.6), (44, 26.0), (48, 36.5), (52, 47.7), (56, 64.7), (64, 121),
        (72, 280), (80, 560), (88, 1100), (96, 2180), (104, 4260), (112, 8330), (120, 16180), (127, 29000)]
# each machine's clip ceiling against GND-SIN's, dB
DIST_M = {"gsin": 0.0, "gprc": 0.0, "sid": 0.0, "fms": -1.4, "fmd": 0.0, "saw": -10.5, "ens": 1.7, "wav": -7.0,
          "vox": -1.4, "fmp": 0.3, "pul": -2.75, "gnoi": 0.0, "dkik": 0.0, "dsnr": 0.0, "dhat": 0.0, "dcym": 0.0}

CHAIN_TABLES = "\n".join([
    tensor("M2K_LPK", [1 / interp(LPQ, q, True) for q in range(128)]),
    tensor("M2K_HPK", [1 / interp(HPQ, q, True) for q in range(128)]),
    tensor("M2K_LPC", [interp(LPC, q) for q in range(128)]),
    tensor("M2K_HPC", [interp(HPC, q) for q in range(128)]),
    tensor("M2K_DISTH", [10 ** (dist_h(d) / 20) for d in range(128)]),
    tensor("M2K_DISTC", [10 ** (dist_c(d) / 20) for d in range(128)]),
    tensor("M2K_EQGAIN", [10 ** (interp(EQUP if v > 64 else EQDN, abs(v - 64)) / 20) for v in range(128)]),
    tensor("M2K_SRRP", [interp(SRRP, v) for v in range(128)]),
    tensor("M2K_FATK", [interp(FATK, v, True) / 1000 for v in range(128)]),
])

# FM+: the 24 ratio steps, the depth law (an index, rad), the decays' time constants, the feedback
FM_R24 = [1 / 64, 1 / 32, 1 / 16, 3 / 32, 1 / 8, 5 / 32, 3 / 16, 1 / 4, 5 / 16, 3 / 8, 7 / 16, 1 / 2, 5 / 8, 3 / 4,
          7 / 8, 1, 1.25, 1.5, 1.75, 2, 2.5, 3, 3.5, 4]
FM_R24_NAMES = "1/64 1/32 1/16 3/32 1/8 5/32 3/16 1/4 5/16 3/8 7/16 1/2 5/8 3/4 7/8 1 1.25 1.5 1.75 2 2.5 3 3.5 4".split()
FM_IDX = [(0, 0), (4, .005), (8, .025), (12, .047), (16, .083), (20, .135), (24, .199), (28, .27), (32, .351),
          (36, .45), (40, .547), (44, .66), (48, .783), (52, .92), (56, 1.075), (60, 1.23), (64, 1.393), (72, 2.75),
          (80, 4.207), (88, 5.578), (96, 6.983), (104, 8.394), (112, 9.754), (120, 11.2), (127, 12.464)]
FMS_K, FMD_K = 1.13, 1.125
FM_TAU = [(64, 1e9), (68, 150.0), (72, 24.0), (76, 4.85), (80, 1.5), (84, .63), (88, .28), (92, .15), (96, .092),
          (100, .058), (104, .04), (108, .028), (112, .019), (116, .0138), (120, .0107), (124, .0078), (127, .0062)]
FM_FB = [(0, 0), (16, .4), (32, .85), (40, 1.0), (127, 2.6)]
FMD_TAU = [(0, 7.5), (8, 6.0), (16, 2.13), (24, .72), (32, .25), (36, .157), (40, .085), (44, .050), (48, .031),
           (52, .0175), (56, .0095), (60, .0055), (64, .0035)]
FMD_TOP = (12.464 - 11.2) / 7
T_FMR24 = tensor("M2K_FMR24", FM_R24)
T_FMB = tensor("M2K_FMB", [FMS_K * interp(FM_IDX, v) for v in range(128)])
T_FMTAU = tensor("M2K_FMTAU", [interp(FM_TAU, v, True) for v in range(64, 128)])
T_FMFB = tensor("M2K_FMFB", [interp(FM_FB, v) for v in range(128)])
T_FMDV = tensor("M2K_FMDV", [FMD_K * (interp(FM_IDX, v) if v < 128 else 12.464 + FMD_TOP * (v - 127))
                             for v in range(257)])
T_FMDTAU = tensor("M2K_FMDTAU", [interp(FMD_TAU, d, True) for d in range(65)])
FMB64 = FMS_K * interp(FM_IDX, 64)
FMDV64 = FMD_K * interp(FM_IDX, 64)

# SWAV-SAW's square sub against its setting
_SUBX = [(0, -120), (8, -12.9), (16, -8.4), (24, -6.3), (32, -5.0), (48, -3.4), (64, -2.4), (80, -1.7), (96, -1.0),
         (112, -0.5), (127, 0)]


def subx(v):
    if v == 0:
        return 0.0
    for (a0, d0), (a1, d1) in zip(_SUBX, _SUBX[1:]):
        if a0 <= v <= a1:
            d = d0 + (d1 - d0) * (v - a0) / (a1 - a0) if a0 else d1 * v / a1 + 20 * math.log10(max(v, 1) / a1)
            return 10 ** (d / 20)


T_SUBX = tensor("M2K_SUBX", [subx(v) for v in range(128)])

# SWAV-ENS's intervals (first knob value, cents): equal tempered, and the just 3/2 4/3 5/4 6/5 beside them
_JUST = {702: 1200 * math.log2(3 / 2), 498: 1200 * math.log2(4 / 3), 386: 1200 * math.log2(5 / 4),
         316: 1200 * math.log2(6 / 5)}
ENS_PCH = [(0, -1200), (2, -1100), (6, -1000), (10, -900), (14, -800), (18, -702), (22, -700), (26, -600),
           (30, -500), (33, -498), (37, -400), (41, -386), (45, -316), (49, -300), (53, -200), (57, -100),
           (61, None), (64, 100), (68, 200), (72, 300), (76, 316), (80, 386), (84, 400), (88, 498), (92, 500),
           (95, 600), (99, 700), (103, 702), (107, 800), (111, 900), (115, 1000), (119, 1100), (123, 1200)]
_JUST_NAME = {702: "3:2", 498: "4:3", 386: "5:4", 316: "6:5"}


def ens_ratio(c):
    if c is None:
        return 0.0
    return 2 ** (math.copysign(_JUST.get(abs(c), abs(c)), c) / 1200)


def ens_name(c):
    if c is None:
        return "Off"
    if abs(c) in _JUST_NAME:
        return ("+" if c > 0 else "-") + _JUST_NAME[abs(c)]
    return "%+d" % (abs(c) // 100 * (1 if c > 0 else -1))


def ens_index(v):
    return max(i for i, (a, _) in enumerate(ENS_PCH) if a <= v)


T_ENSR = tensor("M2K_ENSR", [ens_ratio(c) for _, c in ENS_PCH])
ENS_NAMES = [ens_name(c) for _, c in ENS_PCH]

# GND-NOIS: RED's weights of white, pink and brown; the pink filter's one-poles and gains
GNOI_RED = (0, 16, 32, 48, 64, 80, 96, 112, 127)
GNOI_RED_W = [(1.0000, 0.0000, 0.0000), (0.7509, 0.4858, 0.0000), (0.5031, 0.9641, 0.0000),
              (0.2588, 1.4364, 0.0000), (0.0146, 1.9105, 0.0000), (0.0000, 1.4341, 0.0917),
              (0.0000, 0.9296, 0.2129), (0.0000, 0.4052, 0.3526), (0.0000, 0.0128, 0.4186)]
GNOI_PINK = ((16.5, 42.15), (264.0, 8.014), (3946.0, 2.448))
GNOI_PINK_W, GNOI_TOP = 0.1848, 14000.0


def _gn_lp(f, fc):
    g = 1 - math.exp(-2 * math.pi * fc / 44100)
    return g / (1 - (1 - g) * complex(math.cos(2 * math.pi * f / 44100), -math.sin(2 * math.pi * f / 44100)))


_PK1K = abs(GNOI_PINK_W + sum(k * _gn_lp(1000.0, fc) for fc, k in GNOI_PINK))
_BR1K = abs(_gn_lp(1000.0, GNOI_PINK[0][0]) * _gn_lp(1000.0, GNOI_TOP))


def gn_w(v, k):
    i = max(j for j in range(len(GNOI_RED)) if GNOI_RED[j] <= v)
    if i == len(GNOI_RED) - 1:
        return GNOI_RED_W[i][k]
    u = (v - GNOI_RED[i]) / (GNOI_RED[i + 1] - GNOI_RED[i])
    return GNOI_RED_W[i][k] + (GNOI_RED_W[i + 1][k] - GNOI_RED_W[i][k]) * u


T_RED = "\n".join(tensor(f"M2K_RED{k}", [gn_w(v, k) for v in range(128)]) for k in range(3))

# VO-6: the formants by VOC1 and VOC2, the voice and the noise by VOIC
VO_F1 = {0: 199, 4: 210, 8: 220, 12: 230, 16: 236, 20: 242, 24: 255, 28: 265, 32: 274, 36: 284, 40: 292, 44: 298,
         48: 310, 52: 319, 56: 330, 60: 355, 64: 368, 68: 400, 72: 415, 76: 426, 80: 447, 84: 468, 88: 483, 92: 505,
         96: 531, 100: 543, 104: 560, 108: 573, 112: 594, 116: 622, 120: 651, 124: 668, 127: 702}
VO_F2 = {0: 457, 4: 472, 8: 493, 12: 416, 16: 416, 20: 417, 24: 418, 28: 416, 32: 776, 36: 801, 40: 847, 44: 884,
         48: 955, 52: 997, 56: 1045, 60: 1126, 64: 1164, 68: 1226, 72: 1297, 76: 1381, 80: 1435, 84: 1523, 88: 1605,
         92: 1691, 96: 1779, 100: 1859, 104: 1985, 108: 2100, 112: 2195, 116: 2300, 120: 2481, 124: 2635, 127: 2757}
VO_BW = (100.9, 63.2, 127.2, 246.2)
VO_F34 = (2495.3, 3527.1)
VO_GV = {0: 1.0, 4: 1.0, 8: 1.028, 12: 1.027, 16: 1.024, 20: 1.02, 24: 1.016, 28: 1.012, 32: 1.006, 36: 1.004,
         40: 1.0, 44: 0.992, 48: 0.986, 52: 0.979, 56: 0.965, 60: 0.951, 64: 0.935, 68: 0.917, 72: 0.883, 76: 0.849,
         80: 0.805, 84: 0.745, 88: 0.676, 92: 0.588, 96: 0.488, 100: 0.358, 104: 0.319, 108: 0.279, 112: 0.24,
         116: 0.201, 120: 0.131, 124: 0.064, 127: 0.0}
VO_GN = {0: 0.0, 4: 0.0, 8: 0.0, 12: 0.0, 16: 0.0, 20: 0.049, 24: 0.081, 28: 0.109, 32: 0.139, 36: 0.161, 40: 0.185,
         44: 0.222, 48: 0.251, 52: 0.285, 56: 0.328, 60: 0.373, 64: 0.418, 68: 0.465, 72: 0.524, 76: 0.58, 80: 0.641,
         84: 0.703, 88: 0.765, 92: 0.826, 96: 0.882, 100: 0.936, 104: 0.976, 108: 0.995, 112: 0.992, 116: 1.0,
         120: 1.0, 124: 1.0, 127: 1.0}


def curve(tab, log=False):
    pts = sorted(tab.items())
    return [interp(pts, v, log) for v in range(128)]


T_VOX = "\n".join([tensor("M2K_VOF1", curve(VO_F1, True)), tensor("M2K_VOF2", curve(VO_F2, True)),
                   tensor("M2K_VOGV", curve(VO_GV)), tensor("M2K_VOGN", curve(VO_GN))])


# SID-6581's MIX: the triangle AND the saw as 12-bit values over a cycle, its mean taken off
def _sid_mix():
    out = []
    for i in range(4096):
        ph = i << 20
        tri = ((ph ^ (0xFFFFFFFF if ph & 0x80000000 else 0)) << 1) & 0xFFFFFFFF
        out.append((((tri & ph) >> 20) - 1024) / 2048 * 15 / 32)
    return out


T_SIDMIX = tensor("M2K_SIDMIX", _sid_mix())


# GND-PERC's GRIT: the 93-step loop of an 8-bit console's short noise
def _nes93():
    x, out = 1, []
    for _ in range(93):
        bit = (x ^ (x >> 6)) & 1
        x = (x >> 1) | (bit << 14)
        out.append(1.0 if x & 1 else -1.0)
    return out


T_NES = tensor("M2K_NES", _nes93())

# ---------------------------------------------------------------- shared DSP source
INPUTS = """(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))"""

_XOR_BITS = "\n".join(
    f"  (def a{i} (% (floor (/ lo {2 ** i})) 2))\n  (def b{i} (% (floor (/ mask {2 ** i})) 2))" for i in range(15))
_XOR_AND = " ".join(f"(* {2 ** i} a{i} b{i})" for i in range(15))

MACROS = f"""(defmacro m2k-frac (x)
  (- x (floor x)))
(defmacro m2k-sq (v)
  (* (/ v 127) (/ v 127)))
(defmacro m2k-z1 (x)
  (make-history z_h)
  (def previous (read-history z_h))
  (write-history z_h x)
  previous)
; A note starts on the trigger, or on a gate that opens without one.
(defmacro m2k-onset (gate_sig trig)
  (make-history g_h)
  (def opened (* (gt gate_sig 0.5) (lte (read-history g_h) 0.5)))
  (write-history g_h gate_sig)
  (max (gt trig 0.5) opened))
(defmacro m2k-age (on)
  (make-history t_h)
  (def seconds (gswitch on 0 (read-history t_h)))
  (write-history t_h (+ seconds (/ 1 samplerate)))
  seconds)
; A phase in cycles, read before it advances; `rst` restarts it at zero.
(defmacro m2k-phase (hz rst)
  (make-history ph_h)
  (def ph (gswitch rst 0 (read-history ph_h)))
  (write-history ph_h (m2k-frac (+ ph (/ hz samplerate))))
  ph)
(defmacro m2k-wrapped (ph)
  (make-history w_h)
  (def fell (lt ph (read-history w_h)))
  (write-history w_h ph)
  fell)
; 1 for one sample each cycle of `hz`.
(defmacro m2k-clock (hz)
  (make-history c_h)
  (def advanced (+ (read-history c_h) (/ hz samplerate)))
  (write-history c_h (m2k-frac advanced))
  (gte advanced 1))
; An envelope that starts at 1 on `on` and is multiplied by `coef` each sample.
(defmacro m2k-decay (on coef)
  (make-history e_h)
  (def e (gswitch on 1 (read-history e_h)))
  (write-history e_h (* e coef))
  e)
; The firmware's machine envelope times: to -60 dB in 1 ms x 2^(v / 10) (0: 0.3 ms).
(defmacro m2k-etime-coef (v)
  (exp (/ -6.9078 (* (gswitch (lt v 0.5) 0.0003 (* 0.001 (pow 2 (/ v 10)))) samplerate))))
; A rising PolyBLEP saw, -1..1, for a phase in cycles and its step per sample.
(defmacro m2k-saw (ph dt)
  (def d (max dt 0.0000001))
  (def head (- 1 (/ ph d)))
  (def tail (- 1 (/ (- 1 ph) d)))
  (+ (- (* 2 ph) 1)
     (gswitch (lt ph d) (* head head) (gswitch (lt (- 1 ph) d) (* -1 tail tail) 0))))
; a plain one-pole, y += a (x - y)
(defmacro m2k-op1 (x a)
  (make-history y_h)
  (def y (+ (read-history y_h) (* a (- x (read-history y_h)))))
  (write-history y_h y)
  y)
; a zero-delay one-pole low-pass, G = g / (1 + g)
(defmacro m2k-op (x gg)
  (make-history s_h)
  (def v (* (- x (read-history s_h)) gg))
  (def y (+ v (read-history s_h)))
  (write-history s_h (+ y v))
  y)
; The chain's zero-delay two-pole (g = tan(pi fc / fs), k = 1 / Q): low-pass,
; band-pass, and the high-pass, whose states the clip's ceiling holds.
(defmacro m2k-lp (x g k)
  (make-history s1_h)
  (make-history s2_h)
  (def a1 (/ 1 (+ 1 (* g (+ g k)))))
  (def a2 (* g a1))
  (def v3 (- x (read-history s2_h)))
  (def v1 (+ (* a1 (read-history s1_h)) (* a2 v3)))
  (def v2 (+ (read-history s2_h) (* a2 (read-history s1_h)) (* g a2 v3)))
  (write-history s1_h (clip (- (* 2 v1) (read-history s1_h)) -8192 8192))
  (write-history s2_h (clip (- (* 2 v2) (read-history s2_h)) -8192 8192))
  v2)
(defmacro m2k-bp (x g k)
  (make-history s1_h)
  (make-history s2_h)
  (def a1 (/ 1 (+ 1 (* g (+ g k)))))
  (def a2 (* g a1))
  (def v3 (- x (read-history s2_h)))
  (def v1 (+ (* a1 (read-history s1_h)) (* a2 v3)))
  (def v2 (+ (read-history s2_h) (* a2 (read-history s1_h)) (* g a2 v3)))
  (write-history s1_h (clip (- (* 2 v1) (read-history s1_h)) -8192 8192))
  (write-history s2_h (clip (- (* 2 v2) (read-history s2_h)) -8192 8192))
  v1)
(defmacro m2k-hp (x g k ceil)
  (make-history s1_h)
  (make-history s2_h)
  (def a1 (/ 1 (+ 1 (* g (+ g k)))))
  (def a2 (* g a1))
  (def v3 (- x (read-history s2_h)))
  (def v1 (+ (* a1 (read-history s1_h)) (* a2 v3)))
  (def v2 (+ (read-history s2_h) (* a2 (read-history s1_h)) (* g a2 v3)))
  (write-history s1_h (clip (- (* 2 v1) (read-history s1_h)) (* -1 ceil) ceil))
  (write-history s2_h (clip (- (* 2 v2) (read-history s2_h)) (* -1 ceil) ceil))
  (- x (* k v1) v2))
; FOLD: a triangle fold of anything past full scale
(defmacro m2k-fold (y)
  (def p (% (+ y 1) 4))
  (- (gswitch (gt p 2) (- 4 p) p) 1))
; XOR: the sample as 16 bits, its low 15 XORed with `mask`
(defmacro m2k-xor (s mask)
  (def v (floor (* s 32767)))
  (def lo (- v (* 32768 (floor (/ v 32768)))))
{_XOR_BITS}
  (def both (+ {_XOR_AND}))
  (/ (+ (- v lo) lo mask (* -2 both)) 32768))
; SRR: resampled at `rate` (cycles a sample) and joined by straight lines
(defmacro m2k-srr (s rate on)
  (make-history acc_h)
  (make-history hold_h)
  (make-history prev_h)
  (def advanced (+ (read-history acc_h) rate))
  (def tick (gte advanced 1))
  (def acc (gswitch tick (- advanced 1) advanced))
  (def prev (gswitch tick (read-history hold_h) (read-history prev_h)))
  (def hold (gswitch tick s (read-history hold_h)))
  (write-history acc_h acc)
  (write-history hold_h hold)
  (write-history prev_h prev)
  (gswitch on (+ prev (* (- hold prev) acc)) s))
; The amp envelope. ATK rises to full as the square of its time, 1 ms +
; 16.4 ms (e^(0.0505 v) - 1) (0: a straight 1 ms); HOLD is v / 32 beat at 120
; BPM (127: while the note lasts); DEC and REL fall to -60 dB in 4 ms + twice
; ATK's time (DEC 127: none). SUS past 0 makes it an ADSR, the decay falling
; to (v / 127)^2 and holding. The note's end releases it; with `ring` it ends
; only what waits for it (HOLD 127, DEC 127, a sustain), as the firmware's
; sequencer plays a step. `hard` starts each attack from silence.
(defmacro m2k-amp (held on atk hold dec sus rel ring hard)
  (make-history lv_h)
  (make-history ph_h)
  (make-history st_h)
  (make-history hd_h)
  (def lv0 (read-history lv_h))
  (def lin (lt atk 0.5))
  (def atk_s (gswitch lin 0.00109 (+ 0.001 (* 0.016379 (- (exp (* 0.050519 atk)) 1)))))
  (def dec_c (exp (/ -6.907755 (* (+ 0.004 (* 0.032758 (- (exp (* 0.050519 dec)) 1))) samplerate))))
  (def rel_c (exp (/ -6.907755 (* (+ 0.004 (* 0.032758 (- (exp (* 0.050519 rel)) 1))) samplerate))))
  (def sus_on (gt sus 0))
  (def sus_lv (m2k-sq sus))
  (def ended (not held))
  (def let_go (* ended (max (lt ring 0.5) sus_on)))
  (def hold_inf (gte hold 126.5))
  (def dec_inf (gte dec 126.5))
  (def st (gswitch on 1 (read-history st_h)))
  (def ph0 (gswitch on (gswitch hard 0 (gswitch lin lv0 (sqrt lv0))) (read-history ph_h)))
  (def ph_a (min 1 (+ ph0 (/ 1 (* atk_s samplerate)))))
  (def a_done (gte ph_a 1))
  (def a_quit (* sus_on ended))
  (def lv_a (gswitch a_quit lv0 (gswitch lin ph_a (* ph_a ph_a))))
  (def st_a (gswitch a_quit 4 (gswitch a_done 2 1)))
  (def hd (gswitch (* (eq st 1) a_done) (* hold 0.015625 samplerate) (read-history hd_h)))
  (def st_h2 (gswitch (gswitch hold_inf ended let_go) 4 (gswitch (* (not hold_inf) (lte hd 0)) 3 2)))
  (def falling (gswitch sus_on (+ sus_lv (* (- lv0 sus_lv) dec_c)) (* lv0 dec_c)))
  (def d_quit (max let_go (* dec_inf (not sus_on) ended)))
  (def d_dead (* (not sus_on) (not dec_inf) (lt falling 0.00003)))
  (def lv_d (gswitch (max d_quit dec_inf) lv0 (gswitch d_dead 0 falling)))
  (def st_d (gswitch d_quit 4 (gswitch d_dead 0 3)))
  (def r_dead (lt (* lv0 rel_c) 0.00003))
  (def lv (selector (+ st 1) 0 lv_a lv0 lv_d (gswitch r_dead 0 (* lv0 rel_c))))
  (write-history st_h (selector (+ st 1) 0 st_a st_h2 st_d (gswitch r_dead 0 4)))
  (write-history ph_h ph_a)
  (write-history hd_h (gswitch (eq st 2) (- hd 1) hd))
  (write-history lv_h lv))
; The filter envelope: a straight attack, a straight decay to zero (127:
; stays). FSUS past 0 holds that share of full while the note lasts, then
; falls at FREL's time.
(defmacro m2k-fenv (held on fatk fdec fsus frel)
  (make-history lv_h)
  (make-history st_h)
  (def lv0 (gswitch on 0 (read-history lv_h)))
  (def st (gswitch on 1 (read-history st_h)))
  (def ended (not held))
  (def s_on (gt fsus 0))
  (def s_lv (/ fsus 127))
  (def up (/ 1 (* (peek M2K_FATK fatk) samplerate)))
  (def dn (gswitch (gte fdec 126.5) 0 (/ 1 (* 0.863 (pow 1.565 (/ (- fdec 64) 8)) samplerate))))
  (def rl (gswitch (gte frel 126.5) 0 (/ 1 (* 0.863 (pow 1.565 (/ (- frel 64) 8)) samplerate))))
  (def a_quit (* s_on ended))
  (def rising (min 1 (+ lv0 up)))
  (def toward (gswitch (gt lv0 s_lv) (max s_lv (- lv0 dn)) (min s_lv (+ lv0 dn))))
  (def lv (selector (+ st 1) 0
    (gswitch a_quit lv0 rising)
    (gswitch s_on (gswitch ended lv0 toward) (max 0 (- lv0 dn)))
    (max 0 (- lv0 rl))))
  (write-history st_h (selector (+ st 1) 0
    (gswitch a_quit 3 (gswitch (gte rising 1) 2 1))
    (gswitch (* s_on ended) 3 2)
    3))
  (write-history lv_h lv))"""

TRACK_MACROS = """; PORT: the pitch glides to a note played over a sounding one, a time constant
; of 0.8 ms x 2^(v / 13)
(defmacro m2k-glide (hz port jump)
  (make-history l_h)
  (def target (log hz))
  (def l (gswitch (max jump (lte port 0) (eq (read-history l_h) 0)) target
    (+ (read-history l_h) (* (- target (read-history l_h))
      (- 1 (exp (/ -1 (* 0.0008 (pow 2 (/ port 13)) samplerate))))))))
  (write-history l_h l)
  (exp l))
; An LFO, in knob steps of what it moves. SPD is a cycle in 2^((84 - SPD) / 12)
; beats at 120 BPM on the firmware's clock (1.45 % slow), MULT doubling it, up
; to 345 Hz; a trig restarts it at PHAS (TRIG), samples it (HOLD) or plays one
; cycle or half of one and stops (ONE, HALF). DPTH's distance from 64, squared,
; is the swing: 128 steps at the ends.
(defmacro m2k-lfo (dest wave trig mult spd phas dpth on)
  (make-history ph_h)
  (make-history done_h)
  (make-history rnd_h)
  (make-history hold_h)
  (def hz (gswitch (lte spd 0) 0 (min 344.53 (* (/ 1.97142 (pow 2 (/ (- 84 spd) 12))) (pow 2 mult)))))
  (def start (/ phas 128))
  (def restart (* on (gte trig 1) (not (eq trig 2))))
  (def ph0 (gswitch restart start (read-history ph_h)))
  (def done0 (gswitch restart 0 (read-history done_h)))
  (def moved (+ ph0 (/ hz samplerate)))
  (def wrapped (* (not done0) (gte moved 1)))
  (def rnd (gswitch wrapped (- (* 2 (noise)) 1) (read-history rnd_h)))
  (def was (m2k-frac (- ph0 start)))
  (def now (m2k-frac (- moved start)))
  (def one_end (* (eq trig 3) (not done0) (lt now was)))
  (def half_end (* (eq trig 4) (not done0) (gte now 0.5) (lt was 0.5)))
  (def ph (gswitch done0 ph0
    (gswitch one_end (m2k-frac (+ start 0.999999)) (gswitch half_end (m2k-frac (+ start 0.5)) (m2k-frac moved)))))
  (def fall (- 1 ph))
  (def shape (selector (+ wave 1)
    (- 1 (abs (- (* 4 ph) 2)))
    (sin (* twopi ph))
    (gswitch (lt ph 0.5) 1 -1)
    (- 1 (* 2 ph))
    (* fall fall fall fall)
    ph
    rnd))
  (def held (gswitch (* on (eq trig 2)) shape (read-history hold_h)))
  (write-history ph_h ph)
  (write-history done_h (max done0 one_end half_end))
  (write-history rnd_h rnd)
  (write-history hold_h held)
  (def d (- dpth 64))
  (* (gt dest 0) (gswitch (eq trig 2) held shape) 128 (gswitch (lt d 0) (/ (* -1 d d) 4096) (/ (* d d) 3969))))"""

SPACE_MACROS = """; The MOD effect, on one triangle LFO of 0.1 .. 10 Hz: a chorus (7 .. 17 ms,
; swept), a flanger (0.5 .. 5 ms, fed back) or a phaser (four allpasses swept
; from 0.1 to 0.9, fed back). The chorus and the flanger are stereo: two taps
; swept in opposite ways, their mean the middle and half their difference the
; side. Returns (mid side).
(defmacro m2k-mod (x)
  (def tri (- 1 (abs (- (* 2 (m2k-phase (* 0.1 (pow 100 (/ p_mod_rate 127))) 0)) 1))))
  (def wet (/ (* 2 p_mod_mix) 256))
  (def at44 (/ samplerate 44100))
  (def flanging (eq mod_kind 1))
  (def base (gswitch flanging 20 309))
  (def swing (* (gswitch flanging 1.5625 3.4453125) p_mod_depth))
  (make-history fb_h)
  (def line (+ x (gswitch flanging (* 0.54932 (read-history fb_h)) 0)))
  (def tap_a (delay line (* at44 (+ base (* tri swing)))))
  (def tap_b (delay line (* at44 (+ base (* (- 1 tri) swing)))))
  (write-history fb_h tap_a)
  (make-history a0_h)
  (make-history a1_h)
  (make-history a2_h)
  (make-history a3_h)
  (make-history pfb_h)
  (def a (+ 0.1 (* tri p_mod_depth 0.0062866)))
  (def u0 (- (+ x (* 0.5 (read-history pfb_h))) (* a (read-history a0_h))))
  (def v0 (+ (* a u0) (read-history a0_h)))
  (def u1 (- v0 (* a (read-history a1_h))))
  (def v1 (+ (* a u1) (read-history a1_h)))
  (def u2 (- v1 (* a (read-history a2_h))))
  (def v2 (+ (* a u2) (read-history a2_h)))
  (def u3 (- v2 (* a (read-history a3_h))))
  (def v3 (+ (* a u3) (read-history a3_h)))
  (write-history a0_h (clip u0 -2 2))
  (write-history a1_h (clip u1 -2 2))
  (write-history a2_h (clip u2 -2 2))
  (write-history a3_h (clip u3 -2 2))
  (write-history pfb_h (clip v3 -2 2))
  (def phasing (eq mod_kind 2))
  (def wet_mid (gswitch phasing v3 (* 0.5 (+ tap_a tap_b))))
  (tuple (gswitch (gt p_mod_mix 0) (+ x (* (- wet_mid x) wet)) x)
    (gswitch (* (gt p_mod_mix 0) (not phasing)) (* 0.5 (- tap_a tap_b) wet) 0)))
; The delay line's 8-bit mu-law: what goes round is rounded to its steps. Under
; `gate` a sample takes the step below, so a tail ends in silence.
(defmacro m2k-mulaw (x gate)
  (def mag (min 32635 (* (abs x) 32768)))
  (def seg (clip (- (floor (* 1.442695 (log (+ mag 132)))) 7) 0 7))
  (def stp (pow 2 (+ seg 3)))
  (def man (clip (- (floor (/ (+ mag 132) stp)) 16) 0 15))
  (def dec (- (* (+ (* man 8) 132) (pow 2 seg)) 132))
  (* (sign x) (/ (gswitch (* (lt mag gate) (gte dec mag)) (max 0 (- dec stp)) dec) 32768)))
; The track's delay: DTIM 256ths of a note at 120 BPM plus 7.6 ms; feedback
; DFB / 64; the echoes through a one-pole high-pass at DBAS and a low-pass
; DWID above it. A send over 64 is ping-pong: a sum and a difference line, the
; echo crossing sides on every pass (it needs a pan off centre to start on a
; side). Returns the echoes (left right).
(defmacro m2k-delay (x)
  (make-history time_h)
  (make-history e0_h)
  (make-history e1_h)
  (def target (* samplerate (+ 0.00757 (* 0.0078125 p_dly_time))))
  (def time (gswitch (lt (read-history time_h) 1) target
    (+ (read-history time_h) (* (- target (read-history time_h)) (- 1 (exp (/ -1 (* 0.0116 samplerate))))))))
  (write-history time_h time)
  (def dual (gt dly_send 64))
  (def fb (/ p_dly_fb 64))
  (def gate (gswitch (lt p_dly_fb 64) (/ 1024 (- 64 p_dly_fb)) 0))
  (def hp_a (- 1 (exp (/ (* -1 twopi (min 10000 (* 500 (pow 2 (/ (- p_dly_base 64) 11.5))))) samplerate))))
  (def lp_hz (* 900 (pow 2 (/ (- (min 127 (+ p_dly_base p_dly_width)) 64) 11.5))))
  (def lp_a (gswitch (gt lp_hz 10000) 1 (- 1 (exp (/ (* -1 twopi lp_hz) samplerate)))))
  (def y0 (delay (m2k-mulaw (+ (* x (gswitch dual (+ pan_l pan_r) 1)) (* fb (read-history e0_h))) gate) time))
  (def y1 (delay (m2k-mulaw (gswitch dual (- (* x (- pan_l pan_r)) (* fb (read-history e1_h))) 0) gate) time))
  (def h0 (m2k-op1 y0 hp_a))
  (def h1 (m2k-op1 y1 hp_a))
  (def e0 (m2k-op1 (- y0 h0) lp_a))
  (def e1 (m2k-op1 (- y1 h1) lp_a))
  (write-history e0_h e0)
  (write-history e1_h e1)
  (tuple (gswitch dual (* 0.5 (- e0 e1)) (* e0 pan_l)) (gswitch dual (* 0.5 (+ e0 e1)) (* e0 pan_r))))"""

# the chain's own parameters: (name, default, modulated)
CHAIN_PARAMS = [
    ("amp_atk", 0, False), ("amp_hold", 0, False), ("amp_dec", 64, False), ("amp_sus", 0, False),
    ("amp_rel", 64, False), ("ring", 0, False),
    ("flt_base", 0, True), ("flt_wdth", 127, True), ("flt_hpq", 0, True), ("flt_lpq", 0, True),
    ("flt_atk", 0, False), ("flt_dec", 32, False), ("flt_sus", 0, False), ("flt_rel", 32, False),
    ("flt_bof", 64, True), ("flt_wof", 64, True),
    ("fx_dist", 64, True), ("fx_eqf", 64, True), ("fx_eqg", 64, True), ("fx_srr", 0, True),
    ("fx_bits", 0, False), ("fx_fold", 0, True), ("fx_xor", 0, False),
    ("vol", 64, True), ("level", 100, True), ("pan", 64, True), ("ptch", 64, True), ("port", 0, False),
    ("mod_type", 0, False), ("mod_rate", 40, False), ("mod_depth", 64, False), ("mod_mix", 0, True),
    ("dly_time", 64, False), ("dly_send", 64, True), ("dly_fb", 32, False), ("dly_base", 0, False),
    ("dly_width", 127, False),
] + [(f"lfo{l}_{part}", default, False) for l in (1, 2, 3)
     for part, default in (("dest", 0), ("wave", 0), ("trig", 0), ("mult", 0), ("spd", 32), ("phas", 0), ("dpth", 64))]
# a choice's last index, for the parameters that are one
CHAIN_CHOICES = {"ring": 1, "mod_type": 2, "lfo_wave": 6, "lfo_trig": 4, "lfo_mult": 7}
# what an LFO can move besides the machine's own knobs, in its menu's order: (name, label)
LFO_CHAIN_DESTS = [
    ("ptch", "Pitch"), ("vol", "Volume"), ("level", "Level"), ("pan", "Pan"),
    ("amp_dec", "Amp Decay"), ("amp_rel", "Amp Release"), ("amp_sus", "Amp Sustain"),
    ("flt_base", "Filter Base"), ("flt_wdth", "Filter Width"), ("flt_hpq", "HP Res"), ("flt_lpq", "LP Res"),
    ("flt_dec", "Filter Decay"), ("flt_bof", "Env > Base"), ("flt_wof", "Env > Width"),
    ("fx_dist", "Distortion"), ("fx_eqf", "EQ Freq"), ("fx_eqg", "EQ Gain"), ("fx_srr", "Rate Reduce"),
    ("fx_fold", "Wavefold"), ("mod_rate", "Mod Rate"), ("mod_depth", "Mod Depth"), ("mod_mix", "Mod Mix"),
    ("dly_time", "Delay Time"), ("dly_send", "Delay Send"), ("dly_fb", "Delay Feedback"),
    ("dly_base", "Delay Base"), ("dly_width", "Delay Width"),
]
LFO_WAVES = ["Triangle", "Sine", "Square", "Saw", "Exp", "Ramp", "Random"]
LFO_TRIGS = ["Free", "Trig", "Hold", "One", "Half"]
LFO_MULTS = ["x1", "x2", "x4", "x8", "x16", "x32", "x64", "x128"]
MOD_TYPES = ["Chorus", "Flanger", "Phaser"]
# kit index of each chain parameter (m2k.h)
CHAIN_KIT = {"amp_atk": 8, "amp_hold": 9, "amp_dec": 10, "amp_rel": 11, "amp_sus": 71, "fx_dist": 12, "vol": 13,
             "flt_base": 16, "flt_wdth": 17, "flt_hpq": 18, "flt_lpq": 19, "flt_atk": 20, "flt_dec": 21,
             "flt_bof": 22, "flt_wof": 23, "flt_sus": 72, "flt_rel": 73, "fx_eqf": 24, "fx_eqg": 25, "fx_srr": 26,
             "fx_bits": 32, "fx_fold": 33, "fx_xor": 34, "level": 37, "pan": 14, "port": 15, "ptch": 36,
             "mod_rate": 67, "mod_depth": 68, "mod_mix": 69, "dly_time": 27, "dly_send": 28, "dly_fb": 29,
             "dly_base": 30, "dly_width": 31}

CHAIN = f"""; ---- the track chain: EQ, the low-pass before the clip, the high-pass, then
; MONO2K's own fold and XOR, the amp, the MOD effect, VOL, rate and bit
; reduction, the pan, and the track's delay
(def flt_env (m2k-fenv held onset flt_atk p_flt_dec flt_sus flt_rel))
(def nyq (min 18000 (* 0.45 samplerate)))
(def bofs (- p_flt_bof 64))
(def wofs (- p_flt_wof 64))
; BASE and WDTH count eighths of an octave: the high-pass sits 2^((BASE - 16) / 8)
; times the note, the low-pass WDTH steps over it. The envelope moves each by
; 7 d |d| / 256 steps at full.
(def step_hp (+ p_flt_base (* 0.02734375 bofs (abs bofs) flt_env)))
(def step_lp (+ step_hp p_flt_wdth (* 0.02734375 wofs (abs wofs) flt_env)))
(def hp_hz (* key_hz (pow 2 (/ (- step_hp 16) 8))))
(def lp_hz (* key_hz (pow 2 (/ (- step_lp 16) 8))))
(def lp_g (tan (/ (* 0.5 twopi (clip (* lp_hz (peek M2K_LPC p_flt_lpq)) 8.1758 nyq)) samplerate)))
(def lp_k (peek M2K_LPK p_flt_lpq))
(def hp_g (tan (/ (* 0.5 twopi (clip (* hp_hz (peek M2K_HPC p_flt_hpq)) 8.1758 nyq)) samplerate)))
(def hp_k (peek M2K_HPK p_flt_hpq))
(def lp2_t (tan (/ (* 0.5 twopi (clip (* lp_hz {num(F_LP2)}) 8.1758 nyq)) samplerate)))
(def lp2_g (/ lp2_t (+ 1 lp2_t)))
(def hp1_t (tan (/ (* 0.5 twopi (clip (* hp_hz {num(F_HP1)}) 8.1758 nyq)) samplerate)))
(def hp1_g (/ hp1_t (+ 1 hp1_t)))
; DIST: headroom below 64, a gain into the clip above 72; the ceiling falls
; between 64 and 80, each machine's its own.
(def dist_gain (peek M2K_DISTH p_fx_dist))
(def ceil (* (peek M2K_DISTC p_fx_dist) @@DISTM@@))
; EQ: a band added to the signal, Q 2.2; a cut is the inverse of a boost as deep
(def eq_on (gt (abs (- p_fx_eqg 64)) 0.001))
(def eq_gb (peek M2K_EQGAIN p_fx_eqg))
(def eq_g (tan (/ (* 0.5 twopi (min nyq (pow 2 (+ {num(EQ_A)} (* {num(EQ_B)} p_fx_eqf))))) samplerate)))
(def eq_k (gswitch (gt p_fx_eqg 64) 0.4545455 (* 0.4545455 eq_gb)))
(def eq_c (* (gswitch (gt p_fx_eqg 64) 1 -1) (- eq_gb 1) 0.4545455))
(def fold_gain (+ 1 (* 0.0234375 p_fx_fold)))
(def xor_n (floor fx_xor))
(def xor_mask (% (* 2 xor_n xor_n) 32768))
(def vol_gain (* 1.758 (m2k-sq p_vol)))
(def mod_kind (clip (round mod_type) 0 2))
(def pan_l (cos (* 0.012368475 p_pan)))
(def pan_r (cos (* 0.012368475 (- 127 p_pan))))
(def srr_rate (min 1 (/ 44100 (* (peek M2K_SRRP p_fx_srr) samplerate))))
(def bits_step (/ (pow 2 (floor (/ (* fx_bits 14) 128))) 32768))
(defmacro m2k-chain (x)
  (def driven (* x dist_gain))
  (def banded (gswitch eq_on (+ driven (* (m2k-bp driven eq_g eq_k) eq_c)) driven))
  (def lowpassed (clip (m2k-lp banded lp_g lp_k) (* -1 ceil) ceil))
  (def highpassed (m2k-hp lowpassed hp_g hp_k ceil))
  (def tail (- highpassed (m2k-op highpassed hp1_g)))
  (def filtered (m2k-op (m2k-op tail lp2_g) lp2_g))
  (def folded (gswitch (gt p_fx_fold 0) (m2k-fold (* (clip filtered -1 1) fold_gain)) filtered))
  (def mangled (gswitch (gte xor_n 1) (m2k-xor (clip folded -1 1) xor_mask) folded))
  (* mangled amp_env))
; what follows the MOD effect: VOL (applied by the caller), SRR, BITS
(defmacro m2k-tail (levelled)
  (def reduced (m2k-srr levelled srr_rate (gt p_fx_srr 0)))
  ; (the firmware's integers settle to exactly nothing; a float tail must not read as one step down)
  (def settled (gswitch (lt (abs reduced) 0.00003) 0 (clip reduced -1 1)))
  (gswitch (gt bits_step 0.00004) (* (floor (/ settled bits_step)) bits_step) reduced))"""

OUT_MONO = """; The side (the MOD effect's, high-passed twice at 160 Hz so the low end stays
; in the middle) is added after the pan. A track clips just under
; full scale, a channel at a time; the echoes join after it.
(def (mod_mid mod_side) (m2k-mod (m2k-chain mach_mid)))
(def mid_out (m2k-tail (* mod_mid vol_gain)))
(def mod_wide (* mod_side vol_gain))
(def mod_wide_1 (- mod_wide (m2k-op mod_wide (/ (tan (/ (* 0.5 twopi 160) samplerate)) (+ 1 (tan (/ (* 0.5 twopi 160) samplerate)))))))
(def mod_wide_2 (- mod_wide_1 (m2k-op mod_wide_1 (/ (tan (/ (* 0.5 twopi 160) samplerate)) (+ 1 (tan (/ (* 0.5 twopi 160) samplerate)))))))
(def side_out (* 0.70711 (m2k-tail mod_wide_2)))
(def (echo_l echo_r) (m2k-delay (* (clip mid_out -0.984 0.984) (/ (abs (- p_dly_send 64)) 64))))
(def out_gain (* (m2k-sq p_level) velocity))
(def voice_left (* (+ (clip (+ (* mid_out pan_l) side_out) -0.984 0.984) echo_l) out_gain))
(def voice_right (* (+ (clip (- (* mid_out pan_r) side_out) -0.984 0.984) echo_r) out_gain))
(out voice_left 1 @name left)
(out voice_right 2 @name right)
(use-defmacro voice-amp)
(out (voice-amp amp_env voice_left voice_right) 3 @name amp @amp true)"""

OUT_STEREO = """; The side (the MOD effect's, high-passed twice at 160 Hz so the low end stays
; in the middle; the machine's own goes through a chain of its own) is added after the pan. A track clips just under
; full scale, a channel at a time; the echoes join after it.
(def (mod_mid mod_side) (m2k-mod (m2k-chain mach_mid)))
(def mid_out (m2k-tail (* mod_mid vol_gain)))
(def mod_wide (* mod_side vol_gain))
(def mod_wide_1 (- mod_wide (m2k-op mod_wide (/ (tan (/ (* 0.5 twopi 160) samplerate)) (+ 1 (tan (/ (* 0.5 twopi 160) samplerate)))))))
(def mod_wide_2 (- mod_wide_1 (m2k-op mod_wide_1 (/ (tan (/ (* 0.5 twopi 160) samplerate)) (+ 1 (tan (/ (* 0.5 twopi 160) samplerate)))))))
(def side_out (* 0.70711 (+ (m2k-tail mod_wide_2) (m2k-tail (* (m2k-chain mach_side) vol_gain)))))
(def (echo_l echo_r) (m2k-delay (* (clip mid_out -0.984 0.984) (/ (abs (- p_dly_send 64)) 64))))
(def out_gain (* (m2k-sq p_level) velocity))
(def voice_left (* (+ (clip (+ (* mid_out pan_l) side_out) -0.984 0.984) echo_l) out_gain))
(def voice_right (* (+ (clip (- (* mid_out pan_r) side_out) -0.984 0.984) echo_r) out_gain))
(out voice_left 1 @name left)
(out voice_right 2 @name right)
(use-defmacro voice-amp)
(out (voice-amp amp_env voice_left voice_right) 3 @name amp @amp true)"""

TUNE = "(def tune_st (/ (- p_tune 64) 32))"
DRM_MACROS = """; The drums' time law, after the LXR's: (127 + K v) / (2 (127 - v)) steps of 64
; samples at 44.1 kHz; and its curve, c x / ((127 - c) + (2 c - 127) x).
(defmacro m2k-lxr (v k)
  (* 0.00145125 (max 1 (/ (+ 127 (* k (min v 126))) (* 2 (- 127 (min v 126)))))))
(defmacro m2k-curve (x c)
  (gswitch (lte x 0) 0 (gswitch (gte x 1) 1 (/ (* c x) (+ (- 127 c) (* (- (* 2 c) 127) x))))))
; a carrier: SIN TRI SAW SQR
(defmacro m2k-drm-wave (w ph dt)
  (selector (+ w 1)
    (sin (* twopi ph))
    (- (abs (- (* 4 ph) 2)) 1)
    (* -1 (m2k-saw ph dt))
    (* 0.5 (- (m2k-saw ph dt) (m2k-saw (m2k-frac (+ ph 0.5)) dt)))))"""
NOISE2 = """; A second noise, independent of `(noise)`: identical (noise) nodes are one
; node, so this adds a 16-bit sequence of its own to it, modulo 1.
(defmacro m2k-noise2 (mul)
  (make-history x_h)
  (def x (% (+ (* (read-history x_h) mul) 74) 65537))
  (write-history x_h x)
  (- (* 2 (m2k-frac (+ (noise) (/ x 65537)))) 1))"""
FBSIN = """; an operator fed back on the mean of its last two outputs
(defmacro m2k-fbsin (ph kf)
  (make-history z1_h)
  (make-history z2_h)
  (def y (sin (+ (* twopi ph) (* 0.5 kf (+ (read-history z1_h) (read-history z2_h))))))
  (write-history z2_h (read-history z1_h))
  (write-history z1_h y)
  y)"""
SWEEP = """; PW's sweep: `rate` steps a second, round and round the 128
(defmacro m2k-sweep (rate rst)
  (make-history a_h)
  (def a (gswitch rst 0 (read-history a_h)))
  (write-history a_h (% (+ a (/ rate samplerate)) 128))
  a)"""

SID_NOISE = """; NOIS: the chip's 23-bit register, a step on `tick`, and its 8 output bits (0..255)
(defmacro m2k-sid-noise (tick)
  (make-history x_h)
  (def x0 (gswitch (lt (read-history x_h) 1) 2311527 (read-history x_h)))
  (def b22 (floor (/ x0 4194304)))
  (def b17 (% (floor (/ x0 131072)) 2))
  (def x (gswitch tick (+ (% (* 2 x0) 8388608) (- (+ b22 b17) (* 2 b22 b17))) x0))
  (write-history x_h x)
  (+ (* 128 (% (floor (/ x 1048576)) 2)) (* 64 (% (floor (/ x 262144)) 2)) (* 32 (% (floor (/ x 16384)) 2)) (* 16 (% (floor (/ x 2048)) 2)) (* 8 (% (floor (/ x 512)) 2)) (* 4 (% (floor (/ x 32)) 2)) (* 2 (% (floor (/ x 4)) 2)) (* 1 (% (floor (/ x 1)) 2))))"""

def hat_body(cym):
    own = """(def fall_s (m2k-lxr p_dec 1998))
(def rise_s (m2k-lxr p_atk 198))
(def swelling (* (gte p_atk 1) (lt age rise_s)))
(def fall_age (gswitch (gte p_atk 1) (- age rise_s) age))
(def own_amp (gswitch swelling
  (- 1 (m2k-curve (- 1 (/ age rise_s)) 125))
  (m2k-curve (gswitch (gte p_dec 127) 1 (- 1 (/ fall_age fall_s))) 2)))
(def mach_mid (clip (* car own_amp) -1 1))""" if cym else """(def dec_v (gswitch (gte p_open 1) p_open p_cdec))
(def own_amp (m2k-curve (gswitch (gte dec_v 127) 1 (- 1 (/ age (m2k-lxr dec_v 1998)))) 6))
(def mach_mid (clip (* 0.5 car own_amp) -1 1))"""
    return f"""; Three oscillators on the note, each a semitone offset: the carrier
; phase-modulated by a sine (M1) and a sample-and-hold noise (M2), their sum
; saturated; then its own amp on the LXR's decay law.
(def key_hz pitch)
(def age (m2k-age onset))
(def top (* 0.49 samplerate))
(def hz_c (min top (* pitch (pow 2 (/ (- p_carr 64) 12)))))
(def hz_1 (min top (* pitch (pow 2 (/ (- p_m1fr 64) 12)))))
(def hz_2 (min top (* pitch (pow 2 (/ (- p_m2fr 64) 12)))))
(def nz (- (* 2 (noise)) 1))
(def m1 (* (sin (* twopi (m2k-phase hz_1 onset))) (/ p_m1 127)))
(def m2 (latch (m2k-noise2 75) (m2k-clock hz_2)))
(def pm (clip (+ m1 (* m2 (/ p_m2 127))) -1 1))
(def ph_c (m2k-phase hz_c onset))
; NOIS: a new value each cycle of the carrier's pitch, held
(def car (gswitch (lt p_wave 4)
  (m2k-drm-wave p_wave (m2k-frac (+ ph_c (* pm (gswitch (gt p_wave 0) 4 1)))) (/ hz_c samplerate))
  (latch nz (m2k-wrapped ph_c))))
{own}"""


def fmp_body():
    ops = []
    for j in (1, 2, 3):
        ops.append(f"""(def dec_{j} (m2k-decay onset (exp (/ -1 (* (peek M2K_FMTAU (max 0 (- p_env{j} 64))) samplerate)))))
(def k_{j} (* (peek M2K_FMB p_env{j}) (gswitch (gte p_env{j} 65) dec_{j} 1)))
(def op_{j} (m2k-op1 (m2k-op1 (sin (* twopi (m2k-phase (* hz (peek M2K_FMR24 p_frq{j})) fresh))) lp_a) lp_a))""")
    return f"""; A sine carrier phase-modulated by three sine operators side by side, each on
; the 24 ratio steps and through TONE's low-pass. An ENV up to 64 is its
; depth; over 64 that depth falls from the trig.
{TUNE}
(def key_hz pitch)
(def hz (* pitch (pow 2 (/ tune_st 12))))
(def lp_a (min 1 (- 1 (exp (/ (* -1 twopi 1370 (pow 1.61 (/ (- p_tone 64) 8))) samplerate)))))
{chr(10).join(ops)}
(def ph_c (m2k-frac (+ 0.5 (m2k-phase hz fresh))))
(def mach_mid (* 0.5 (sin (+ (* twopi ph_c) (* op_1 k_1) (* op_2 k_2) (* op_3 k_3)))))"""


K = "k"       # a knob, 0..127
B = "b"       # a knob centred on 64

# Each machine: its folder, the firmware's name, a line about it, its page (name, label, kind, default from the
# firmware's INIT, and for a choice its options), the knobs on the panel, and its DSP.
MACHINES = [
    dict(key="gsin", folder="M2K Sine", machine=0, title="GND-SIN", drum=False,
         about="a sine that folds, with a sub, noise, a pitch drop and a click",
         page=[("fold", "Fold", K), ("sub", "Sub", K), ("nois", "Noise", K), ("pdep", "Pitch Drop", K),
               ("pdec", "Drop Time", K), ("clik", "Click", K), ("harm", "2nd Harm", K), ("tune", "Tune", B)],
         knobs=["fold", "sub", "harm"], tables="", macros="",
         body=f"""; A sine, its second harmonic and a fold; a sine an octave down; noise; a
; pitch drop from the trig; a click. TUNE is +-2 semitones.
{TUNE}
(def key_hz (* pitch (pow 2 (/ tune_st 12))))
(def drop (m2k-decay onset (m2k-etime-coef p_pdec)))
(def click (m2k-decay onset (exp (/ -1 (* 0.001553 samplerate)))))
(def hz (* pitch (pow 2 (/ (+ tune_st (* 0.375 p_pdep drop)) 12))))
(def ph (m2k-phase hz fresh))
(def sub_ph (m2k-phase (* 0.5 hz) fresh))
(def nz (- (* 2 (noise)) 1))
(def tone (+ (sin (* twopi ph)) (* 0.5 (m2k-sq p_harm) (sin (* 2 twopi ph)))))
(def folded (gswitch (gt p_fold 0) (m2k-fold (* tone (+ 1 (/ p_fold 16)))) tone))
(def mach_mid (clip (+ folded (* (m2k-sq p_sub) (sin (* twopi sub_ph)))
  (* nz (+ (* 0.5 (m2k-sq p_nois)) (* click (/ p_clik 128))))) -1 1))"""),
    dict(key="saw", folder="M2K Saw", machine=5, title="SWAV-SAW", drum=False,
         about="a supersaw: two unison pairs, a square sub and two sine subs",
         page=[("unil", "Unison", K), ("uniw", "Uni Width", K), ("unix", "Uni Ext", K), ("drft", "Drift", K),
               ("subx", "Square Sub", K), ("sub1", "Sub -1", K), ("sub2", "Sub -2", K), ("tune", "Tune", B)],
         knobs=["unil", "uniw", "sub1"], tables=T_SUBX, macros="""; DRFT: a random walk of the pitch, a step every 16 samples at 44.1 kHz
(defmacro m2k-drift (amt)
  (make-history w_h)
  (def stepped (clip (+ (read-history w_h) (* (- (* 2 (noise)) 1) 4 amt)) (* -8 amt) (* 8 amt)))
  (def w (gswitch (m2k-clock 2756.25) stepped (read-history w_h)))
  (write-history w_h w)
  (/ w 4096))""",
         body=f"""; A rising saw, free running; the unison pair -0.42 / +0.43 cents a step of
; UNIW off, the extended pair at half that; a square an octave down; all
; through a pole of high-pass that follows the note; then sines an octave and
; two down.
{TUNE}
(def key_hz pitch)
(def hz (* pitch (pow 2 (/ (+ tune_st (m2k-drift p_drft)) 12))))
(def dt (/ hz samplerate))
(defmacro m2k-saw-voice (ratio)
  (m2k-saw (m2k-phase (* hz ratio) 0) (* dt ratio)))
(def g1 (* 0.15765 (/ p_unil 127)))
(def saws (+ (* 0.15765 (m2k-saw-voice 1))
  (* g1 (+ (m2k-saw-voice (pow 2 (/ (* -0.4168 p_uniw) 1200))) (m2k-saw-voice (pow 2 (/ (* 0.4276 p_uniw) 1200)))))
  (* g1 (/ p_unix 127)
    (+ (m2k-saw-voice (pow 2 (/ (* -0.2109 p_uniw) 1200))) (m2k-saw-voice (pow 2 (/ (* 0.2109 p_uniw) 1200)))))))
(def ph_half (m2k-phase (* 0.5 hz) 0))
(def ph_quarter (m2k-phase (* 0.25 hz) 0))
(def square (- (m2k-saw ph_half (* 0.5 dt)) (m2k-saw (m2k-frac (+ ph_half 0.5)) (* 0.5 dt))))
(def raw (+ saws (* 0.10281 (peek M2K_SUBX p_subx) square)))
; the high-pass: cutoff (0.98 + 0.0223 (note - 24)) x the note, 0.9 .. 2.6
(def note (+ 69 (* 17.3123405 (log (/ hz 440)))))
(def hp_a (exp (/ (* -1 twopi (min (* hz (clip (+ 0.98 (* 0.0223 (- note 24))) 0.9 2.6)) (* 0.45 samplerate)))
  samplerate)))
(make-history hp_y_h)
(make-history hp_x_h)
(def hollow (* hp_a (- (+ (read-history hp_y_h) raw) (read-history hp_x_h))))
(write-history hp_y_h hollow)
(write-history hp_x_h raw)
(def mach_mid (clip (+ hollow (* 0.21658 (/ p_sub1 127) (sin (* twopi ph_half)))
  (* 0.08243 (/ p_sub2 127) (sin (* twopi ph_quarter)))) -1 1))"""),
    dict(key="pul", folder="M2K Pulse", machine=10, title="SWAV-PULS", drum=False,
         about="a pulse with a unison pair, a width sweep and two sine subs",
         page=[("unil", "Unison", K), ("uniw", "Uni Width", K), ("sub1", "Sub -1", K), ("sub2", "Sub -2", K),
               ("pw", "Pulse Width", K), ("pwad", "PW Sweep", K), ("pwrs", "Sweep Reset", ["Off", "On"]),
               ("tune", "Tune", B)],
         knobs=["pw", "pwad", "unil"], tables="", macros=SWEEP,
         body=f"""; A pulse, its duty PW / 128; PWAD sweeps it, 5.38 steps a second a step,
; back and forth between 4 % and 96 %, PWRS starting it again at each note; a
; unison pair -+0.21 cents a step of UNIW off; sines an octave and two down.
{TUNE}
(def key_hz pitch)
(def hz (* pitch (pow 2 (/ tune_st 12))))
(def dt (/ hz samplerate))
(def sweep (m2k-sweep (* 5.38330078 p_pwad) (* onset (gte p_pwrs 0.5))))
(def turn (/ (% (+ p_pw sweep) 128) 128))
(def duty (gswitch (gte p_pwad 1) (+ 0.04 (* 0.92 (- 1 (abs (- (* 2 turn) 1))))) turn))
(defmacro m2k-pulse-voice (ratio)
  (def ph (m2k-phase (* hz ratio) fresh))
  (+ (- (m2k-saw ph (* dt ratio)) (m2k-saw (m2k-frac (- ph duty)) (* dt ratio))) (- 1 (* 2 duty))))
(def pulses (+ (* 0.10468 (m2k-pulse-voice 1))
  (* 0.10468 (/ p_unil 127)
    (+ (m2k-pulse-voice (pow 2 (/ (* -0.2109 p_uniw) 1200))) (m2k-pulse-voice (pow 2 (/ (* 0.2109 p_uniw) 1200)))))))
(def mach_mid (clip (+ pulses (* (/ p_sub1 127) (sin (* twopi (m2k-phase (* 0.5 hz) 0))))
  (* 0.9613 (/ p_sub2 127) (sin (* twopi (m2k-phase (* 0.25 hz) 0))))) -1 1))"""),
    dict(key="ens", folder="M2K Ensemble", machine=6, title="SWAV-ENS", drum=False, stereo=True,
         about="chords on one key: the root and three voices, chorused",
         page=[("pch2", "Pitch 2", ENS_NAMES), ("pch3", "Pitch 3", ENS_NAMES), ("pch4", "Pitch 4", ENS_NAMES),
               ("wave", "Saw > Pulse", K), ("pw", "Pulse Width", K), ("chrl", "Chorus", K),
               ("chrw", "Chorus Width", K), ("tune", "Tune", B)],
         knobs=["wave", "chrl", "chrw"], tables=T_ENSR, macros="",
         body=f"""; The root and up to three voices off the interval table. A voice is two saws
; an octave under its note, the second PW / 128 of a period on; WAVE fades
; their sum out and their difference in. The chorus: two copies delayed by a
; 0.2 Hz sine swinging +-16.8 cents, the second a quarter turn on; CHRL their
; mix, CHRW how far apart across the stereo they stand.
{TUNE}
(def key_hz pitch)
(def hz (* pitch (pow 2 (/ (- tune_st 12) 12))))
(def morph (/ p_wave 127))
(defmacro m2k-ens-voice (ratio)
  (def ph (m2k-phase (* hz ratio) fresh))
  (* (gt ratio 0) (+ (* (- 1 (* 0.37 morph)) (m2k-saw ph (/ (* hz ratio) samplerate)))
    (* (- 1 (* 1.63 morph)) (m2k-saw (m2k-frac (+ ph (/ p_pw 128))) (/ (* hz ratio) samplerate))))))
(def voices (* 0.21725 (+ (m2k-ens-voice 1) (m2k-ens-voice (peek M2K_ENSR p_pch2))
  (m2k-ens-voice (peek M2K_ENSR p_pch3)) (m2k-ens-voice (peek M2K_ENSR p_pch4)))))
(def turn (m2k-phase 0.2 0))
(def copy_a (delay voices (* samplerate (+ 0.0000907 (* 0.0077597 (+ 1 (sin (* twopi turn))))))))
(def copy_b (delay voices (* samplerate (+ 0.0000907 (* 0.0077597 (+ 1 (sin (* twopi (+ turn 0.25)))))))))
(def chorus (/ p_chrl 127))
(def apart (* 0.355 (pow (/ p_chrw 127) 1.153)))
(def wet (* 0.85 chorus (sqrt (/ 2 (+ 1 (* apart apart))))))
(def mach_mid (clip (gswitch (gt p_chrl 0)
  (+ (* voices (- 1 (* 0.83 chorus))) (* 0.5 (+ copy_a copy_b) wet)) voices) -1 1))
(def mach_side (clip (gswitch (gt p_chrl 0) (* 0.5 (- copy_a copy_b) wet apart) 0) -1 1))"""),
    dict(key="fms", folder="M2K FM Static", machine=3, title="FM+STAT", drum=False,
         about="a sine carrier and two operators side by side, the first fed back",
         page=[("frq1", "Ratio 1", FM_R24_NAMES), ("fin1", "Fine 1", B), ("env1", "Depth/Decay 1", K),
               ("fb1", "Feedback 1", K), ("frq2", "Ratio 2", FM_R24_NAMES), ("vol2", "Depth 2", K),
               ("tone", "Tone", K), ("tune", "Tune", B)],
         knobs=["env1", "vol2", "tone"], tables="\n".join([T_FMR24, T_FMB, T_FMTAU, T_FMFB]), macros=FBSIN,
         body=f"""; A sine carrier at half level, phase-modulated by two sine operators side by
; side. The first's ratio is fine-tuned by 0.75 .. 1.25 and it feeds back on
; itself; 1ENV is its depth up to 64, above 64 that depth falling from the
; trig; 2VOL the second's depth. Both go through a low-pass, TONE its cutoff.
{TUNE}
(def key_hz pitch)
(def hz (* pitch (pow 2 (/ tune_st 12))))
(def falling (m2k-decay onset (exp (/ -1 (* (peek M2K_FMTAU (max 0 (- p_env1 64))) samplerate)))))
(def k_1 (gswitch (gte p_env1 65) (* {num(FMB64)} falling) (peek M2K_FMB (min p_env1 64))))
(def k_2 (peek M2K_FMB p_vol2))
(def lp_a (min 1 (- 1 (exp (/ (* -1 twopi 1370 (pow 1.61 (/ (- p_tone 64) 8))) samplerate)))))
(def ph_1 (m2k-phase (* hz (peek M2K_FMR24 p_frq1) (/ (+ 192 p_fin1) 256)) fresh))
(def ph_2 (m2k-phase (* hz (peek M2K_FMR24 p_frq2)) fresh))
(def op_1 (m2k-op1 (m2k-op1 (m2k-fbsin ph_1 (peek M2K_FMFB p_fb1)) lp_a) lp_a))
(def op_2 (m2k-op1 (m2k-op1 (sin (* twopi ph_2)) lp_a) lp_a))
; the carrier starts half a cycle on from its modulators
(def ph_c (m2k-frac (+ 0.5 (m2k-phase hz fresh))))
(def mach_mid (* 0.5 (sin (+ (* twopi ph_c) (* op_1 k_1) (* op_2 k_2)))))"""),
    dict(key="fmp", folder="M2K FM Parallel", machine=9, title="FM+PAR", drum=False,
         about="a sine carrier and three operators side by side",
         page=[("frq1", "Ratio 1", FM_R24_NAMES), ("env1", "Depth/Decay 1", K), ("frq2", "Ratio 2", FM_R24_NAMES),
               ("env2", "Depth/Decay 2", K), ("frq3", "Ratio 3", FM_R24_NAMES), ("env3", "Depth/Decay 3", K),
               ("tone", "Tone", K), ("tune", "Tune", B)],
         knobs=["env1", "env2", "env3"], tables="\n".join([T_FMR24, T_FMB, T_FMTAU]), macros="", body=fmp_body()),
    dict(key="fmd", folder="M2K FM Dynamic", machine=4, title="FM+DYN", drum=False,
         about="a sine carrier, two operators whose pitch and depth move",
         page=[("frq1", "Ratio 1", K), ("fen1", "Ratio 1 Env", B), ("vol1", "Depth 1", K),
               ("ven1", "Depth 1 Env", B), ("frq2", "Ratio 2", K), ("env2", "Depth/Decay 2", K),
               ("fb2", "Feedback 2", K), ("tune", "Tune", B)],
         knobs=["vol1", "ven1", "env2"], tables="\n".join([T_FMDV, T_FMDTAU, T_FMTAU, T_FMFB]), macros=FBSIN,
         body=f"""; FM+STAT's carrier and two operators. The first's ratio is 1FRQ / 64; 1FEN
; pushes its frequency from the trig (up over 64, a quarter as far down under)
; and lets it fall back; 1VOL is its depth; 1VEN over 64 pushes that depth up
; from the trig, under 64 cuts it (past half the cut the operator turns
; over). The second's ratio is (2FRQ / 64)^2, 2ENV its depth or its decay,
; 2FB its feedback.
{TUNE}
(def key_hz pitch)
(def hz (* pitch (pow 2 (/ tune_st 12))))
(def ratio_1 (gswitch (gt p_frq1 126) (/ (- (* 2 p_frq1) 126) 64) (/ p_frq1 64)))
(def ratio_2 (gswitch (gt p_frq2 126) (/ (+ 15876 (* 508 (- p_frq2 126))) 4096) (* (/ p_frq2 64) (/ p_frq2 64))))
(def fen_d (abs (- p_fen1 64)))
(def push_f (m2k-decay onset (exp (/ -1 (* (peek M2K_FMDTAU fen_d) samplerate)))))
(def hz_1 (* (+ hz (* (gswitch (gte p_fen1 64) 1.35 -0.34) fen_d fen_d push_f)) ratio_1))
(def push_v (m2k-decay onset (exp (/ -1 (* (peek M2K_FMDTAU (abs (- p_ven1 64))) samplerate)))))
(def k_plain (peek M2K_FMDV p_vol1))
; a push: 4 steps of the law a step, to 128; under 64's depth it adds straight
(def pushed (* (gswitch (lt p_ven1 96) (* 4 (- p_ven1 64)) 128) push_v))
(def k_up (gswitch (gte (+ p_vol1 pushed) 64)
  (peek M2K_FMDV (clip (+ p_vol1 pushed) 0 256))
  (min {num(FMDV64)} (+ k_plain (* {num(FMDV64)} (/ pushed 32))))))
; a cut: 1 / 32 of 1VOL a step
(def keep (- 1 (* (/ (- 64 p_ven1) 32) push_v)))
(def cut_v (* (gswitch (* (lt keep 0) (gt p_vol1 64)) 64 p_vol1) keep))
(def over (- p_vol1 64))
(def k_down (gswitch (gte cut_v 64)
  (peek M2K_FMDV (clip cut_v 0 256))
  (gswitch (gte p_vol1 64)
    (min {num(FMDV64)} (* {num(FMDV64)} (/ (- cut_v (- 32 (* 0.008061 over over))) 32)))
    (* k_plain (- (* 2 keep) 1)))))
(def k_1 (gswitch (gt p_ven1 64) k_up (gswitch (lt p_ven1 64) k_down k_plain)))
(def falling (m2k-decay onset (exp (/ -1 (* (peek M2K_FMTAU (max 0 (- p_env2 64))) samplerate)))))
(def k_2 (gswitch (gte p_env2 65) (* {num(FMDV64)} falling) (peek M2K_FMDV (min p_env2 64))))
(def op_1 (sin (* twopi (m2k-phase hz_1 fresh))))
(def op_2 (m2k-fbsin (m2k-phase (* hz ratio_2) fresh) (peek M2K_FMFB p_fb2)))
(def ph_c (m2k-frac (+ 0.5 (m2k-phase hz fresh))))
(def mach_mid (* 0.5 (sin (+ (* twopi ph_c) (* op_1 k_1) (* op_2 k_2)))))"""),
    dict(key="vox", folder="M2K Vox", machine=8, title="VOX-6", drum=False,
         about="a formant voice: a pulse and a whisper through four resonators",
         page=[("voc1", "Vowel F1", K), ("voc2", "Vowel F2", K), ("voic", "Whisper", K), ("tune", "Tune", B)],
         kit={"voc1": 0, "voc2": 1, "voic": 3, "tune": 7},
         knobs=["voc1", "voc2", "voic"], tables=T_VOX, macros="""; The voice's compressor gain (log2): down at once, up at most 0.23 dB a ms;
; a note from silence starts it low and brings it up four times as fast.
(defmacro m2k-vo-gain (target on)
  (make-history g_h)
  (make-history fast_h)
  (def g0 (gswitch on -4.103 (read-history g_h)))
  (def fast (gswitch on 1 (read-history fast_h)))
  (def g (gswitch (lt target g0) target (min target (+ g0 (/ (gswitch fast 153.43 38.36) samplerate)))))
  (write-history g_h g)
  (write-history fast_h (* fast (lt g target)))
  (pow 2 g))""",
         body=f"""; An impulse a period (the first difference of a band-limited saw) and white
; noise, crossfaded by VOIC; a 188 Hz high-pass; four resonators in series, F1
; on VOC1, F2 on VOC2, F3 2495 Hz, F4 3527 Hz. Its pitch is in whole hertz.
; Then a 10:1 compressor on the cascade's level.
{TUNE}
(def key_hz pitch)
(def hz (max 8 (floor (* pitch (pow 2 (/ tune_st 12))))))
(def saw (m2k-saw (m2k-phase hz 0) (/ hz samplerate)))
(def nz (- (* 2 (noise)) 1))
(def source (+ (* (- saw (m2k-z1 saw)) (peek M2K_VOGV p_voic) (sqrt (/ 130 hz)))
  (* nz (peek M2K_VOGN p_voic) 0.24976)))
(def hp_t (tan (/ (* 0.5 twopi 188.1) samplerate)))
(def lifted (- source (m2k-op source (/ hp_t (+ 1 hp_t)))))
(def f1 (peek M2K_VOF1 p_voc1))
(def f2 (peek M2K_VOF2 p_voc2))
(def r1 (m2k-lp lifted (tan (/ (* 0.5 twopi f1) samplerate)) (/ {num(VO_BW[0])} f1)))
(def r2 (m2k-lp r1 (tan (/ (* 0.5 twopi f2) samplerate)) (/ {num(VO_BW[1])} f2)))
(def r3 (m2k-lp r2 (tan (/ (* 0.5 twopi {num(VO_F34[0])}) samplerate)) {num(VO_BW[2] / VO_F34[0])}))
(def r4 (m2k-lp r3 (tan (/ (* 0.5 twopi {num(VO_F34[1])}) samplerate)) {num(VO_BW[3] / VO_F34[1])}))
; the mean square, followed over 25 ms; unity gain where the rms is 0.1515
(def power (m2k-op1 (* r4 r4) (- 1 (exp (/ -1 (* 0.025 samplerate))))))
(def level_log (* 0.7213475 (log (max power 0.000061035))))
(def mach_mid (clip (* r4 (m2k-vo-gain (* 0.9 (- -2.7227 level_log)) fresh)) -1 1))"""),
    dict(key="wav", folder="M2K Wave", machine=7, title="DIGI-WAV", drum=False,
         about="a wavetable voice: single cycles scanned by an envelope",
         page=[("wave", "Wave", K), ("scan", "Scan", B), ("stim", "Scan Time", K), ("sync", "Hard Sync", K),
               ("bits", "Wave Bits", K), ("dtun", "Osc 2 Detune", B), ("mix2", "Osc 2 Level", K),
               ("step", "Phase Steps", ["Smooth", "128", "64", "32", "16", "8"]),
               ("wbnk", "Bank", ["MONO2K 32", "Sequencist 64"])],
         kit={"wave": 0, "scan": 1, "stim": 2, "sync": 3, "bits": 4, "dtun": 5, "mix2": 6, "step": 7, "wbnk": 70},
         knobs=["wave", "scan", "stim"], files={"waves/bank32.json": "waves32.json", "waves/bank64.json": "waves64.json"},
         tables="""(def bank32 (tensor @shape [256 32] @file "waves/bank32.json"))
(def bank64 (tensor @shape [256 64] @file "waves/bank64.json"))""", macros="",
         body="""; A cycle read between two waves of the bank: MONO2K's 32 across WAVE's range,
; or the 64 two values a wave. SCAN moves the place by an envelope from the
; trig, STIM its time (127: it stays). The cycle is hard-synced to the note,
; SYNC how much faster it runs; a second oscillator DTUN off reads the lower
; wave; BITS and STEP reduce the wave's depth and its phase.
(def key_hz pitch)
(def scan_env (m2k-decay onset (gswitch (gte p_stim 127) 1 (m2k-etime-coef p_stim))))
(def scan (* 2 (- p_scan 64) scan_env))
(def big (gte p_wbnk 0.5))
(def place (gswitch big
  (clip (+ (/ p_wave 2) (/ (* 63 scan) 128)) 0 63)
  (clip (+ (/ (* 31 p_wave) 127) (/ (* 31 scan) 128)) 0 31)))
(def master (m2k-phase pitch fresh))
(def synced (m2k-phase (* pitch (+ 1 (* 0.0546875 p_sync))) (max fresh (m2k-wrapped master))))
(def steps (pow 2 (- 8 p_step)))
(def stepped (gt p_step 0.5))
(def ph_1 (gswitch stepped (/ (floor (* synced steps)) steps) synced))
(def second (m2k-phase (* pitch (pow 2 (/ (- p_dtun 64) 96))) fresh))
(def ph_2 (/ (floor (* (gswitch stepped (/ (floor (* second steps)) steps) second) 256)) 256))
(def osc_1 (gswitch big (sample bank64 ph_1 place) (sample bank32 ph_1 place)))
(def osc_2 (gswitch big (sample bank64 ph_2 (floor place)) (sample bank32 ph_2 (floor place))))
(def both (gswitch (gt p_mix2 0) (* 0.75 (+ osc_1 (* osc_2 (m2k-sq p_mix2)))) osc_1))
(def wave_step (/ (pow 2 (floor (/ (* p_bits 14) 128))) 32768))
(def mach_mid (clip (gswitch (gt wave_step 0.00004) (* (floor (/ both wave_step)) wave_step) both) -1 1))"""),
    dict(key="sid", folder="M2K SID", machine=2, title="SID-6581", drum=False,
         about="a chip voice: five waves, with ring modulation and sync",
         page=[("pw", "Pulse Width", K), ("pwad", "PW Sweep", K), ("pwrs", "Sweep Reset", ["Off", "On"]),
               ("wave", "Wave", ["Triangle", "Saw", "Pulse", "Mix", "Noise"]),
               ("mod", "Ring / Sync", ["Off", "Ring", "Sync", "Ring + Sync"]),
               ("mfrq", "Mod Freq", K), ("tune", "Tune", B)],
         kit={"pw": 0, "pwad": 1, "pwrs": 2, "wave": 3, "mod": 4, "mfrq": 6, "tune": 7},
         knobs=["pw", "pwad", "mfrq"], tables=T_SIDMIX, macros=SWEEP + "\n" + SID_NOISE,
         body=f"""; An oscillator on the note: TRI SAW PULS MIX NOIS at one peak level. The
; pulse's duty is |PW - 64| / 128; PWAD sweeps PW on from the trig, 2.7 steps a
; second a step, PWRS starting it again at each note. A second oscillator at
; MFRQ (C3 at 0, an octave every 32 steps): SYNC plays it in the wave,
; hard-synced to the note; RING multiplies the two triangles.
{TUNE}
(def key_hz pitch)
(def hz_1 (* pitch (pow 2 (/ tune_st 12))))
(def hz_2 (* 130.8128 (pow 2 (/ (* 0.375 p_mfrq) 12))))
(def synced (gte p_mod 2))
(def ringing (gt (% p_mod 2) 0.5))
(def second (eq p_mod 2))
(def ph_1 (m2k-phase hz_1 0))
; the second restarts half a cycle on with the note's cycle
(make-history ph_2_h)
(def ph_2 (gswitch (* synced (m2k-wrapped ph_1))
  (m2k-frac (+ 0.5 (* (/ ph_1 hz_1) hz_2)))
  (read-history ph_2_h)))
(write-history ph_2_h (m2k-frac (+ ph_2 (/ hz_2 samplerate))))
(def sweep (m2k-sweep (* 2.69165039 p_pwad) (* onset (gte p_pwrs 0.5))))
(def duty (/ (abs (- (% (+ p_pw sweep) 128) 64)) 128))
(def ph (gswitch second ph_2 ph_1))
(def dt (/ (gswitch second hz_2 hz_1) samplerate))
(def saw (m2k-saw ph dt))
(def noise_step (m2k-clock (* 16 (gswitch second hz_2 hz_1))))
(def wave_out (selector (+ p_wave 1)
  (- (* 2 (- 1 (abs (- (* 2 ph) 1)))) 1)
  saw
  (+ (- saw (m2k-saw (m2k-frac (- ph duty)) dt)) (- 1 (* 2 duty)))
  (peek M2K_SIDMIX (floor (* ph 4096)))
  (* 1.03125 (/ (- (* 2 (m2k-sid-noise noise_step)) 255) 256))))
(def ring_out (- (* (- 1 (abs (- (* 2 ph_1) 1))) (- 1 (abs (- (* 2 ph_2) 1)))) 0.25))
(def mach_mid (clip (* 0.76141 (gswitch ringing ring_out wave_out)) -1 1))"""),
    dict(key="dkik", folder="M2K Kick", machine=15, title="DRM-KICK", drum=True,
         about="a swept drum voice with FM, a snap and a click",
         page=[("wave", "Wave", ["Sine", "Triangle", "Saw", "Square"]), ("pdep", "Sweep", K),
               ("pdec", "Sweep Time", K), ("pcrv", "Sweep Curve", K), ("fm", "FM Depth", K),
               ("fmfr", "FM Pitch", B), ("snap", "Snap", K), ("clik", "Click", K)],
         knobs=["pdep", "pdec", "snap"], tables="", macros=DRM_MACROS,
         body="""; A carrier swept f0 (1 + 32 (PDEP / 127)^2 P), P a ramp falling in PDEC's
; time on PCRV's curve; FM by a sine FMFR semitones from the note, its depth
; riding P; the snap a blip of pitch over 7 ms; a 1 ms click on top.
(def key_hz pitch)
(def age (m2k-age onset))
(def ramp (m2k-curve (- 1 (/ age (m2k-lxr p_pdec 198))) (+ 1 (* 0.984375 p_pcrv))))
(def snap (max 0 (- 1 (/ age 0.0072562))))
(def hz (min (* 0.49 samplerate) (* pitch (+ 1 (* 32 (m2k-sq p_pdep) ramp) (* 0.1875 p_snap snap snap)))))
(def fm_hz (* pitch (pow 2 (/ (- p_fmfr 64) 12))))
(def depth (/ p_fm 127))
(def offset (* (sin (* twopi (m2k-phase fm_hz onset))) depth depth ramp (gswitch (gt p_wave 0) 4 1)))
(def car (m2k-drm-wave p_wave (m2k-frac (+ (m2k-phase hz onset) offset)) (/ hz samplerate)))
(def mach_mid (clip (+ (* 0.9 car) (* (/ p_clik 127) (exp (/ (* -1 age) 0.001)))) -1 1))"""),
    dict(key="dsnr", folder="M2K Snare", machine=16, title="DRM-SNAR", drum=True,
         about="a swept tone against held noise, with a clap's repeats",
         page=[("tone", "Tone Wave", ["Sine", "Triangle", "Saw", "Square"]), ("pdep", "Sweep", K),
               ("pdec", "Sweep Time", K), ("nois", "Noise Rate", K), ("mix", "Tone > Noise", K),
               ("nflt", "Noise Filter", B), ("clap", "Clap Hits", [str(i) for i in range(16)]),
               ("cspc", "Clap Spacing", K)],
         knobs=["mix", "nois", "nflt"], tables="", macros=DRM_MACROS + "\n" + """(defmacro m2k-svf2 (x g k)
  (make-history s1_h)
  (make-history s2_h)
  (def a1 (/ 1 (+ 1 (* g (+ g k)))))
  (def a2 (* g a1))
  (def v3 (- x (read-history s2_h)))
  (def v1 (+ (* a1 (read-history s1_h)) (* a2 v3)))
  (def v2 (+ (read-history s2_h) (* a2 (read-history s1_h)) (* g a2 v3)))
  (write-history s1_h (clip (- (* 2 v1) (read-history s1_h)) -64 64))
  (write-history s2_h (clip (- (* 2 v2) (read-history s2_h)) -64 64))
  (tuple v2 (- x (* k v1) v2)))""",
         body="""; A tone swept as the kick's (its curve fixed) and a sample-and-hold noise at
; NOIS (22 kHz at 127), crossfaded by MIX. NFLT filters the noise alone: below
; 64 a low-pass down from 18 kHz, above a high-pass up from 100 Hz. CLAP
; repeats the hit: so many quick falls at CSPC's spacing.
(def key_hz pitch)
(def age (m2k-age onset))
(def ramp (m2k-curve (- 1 (/ age (m2k-lxr p_pdec 198))) 15))
(def hz (min (* 0.49 samplerate) (* pitch (+ 1 (* 32 (m2k-sq p_pdep) ramp)))))
(def tone_out (m2k-drm-wave p_tone (m2k-phase hz onset) (/ hz samplerate)))
(def nz (- (* 2 (noise)) 1))
(def held_noise (latch (* 0.9 nz) (m2k-clock (min (* 0.5 samplerate) (* 173.622 (max p_nois 1))))))
(def tilt (- p_nflt 64))
(def cutoff (clip (gswitch (lt tilt 0) (* 18000 (pow 2 (/ (* 9 tilt) 96))) (* 100 (pow 2 (/ (* 10 tilt) 96))))
  8.1758 (min 18000 (* 0.45 samplerate))))
(def (noise_lp noise_hp) (m2k-svf2 held_noise (tan (/ (* 0.5 twopi cutoff) samplerate)) 1.1))
(def coloured (gswitch (lt tilt 0) noise_lp (gswitch (gt tilt 0) noise_hp held_noise)))
(def blend (/ p_mix 127))
(def spacing (m2k-lxr p_cspc 198))
(def clap (gswitch (lt (floor (/ age spacing)) p_clap) (m2k-curve (- 1 (m2k-frac (/ age spacing))) 20) 1))
(def mach_mid (clip (* (+ (* tone_out (- 1 blend)) (* coloured blend)) clap) -1 1))"""),
    dict(key="dhat", folder="M2K Hat", machine=17, title="DRM-HATS", drum=True,
         about="hats: a carrier phase-modulated by a sine and a noise",
         page=[("carr", "Carrier", B), ("m1fr", "Mod 1 Pitch", B), ("m1", "Mod 1", K), ("m2fr", "Noise Pitch", B),
               ("m2", "Noise", K), ("wave", "Wave", ["Sine", "Triangle", "Saw", "Square", "Noise"]),
               ("cdec", "Closed Decay", K), ("open", "Open Decay", K)],
         knobs=["cdec", "open", "m2"], tables="", macros=DRM_MACROS + "\n" + NOISE2, body=hat_body(False)),
    dict(key="dcym", folder="M2K Cymbal", machine=18, title="DRM-CYMB", drum=True,
         about="cymbals: the hats' voice with a swell and a long fall",
         page=[("carr", "Carrier", B), ("m1fr", "Mod 1 Pitch", B), ("m1", "Mod 1", K), ("m2fr", "Noise Pitch", B),
               ("m2", "Noise", K), ("wave", "Wave", ["Sine", "Triangle", "Saw", "Square", "Noise"]),
               ("atk", "Attack", K), ("dec", "Decay", K)],
         knobs=["dec", "m1", "m2"], tables="", macros=DRM_MACROS + "\n" + NOISE2, body=hat_body(True)),
    dict(key="gprc", folder="M2K Perc", machine=1, title="GND-PERC", drum=True,
         about="noise percussion: coloured, pitched, with metal and 8-bit grit",
         page=[("colr", "Colour", B), ("sh", "Pitched Hold", K), ("meta", "Metal", K), ("mspr", "Metal Spread", K),
               ("pdep", "Pitch Drop", K), ("pdec", "Drop Time", K), ("grit", "Grit", K)],
         knobs=["colr", "meta", "grit"], tables=T_NES, macros="",
         body="""; Noise, COLR darker (a low-pass falling to ~300 Hz) or thinner (a high-pass
; rising to ~5 kHz); S&H holds it at a pitch on the note; GRIT fades it to the
; 93-step loop of an 8-bit console's short noise; META mixes in six squares at
; the 808's ratios, MSPR their spread; a pitch drop from the trig.
(def key_hz pitch)
(def drop (m2k-decay onset (m2k-etime-coef p_pdec)))
(def hz (* pitch (pow 2 (/ (* 0.375 p_pdep drop) 12))))
(def colour (- p_colr 64))
(def colour_hz (gswitch (lt colour 0)
  (* 20 (pow 1000 (/ (clip (+ 127 (* 1.5 colour)) 20 127) 127)))
  (* 20 (pow 1000 (/ (clip (* 1.6 colour) 0 102) 127)))))
(def tick (gswitch (gt p_sh 0) (m2k-clock (min (* 0.5 samplerate) (* hz (pow 2 (/ (- (* 0.5 p_sh) 24) 12))))) 1))
(make-history nes_h)
(def nes_i (gswitch tick (% (+ (read-history nes_h) 1) 93) (read-history nes_h)))
(write-history nes_h nes_i)
(def white (- (* 2 (noise)) 1))
(def held_noise (latch (+ white (* (- (* 0.73242 (peek M2K_NES nes_i)) white) (/ p_grit 128))) tick))
(def dark (m2k-op1 held_noise (- 1 (exp (/ (* -1 twopi (min colour_hz 20000)) samplerate)))))
(def coloured (gswitch (lt colour 0) dark (gswitch (gt colour 0) (- held_noise dark) held_noise)))
(def spread (+ 1 (* 0.0234375 p_mspr)))
(defmacro m2k-square (ratio)
  (gswitch (gte (m2k-phase (min (* 0.49 samplerate) (* hz ratio spread 0.0078125)) 0) 0.5) 1 -1))
(def metal (* 0.16479 (+ (m2k-square 205) (m2k-square 304) (m2k-square 370) (m2k-square 523) (m2k-square 540)
  (m2k-square 800))))
(def mach_mid (clip (+ coloured (* (- metal coloured) (m2k-sq p_meta))) -1 1))"""),
    dict(key="gnoi", folder="M2K Noise", machine=14, title="GND-NOIS", drum=False, stereo=True,
         about="noise you play: white to pink to red, mono or wide",
         page=[("st", "Stereo", K), ("red", "Redness", K), ("ston", "Stereo On", ["Off", "On"]), ("tune", "Tune", B)],
         kit={"st": 0, "red": 1, "ston": 2, "tune": 7},
         knobs=["red", "st", "tune"], tables=T_RED, macros=NOISE2 + "\n" + f"""; white, pink (one-poles at 16.5, 264 and 3946 Hz and the white through) and
; brown (the pink's lowest pole, then one at 14 kHz), by RED's weights
(defmacro m2k-colour (white)
  (def low (m2k-op1 white (- 1 (exp (/ (* -1 twopi 16.5) samplerate)))))
  (def pink (+ (* {num(GNOI_PINK_W / _PK1K)} white) (* {num(GNOI_PINK[0][1] / _PK1K)} low)
    (* {num(GNOI_PINK[1][1] / _PK1K)} (m2k-op1 white (- 1 (exp (/ (* -1 twopi 264) samplerate)))))
    (* {num(GNOI_PINK[2][1] / _PK1K)} (m2k-op1 white (- 1 (exp (/ (* -1 twopi 3946) samplerate)))))))
  (def brown (* {num(1 / _BR1K)} (m2k-op1 low (- 1 (exp (/ (* -1 twopi (min 14000 (* 0.45 samplerate))) samplerate))))))
  (+ (* white (peek M2K_RED0 p_red)) (* pink (peek M2K_RED1 p_red)) (* brown (peek M2K_RED2 p_red))))""",
         body=f"""; White noise, the same at every note (the filter follows the note and TUNE).
; RED colours it: white at 0, pink at 64, red at 127. ST mixes in a second
; noise coloured alike: in the middle, or with STON across the stereo.
{TUNE}
(def key_hz (* pitch (pow 2 (/ tune_st 12))))
(def first (m2k-colour (* 0.71594 (- (* 2 (noise)) 1))))
(def other (* (m2k-colour (* 0.71594 (m2k-noise2 75))) (/ p_st 127)))
(def wide (gte p_ston 0.5))
(def mach_mid (gswitch wide first (+ first other)))
(def mach_side (gswitch wide other 0))"""),
]


def page_kit(machine):
    """Each page parameter's index in the firmware's kit."""
    if "kit" in machine:
        return machine["kit"]
    return {name: i for i, (name, _, _) in enumerate(machine["page"])}


def choice_index(machine, name, options, v):
    """A firmware knob value as the index of the choice it plays."""
    if options is FM_R24_NAMES:
        return (v * 24 + 8) >> 7
    if options is ENS_NAMES:
        return ens_index(v)
    if options == ["Off", "On"] or name == "wbnk":
        return 1 if v >= 64 else 0
    return (v * len(options)) >> 7


def lfo_dests(machine):
    """What this machine's LFOs can move, in their menu's order (after "Off"): (name, label)."""
    return [(n, label) for n, label, kind in machine["page"] if not isinstance(kind, list)] + LFO_CHAIN_DESTS


def chain_max(name):
    if name in CHAIN_CHOICES:
        return CHAIN_CHOICES[name]
    if name.startswith("lfo") and name[5:] in ("wave", "trig", "mult"):
        return CHAIN_CHOICES["lfo_" + name[5:]]
    return 127


P_LFO = 42
P_MODT = 66


def params_of(machine, kit):
    """The instrument's parameters for a firmware kit."""
    out = {}
    index = page_kit(machine)
    for name, _, kind in machine["page"]:
        v = kit[index[name]]
        out[name] = choice_index(machine, name, kind, v) if isinstance(kind, list) else v
    for name, default, _ in CHAIN_PARAMS:
        if name in CHAIN_KIT:
            out[name] = kit[CHAIN_KIT[name]]
    out["mod_type"] = (kit[P_MODT] * 3) >> 7
    # an LFO's destination is a kit index + 1; here, its place in this machine's menu
    by_kit = {index[n]: n for n, _, kind in machine["page"] if not isinstance(kind, list)}
    by_kit.update({k: n for n, k in CHAIN_KIT.items()})
    names = [n for n, _ in lfo_dests(machine)]
    for l in (1, 2, 3):
        b = P_LFO + 8 * (l - 1)
        target = by_kit.get(kit[b + 1] - 1) if kit[b + 1] else None
        out[f"lfo{l}_dest"] = names.index(target) + 1 if target in names else 0
        out[f"lfo{l}_wave"] = (kit[b + 2] * 7) >> 7
        out[f"lfo{l}_trig"] = (kit[b + 3] * 5) >> 7
        out[f"lfo{l}_mult"] = (kit[b + 4] * 8) >> 7
        out[f"lfo{l}_spd"], out[f"lfo{l}_phas"], out[f"lfo{l}_dpth"] = kit[b + 5], kit[b + 6], kit[b + 7]
    return out


def lfo_lost(machine, kit):
    """Whether one of the kit's LFOs moves something this port cannot (another LFO, a choice)."""
    got = params_of(machine, kit)
    return any(kit[P_LFO + 8 * (l - 1) + 1] and kit[P_LFO + 8 * (l - 1) + 7] != 64 and not got[f"lfo{l}_dest"]
               for l in (1, 2, 3))


def gen_dsp(machine, defaults):
    import re
    lines = [
        f"; {machine['folder']}: the {machine['title']} machine of MONO2K, {machine['about']}.",
        "; GENERATED by tools/mono2k/generate.py: edit the generator, not this file.",
        ";",
        "; A port of MONO2K, a firmware for the M-VAVE FM-1 by Sequencist",
        "; (https://github.com/InigoHernandez/mono2k): the machine and the whole track",
        "; after it (firmware/src/m2k_dsp.c, m2k_fx.c), with the laws of",
        "; tools/gen_tables.py. GPL-3.0-only, the same licence as eseq. MONO2K's",
        "; machines are clean-room designs after what is published about the Elektron",
        "; Monomachine's machine families"
        + ("; its DRM- drums follow the voice design of the Erica Synths LXR." if machine["key"].startswith("d") else "."),
        ";",
        "; Every knob is the firmware's, 0..127 (a bipolar one centres on 64). Changes",
        "; from the firmware: the integer DSP is written in floats with the same laws,",
        "; its 16-sample control blocks run per sample; HOLD, the LFOs and the delay",
        "; count beats at 120 BPM; the delay's line runs at the full rate (the",
        "; firmware's at half, and slowed past 0.74 s); an LFO moves its own voice;",
        "; the bus (reverb send, drive) is not part of a track; a note over a sounding",
        "; one keeps the oscillators running where the firmware restarts them through",
        "; a crossfade" + (" (the drums restart hard, as its do)." if machine["drum"] else "."),
        "",
        INPUTS,
        "",
        CHAIN_TABLES,
    ]
    if machine["tables"]:
        lines.append(machine["tables"])
    lines.append("")
    mod = " @mod true @mod-mode additive @mod-depth-min -127 @mod-depth-max 127"
    for name, _, kind in machine["page"]:
        d = defaults[name]
        if isinstance(kind, list):
            lines.append(f"(param {name} @default {d} @min 0 @max {len(kind) - 1})")
        else:
            lines.append(f"(param {name} @default {d} @min 0 @max 127{mod})")
    dests = [n for n, _ in lfo_dests(machine)]
    for name, _, modulated in CHAIN_PARAMS:
        hi = len(dests) if name.endswith("_dest") else chain_max(name)
        lines.append(f"(param {name} @default {defaults[name]} @min 0 @max {hi}{mod if modulated else ''})")
    lines += ["", MACROS, TRACK_MACROS, SPACE_MACROS]
    if machine["macros"]:
        lines.append(machine["macros"])
    lines += ["", "(def onset (m2k-onset gate trigger))", "(def held (gt gate 0.5))",
              "; the three LFOs, and each knob with what they add to it"]
    for l in (1, 2, 3):
        lines.append(f"(def lfo{l}_to (round lfo{l}_dest))")
        lines.append(f"(def lfo{l}_out (m2k-lfo lfo{l}_to (round lfo{l}_wave) (round lfo{l}_trig) (round lfo{l}_mult)"
                     f" lfo{l}_spd lfo{l}_phas lfo{l}_dpth onset))")
    modulated = {n for n, _, m in CHAIN_PARAMS if m}
    for name, _, kind in machine["page"]:
        if isinstance(kind, list):
            lines.append(f"(def p_{name} (clip (round {name}) 0 {len(kind) - 1}))")
    for i, name in enumerate(dests, 1):
        read = f"(mod {name})" if name in modulated or name not in dict((n, 0) for n, _, _ in CHAIN_PARAMS) else name
        swing = " ".join(f"(* (eq lfo{l}_to {i}) lfo{l}_out)" for l in (1, 2, 3))
        lines.append(f"(def p_{name} (clip (+ {read} {swing}) 0 127))")
    hard = 1 if machine["drum"] else 0
    # the machine plays the glided, transposed note; the filter keeps the played one
    body = "\n".join(line if line.startswith("(def key_hz") else re.sub(r"\bpitch\b", "note_hz", line)
                     for line in machine["body"].split("\n"))
    lines += [
        "",
        f"(def amp_env (m2k-amp held onset amp_atk amp_hold p_amp_dec p_amp_sus p_amp_rel ring {hard}))",
        "; a note from silence restarts the oscillators",
        "(make-history amp_prev_h)",
        "(def fresh (* onset (lt (read-history amp_prev_h) 0.0003)))",
        "(write-history amp_prev_h amp_env)",
        "; PTCH: the track's pitch, a semitone a step",
        "(def note_hz (* (m2k-glide pitch port fresh) (pow 2 (/ (- p_ptch 64) 12))))",
        "",
        body,
        "",
        CHAIN.replace("@@DISTM@@", num(10 ** (DIST_M[machine["key"]] / 20))),
        "",
        OUT_STEREO if machine.get("stereo") else OUT_MONO,
        "",
    ]
    return "\n".join(lines)


# ------------------------------------------------------------------------------ UI
S = "eseq.effects.mnm-surface"
R = "eseq.effects.custom-ui-runtime"

UI_SHARED = """;; The amp envelope from its knobs: attack, hold, decay to the sustain's level
;; (or to nothing), the release. Longer times draw longer segments.
(defwidget @P@-amp-view
  :width 35.2 :height 2.6 :state (atk hold dec sus rel)
  :shader
  (let ((wa (+ 0.04 (* 0.96 (/ atk 127))))
        (wh (/ hold 127))
        (wd (+ 0.04 (* 0.96 (/ dec 127))))
        (wr (+ 0.04 (* 0.96 (/ rel 127))))
        (k (/ (* 2 aspect 0.94) (+ wa wh wd wr 0.5)))
        (x0 (* aspect -0.94))
        (x1 (+ x0 (* k wa)))
        (x2 (+ x1 (* k wh)))
        (x3 (+ x2 (* k wd)))
        (x4 (+ x3 (* k 0.5)))
        (x5 (+ x4 (* k wr)))
        (ys (- 0.75 (* 1.5 (/ sus 127) (/ sus 127))))
        (yd (if (> dec 126.5) -0.75 ys))
        (d (min (sdf/line x0 0.75 x1 -0.75) (min (sdf/line x1 -0.75 x2 -0.75)
             (min (sdf/line x2 -0.75 x3 yd) (min (sdf/line x3 yd x4 yd) (sdf/line x4 yd x5 0.75)))))))
    (sdf/layer
      (sdf/region :env (sdf/rect width height) :yellow)
      (sdf/paint (sdf/translate x4 0 (sdf/rect 0.006 height)) (rgba 0 0 0 0.25))
      (sdf/paint (- d 0.03) :black))))
(def @P@-amp-page ()
  (v-stack :gap 0.25
    (@P@-amp-view :debug-name "@P@-amp"
      :atk (@S@/mnm-bind "amp_atk") :hold (@S@/mnm-bind "amp_hold") :dec (@S@/mnm-bind "amp_dec")
      :sus (@S@/mnm-bind "amp_sus") :rel (@S@/mnm-bind "amp_rel"))
    (h-stack :gap 0.3
      (@S@/mnm-num "amp_atk" "Attack" 0) (@S@/mnm-num "amp_hold" "Hold" 0)
      (@S@/mnm-num "amp_dec" "Decay" 0) (@S@/mnm-num "amp_rel" "Release" 0))
    (h-stack :gap 0.3
      (@S@/mnm-num "amp_sus" "Sustain" 0) (@S@/mnm-num "vol" "Volume" 0)
      (@S@/mnm-num "level" "Level" 0) (@S@/mnm-num "pan" "Pan" 0))
    (@S@/mnm-option "ring" '("Note off releases" "Note off rings out"))
    (@S@/mnm-caption "Hold 127: while the note lasts. Decay 127: none.")))
;; The filter's band over the note: the high-pass at BASE, the low-pass WDTH
;; steps above it (eight steps an octave), a bump at each for its resonance.
;; Drag across for BASE, up and down for WDTH.
(defwidget @P@-filter-view
  :width 35.2 :height 2.6 :state (base wdth hpq lpq)
  :shader
  (let ((xa (* aspect -0.94))
        (span (* aspect 1.88))
        (xh (+ xa (* span (/ (clamp base 0 190) 190))))
        (xl (+ xa (* span (/ (clamp (+ base wdth) 0 190) 190))))
        (w (* span 0.06))
        (yh (- -0.2 (* 0.55 (/ hpq 127))))
        (yl (- -0.2 (* 0.55 (/ lpq 127))))
        (d (min (sdf/line (- xh w) 0.75 xh yh) (min (sdf/line xh yh (+ xh (* 0.4 w)) -0.2)
             (min (sdf/line (+ xh (* 0.4 w)) -0.2 (- xl (* 0.4 w)) -0.2)
               (min (sdf/line (- xl (* 0.4 w)) -0.2 xl yl) (sdf/line xl yl (+ xl w) 0.75)))))))
    (sdf/layer
      (sdf/region :band (sdf/rect width height) :yellow)
      (sdf/paint (sdf/translate (+ xa (* span (/ 16 190))) 0 (sdf/rect 0.006 height)) (rgba 0 0 0 0.25))
      (sdf/paint (- d 0.03) :black))))
(def @P@-filter ()
  (let ((scope (@R@/custom-ui-current-scope))
        (gesture (dict :start nil)))
    (@P@-filter-view :debug-name "@P@-filter"
      :base (@S@/mnm-bind "flt_base") :wdth (@S@/mnm-bind "flt_wdth")
      :hpq (@S@/mnm-bind "flt_hpq") :lpq (@S@/mnm-bind "flt_lpq")
      :on-mouse-down (lambda (x y region)
        (set! gesture.start (list x y (@S@/mnm-value "flt_base") (@S@/mnm-value "flt_wdth"))))
      :on-mouse-up (lambda (x y region) (set! gesture.start nil))
      :on-drag (lambda (x y region)
        (if gesture.start
          (do (@S@/mnm-write scope "flt_base" (+ (nth gesture.start 2) (* 60 (- x (nth gesture.start 0)))))
              (@S@/mnm-write scope "flt_wdth" (+ (nth gesture.start 3) (* 60 (- (nth gesture.start 1) y)))))
          false)))))
(def @P@-filter-page ()
  (v-stack :gap 0.2
    (@P@-filter)
    (h-stack :gap 0.3
      (@S@/mnm-num "flt_base" "Base" 0) (@S@/mnm-num "flt_wdth" "Width" 0)
      (@S@/mnm-num "flt_hpq" "HP Res" 0) (@S@/mnm-num "flt_lpq" "LP Res" 0))
    (h-stack :gap 0.3
      (@S@/mnm-num "flt_atk" "Env Attack" 0) (@S@/mnm-num "flt_dec" "Env Decay" 0)
      (@S@/mnm-num "flt_bof" "Env > Base" 0) (@S@/mnm-num "flt_wof" "Env > Width" 0))
    (h-stack :gap 0.3
      (@S@/mnm-num "flt_sus" "Env Sustain" 0) (@S@/mnm-num "flt_rel" "Env Release" 0))
    (@S@/mnm-caption "The line marks the note. The envelope amounts centre on 64.")))
(def @P@-fx-page ()
  (v-stack :gap 0.3
    (h-stack :gap 0.3
      (@S@/mnm-num "fx_dist" "Distortion" 0) (@S@/mnm-num "fx_eqf" "EQ Freq" 0)
      (@S@/mnm-num "fx_eqg" "EQ Gain" 0) (@S@/mnm-num "fx_srr" "Rate Reduce" 0))
    (h-stack :gap 0.3
      (@S@/mnm-num "fx_bits" "Bit Depth" 0) (@S@/mnm-num "fx_fold" "Wavefold" 0)
      (@S@/mnm-num "fx_xor" "XOR Mangle" 0))
    (@S@/mnm-caption "Distortion: headroom below 64, clean to 72, then into the clip.")
    (@S@/mnm-caption "EQ Gain centres on 64. The fold and the XOR are MONO2K's own.")))
;; The MOD effect and the track's delay, with the track's pitch and glide.
(def @P@-space-page ()
  (v-stack :gap 0.25
    (@S@/mnm-option "mod_type" '("Mod: Chorus" "Mod: Flanger" "Mod: Phaser"))
    (h-stack :gap 0.3
      (@S@/mnm-num "mod_rate" "Mod Rate" 0) (@S@/mnm-num "mod_depth" "Mod Depth" 0)
      (@S@/mnm-num "mod_mix" "Mod Mix" 0) (@S@/mnm-num "ptch" "Pitch" 0))
    (h-stack :gap 0.3
      (@S@/mnm-num "dly_time" "Delay Time" 0) (@S@/mnm-num "dly_send" "Delay Send" 0)
      (@S@/mnm-num "dly_fb" "Feedback" 0) (@S@/mnm-num "port" "Portamento" 0))
    (h-stack :gap 0.3
      (@S@/mnm-num "dly_base" "Delay Base" 0) (@S@/mnm-num "dly_width" "Delay Width" 0))
    (@S@/mnm-caption "Delay Send centres on 64: under it mono, over it ping-pong. Pitch centres on 64.")))
(def @P@-lfo-page (n)
  (v-stack :gap 0.3
    (h-stack :gap 0.3
      (@S@/mnm-option (str "lfo" n "_dest") @P@-lfo-dests)
      (@S@/mnm-option (str "lfo" n "_wave") '(@WAVES@)))
    (h-stack :gap 0.3
      (@S@/mnm-option (str "lfo" n "_trig") '(@TRIGS@))
      (@S@/mnm-option (str "lfo" n "_mult") '(@MULTS@)))
    (h-stack :gap 0.3
      (@S@/mnm-num (str "lfo" n "_spd") "Speed" 0) (@S@/mnm-num (str "lfo" n "_phas") "Phase" 0)
      (@S@/mnm-num (str "lfo" n "_dpth") "Depth" 0))
    (@S@/mnm-caption "Depth centres on 64. Speed 84 is a beat at 120 BPM, 12 steps an octave.")))
;; A page with no knob panel of its own: a tab that opens it.
(def @P@-tab (n title)
  (box :debug-name (str "@P@-tab-" n) :width 7.4 :height 2.3 :padding 0.2
    :background-color (if (= (@S@/mnm-section) n) :instrument-panel-bg :instrument-group-bg)
    :on-click (eseq.effects.custom-ui-sections/ui-section-select-callback n)
    (v-stack :gap 0.15
      (box :width 7 :height 0.7 :background-color (@S@/mnm-accent)
        (label title :width 7 :height 0.7 :font-size 8 :h-align :center :v-align :center
          :color :black :bg :transparent)))))"""


def gen_ui(machine):
    p = "m2k-" + machine["key"]
    nums = [(n, label) for n, label, kind in machine["page"] if not isinstance(kind, list)]
    # a dropdown shows its own name beside the choice
    opts = [(n, [f"{label}: {o}" for o in kind]) for n, label, kind in machine["page"] if isinstance(kind, list)]
    rows = []
    for i in range(0, len(opts), 2):
        cells = " ".join(f"({S}/mnm-option \"{n}\" '({' '.join(json.dumps(o) for o in options)}))"
                         for n, options in opts[i:i + 2])
        rows.append(f"    (h-stack :gap 0.3 {cells})")
    for i in range(0, len(nums), 4):
        cells = " ".join(f'({S}/mnm-num "{n}" "{label}" 0)' for n, label in nums[i:i + 4])
        rows.append(f"    (h-stack :gap 0.3 {cells})")
    labels = {n: label for n, label, _ in machine["page"]}
    knobs = " ".join(f'({S}/mnm-knob 0 "{n}" "{labels[n]}" 6.8 0 :linear)' for n in machine["knobs"])
    about = machine["about"][0].upper() + machine["about"][1:] + "."
    return "\n".join([
        f";; {machine['folder']}: the {machine['title']} machine of the MONO2K firmware for the FM-1.",
        ";; GENERATED by tools/mono2k/generate.py: edit the generator, not this file.",
        ";; Knob panels: the machine, the amp, the filter and the effects; each opens",
        ";; its page in the display, and the tabs open the LFOs' and the MOD effect and",
        ";; delay's. Every value is the firmware's knob, 0..127.",
        f"(def {p}-lfo-dests '({' '.join(json.dumps('To: ' + label) for label in ['Off'] + [l for _, l in lfo_dests(machine)])}))",
        UI_SHARED.replace("@P@", p).replace("@S@", S).replace("@R@", R)
        .replace("@WAVES@", " ".join(json.dumps("Wave: " + w) for w in LFO_WAVES))
        .replace("@TRIGS@", " ".join(json.dumps("Trig: " + w) for w in LFO_TRIGS))
        .replace("@MULTS@", " ".join(json.dumps("Speed " + w) for w in LFO_MULTS)),
        f"(def {p}-synth-page ()",
        "  (v-stack :gap 0.3",
        f'    ({S}/mnm-caption "{about}")',
        "\n".join(rows) + "))",
        "(defsynth-ui",
        "  (h-stack :height 9.8 :gap 0.3 :align :start",
        "    (v-stack :gap 0.2",
        f'      ({S}/mnm-panel 0 "{machine["title"]}" 21.4',
        f"        (h-stack :gap 0.2 {knobs}))",
        f'      ({S}/mnm-panel 1 "AMP" 21.4',
        "        (h-stack :gap 0.2",
        f'          ({S}/mnm-knob 1 "amp_atk" "Attack" 6.8 0 :linear)',
        f'          ({S}/mnm-knob 1 "amp_dec" "Decay" 6.8 0 :linear)',
        f'          ({S}/mnm-knob 1 "amp_rel" "Release" 6.8 0 :linear))))',
        f'    ({S}/mnm-display "{machine["folder"].upper()}"',
        f'      \'("{machine["title"]}" "AMP" "FILTER" "EFFECTS" "LFO 1" "LFO 2" "LFO 3" "MOD + DELAY")',
        f"      (list {p}-synth-page {p}-amp-page {p}-filter-page {p}-fx-page",
        f"        (lambda () ({p}-lfo-page 1)) (lambda () ({p}-lfo-page 2)) (lambda () ({p}-lfo-page 3)) {p}-space-page))",
        "    (v-stack :gap 0.2",
        f'      ({S}/mnm-panel 2 "FILTER" 14.6',
        "        (h-stack :gap 0.2",
        f'          ({S}/mnm-knob 2 "flt_base" "Base" 7 0 :linear)',
        f'          ({S}/mnm-knob 2 "flt_wdth" "Width" 7 0 :linear)))',
        f'      ({S}/mnm-panel 3 "EFFECTS" 14.6',
        "        (h-stack :gap 0.2",
        f'          ({S}/mnm-knob 3 "fx_dist" "Distortion" 7 0 :linear)',
        f'          ({S}/mnm-knob 3 "level" "Level" 7 0 :linear))))',
        "    (v-stack :gap 0.2",
        f'      ({p}-tab 4 "LFO 1") ({p}-tab 5 "LFO 2") ({p}-tab 6 "LFO 3") ({p}-tab 7 "MOD + DELAY"))))',
        "",
    ])


# --------------------------------------------------------------------------- presets
TAKE_NAMES = {   # the INIT sheet's B and C takes, named for what the sheet says they are
    0: ("Sub Organ", "Fold Pluck"), 5: ("Big Bass", "Filter Lead"), 10: ("PWM Pad", "Square Bass"),
    6: ("Dub Stab", "Open Fifths"), 3: ("Soft Bell", "Mallet"), 9: ("Kalimba", "Clang"),
    4: ("Feedback Bass", "Warm Pluck"), 8: ("Ooh", "Breathy Oh"), 7: ("Moving Pad", "Organ"),
    2: ("PWM Bass", "Nasal Mix"), 15: ("Long Kick", "Tight Kick"), 16: ("Clap", "Dark Snare"),
    17: ("Open Hat", "Metal Hat"), 18: ("Ride", "Swell"), 1: ("Shaker", "Wood Tok"), 14: ("Sea", "Breath"),
}
INIT_NAMES = {0: "Sine Bass", 5: "Lush Pad", 10: "Reed Lead", 6: "Minor 7 Pad", 3: "E-Piano", 9: "Gong Bell",
              4: "FM Bass", 8: "Aah Choir", 7: "Scan Pluck", 2: "Sync Lead", 15: "Kick", 16: "Snare",
              17: "Closed Hat", 18: "Crash", 1: "Metal Hit", 14: "Wind"}
DRUM_CATS = (1, 2, 3, 4)       # KICK SNARE HATS PERC


def gen_presets(machine, sounds):
    m = machine["machine"]
    presets = []

    def add(name, kit, root, ring):
        params = params_of(machine, kit)
        params["ring"] = 1 if ring else 0
        presets.append({"id": name, "name": name, "base_note_offset": float(root - 60),
                        "params": {k: float(v) for k, v in params.items()}})

    init = sounds["init"][m]
    add(INIT_NAMES[m], init["kit"], init["root"], machine["drum"])
    for take in sounds["takes"]:
        if take["machine"] == m:
            add(TAKE_NAMES[m]["BC".index(take["take"])], take["kit"], take["root"], machine["drum"])
    for sound in sounds["lib"]:
        if sound["machine"] == m and not lfo_lost(machine, sound["kit"]):
            # A hit keeps the note it was tuned at. A pitched sound was made at a note of the factory songs' key
            # (A minor), which would put an A under the C key: it goes to the nearest octave instead.
            drum = sound["cat"] in DRUM_CATS
            root = sound["root"] if drum else 60 + 12 * round((sound["root"] - 60) / 12)
            add(sound["name"], sound["kit"], root, drum)
    add("Blank", sounds["blank"][m]["kit"], 60, machine["drum"])
    return presets


def main():
    sounds = json.loads((DATA / "sounds.json").read_text())
    for machine in MACHINES:
        out = SYNTHS / machine["folder"]
        out.mkdir(parents=True, exist_ok=True)
        presets = gen_presets(machine, sounds)
        defaults = {k: int(v) for k, v in presets[0]["params"].items()}
        (out / "dsp.lisp").write_text(gen_dsp(machine, defaults))
        (out / "ui.lisp").write_text(gen_ui(machine))
        for target, source in machine.get("files", {}).items():
            (out / target).parent.mkdir(exist_ok=True)
            (out / target).write_text((DATA / source).read_text())
        bank = {"version": 1, "engine_name": f"Synths/{machine['folder']}/",
                "source_file": f"instruments/Synths/{machine['folder']}/dsp.lisp", "presets": presets}
        (SYNTHS / f"{machine['folder']}.presets").write_text(json.dumps(bank, indent=2) + "\n")
        print(f"wrote {out.relative_to(ROOT)}: {len(presets)} presets")
    # the browser's sub-folder
    categories = SYNTHS / ".categories.json"
    doc = json.loads(categories.read_text())
    groups = [g for g in doc["groups"] if g["label"] != GROUP]
    groups.append({"label": GROUP, "instruments": sorted((machine["folder"] for machine in MACHINES), key=str.lower)})
    groups.sort(key=lambda g: g["label"])
    lines = ",\n".join("    " + json.dumps(g) for g in groups)
    categories.write_text('{\n  "version": 1,\n  "groups": [\n' + lines + "\n  ]\n}\n")


if __name__ == "__main__":
    main()
