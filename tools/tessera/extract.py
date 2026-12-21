#!/usr/bin/env python3
"""Tessera feature extraction: analyse one-shot samples into phase-coherent token sequences.

For each sample:
  1. stereo load, onset trim, loudness normalisation (top-frame RMS -> TARGET_RMS)
  2. fundamental from a harmonic-sum search on the sustained part (20..1500 Hz)
  3. per-hop pitch deviation from the phase advance of the strongest low harmonic
  4. complex harmonic coefficients by demodulating against the synth's own reference
     oscillator (phase 0 at onset), pitch-adaptive Hann window (3 periods, 512..4096)
  5. harmonics 1..64 -> log-amp + phase; harmonics 65..192 -> 24-bin log-frequency envelope
  6. residual = signal - phase-exact harmonic resynthesis; 16-band noise levels of the residual
  7. per-hop stereo width (side/mid RMS ratio)

Output: features.npz (concatenated tokens + per-note metadata) and meta.json.
"""

import argparse
import json
import math
import os
import sqlite3
import struct
import sys
from concurrent.futures import ProcessPoolExecutor

import numpy as np
from scipy.signal import fftconvolve, resample_poly

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tessera_core as tc  # noqa: E402

SR = tc.SR
HOP = tc.HOP
MAX_FRAMES = 1033          # 6.0 s
TARGET_RMS = 0.12


