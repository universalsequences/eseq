"""Extract clean 48-mode physical bodies + 64-frame inverse-physics gesture trajectories for Anima.

Fixes the metallic piano issue at the root:
  - Harmonic instruments (Grand Pianos, Una Corda, Rhodes, Flutes, Sax, Cello, Guitars,
    Marimba, Vibraphone) extract STRICT stretched-harmonic modes f_k = k * f0 * sqrt(1 + B*k^2)
    measured AFTER the initial hammer/chiff transient, with real high-harmonic T60 rolloff
    and zero bogus inharmonic hammer-thump sine peaks.
  - Inharmonic instruments (Kalimba, Celeste, Glock, Agogos, Gamelan Gong, Windchimes,
    Membranes, Metal Plates) extract genuine sustained post-transient resonant modes.
  - Every recording also yields a real 64-frame (@hop 1024 = 43.07 Hz, 1.49s) 8-dim physical
    gesture trajectory + 3-dim closed-loop acoustic telemetry [Energy, Flux, Tilt].
"""

import json
import math
import os
import numpy as np
from scipy.io import wavfile
from scipy.signal import resample_poly, stft, find_peaks

IN_CORPUS = ".local/research/anima/corpus.json"
OUT_NPZ = ".local/research/anima/anima_36.npz"

SR = 44100
N_MODES = 48
N_FRAMES = 64
HOP = 1024
CTRL_DIM = 8
TELEM_DIM = 3
EXC_DIM = 10


