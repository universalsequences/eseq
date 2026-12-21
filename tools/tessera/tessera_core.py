"""Shared constants, token layout and the reference synthesizer for Tessera.

Tessera is a phase-coherent neural resynthesis instrument. Every 256-sample hop the
transformer emits one token; the synth ramps from the previous token to the new one
across the hop. This module is the single source of truth for the token layout and the
synthesis math: the extractor, the trainer and the parity checks all import it, and
content/instruments/Synths/Tessera/dsp.lisp implements the same equations.

Token layout (TOKEN_DIM = 265):
  [0:64)    harmonic log-amplitude, harmonics k = 1..64       (log code, see amp_to_code)
  [64:128)  harmonic phase cosine, k = 1..64
  [128:192) harmonic phase sine,   k = 1..64
  [192:216) upper-harmonic envelope, 24 log-spaced bins (log code), for k = 65..K_MAX
  [216:232) residual noise, 16 constant-Q bands (log code)
  [232]     pitch deviation, semitones / PDEV_MAX            (tanh range)
  [233:241) stereo decorrelated side/mid ratio in 8 log-spaced bands / SIDE_MAX (sigmoid range)
  [241:249) stereo pan (correlated side/mid ratio, signed) in the same 8 bands  (tanh range)
  [249:257) free (inharmonic) partial log-amplitudes, 8 partials                 (log code)
  [257:265) free partial frequency ratio to f(t), code = log2(ratio) / 6         (tanh range)

Harmonic phase is measured against the synth's own reference oscillator: harmonic k runs
at k_s * f(t) with k_s = k * sqrt(1 + B k^2), f(t) = f0 * 2^(pdev(t)/12), and every
oscillator restarts at phase 0 on note-on. A component is a_k * Re((c + i s) e^{i 2 pi phi_k}).
"""

import math

import numpy as np

SR = 44100
HOP = 256
N_LOW = 64          # phase-coherent harmonics
K_MAX = 192         # harmonics analysed (upper ones feed the envelope)
K_RENDER = 128      # harmonics rendered by the instrument (C1 reaches 4.2 kHz; noise bands above)
N_UP = 24           # upper envelope bins
UP_LO, UP_HI = 400.0, 18000.0
N_BANDS = 16
N_SIDE = 8
SIDE_FC = np.geomspace(60.0, 12000.0, N_SIDE)
N_FREE = 8
TOKEN_DIM = 3 * N_LOW + N_UP + N_BANDS + 1 + 2 * N_SIDE + 2 * N_FREE  # 265

# Transformer architecture & conditioning constants (shared by train.py and gen_dsp.py)
N_FOURIER = 8
FOURIER_PERIODS = np.geomspace(0.03, 8.0, N_FOURIER)
AGE_TAUS = (0.035, 0.20, 1.00, 4.00)
N_SCALARS = 1 + len(AGE_TAUS) + 2 * N_FOURIER  # 21
COND_EMB_DIM = 32
D_MODEL = 128
N_HEADS = 4
HEAD_DIM = 32
D_FF = 256
N_LAYERS = 3
CACHE_LEN = 48
N_SINKS = 4
WINDOW_LEN = CACHE_LEN - N_SINKS
ROPE_BASE = 10000.0
I_AMP = slice(0, 64)
I_COS = slice(64, 128)
I_SIN = slice(128, 192)
I_UP = slice(192, 216)
I_NZ = slice(216, 232)
I_PDEV = 232
I_SIDE = slice(233, 241)
I_PAN = slice(241, 249)
I_FAMP = slice(249, 257)
I_FRAT = slice(257, 265)
FRAT_SCALE = 6.0
PDEV_MAX = 2.0      # semitones
SIDE_MAX = 1.5
NYQ_FRAC = 0.45

LOG_EPS = 1e-5
LOG_BIAS = 6.0
LOG_SCALE = 5.0
CODE_MAX = 1.3
SILENCE_CODE = (math.log(LOG_EPS) + LOG_BIAS) / LOG_SCALE  # -1.1026