def load_stereo(path):
    with open(path, "rb") as f:
        d = f.read()
    if d[:4] != b"RIFF" or d[8:12] != b"WAVE":
        raise ValueError("not a RIFF WAVE")
    pos = 12
    fmt = audio = None
    while pos + 8 <= len(d):
        cid = d[pos:pos + 4]
        csz = struct.unpack_from("<I", d, pos + 4)[0]
        pos += 8
        ch = d[pos:pos + csz]
        pos += csz + (csz & 1)
        if cid == b"fmt ":
            fmt = struct.unpack_from("<HHIIHH", ch, 0)
        elif cid == b"data":
            audio = ch
    wfmt, nch, sr, _, _, bps = fmt
    if wfmt == 0xFFFE:
        wfmt = 3 if bps == 32 and len(audio) % 4 == 0 and _looks_float(audio) else 1
    if wfmt == 3 and bps == 32:
        x = np.frombuffer(audio[: len(audio) // 4 * 4], "<f4").astype(np.float64)
    elif wfmt == 3 and bps == 64:
        x = np.frombuffer(audio[: len(audio) // 8 * 8], "<f8").astype(np.float64)
    elif bps == 16:
        x = np.frombuffer(audio[: len(audio) // 2 * 2], "<i2") / 32768.0
    elif bps == 24:
        b = np.frombuffer(audio[: len(audio) // 3 * 3], np.uint8).reshape(-1, 3)
        v = b[:, 0].astype(np.int32) | (b[:, 1].astype(np.int32) << 8) | (b[:, 2].astype(np.int32) << 16)
        x = np.where(v >= 0x800000, v - 0x1000000, v) / 8388608.0
    elif bps == 32:
        x = np.frombuffer(audio[: len(audio) // 4 * 4], "<i4") / 2147483648.0
    else:
        raise ValueError(f"unsupported wav fmt={wfmt} bits={bps}")
    x = x[: len(x) // nch * nch].reshape(-1, nch)
    if nch == 1:
        x = np.repeat(x, 2, axis=1)
    else:
        x = x[:, :2]
    if sr != SR:
        g = math.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g, axis=0)
    return x


def _looks_float(audio):
    v = np.frombuffer(audio[: min(len(audio), 400000) // 4 * 4], "<f4")
    return np.all(np.isfinite(v)) and np.max(np.abs(v)) < 64.0


def detect_f0(x):
    """Fundamental of a one-shot, in Hz.

    Take the strongest spectral peak p (20 Hz .. 4 kHz) of a sustained excerpt, then pick the
    lowest candidate p/m (m = 1..8, >= 26 Hz) that has a genuine spectral peak of its own
    (within 26 dB of p). Plain harmonic-sum searches favour sub-octaves on sparse spectra
    (a C5 pad scored best at C3); requiring energy at the candidate fundamental avoids that.
    Finally refine with a harmonic-sum over the candidate's first 8 multiples."""
    n = len(x)
    start = min(int(0.05 * SR), n // 4)
    seg = x[start:start + min(n - start, 1 << 17)]
    if len(seg) < 4096:
        seg = x
    N = 1 << 19
    sp = np.abs(np.fft.rfft(seg * np.hanning(len(seg)), n=N))
    ff = np.fft.rfftfreq(N, 1.0 / SR)
    band = (ff >= 20.0) & (ff <= 4000.0)
    p = float(ff[band][int(np.argmax(sp[band]))])
    pmax = float(np.max(sp[band]))

    def peak_near(c, tol=0.012):
        m = (ff > c * (1 - tol)) & (ff < c * (1 + tol))
        return float(np.max(sp[m])) if np.any(m) else 0.0

    c0 = p
    for m in range(8, 1, -1):
        c = p / m
        if c < 26.0:   # below C1 - 1 semitone: wobble/beating artefacts, not fundamentals
            continue
        if peak_near(c) >= pmax * 10 ** (-26 / 20):
            c0 = c
            break
    ks = np.arange(1, 9)
    w = 1.0 / np.sqrt(ks)
    fine = np.linspace(c0 * 0.985, c0 * 1.015, 400)
    fs = np.array([np.sum(np.interp(c * ks, ff, sp) * w) for c in fine])
    return float(fine[int(np.argmax(fs))])


def demod(x, phase_cycles, kk, win):
    """Complex coefficient of x at the time-varying phase kk*phase, Hann-smoothed, every sample."""
    z = x * np.exp(-2j * math.pi * kk * phase_cycles)
    return fftconvolve(z, win, mode="same") * (2.0 / win.sum())


def analyse(job):
    path, sound_id, title = job
    try:
        st = load_stereo(path)
    except Exception as e:  # noqa: BLE001
        return {"error": f"{title}: {e}"}
    mono = st.mean(axis=1)
    side = 0.5 * (st[:, 0] - st[:, 1])
    nh = len(mono) // HOP
    if nh < 16:
        return {"error": f"{title}: too short"}
    fr = mono[: nh * HOP].reshape(nh, HOP)
    env = np.sqrt((fr * fr).mean(1) + 1e-14)
    on = int(np.where(env > env.max() * 0.04)[0][0])
    # last frame above -65 dB from peak (+ a few hops of tail)
    alive = np.where(env > env.max() * 10 ** (-65 / 20))[0]
    end = min(nh, on + MAX_FRAMES, int(alive[-1]) + 8)
    T = end - on
    if T < 16:
        return {"error": f"{title}: too short after trim"}
    x = mono[on * HOP: end * HOP].copy()
    sd = side[on * HOP: end * HOP].copy()
    segf = x.reshape(T, HOP)
    srms = np.sqrt((segf * segf).mean(1) + 1e-14)
    top = max(2, min(16, T // 6))
    gain = TARGET_RMS / (np.mean(np.sort(srms)[-top:]) + 1e-9)
    if np.max(np.abs(x)) * gain > 0.96:
        gain = 0.96 / (np.max(np.abs(x)) + 1e-9)
    x *= gain
    sd *= gain
    n = len(x)

    f0 = detect_f0(x)
    try:
        sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "mnemosyne"))
        import extract_v2 as ev2  # noqa: E402
        B = float(ev2.estimate_inharmonicity_b(x, f0)) if f0 > 60 else 0.0
    except Exception:  # noqa: BLE001
        B = 0.0
    B = float(np.clip(B, 0.0, 0.008))
    ks = tc.k_stretched(B)

    # window: 3 periods, clamped
    L = int(round(3.0 * SR / f0))
    L = max(512, min(4096, L + (L % 2)))
    win = np.hanning(L)

    # --- pitch deviation track from phase advance of strongest low harmonic ---
    base0 = np.arange(n) / SR * f0
    k_probe = [j for j in range(6) if ks[j] * f0 < 0.4 * SR] or [0]
    coefs = [demod(x, base0, ks[j], win) for j in k_probe]
    centers = np.minimum((np.arange(T) + 1) * HOP - 1, n - 1)
    mags = np.array([np.abs(c[centers]) for c in coefs])        # [k, T]
    jbest = int(np.argmax(mags.sum(1)))
    cz = coefs[jbest]
    hop_ph = cz[centers]
    dphi = np.angle(hop_ph[1:] * np.conj(hop_ph[:-1]))           # radians per hop
    off_hz = dphi / (2 * math.pi * HOP / SR) / ks[jbest]
    off_hz = np.concatenate([[off_hz[0] if len(off_hz) else 0.0], off_hz])
    strong = mags[jbest] > mags[jbest].max() * 0.03
    off_hz = np.where(strong, off_hz, 0.0)
    # median-ish smoothing
    from scipy.ndimage import median_filter, uniform_filter1d
    off_hz = uniform_filter1d(median_filter(off_hz, 5), 3)
    pdev = 12.0 * np.log2(np.clip(1.0 + off_hz / f0, 2 ** (-tc.PDEV_MAX / 12), 2 ** (tc.PDEV_MAX / 12)))

    # reference phase exactly as the synth computes it
    tokens = np.zeros((T, tc.TOKEN_DIM), dtype=np.float32)
    tokens[:, tc.I_PDEV] = pdev / tc.PDEV_MAX
    pd_s = tc.ramp(tokens[:, tc.I_PDEV].astype(np.float64) * tc.PDEV_MAX, n)
    f_s = f0 * np.power(2.0, pd_s / 12.0)
    base = np.cumsum(f_s) / SR - f_s[0] / SR

    # --- harmonic coefficients ---
    amps = np.zeros((T, tc.K_MAX))
    harm_sig = np.zeros(n)
    for j in range(tc.K_MAX):
        fk = ks[j] * f0
        if fk > tc.NYQ_FRAC * SR:
            break
        cj = demod(x, base, ks[j], win)
        cc = cj[centers]
        amps[:, j] = np.abs(cc)
        if j < tc.N_LOW:
            ph = np.angle(cc)
            tokens[:, tc.I_COS.start + j] = np.cos(ph)
            tokens[:, tc.I_SIN.start + j] = np.sin(ph)
        # phase-exact resynthesis (smoothed coefficient, every sample) for the residual
        harm_sig += np.real(cj * np.exp(2j * math.pi * ks[j] * base))
    for j in range(tc.N_LOW):
        if ks[j] * f0 > tc.NYQ_FRAC * SR:
            tokens[:, tc.I_COS.start + j] = 1.0
            tokens[:, tc.I_SIN.start + j] = 0.0
    tokens[:, tc.I_AMP] = tc.amp_to_code(amps[:, : tc.N_LOW])

    # upper envelope: log-domain average of harmonics 65.. falling near each bin centre
    up_codes = np.full((T, tc.N_UP), tc.SILENCE_CODE)
    lf_bins = np.log2(tc.UP_FC)
    step = lf_bins[1] - lf_bins[0]
    fk_up = ks[tc.N_LOW:] * f0
    valid_up = fk_up < tc.NYQ_FRAC * SR
    lf_up = np.log2(fk_up)
    a_up = amps[:, tc.N_LOW:]
    for b in range(tc.N_UP):
        wts = np.clip(1.0 - np.abs(lf_up - lf_bins[b]) / step, 0.0, 1.0) * valid_up
        if wts.sum() < 1e-6:
            continue
        p = (a_up ** 2 * wts[None, :]).sum(1) / wts.sum()
        up_codes[:, b] = tc.amp_to_code(np.sqrt(p))
    # bins entirely below harmonic 65 (or above Nyquist) inherit the nearest defined bin
    defined = [b for b in range(tc.N_UP) if (np.clip(1.0 - np.abs(lf_up - lf_bins[b]) / step, 0, 1) * valid_up).sum() > 1e-6]
    if defined:
        for b in range(tc.N_UP):
            if b not in defined:
                nb = min(defined, key=lambda d: abs(d - b))
                up_codes[:, b] = up_codes[:, nb]
    tokens[:, tc.I_UP] = up_codes

    # --- free (inharmonic) partials: prominent stable peaks left in the harmonic residual ---
    resid = x - harm_sig
    tokens[:, tc.I_FAMP] = tc.SILENCE_CODE
    tokens[:, tc.I_FRAT] = 0.0
    nlong = min(n, int(1.5 * SR))
    NL = 1 << 17
    spec = np.abs(np.fft.rfft(resid[:nlong] * np.hanning(nlong), n=NL))
    fl = np.fft.rfftfreq(NL, 1.0 / SR)
    from scipy.ndimage import median_filter as _mf
    from scipy.signal import find_peaks
    loc_med = _mf(spec, size=int(0.02 * NL / SR * 2000) | 1) + 1e-12
    ok = (fl > 0.45 * f0) & (fl < tc.NYQ_FRAC * SR)
    harm_pos = np.abs(((fl / f0) + 0.5) % 1.0 - 0.5) * f0      # Hz distance to nearest k*f0
    ok &= harm_pos > np.maximum(0.02 * fl, 3.0)
    pk, _ = find_peaks(spec * ok, distance=max(3, int(0.03 * f0 / (SR / NL))))
    pk = [i for i in pk if spec[i] > 6.0 * loc_med[i] and spec[i] > spec[ok].max() * 10 ** (-45 / 20)]
    pk = sorted(pk, key=lambda i: -spec[i])[: tc.N_FREE]
    pk = sorted(pk, key=lambda i: fl[i])
    for slot, i in enumerate(pk):
        ratio = float(fl[i] / f0)
        cj = demod(resid, base, ratio, win)
        tokens[:, tc.I_FAMP.start + slot] = tc.amp_to_code(np.abs(cj[centers]))
        tokens[:, tc.I_FRAT.start + slot] = math.log2(ratio) / tc.FRAT_SCALE
        resid = resid - np.real(cj * np.exp(2j * math.pi * ratio * base))
    for slot in range(len(pk), tc.N_FREE):
        tokens[:, tc.I_FRAT.start + slot] = 0.0
    n_free = len(pk)

    # --- residual noise bands ---
    nfft = 2048
    W = _band_weights(nfft)
    sw = np.hanning(nfft)
    sw_pow = float(np.sum(sw * sw))
    rp = np.pad(resid, (nfft // 2, nfft // 2))
    frames = np.lib.stride_tricks.sliding_window_view(rp, nfft)[centers] * sw[None, :]
    P = np.abs(np.fft.rfft(frames, axis=1)) ** 2 / (nfft * sw_pow)
    P[:, 1:-1] *= 2.0
    band_p = P @ W.T
    tokens[:, tc.I_NZ] = tc.amp_to_code(np.sqrt(np.maximum(band_p, 0.0)))

    # --- stereo: side/mid amplitude ratio in 8 log-spaced bands ---
    Ws = _side_weights(nfft)
    xp = np.pad(x, (nfft // 2, nfft // 2))
    sp_ = np.pad(sd, (nfft // 2, nfft // 2))
    Mc = np.fft.rfft(np.lib.stride_tricks.sliding_window_view(xp, nfft)[centers] * sw[None, :], axis=1)
    Sc = np.fft.rfft(np.lib.stride_tricks.sliding_window_view(sp_, nfft)[centers] * sw[None, :], axis=1)
    mb = (np.abs(Mc) ** 2) @ Ws.T
    sb = (np.abs(Sc) ** 2) @ Ws.T
    xb = np.real(Sc * np.conj(Mc)) @ Ws.T                     # side-mid cross power
    den = mb + 1e-12 + 1e-6 * mb.max()
    pan = np.clip(uniform_filter1d(xb / den, 5, axis=0), -1.0, 1.0)          # correlated part
    dec = np.sqrt(np.maximum(sb / den - pan ** 2, 0.0))                       # decorrelated part
    dec = np.clip(uniform_filter1d(dec, 5, axis=0), 0.0, tc.SIDE_MAX)
    tokens[:, tc.I_PAN] = pan
    tokens[:, tc.I_SIDE] = dec / tc.SIDE_MAX

    midi = 69.0 + 12.0 * math.log2(f0 / 440.0)
    return {
        "sound_id": sound_id,
        "title": title,
        "tokens": tokens,
        "f0": f0,
        "midi": midi,
        "B": B,
        "win": L,
        "gain": float(gain),
        "n_frames": T,
        "n_free": n_free,
        "dur_full": len(mono) / SR,
    }


_W_CACHE = {}


def _band_weights(nfft):
    if nfft not in _W_CACHE:
        from scipy.signal import freqz
        freqs = np.fft.rfftfreq(nfft, 1.0 / SR)
        w_rad = 2.0 * math.pi * freqs / SR
        h2 = np.zeros((tc.N_BANDS, len(freqs)))
        for b, fc in enumerate(tc.BAND_FC):
            bb, aa = tc.rbj_bandpass(fc)
            _, h1 = freqz(bb, aa, worN=w_rad)
            h2[b] = np.abs(h1) ** 4
        s = h2.sum(0, keepdims=True)
        mask = (freqs >= 70.0) & (freqs <= 20000.0)
        _W_CACHE[nfft] = np.where(mask[None, :], h2 / np.maximum(s, 1e-12), 0.0)
    return _W_CACHE[nfft]


_S_CACHE = {}


def _side_weights(nfft):
    """Triangular partition over log2(f) for the 8 side bands."""
    if nfft not in _S_CACHE:
        freqs = np.maximum(np.fft.rfftfreq(nfft, 1.0 / SR), 1.0)
        lf = np.log2(freqs)
        lc = np.log2(tc.SIDE_FC)
        step = lc[1] - lc[0]
        W = np.clip(1.0 - np.abs(lf[None, :] - lc[:, None]) / step, 0.0, 1.0)
        W[0, lf < lc[0]] = 1.0
        W[-1, lf > lc[-1]] = 1.0
        W[:, freqs < 30.0] = 0.0
        _S_CACHE[nfft] = W
    return _S_CACHE[nfft]


def collect_jobs(db_path, samples_dir, tag, extra_tag):
    db = sqlite3.connect(db_path)
    rows = db.execute(
        """select s.hash, s.title from samples s
           join sample_tags a on a.sample_id=s.id join tags t on t.id=a.tag_id and t.name=?
           join sample_tags b on b.sample_id=s.id join tags u on u.id=b.tag_id and u.name=?
           order by s.title""",
        (tag, extra_tag),
    ).fetchall()
    jobs = []
    for i, (h, title) in enumerate(rows):
        p = os.path.join(samples_dir, f"{h}.wav")
        if os.path.exists(p):
            jobs.append((p, len(jobs), title))
    return jobs


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--db", default=".local/samples.db")
    ap.add_argument("--samples", default=".local/samples")
    ap.add_argument("--tag", default="carsonbeats")
    ap.add_argument("--with-tag", default="instruments")
    ap.add_argument("--out", default=".local/research/tessera")
    ap.add_argument("--only", nargs="*", default=None, help="restrict to these titles")
    ap.add_argument("--workers", type=int, default=8)
    args = ap.parse_args()

    os.makedirs(args.out, exist_ok=True)
    jobs = collect_jobs(args.db, args.samples, args.tag, args.with_tag)
    if args.only:
        jobs = [(p, i, t) for (p, i, t) in jobs if t in set(args.only)]
    print(f"analysing {len(jobs)} samples ...", flush=True)
    results = []
    with ProcessPoolExecutor(max_workers=args.workers) as ex:
        for r in ex.map(analyse, jobs):
            if "error" in r:
                print("  skip:", r["error"], flush=True)
                continue
            results.append(r)
            print(f"  {r['title']:34s} f0={r['f0']:8.2f}Hz midi={r['midi']:5.1f} B={r['B']:.5f} "
                  f"win={r['win']:4d} frames={r['n_frames']} free={r['n_free']}", flush=True)
    results.sort(key=lambda r: r["title"])
    for i, r in enumerate(results):
        r["sound_id"] = i
    offsets = np.cumsum([0] + [r["n_frames"] for r in results])
    np.savez_compressed(
        os.path.join(args.out, "features.npz"),
        tokens=np.concatenate([r["tokens"] for r in results]).astype(np.float32),
        offsets=offsets,
        f0=np.array([r["f0"] for r in results]),
        B=np.array([r["B"] for r in results]),
        midi=np.array([r["midi"] for r in results]),
    )
    meta = {
        "sounds": [
            {k: r[k] for k in ("title", "f0", "midi", "B", "win", "gain", "n_frames", "n_free", "dur_full")}
            for r in results
        ],
        "token_dim": int(tc.TOKEN_DIM),
        "hop": HOP,
        "sr": SR,
    }
    with open(os.path.join(args.out, "meta.json"), "w") as f:
        json.dump(meta, f, indent=1)
    print(f"wrote {len(results)} sounds, {int(offsets[-1])} frames -> {args.out}")


if __name__ == "__main__":
    main()