def load_44k_mono(path):
    sr, data = wavfile.read(path)
    if data.ndim > 1:
        x = data.mean(axis=1).astype(np.float64)
    else:
        x = data.astype(np.float64)
    if data.dtype == np.int16:
        x /= 32768.0
    elif data.dtype == np.int32:
        x /= 2147483648.0
    elif data.dtype == np.uint8:
        x = (x - 128.0) / 128.0
    if sr != SR:
        g = math.gcd(int(sr), SR)
        x = resample_poly(x, SR // g, int(sr) // g)
    # Trim leading silence cleanly
    pk = np.max(np.abs(x)) + 1e-12
    x = x / pk
    # For long performance recordings (>3s), find the strongest active musical phrase onset
    env_win = int(0.02 * SR)
    rms_fast = np.sqrt(np.convolve(x * x, np.ones(env_win) / env_win, mode="same") + 1e-12)
    idx = np.where(rms_fast > 0.045)[0]
    if len(idx) > 0:
        start = max(0, int(idx[0]) - int(0.004 * SR))
        x = x[start:]
    pk2 = np.max(np.abs(x[: int(2.5 * SR)])) + 1e-12
    x = x / pk2
    return x


def estimate_f0_harmonic(x, hint_midi=None):
    """Robust f0 estimator using harmonic-sum spectrum on post-transient body."""
    nfft = 16384
    start = min(int(0.05 * SR), max(0, len(x) // 8))
    seg = x[start : start + nfft]
    if len(seg) < 4096:
        seg = np.pad(seg, (0, 4096 - len(seg)))
    win = np.hanning(len(seg))
    spec = np.abs(np.fft.rfft(seg * win, n=nfft))
    freqs = np.fft.rfftfreq(nfft, 1.0 / SR)
    spec_log = np.log1p(spec * 20.0)

    # Candidate grid in Hz
    if hint_midi is not None:
        f_hint = 440.0 * (2.0 ** ((hint_midi - 69.0) / 12.0))
        # Check hint and +/- 1 octave (catches mislabelled octave hints like Classic Gtr!)
        cand_min = max(55.0, f_hint * 0.48)
        cand_max = min(1400.0, f_hint * 2.15)
    else:
        cand_min, cand_max = 65.0, 1100.0

    f_grid = np.geomspace(cand_min, cand_max, 600)
    scores = np.zeros_like(f_grid)
    df = SR / nfft
    for h in range(1, 9):
        w = 1.0 / (h ** 0.45)
        bins = np.round((f_grid * h) / df).astype(int)
        valid = bins < len(spec_log) - 1
        scores[valid] += w * spec_log[bins[valid]]
    # Subharmonic penalty: require fundamental bin itself to have real energy
    b1 = np.round(f_grid / df).astype(int)
    b1 = np.clip(b1, 1, len(spec) - 2)
    f1_loc = np.maximum(spec[b1], np.maximum(spec[b1 - 1], spec[b1 + 1]))
    f1_norm = f1_loc / (np.max(spec) + 1e-12)
    scores *= (0.35 + 0.65 * np.clip(f1_norm * 5.0, 0.0, 1.0))

    if hint_midi is not None:
        # Gentle prior toward hint_midi (within +-2 semitones) if fundamental is strong there
        f_hint = 440.0 * (2.0 ** ((hint_midi - 69.0) / 12.0))
        dist = np.abs(np.log2(f_grid / f_hint))
        scores *= (1.0 + 0.25 * np.exp(-0.5 * (dist / 0.08) ** 2))

    f0_coarse = float(f_grid[int(np.argmax(scores))])
    # Refine around f0_coarse via parabolic peak in magnitude spectrum
    k0 = int(round(f0_coarse / df))
    lo = max(2, k0 - 6)
    hi = min(len(spec) - 2, k0 + 7)
    pk = lo + int(np.argmax(spec[lo:hi]))
    y0, y1, y2 = spec[pk - 1], spec[pk], spec[pk + 1]
    denom = (y0 - 2 * y1 + y2)
    delta = 0.5 * (y0 - y2) / denom if abs(denom) > 1e-12 else 0.0
    return float((pk + np.clip(delta, -0.5, 0.5)) * df)


def fit_decay_tau(env_t, dt, min_tau=0.015, max_tau=6.0):
    """Weighted log-linear decay regression on a mode's STFT magnitude envelope."""
    pk = np.max(env_t)
    if pk < 1e-6 or len(env_t) < 4:
        return 0.08
    # Start after peak
    i0 = int(np.argmax(env_t))
    tail = env_t[i0:]
    if len(tail) < 3:
        return 0.08
    rel = tail / (tail[0] + 1e-12)
    valid = rel > 0.04
    if np.sum(valid) < 3:
        return float(np.clip(len(tail) * dt * 0.5, min_tau, max_tau))
    t = np.arange(len(tail), dtype=np.float64)[valid] * dt
    y = np.log(rel[valid] + 1e-9)
    w = rel[valid] ** 1.5
    sw = np.sum(w)
    tm = np.sum(w * t) / sw
    ym = np.sum(w * y) / sw
    denom = np.sum(w * (t - tm) ** 2) + 1e-12
    slope = np.sum(w * (t - tm) * (y - ym)) / denom
    if slope >= -0.05:
        # Sustained breath/bowed sound!
        return max_tau
    tau = -1.0 / slope
    return float(np.clip(tau, min_tau, max_tau))


def extract_harmonic_body(x, obj):
    """Extract clean stretched-harmonic 48-mode body (zero metallic hammer-thump peaks!)."""
    f0 = estimate_f0_harmonic(x, obj["hint_midi"])
    # High-resolution STFT for accurate harmonic separation
    nperseg = 4096
    noverlap = 3072
    f_stft, t_stft, Z = stft(x[: min(len(x), int(4.0 * SR))], fs=SR, nperseg=nperseg, noverlap=noverlap)
    mag = np.abs(Z)
    dt = (nperseg - noverlap) / float(SR)
    df = f_stft[1] - f_stft[0]

    # Measure harmonic ratios & stiffness B from post-transient body (t >= 35 ms)
    t_body = np.where(t_stft >= 0.035)[0]
    if len(t_body) < 3:
        t_body = np.arange(mag.shape[1])
    body_spec = np.mean(mag[:, t_body[: min(len(t_body), 24)]], axis=1)

    # Estimate real string inharmonicity B from harmonics k=2..10
    B_est = 0.0
    if obj["family"] in ("keys", "string"):
        bs = []
        for k in range(2, 11):
            fk = k * f0
            if fk > 0.42 * SR:
                break
            lo = max(1, int(round(fk * 0.975 / df)))
            hi = min(len(body_spec) - 2, int(round(fk * 1.035 / df)))
            if hi <= lo + 1:
                continue
            p = lo + int(np.argmax(body_spec[lo:hi]))
            if body_spec[p] < 0.015 * np.max(body_spec):
                continue
            y0, y1, y2 = body_spec[p - 1], body_spec[p], body_spec[p + 1]
            den = (y0 - 2 * y1 + y2)
            dl = 0.5 * (y0 - y2) / den if abs(den) > 1e-12 else 0.0
            f_meas = (p + np.clip(dl, -0.5, 0.5)) * df
            ratio_sq = (f_meas / (k * f0)) ** 2
            b_k = (ratio_sq - 1.0) / (k * k)
            if 0.0 <= b_k <= 0.0012:
                bs.append(b_k)
        if bs:
            B_est = float(np.clip(np.median(bs), 0.0, 0.0006))

    ratios = np.zeros(N_MODES, dtype=np.float64)
    taus = np.zeros(N_MODES, dtype=np.float64)
    amps = np.zeros(N_MODES, dtype=np.float64)

    is_sustained = obj["exc_kind"] in ("breath", "bow")
    for k in range(1, N_MODES + 1):
        r_k = k * math.sqrt(1.0 + B_est * k * k)
        ratios[k - 1] = r_k
        fk = r_k * f0
        if fk >= 0.45 * SR:
            amps[k - 1] = 1e-4
            taus[k - 1] = 0.025
            continue
        # Tight bin window around exact harmonic k
        bw = max(1, int(round(max(12.0, fk * 0.014) / df)))
        c_bin = int(round(fk / df))
        lo = max(1, c_bin - bw)
        hi = min(mag.shape[0] - 1, c_bin + bw + 1)
        env_k = np.max(mag[lo:hi, t_body], axis=0)
        # Measure initial post-transient amplitude (smooth over first ~60ms of body)
        amp_k = float(np.max(env_k[: min(len(env_k), 8)]))
        amps[k - 1] = amp_k
        tau_k = fit_decay_tau(env_k, dt, min_tau=0.02, max_tau=5.0 if is_sustained else 3.8)
        # Physical high-harmonic damping guard for pianos/strings/wood (prevents noise-floor high partials ringing like metal!)
        if not is_sustained and k >= 6:
            max_hi_tau = max(0.04, 2.6 / (k ** 0.85))
            tau_k = min(tau_k, max_hi_tau)
        taus[k - 1] = tau_k

    # Normalize amplitudes cleanly relative to max harmonic
    a_pk = float(np.max(amps)) + 1e-9
    amps = np.clip(amps / a_pk, 0.0005, 1.0)
    # Gentle natural rolloff on unmeasured faint upper partials (> -45 dB)
    for k in range(N_MODES):
        if amps[k] < 0.004:
            taus[k] = min(taus[k], 0.05)

    return f0, ratios, taus, amps, B_est


def extract_inharmonic_body(x, obj):
    """Extract genuine sustained post-transient resonant modes for bells/bars/membranes/plates."""
    nperseg = 4096
    noverlap = 3072
    f_stft, t_stft, Z = stft(x[: min(len(x), int(3.5 * SR))], fs=SR, nperseg=nperseg, noverlap=noverlap)
    mag = np.abs(Z)
    dt = (nperseg - noverlap) / float(SR)
    df = f_stft[1] - f_stft[0]

    # Post-transient resonant spectrum (skip initial 20ms impact click)
    t_body = np.where(t_stft >= 0.020)[0]
    if len(t_body) < 2:
        t_body = np.arange(mag.shape[1])
    spec = np.mean(mag[:, t_body[: min(len(t_body), 20)]], axis=1)
    spec_pk = float(np.max(spec)) + 1e-12

    peaks, _ = find_peaks(spec, height=spec_pk * 0.006, distance=max(2, int(28.0 / df)))
    p_freqs = f_stft[peaks]
    p_amps = spec[peaks]

    # Anchor Mode 0 cleanly to the lowest strong sustained mode (or hint_midi if pitched bell/kalimba)
    if obj["hint_midi"] is not None:
        f_hint = 440.0 * (2.0 ** ((obj["hint_midi"] - 69.0) / 12.0))
        strong = (p_freqs >= f_hint * 0.48) & (p_freqs <= f_hint * 2.1) & (p_amps >= spec_pk * 0.12)
        if np.any(strong):
            # Prefer closest strong peak to hint_midi
            idx_c = np.where(strong)[0]
            best_i = idx_c[int(np.argmin(np.abs(np.log2(p_freqs[idx_c] / f_hint))))]
            f0 = float(p_freqs[best_i])
        else:
            f0 = f_hint
    else:
        strong = (p_freqs >= 65.0) & (p_amps >= spec_pk * 0.22)
        if np.any(strong):
            f0 = float(p_freqs[np.where(strong)[0][0]])
        else:
            f0 = float(p_freqs[int(np.argmax(p_amps))]) if len(p_freqs) > 0 else 220.0

    # Keep peaks >= 0.94 * f0, sorted by amplitude, top N_MODES, then sorted by frequency
    keep = (p_freqs >= f0 * 0.94) & (p_freqs <= 0.44 * SR)
    kf = p_freqs[keep]
    ka = p_amps[keep]
    kp = peaks[keep]

    order = np.argsort(-ka)[:N_MODES]
    sel_f = kf[order]
    sel_a = ka[order]
    sel_p = kp[order]

    # Ensure Mode 0 is strictly f0
    if len(sel_f) == 0 or abs(sel_f[0] / f0 - 1.0) > 0.05:
        c0 = int(round(f0 / df))
        c0 = int(np.clip(c0, 1, len(spec) - 1))
        sel_f = np.concatenate([[f0], sel_f[: N_MODES - 1]])
        sel_a = np.concatenate([[max(spec[c0], spec_pk * 0.35)], sel_a[: N_MODES - 1]])
        sel_p = np.concatenate([[c0], sel_p[: N_MODES - 1]])

    # Sort selected modes ascending by frequency so Mode 0 = 1.000x
    s_ord = np.argsort(sel_f)
    sel_f = sel_f[s_ord]
    sel_a = sel_a[s_ord]
    sel_p = sel_p[s_ord]
    sel_f[0] = f0

    ratios = np.ones(N_MODES, dtype=np.float64)
    taus = np.full(N_MODES, 0.04, dtype=np.float64)
    amps = np.full(N_MODES, 0.0008, dtype=np.float64)

    n_got = len(sel_f)
    for i in range(n_got):
        ratios[i] = max(1.0, sel_f[i] / f0)
        b = int(sel_p[i])
        lo = max(1, b - 2)
        hi = min(mag.shape[0] - 1, b + 3)
        env_i = np.max(mag[lo:hi, t_body], axis=0)
        amps[i] = float(sel_a[i])
        taus[i] = fit_decay_tau(env_i, dt, min_tau=0.015, max_tau=4.5)

    # Pad any remaining slots smoothly above last ratio with faint short decay
    last_r = ratios[n_got - 1] if n_got > 0 else 1.0
    for i in range(n_got, N_MODES):
        ratios[i] = min(38.0, last_r + 0.65 * (i - n_got + 1))
        amps[i] = 0.0006
        taus[i] = 0.03

    ratios[0] = 1.0
    amps = np.clip(amps / (np.max(amps) + 1e-12), 0.0006, 1.0)
    return f0, ratios, taus, amps, 0.0


def extract_trajectory_and_exciter(x, f0, obj, B_est):
    """Extract 64-frame (@hop 1024 = 43.07 Hz, 1.49s) physical gesture trajectory + 3-dim telemetry + 10-dim exciter."""
    need_len = (N_FRAMES + 2) * HOP
    if len(x) < need_len:
        x_pad = np.pad(x, (0, need_len - len(x)))
    else:
        x_pad = x[:need_len]

    # STFT aligned exactly to HOP = 1024
    nfft = 2048
    win = np.hanning(nfft)
    freqs = np.fft.rfftfreq(nfft, 1.0 / SR)
    df = SR / nfft

    rms_f = np.zeros(N_FRAMES)
    hf_f = np.zeros(N_FRAMES)
    lf_f = np.zeros(N_FRAMES)
    cent_f = np.zeros(N_FRAMES)
    flat_f = np.zeros(N_FRAMES)
    odd_even_f = np.zeros(N_FRAMES)
    pitch_st_f = np.zeros(N_FRAMES)
    flux_f = np.zeros(N_FRAMES)
    harm_ratio_f = np.zeros(N_FRAMES)

    prev_mag = None
    for t in range(N_FRAMES):
        s0 = t * HOP
        frame = x_pad[s0 : s0 + nfft]
        if len(frame) < nfft:
            frame = np.pad(frame, (0, nfft - len(frame)))
        rms_f[t] = math.sqrt(float(np.mean(frame * frame)) + 1e-12)
        mag = np.abs(np.fft.rfft(frame * win)) + 1e-9
        pow_s = mag * mag
        tot_p = float(np.sum(pow_s)) + 1e-12

        # Low / High bands & Spectral Centroid
        lf_f[t] = float(np.sum(pow_s[freqs < 800.0]) / tot_p)
        hf_f[t] = float(np.sum(pow_s[freqs >= 2200.0]) / tot_p)
        cent_f[t] = float(np.sum(freqs * pow_s) / tot_p)
        # Spectral flatness (air/noise/chiff ratio!)
        gmean = math.exp(float(np.mean(np.log(mag[4:400]))))
        amean = float(np.mean(mag[4:400])) + 1e-12
        flat_f[t] = float(np.clip(gmean / amean, 0.0, 1.0))

        # Positive spectral flux (transients, micro-bursts, windchimes, articulations)
        if prev_mag is not None:
            diff = np.maximum(0.0, mag - prev_mag)
            flux_f[t] = float(np.sum(diff) / (np.sum(mag) + 1e-9))
        prev_mag = mag

        # Odd vs Even harmonic energy & local pitch deviation around f0
        e_odd, e_even, e_harm = 1e-9, 1e-9, 1e-9
        f_devs = []
        f_wts = []
        for h in range(1, 9):
            fh = h * f0
            if fh >= 0.42 * SR:
                break
            bw = max(2, int(round(fh * 0.06 / df)))
            cb = int(round(fh / df))
            lo, hi = max(1, cb - bw), min(len(mag) - 2, cb + bw + 1)
            if hi <= lo:
                continue
            sub = mag[lo:hi]
            pk = lo + int(np.argmax(sub))
            e_k = float(mag[pk] ** 2)
            e_harm += e_k
            if h % 2 == 1:
                e_odd += e_k
            else:
                e_even += e_k
            if h <= 4 and mag[pk] > 0.02 * np.max(mag):
                y0, y1, y2 = mag[pk - 1], mag[pk], mag[pk + 1]
                den = (y0 - 2 * y1 + y2)
                dl = 0.5 * (y0 - y2) / den if abs(den) > 1e-12 else 0.0
                f_meas = (pk + np.clip(dl, -0.5, 0.5)) * df
                st = 12.0 * math.log2(max(0.5, f_meas / fh))
                if abs(st) < 2.2:
                    f_devs.append(st)
                    f_wts.append(e_k)
        odd_even_f[t] = math.tanh(0.8 * math.log((e_odd + 1e-9) / (e_even + 1e-9)))
        harm_ratio_f[t] = float(np.clip(e_harm / tot_p, 0.0, 1.0))
        if f_wts and rms_f[t] > 0.025 * np.max(rms_f):
            pitch_st_f[t] = float(np.average(f_devs, weights=f_wts))
        else:
            pitch_st_f[t] = pitch_st_f[t - 1] * 0.85 if t > 0 else 0.0

    # Smooth pitch track gently to remove frame jitter while keeping true vibrato & scoops
    pitch_sm = np.convolve(pitch_st_f, [0.2, 0.6, 0.2], mode="same")
    # Remove global DC offset from pitch track so note center = 0 cents!
    active = rms_f > 0.15 * np.max(rms_f)
    if np.any(active):
        pitch_sm = pitch_sm - np.median(pitch_sm[active])
    pitch_ctrl = np.clip(pitch_sm / 1.5, -1.0, 1.0)  # +-1.5 semitones full scale

    rms_norm = rms_f / (np.max(rms_f) + 1e-9)
    # 1. Exciter Drive c[0]:
    #    - For sustained breath/bow instruments: follows actual smoothed energy replenishment!
    #    - For struck/plucked instruments: captures the onset impulse + any re-articulations!
    is_sustained = obj["exc_kind"] in ("breath", "bow")
    if is_sustained:
        excite_c = np.clip(rms_norm ** 0.75, 0.0, 1.0)
    else:
        # Energy replenishment = positive derivative of RMS + strong onset at t=0
        drms = np.maximum(0.0, np.diff(rms_norm, prepend=0.0))
        excite_c = np.clip(drms * 2.5, 0.0, 1.0)
        excite_c[0] = 1.0

    # 2. Air / Chiff / Hammer Noise c[1]:
    air_c = np.clip((flat_f * 2.2) * np.sqrt(rms_norm + 0.02), 0.0, 1.0)
    if obj["exc_kind"] == "breath":
        # Emphasize real breath chiff and sustained breathiness
        air_c = np.clip(air_c * 1.45 + 0.18 * excite_c, 0.0, 1.0)

    # 3. Brightness Tilt c[2] (-1..+1):
    log_cent = np.log2(np.clip(cent_f, 80.0, 12000.0))
    c_ref = float(np.median(log_cent[active])) if np.any(active) else float(np.median(log_cent))
    bright_c = np.clip((log_cent - c_ref) / 1.4, -1.0, 1.0)

    # 4. Damping Mod c[4] (-1..+1): local decay vs sustain rate
    log_e = np.log(rms_norm + 1e-4)
    d_loge = np.diff(log_e, prepend=log_e[0])
    damp_c = np.clip(np.tanh(d_loge * 1.8 + 0.35), -1.0, 1.0)

    # 5. Position / Odd-Even c[5] (-1..+1):
    pos_c = np.clip(odd_even_f, -1.0, 1.0)

    # 6. Swarm / Micro-Burst c[6] (0..1): post-attack transient bursts (windchimes, gamelan, articulations)
    swarm_c = np.clip((flux_f - 0.18) * 2.4, 0.0, 1.0)
    swarm_c[0] = 0.0  # onset is handled by Strike, not Swarm!

    # 7. Timbre Drift c[7] (-1..+1): spectral texture drift over time
    f_ref = float(np.median(flat_f[active])) if np.any(active) else 0.1
    drift_c = np.clip(np.tanh((flat_f - f_ref) * 4.0 + 0.5 * bright_c), -1.0, 1.0)

    traj = np.stack([excite_c, air_c, bright_c, pitch_ctrl, damp_c, pos_c, swarm_c, drift_c], axis=-1)

    # 3-dim closed-loop Telemetry [Energy, Flux, Tilt] matching live 44.1 kHz resonator telemetry!
    sm_e = np.zeros(N_FRAMES)
    slow_e = np.zeros(N_FRAMES)
    for t in range(N_FRAMES):
        e_in = math.tanh(2.2 * rms_norm[t])
        sm_e[t] = e_in if t == 0 else sm_e[t - 1] + 0.55 * (e_in - sm_e[t - 1])
        slow_e[t] = e_in if t == 0 else slow_e[t - 1] + 0.14 * (e_in - slow_e[t - 1])
    tel_flux = np.tanh(4.5 * (sm_e - slow_e))
    tel_tilt = np.tanh(2.5 * (hf_f - lf_f))
    telem = np.stack([sm_e, tel_flux, tel_tilt], axis=-1)

    # 10-dim Body/Exciter physics vector:
    #   e0: hardness cutoff (0=soft felt piano, 1=bright metal/pick)
    #   e1: contact pulse width (1=warm 4-6ms felt hammer, 0=crisp 0.6ms pluck/metal)
    #   e2: woody keybed/soundboard knock (low-freq onset energy)
    #   e3: default strike gain
    #   e4: default bow gain
    #   e5: default blow gain
    #   e6: breath/rosin air ratio
    #   e7: unison string warmth (multi-string beating!)
    #   e8: string stiffness B (0..1)
    #   e9: expressive pitch vibrato/bend scale
    ek = obj["exc_kind"]
    cent_init = float(cent_f[0])
    hard_0 = float(np.clip((math.log2(max(120.0, cent_init)) - 7.5) / 5.0, 0.05, 0.98))
    if ek == "felt_strike":
        hard_0 = float(np.clip(hard_0 * 0.55, 0.06, 0.42))
        pulse_w = 0.85 if obj["family"] == "keys" else 0.72
        knock = 0.65 if obj["family"] == "keys" else 0.45
        d_stk, d_bow, d_blw = 1.0, 0.0, 0.0
        unison = 0.68 if obj["family"] == "keys" else 0.18
    elif ek == "pluck":
        hard_0 = float(np.clip(hard_0 * 0.85, 0.25, 0.78))
        pulse_w = 0.22
        knock = 0.35
        d_stk, d_bow, d_blw = 1.0, 0.0, 0.0
        unison = 0.35 if obj["family"] == "string" else 0.10
    elif ek == "breath":
        hard_0 = float(np.clip(hard_0 * 0.70, 0.18, 0.65))
        pulse_w = 0.50
        knock = 0.05
        d_stk, d_bow, d_blw = 0.08, 0.0, 1.0
        unison = 0.45 if "choir" in obj["name"].lower() else 0.12
    elif ek == "bow":
        hard_0 = float(np.clip(hard_0 * 0.75, 0.20, 0.70))
        pulse_w = 0.45
        knock = 0.10
        d_stk, d_bow, d_blw = 0.10, 1.0, 0.0
        unison = 0.42
    elif ek == "membrane":
        hard_0 = float(np.clip(hard_0 * 0.75, 0.18, 0.65))
        pulse_w = 0.60
        knock = 0.85
        d_stk, d_bow, d_blw = 1.0, 0.0, 0.0
        unison = 0.08
    else:  # hard_strike / plate
        hard_0 = float(np.clip(hard_0 * 1.15, 0.45, 0.98))
        pulse_w = 0.12
        knock = 0.18
        d_stk, d_bow, d_blw = 1.0, 0.0, 0.0
        unison = 0.12

    air_mean = float(np.clip(np.mean(air_c[:24]), 0.02, 0.95))
    vib_std = float(np.clip(np.std(pitch_sm[active]) if np.any(active) else 0.0, 0.0, 1.0))
    exc = np.array([
        hard_0, pulse_w, knock, d_stk, d_bow, d_blw,
        air_mean, unison, float(np.clip(B_est / 0.0005, 0.0, 1.0)), vib_std
    ], dtype=np.float64)

    # 64-pt peak envelope for family-map waveform preview
    env64 = rms_norm.astype(np.float32)
    return traj.astype(np.float32), telem.astype(np.float32), exc.astype(np.float32), env64


def main():
    corpus = json.load(open(IN_CORPUS))["objects"]
    N = len(corpus)
    names, families, mtypes, ekinds = [], [], [], []
    f0s = np.zeros(N, dtype=np.float32)
    log_ratios = np.zeros((N, N_MODES), dtype=np.float32)
    log_taus = np.zeros((N, N_MODES), dtype=np.float32)
    log_amps = np.zeros((N, N_MODES), dtype=np.float32)
    excs = np.zeros((N, EXC_DIM), dtype=np.float32)
    trajs = np.zeros((N, N_FRAMES, CTRL_DIM), dtype=np.float32)
    telems = np.zeros((N, N_FRAMES, TELEM_DIM), dtype=np.float32)
    envs = np.zeros((N, 64), dtype=np.float32)

    print(f"Extracting clean physics + 64-frame trajectories for {N} recordings...")
    for i, obj in enumerate(corpus):
        x = load_44k_mono(obj["path"])
        if obj["mode_type"] == "harmonic":
            f0, r, t, a, B_est = extract_harmonic_body(x, obj)
        else:
            f0, r, t, a, B_est = extract_inharmonic_body(x, obj)
        traj, telem, exc, env64 = extract_trajectory_and_exciter(x, f0, obj, B_est)

        names.append(obj["name"])
        families.append(obj["family"])
        mtypes.append(obj["mode_type"])
        ekinds.append(obj["exc_kind"])
        f0s[i] = f0
        log_ratios[i] = np.log2(np.clip(r, 1.0, 48.0))
        log_ratios[i, 0] = 0.0  # exact Mode 0 = 1.000x
        log_taus[i] = np.log(np.clip(t, 0.012, 6.0))
        log_amps[i] = np.log(np.clip(a, 0.0005, 1.0))
        excs[i] = exc
        trajs[i] = traj
        telems[i] = telem
        envs[i] = env64

        r_str = ", ".join(f"{r[k]:.2f}" for k in range(5))
        t_str = ", ".join(f"{t[k]:.2f}s" for k in range(4))
        p_rng = float(np.max(traj[:, 3]) - np.min(traj[:, 3])) * 1.5
        print(f"  [{i:2d}] {obj['name']:<13} f0={f0:6.1f}Hz B={B_est:.5f}  r=[{r_str}]  tau=[{t_str}]  pitch_rng={p_rng:.2f}st  air={exc[6]:.2f}")

    np.savez(
        OUT_NPZ,
        names=np.array(names),
        families=np.array(families),
        mode_types=np.array(mtypes),
        exc_kinds=np.array(ekinds),
        f0=f0s,
        log_ratio=log_ratios,
        log_tau=log_taus,
        log_amp=log_amps,
        exc=excs,
        traj=trajs,
        telem=telems,
        env64=envs,
    )
    print(f"\nSaved -> {OUT_NPZ}  trajs={trajs.shape}  telems={telems.shape}")


if __name__ == "__main__":
    main()