BAND_FC = np.geomspace(100.0, 18000.0, N_BANDS)
BAND_Q = 1.8
UP_FC = np.geomspace(UP_LO, UP_HI, N_UP)
# Side-channel sign pattern per harmonic (decorrelates side from mid), shared with dsp.lisp
HARM_SIGN = np.array([(1.0 if (k * 7919) % 13 < 7 else -1.0) for k in range(K_MAX)])
FREE_PHASE = np.array([0.11, 0.53, 0.29, 0.87, 0.71, 0.07, 0.43, 0.97])
# Fixed pseudo-random phases (cycles) for the upper harmonics
UP_PHASE = np.array([(0.6180339887 * (k + 1) * (k + 1) * 0.37) % 1.0 for k in range(K_MAX)])


def amp_to_code(a):
    return (np.log(np.clip(a, 0.0, 2.5) + LOG_EPS) + LOG_BIAS) / LOG_SCALE


def code_to_amp(u):
    return np.maximum(0.0, np.exp(np.clip(u, -CODE_MAX, CODE_MAX) * LOG_SCALE - LOG_BIAS) - LOG_EPS)


def silence_token():
    t = np.zeros(TOKEN_DIM, dtype=np.float32)
    t[I_AMP] = SILENCE_CODE
    t[I_COS] = 1.0
    t[I_SIN] = 0.0
    t[I_UP] = SILENCE_CODE
    t[I_NZ] = SILENCE_CODE
    t[I_FAMP] = SILENCE_CODE
    return t


def k_stretched(B, k_max=K_MAX):
    k = np.arange(1, k_max + 1, dtype=np.float64)
    return k * np.sqrt(1.0 + B * k * k)


def rbj_bandpass(fc, sr=SR, q=BAND_Q):
    w0 = 2.0 * math.pi * fc / sr
    alpha = math.sin(w0) / (2.0 * q)
    a0 = 1.0 + alpha
    return np.array([alpha / a0, 0.0, -alpha / a0]), np.array([1.0, -2.0 * math.cos(w0) / a0, (1.0 - alpha) / a0])


def band_norms(sr=SR, n=32768, q=BAND_Q):
    """Exact 1 / RMS of unit-variance white noise through each 2-stage RBJ band filter (Parseval)."""
    w = np.linspace(0.0, math.pi, n)
    ejw = np.exp(-1j * w)
    e2 = ejw * ejw
    out = []
    for fc in BAND_FC:
        b, a = rbj_bandpass(fc, sr, q=q)
        h = (b[0] + b[2] * e2) / (1.0 + a[1] * ejw + a[2] * e2)
        out.append(1.0 / math.sqrt(float(np.mean(np.abs(h) ** 4))))
    return np.array(out)


def up_env_at(freqs, up_codes):
    """Upper-envelope amplitude at arbitrary frequencies: linear interpolation of the log code
    over log2(frequency) between bin centres, clamped at both ends."""
    lf = np.log2(np.maximum(freqs, 1.0))
    x = (lf - math.log2(UP_LO)) / (math.log2(UP_HI) - math.log2(UP_LO)) * (N_UP - 1)
    x = np.clip(x, 0.0, N_UP - 1)
    i0 = np.floor(x).astype(int)
    i1 = np.minimum(i0 + 1, N_UP - 1)
    fr = x - i0
    if up_codes.ndim == 2 and np.ndim(freqs) == 1 and len(freqs) == len(up_codes):
        rows = np.arange(len(up_codes))
        lo, hi = up_codes[rows, i0], up_codes[rows, i1]
    else:
        lo, hi = up_codes[..., i0], up_codes[..., i1]
    return code_to_amp(lo * (1 - fr) + hi * fr)


def side_at(freqs, side_vals):
    """Side/mid ratio at arbitrary frequencies: linear interpolation over log2(f) between the
    8 band centres, clamped. side_vals [n, N_SIDE] (already scaled by SIDE_MAX), freqs [n] or scalar."""
    lf = np.log2(np.maximum(freqs, 1.0))
    x = (lf - math.log2(SIDE_FC[0])) / (math.log2(SIDE_FC[-1]) - math.log2(SIDE_FC[0])) * (N_SIDE - 1)
    x = np.clip(x, 0.0, N_SIDE - 1)
    i0 = np.floor(x).astype(int)
    i1 = np.minimum(i0 + 1, N_SIDE - 1)
    fr = x - i0
    if side_vals.ndim == 2 and np.ndim(freqs) == 1:
        rows = np.arange(len(side_vals))
        return side_vals[rows, i0] * (1 - fr) + side_vals[rows, i1] * fr
    return side_vals[..., i0] * (1 - fr) + side_vals[..., i1] * fr


def ramp_angle(psi, n):
    """Per-sample phase offsets (cycles): hop t moves from psi[t-1] to psi[t] along the shortest
    way round the circle. Matches the instrument's (wrap d -0.5 0.5) interpolation."""
    T = len(psi)
    prev = np.concatenate([psi[:1], psi[:-1]], axis=0)
    d = (psi - prev + 0.5) % 1.0 - 0.5
    fr = (np.arange(HOP) + 1) / HOP
    v = prev[:, None, ...] + d[:, None, ...] * fr.reshape((1, HOP) + (1,) * (psi.ndim - 1))
    return v.reshape((T * HOP,) + psi.shape[1:])[:n]


def scale_psi(psi, ratio):
    """Unwrap the per-hop phase offsets along the shortest arc and scale their motion by the
    transposition ratio, so phase drift transposes like a sampler (constant in cents) instead
    of a constant Hz offset that doubles in cents per octave down. ratio 1 = the stored path."""
    d = (np.diff(psi, axis=0) + 0.5) % 1.0 - 0.5
    return np.concatenate([psi[:1], psi[:1] + ratio * np.cumsum(d, axis=0)], axis=0)


def ramp(tokcol, n):
    """Per-sample values: hop t ramps linearly from token t-1 to token t (token -1 = first token)."""
    T = len(tokcol)
    prev = np.concatenate([tokcol[:1], tokcol[:-1]], axis=0)
    fr = (np.arange(HOP) + 1) / HOP
    v = prev[:, None, ...] + (tokcol - prev)[:, None, ...] * fr.reshape((1, HOP) + (1,) * (tokcol.ndim - 1))
    return v.reshape((T * HOP,) + tokcol.shape[1:])[:n]


FREE_SIGN = np.array([(1.0 if i % 2 else -1.0) for i in range(N_FREE)])


def interp_weights(x, n_bins):
    """Linear-interpolation weights [len(x), n_bins] for fractional bin positions x (clamped)."""
    x = np.clip(np.asarray(x, dtype=np.float64), 0.0, n_bins - 1)
    return np.maximum(0.0, 1.0 - np.abs(x[:, None] - np.arange(n_bins)[None, :]))


def up_pos(freqs):
    return (np.log2(np.maximum(freqs, 1.0)) - math.log2(UP_LO)) / (math.log2(UP_HI) - math.log2(UP_LO)) * (N_UP - 1)


def side_pos(freqs):
    return (np.log2(np.maximum(freqs, 1.0)) - math.log2(SIDE_FC[0])) / (math.log2(SIDE_FC[-1]) - math.log2(SIDE_FC[0])) * (N_SIDE - 1)


def decode_hops(tokens, f0, B):
    """Hop-rate controls, computed exactly as dsp.lisp does once per hop.
    Frequency-dependent lookups (upper envelope, stereo) use the nominal f0 of the hop."""
    ks = k_stretched(B, K_RENDER)
    k_lo, k_up = ks[:N_LOW], ks[N_LOW:]
    W_up = interp_weights(up_pos(k_up * f0), N_UP)                    # [64, 24]
    S_lo = interp_weights(side_pos(k_lo * f0), N_SIDE)                # [64, 8]
    S_up = interp_weights(side_pos(k_up * f0), N_SIDE)
    S_nz = interp_weights(side_pos(BAND_FC), N_SIDE)                  # [16, 8]
    pan = tokens[:, I_PAN]
    dec = tokens[:, I_SIDE] * SIDE_MAX
    frat = np.power(2.0, tokens[:, I_FRAT] * FRAT_SCALE)
    # free-partial stereo uses each partial's own frequency
    fpos = side_pos(frat * f0)                                         # [T, 8]
    fw = np.maximum(0.0, 1.0 - np.abs(np.clip(fpos, 0, N_SIDE - 1)[..., None] - np.arange(N_SIDE)))  # [T, 8, 8]
    return {
        "k_lo": k_lo,
        "k_up": k_up,
        "amp_lo": code_to_amp(tokens[:, I_AMP]),
        "psi": np.arctan2(tokens[:, I_SIN], tokens[:, I_COS]) / (2.0 * math.pi),
        "amp_up": code_to_amp(tokens[:, I_UP] @ W_up.T),
        "sg_lo": pan @ S_lo.T + HARM_SIGN[None, :N_LOW] * (dec @ S_lo.T),
        "sg_up": pan @ S_up.T + HARM_SIGN[None, N_LOW:K_RENDER] * (dec @ S_up.T),
        "famp": code_to_amp(tokens[:, I_FAMP]),
        "frat": frat,
        "sg_free": np.einsum("tib,tb->ti", fw, pan) + FREE_SIGN[None, :] * np.einsum("tib,tb->ti", fw, dec),
        "nz": code_to_amp(tokens[:, I_NZ]),
        "nz_pan": pan @ S_nz.T,
        "nz_dec": dec @ S_nz.T,
        "pdev": tokens[:, I_PDEV] * PDEV_MAX,
    }


def render(tokens, f0, B=0.0, noise_seed=1, stereo=True, native_f0=None):
    """Reference synthesis of a token sequence [T, TOKEN_DIM] at base frequency f0, mirroring
    dsp.lisp: decode each hop, then ramp every control linearly across the hop (phase offsets
    along the shortest arc). Returns (left, right) or mono."""
    from scipy.signal import lfilter
    T = len(tokens)
    n = T * HOP
    h = decode_hops(np.asarray(tokens, dtype=np.float64), f0, B)
    pdev = ramp(h["pdev"], n)
    f = f0 * np.power(2.0, pdev / 12.0)

    def phase(freq):                      # stateful phasor from 0 at the first sample
        return np.cumsum(freq, axis=0) / SR - freq[:1] / SR

    mid = np.zeros(n)
    side = np.zeros(n)
    # phase-coherent harmonics
    ratio = 1.0 if native_f0 is None else f0 / native_f0
    amp, psi, sg = ramp(h["amp_lo"], n), ramp(scale_psi(h["psi"], ratio), n), ramp(h["sg_lo"], n)
    for j in range(N_LOW):
        fk = h["k_lo"][j] * f
        nyq = np.clip((NYQ_FRAC * SR - fk) / (0.04 * SR), 0.0, 1.0)
        comp = amp[:, j] * nyq * np.cos(2.0 * math.pi * (phase(fk) + psi[:, j]))
        mid += comp
        side += comp * sg[:, j]
    # upper harmonics
    amp, sg = ramp(h["amp_up"], n), ramp(h["sg_up"], n)
    for j in range(K_RENDER - N_LOW):
        fk = h["k_up"][j] * f
        nyq = np.clip((NYQ_FRAC * SR - fk) / (0.04 * SR), 0.0, 1.0)
        comp = amp[:, j] * nyq * np.sin(2.0 * math.pi * (phase(fk) + UP_PHASE[N_LOW + j]))
        mid += comp
        side += comp * sg[:, j]
    # free partials
    amp, rat, sg = ramp(h["famp"], n), ramp(h["frat"], n), ramp(h["sg_free"], n)
    for i in range(N_FREE):
        fi = rat[:, i] * f
        nyq = np.clip((NYQ_FRAC * SR - fi) / (0.04 * SR), 0.0, 1.0)
        comp = amp[:, i] * nyq * np.sin(2.0 * math.pi * (phase(fi) + FREE_PHASE[i]))
        mid += comp
        side += comp * sg[:, i]
    # noise bank: one white source for mid (and correlated side), an independent one for width
    rng = np.random.default_rng(noise_seed)
    wn = rng.standard_normal(n)
    wn_side = rng.standard_normal(n)
    norms = band_norms()
    nz, npan, ndec = ramp(h["nz"], n), ramp(h["nz_pan"], n), ramp(h["nz_dec"], n)
    for b in range(N_BANDS):
        bb, aa = rbj_bandpass(BAND_FC[b])
        z = lfilter(bb, aa, lfilter(bb, aa, wn)) * norms[b] * nz[:, b]
        zs = lfilter(bb, aa, lfilter(bb, aa, wn_side)) * norms[b] * nz[:, b]
        mid += z
        side += z * npan[:, b] + zs * ndec[:, b]
    if not stereo:
        return mid
    return mid + side, mid - side
