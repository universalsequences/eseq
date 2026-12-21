"""Honest, ungameable acoustic realism benchmark for Synths/Fossil (or any eseq synth).

Key design principles:
  1. Evaluates ONLY actual compiled DGenLisp audio rendered via `instrument_probe` at 44.1 kHz
     (never a differentiable training proxy).
  2. Uses 12 verified, clean, accurately-pitched reference recordings from VSCO-2-CE & ESC-50.
  3. Calibrates every metric against TWO anchors per instrument:
       - FLOOR (0 pts): the BETTER of (White Noise x true envelope) and (Pure Sine(f0) x true envelope).
                        If a synth cannot beat a trivial shaped sine or noise burst, it gets 0.
       - CEILING (100 pts): a second real recording of the SAME instrument (human/real ceiling).
  4. Measures 7 orthogonal perceptual dimensions:
       - Multi-res log-STFT MAE (dB)
       - 20-MFCC + delta timbral distance
       - Log-dB RMS temporal envelope MAE (attack/body/tail)
       - 4-band spectral balance MAE (dB)  [catches cymbal-like church bell / 261 Hz drone]
       - Spectral flatness error (dB)      [catches metallic comb wash / bad friction]
       - Harmonic-vs-interharmonic smear & pitch cents (pitched cases) [catches smeared strings]
       - Excess partial-frequency wobble (cents) [catches modulated delay line artifacts]
  5. Evaluates Nearest-Neighbor Corpus Identification (Top-1 accuracy across all 12 real refs):
     Does `syn(Church Bell)` actually sound closer to `ref(Church Bell)` than to `ref(Tam-Tam Gong)`?
"""

import argparse
import json
import math
import os
import subprocess
import tempfile
import wave
from dataclasses import dataclass

import numpy as np
from scipy.io import wavfile
from scipy.signal import resample_poly

SR = 44100
EVAL_SEC = 1.50
EVAL_N = int(SR * EVAL_SEC)

VSCO = ".local/datasets/tecton/raw/vsco/VSCO-2-CE-1.1.0"
ESC = ".local/datasets/tecton/raw/esc50/ESC-50-master/audio"


@dataclass
class BenchCase:
    id: str
    label: str
    preset: str
    ref_a: str
    ref_b: str          # real same-instrument sibling (acoustic ceiling = 100)
    midi: int           # verified acoustic MIDI pitch
    pitched: bool       # whether integer harmonic clarity applies
    gate_sec: float     # how long to hold gate during probe
    ref_b_shift_st: float = 0.0  # optional pitch match if sibling is nearby note


CASES = [
    BenchCase(
        "cello_arco", "Cello Arco", "cello_arco",
        os.path.join(VSCO, "Strings/Cello Section/susvib/susvib_C3_v1_1.wav"),
        os.path.join(VSCO, "Strings/Cello Section/susvib/susvib_C3_v3_1.wav"),
        midi=60, pitched=True, gate_sec=1.40,
    ),
    BenchCase(
        "violin_tremolo", "Violin Trem", "violin_tremolo",
        os.path.join(VSCO, "Strings/Solo Violin/Trem/LLVln_trem_C4_v1_rr1.wav"),
        os.path.join(VSCO, "Strings/Solo Violin/Trem/LLVln_trem_C4_v2_rr1.wav"),
        midi=72, pitched=True, gate_sec=1.40,
    ),
    BenchCase(
        "concert_harp", "Concert Harp", "concert_harp",
        os.path.join(VSCO, "Strings/Harp/KSHarp_D4_mf.wav"),
        os.path.join(VSCO, "Strings/Harp/KSHarp_B3_mf.wav"),
        midi=62, pitched=True, gate_sec=1.35, ref_b_shift_st=3.0,
    ),
    BenchCase(
        "marimba_wood", "Marimba Wood", "marimba_wood",
        os.path.join(VSCO, "Percussion/Marimba/Marimba_hit_Outrigger_C4_loud_01.wav"),
        os.path.join(VSCO, "Percussion/Marimba/Marimba_hit_Outrigger_G4_loud_01.wav"),
        midi=72, pitched=True, gate_sec=1.20, ref_b_shift_st=-7.0,
    ),
    BenchCase(
        "timpani_skin", "Timpani Skin", "timpani_skin",
        os.path.join(VSCO, "Percussion/Timpani/Timpani3_Hit_v3_rr1_Sum.wav"),
        os.path.join(VSCO, "Percussion/Timpani/Timpani3_Hit_v3_rr2_Sum.wav"),
        midi=37, pitched=True, gate_sec=1.35,
    ),
    BenchCase(
        "church_bell", "Church Bell", "church_bell",
        os.path.join(VSCO, "Miscellania Raw/Misc 2/NepaleseBells/fx_long_1_main.wav"),
        os.path.join(VSCO, "Miscellania Raw/Misc 2/NepaleseBells/fx_long2_main.wav"),
        midi=72, pitched=False, gate_sec=1.40,
    ),
    BenchCase(
        "tam_tam_gong", "Tam-Tam Gong", "tam_tam_gong",
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Gong/gong_hit_f.wav"),
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Gong/gong_hit_mf.wav"),
        midi=38, pitched=False, gate_sec=1.40,
    ),
    BenchCase(
        "wind_chimes", "Wind Chimes", "wind_chimes",
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/various/windchimes_random.wav"),
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/various/windchimes_asc1.wav"),
        midi=60, pitched=False, gate_sec=1.40,
    ),
    BenchCase(
        "snare_wire", "Snare Wire", "snare_wire",
        os.path.join(VSCO, "Percussion/Snare2-HitSN_v5_rr1_Sum.wav"),
        os.path.join(VSCO, "Percussion/Snare2-HitSN_v5_rr2_Sum.wav"),
        midi=56, pitched=False, gate_sec=1.10,
    ),
    BenchCase(
        "glass_shatter", "Glass Shatter", "glass_shatter",
        os.path.join(ESC, "1-20133-A-39.wav"),
        os.path.join(ESC, "1-84536-A-39.wav"),
        midi=60, pitched=False, gate_sec=1.40,
    ),
    BenchCase(
        "pouring_water", "Pouring Water", "pouring_water",
        os.path.join(ESC, "1-51433-A-17.wav"),
        os.path.join(ESC, "1-118559-A-17.wav"),
        midi=60, pitched=False, gate_sec=1.40,
    ),
    BenchCase(
        "fire_crackle", "Fire Crackle", "fire_crackle",
        os.path.join(ESC, "1-17808-A-12.wav"),
        os.path.join(ESC, "1-17150-A-12.wav"),
        midi=60, pitched=False, gate_sec=1.40,
    ),
]


def load_wav_mono(path, target_sr=SR, shift_st=0.0):
    sr, d = wavfile.read(path)
    if d.dtype == np.int16:
        x = d.astype(np.float64) / 32768.0
    elif d.dtype == np.int32:
        x = d.astype(np.float64) / 2147483648.0
    elif d.dtype == np.uint8:
        x = (d.astype(np.float64) - 128.0) / 128.0
    else:
        x = d.astype(np.float64)
    if x.ndim > 1:
        x = x.mean(axis=1)
    if abs(shift_st) > 1e-4:
        ratio = 2.0 ** (shift_st / 12.0)
        eff_sr = int(round(sr * ratio))
        g = math.gcd(eff_sr, target_sr)
        x = resample_poly(x, target_sr // g, eff_sr // g)
    elif sr != target_sr:
        g = math.gcd(sr, target_sr)
        x = resample_poly(x, target_sr // g, sr // g)
    return x.astype(np.float64)


def align_and_norm(x, n=EVAL_N, sr=SR):
    """Trim leading silence (onset = first sample > -28 dB of peak), pad/crop to n, RMS-norm to 0.15."""
    x = np.asarray(x, dtype=np.float64)
    x = x - np.mean(x)
    pk = float(np.max(np.abs(x)))
    if pk < 1e-8:
        return np.zeros(n, dtype=np.float64)
    thresh = pk * (10.0 ** (-28.0 / 20.0))
    hits = np.where(np.abs(x) >= thresh)[0]
    onset = max(0, int(hits[0]) - int(0.004 * sr)) if len(hits) else 0
    seg = x[onset:onset + n]
    if len(seg) < n:
        seg = np.pad(seg, (0, n - len(seg)))
    rms = float(np.sqrt(np.mean(seg ** 2)) + 1e-12)
    return seg * (0.15 / rms)


def write_wav16(path, x, sr=SR):
    x = np.asarray(x, dtype=np.float64)
    pk = float(np.max(np.abs(x)) + 1e-9)
    if pk > 0.95:
        x = x * (0.92 / pk)
    pcm = np.clip(x * 32767.0, -32768, 32767).astype(np.int16)
    with wave.open(path, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(sr)
        wf.writeframes(pcm.tobytes())


def render_synth(instrument, preset, midi, gate_sec, frames=EVAL_N + 4096):
    with tempfile.NamedTemporaryFile(suffix=".f32", delete=False) as tf:
        raw_path = tf.name
    cmd = [
        "target/debug/instrument_probe", instrument,
        "--preset", preset, "--midi-note", str(midi), "--velocity", "0.85",
        "--frames", str(frames), "--gate-frames", str(int(gate_sec * SR)),
        "--raw", raw_path, "--json", "--min-peak", "0.0", "--min-rms", "0.0",
    ]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        os.unlink(raw_path)
        raise RuntimeError(f"instrument_probe failed on {preset}: {r.stderr[:400]}")
    raw = np.fromfile(raw_path, dtype=np.float32).astype(np.float64)
    os.unlink(raw_path)
    lines = [l for l in r.stdout.strip().splitlines() if l.startswith("{")]
    rep = json.loads(lines[-1])
    return raw, rep


# ---- Perceptual Feature & Metric Primitives ----

def stft_mag(x, n_fft, hop):
    win = np.hanning(n_fft)
    n_frames = 1 + max(0, (len(x) - n_fft) // hop)
    if n_frames == 0:
        return np.zeros((n_fft // 2 + 1, 1))
    idx = np.arange(n_fft)[None, :] + (np.arange(n_frames) * hop)[:, None]
    frames = x[idx] * win[None, :]
    return np.abs(np.fft.rfft(frames, axis=1)).T  # [F, T]


def mel_filterbank(sr, n_fft, n_mels=40, fmin=40.0, fmax=14000.0):
    def hz2mel(f): return 2595.0 * np.log10(1.0 + f / 700.0)
    def mel2hz(m): return 700.0 * (10.0 ** (m / 2595.0) - 1.0)
    mels = np.linspace(hz2mel(fmin), hz2mel(fmax), n_mels + 2)
    hz = mel2hz(mels)
    bins = np.floor((n_fft + 1) * hz / sr).astype(int)
    fb = np.zeros((n_mels, n_fft // 2 + 1), dtype=np.float64)
    for m in range(1, n_mels + 1):
        b0, b1, b2 = bins[m - 1], bins[m], bins[m + 1]
        if b1 > b0:
            fb[m - 1, b0:b1] = (np.arange(b0, b1) - b0) / max(1, b1 - b0)
        if b2 > b1:
            fb[m - 1, b1:b2] = (b2 - np.arange(b1, b2)) / max(1, b2 - b1)
    # area normalize
    fb /= np.maximum(fb.sum(axis=1, keepdims=True), 1e-12)
    return fb


MEL_FB = mel_filterbank(SR, 2048, n_mels=40, fmin=40.0, fmax=14000.0)
DCT_M = np.cos(math.pi / 40.0 * (np.arange(40)[None, :] + 0.5) * np.arange(21)[:, None])
DCT_M *= math.sqrt(2.0 / 40.0)


def compute_mfcc(x):
    S = stft_mag(x, 2048, 512) ** 2
    M = np.log(np.maximum(MEL_FB @ S, 1e-10))
    C = (DCT_M @ M)[1:21, :]  # exclude c0 (energy), keep 20 timbral MFCCs
    dC = np.diff(C, axis=1, prepend=C[:, :1])
    return C, dC


def log_rms_env_db(x, win=882, hop=441):
    n_frames = 1 + max(0, (len(x) - win) // hop)
    idx = np.arange(win)[None, :] + (np.arange(n_frames) * hop)[:, None]
    rms = np.sqrt(np.mean(x[idx] ** 2, axis=1) + 1e-12)
    return 20.0 * np.log10(np.maximum(rms, 1e-4))


def band_energy_db(x):
    S = stft_mag(x, 4096, 1024) ** 2
    p = S.mean(axis=1)
    f = np.fft.rfftfreq(4096, 1.0 / SR)
    tot = float(p.sum() + 1e-18)
    edges = [(20, 300), (300, 1200), (1200, 4000), (4000, 14000)]
    out = []
    for lo, hi in edges:
        mask = (f >= lo) & (f < hi)
        frac = float(p[mask].sum() + 1e-18) / tot
        out.append(10.0 * np.log10(max(frac, 1e-6)))
    return np.array(out)


def spectral_flatness_db(x):
    S = stft_mag(x, 2048, 512) ** 2
    # restrict to active frames (within 25 dB of peak frame energy) and 80 Hz..12 kHz
    f = np.fft.rfftfreq(2048, 1.0 / SR)
    fmask = (f >= 80.0) & (f <= 12000.0)
    S = S[fmask, :] + 1e-12
    fe = S.sum(axis=0)
    active = fe >= fe.max() * (10.0 ** (-25.0 / 10.0))
    if not np.any(active):
        return -60.0
    Sa = S[:, active]
    geo = np.exp(np.mean(np.log(Sa), axis=0))
    ari = np.mean(Sa, axis=0)
    sfm = np.mean(geo / np.maximum(ari, 1e-12))
    return float(10.0 * np.log10(max(sfm, 1e-6)))


def harmonic_clarity_db(x, midi):
    """Ratio (dB) of energy at true integer harmonics n*f0 (+/- 2.5%) vs inter-harmonic energy (comb smear)."""
    f0 = 440.0 * (2.0 ** ((midi - 69.0) / 12.0))
    S = stft_mag(x, 4096, 1024) ** 2
    # active frames
    fe = S.sum(axis=0)
    active = fe >= fe.max() * 0.02
    p = S[:, active].mean(axis=1) if np.any(active) else S.mean(axis=1)
    f = np.fft.rfftfreq(4096, 1.0 / SR)
    band = (f >= max(40.0, 0.75 * f0)) & (f <= min(10000.0, 14.5 * f0))
    h_mask = np.zeros_like(band)
    for k in range(1, 15):
        fk = k * f0
        if fk > 10000.0:
            break
        bw = max(12.0, 0.025 * fk)
        h_mask |= (np.abs(f - fk) <= bw)
    e_harm = float(p[band & h_mask].sum() + 1e-18)
    e_inter = float(p[band & (~h_mask)].sum() + 1e-18)
    return float(10.0 * np.log10(e_harm / e_inter))


def partial_wobble_cents(x):
    """Frame-to-frame pitch jitter (cents) of dominant spectral peak in active tail (0.15s..1.25s)."""
    S = stft_mag(x, 4096, 1024)
    f = np.fft.rfftfreq(4096, 1.0 / SR)
    t_frames = (np.arange(S.shape[1]) * 1024 + 2048) / SR
    mask_t = (t_frames >= 0.15) & (t_frames <= 1.25)
    fmask = (f >= 65.0) & (f <= 8000.0)
    Sf = S[fmask, :][:, mask_t]
    ff = f[fmask]
    if Sf.shape[1] < 4:
        return 0.0
    fe = (Sf ** 2).sum(axis=0)
    active = fe >= fe.max() * 0.01
    if active.sum() < 4:
        return 0.0
    Sa = Sf[:, active]
    # Pick dominant bin in median spectrum, then track local peak +/- 12% around it across frames
    med = np.median(Sa, axis=1)
    f_dom = float(ff[int(np.argmax(med))])
    loc = (ff >= f_dom * 0.88) & (ff <= f_dom * 1.12)
    if loc.sum() < 3:
        return 0.0
    Sloc = Sa[loc, :]
    floc = ff[loc]
    # Parabolic interpolation around frame peak
    cents = []
    for j in range(Sloc.shape[1]):
        col = Sloc[:, j]
        k = int(np.argmax(col))
        if 0 < k < len(col) - 1:
            y0, y1, y2 = np.log(col[k - 1] + 1e-12), np.log(col[k] + 1e-12), np.log(col[k + 1] + 1e-12)
            denom = (y0 - 2 * y1 + y2)
            delta = 0.5 * (y0 - y2) / denom if abs(denom) > 1e-12 else 0.0
            delta = float(np.clip(delta, -0.5, 0.5))
            fk = floc[k] + delta * (floc[1] - floc[0])
        else:
            fk = floc[k]
        cents.append(1200.0 * math.log2(max(fk, 1.0) / f_dom))
    # Frame-to-frame step std / sqrt(2) captures wobble without penalizing smooth vibrato excessively
    diffs = np.diff(cents)
    return float(np.std(diffs) / math.sqrt(2.0))


def acoustic_embedding(x):
    """Fixed 47-dim perceptual embedding for corpus nearest-neighbor retrieval."""
    C, dC = compute_mfcc(x)
    env = log_rms_env_db(x)
    slope = float((env[-10:].mean() - env[:10].mean()) / 40.0)
    bands = band_energy_db(x) / 15.0
    flat = spectral_flatness_db(x) / 20.0
    return np.concatenate([
        C.mean(axis=1) / 10.0,
        C.std(axis=1) / 10.0,
        bands,
        [flat, slope, float(dC.std() / 5.0)],
    ])


def compare_pair(ref, cand, midi, pitched):
    # 1. Multi-resolution log-STFT MAE (dB)
    mr_errs = []
    for n_fft, hop in [(512, 128), (1024, 256), (2048, 512), (4096, 1024)]:
        Sr = 20.0 * np.log10(stft_mag(ref, n_fft, hop) + 1e-3)
        Sc = 20.0 * np.log10(stft_mag(cand, n_fft, hop) + 1e-3)
        # restrict to bins <= 14 kHz
        f = np.fft.rfftfreq(n_fft, 1.0 / SR)
        m = f <= 14000.0
        mr_errs.append(float(np.mean(np.abs(Sr[m] - Sc[m]))))
    mr_stft_db = float(np.mean(mr_errs))

    # 2. MFCC + delta L2
    Cr, dCr = compute_mfcc(ref)
    Cc, dCc = compute_mfcc(cand)
    mfcc_l2 = float(np.mean(np.sqrt(np.sum((Cr - Cc) ** 2, axis=0))) +
                    0.5 * np.mean(np.sqrt(np.sum((dCr - dCc) ** 2, axis=0))))

    # 3. Log-dB envelope MAE
    er = log_rms_env_db(ref)
    ec = log_rms_env_db(cand)
    log_env_db = float(np.mean(np.abs(er - ec)))

    # 4. 4-band spectral balance MAE (dB)
    br = band_energy_db(ref)
    bc = band_energy_db(cand)
    band_bal_db = float(np.mean(np.abs(br - bc)))
    hi_excess_db = float((bc[2] + bc[3]) * 0.5 - (br[2] + br[3]) * 0.5)

    # 5. Spectral flatness error (dB)
    fr = spectral_flatness_db(ref)
    fc = spectral_flatness_db(cand)
    flat_err_db = abs(fc - fr)

    # 6. Harmonic clarity error (pitched only)
    if pitched:
        hr = harmonic_clarity_db(ref, midi)
        hc = harmonic_clarity_db(cand, midi)
        harm_err_db = max(0.0, hr - hc) + 0.35 * max(0.0, hc - hr)
    else:
        hr, hc, harm_err_db = 0.0, 0.0, 0.0

    # 7. Excess partial wobble (cents)
    wr = partial_wobble_cents(ref)
    wc = partial_wobble_cents(cand)
    wobble_excess = max(0.0, wc - wr - 5.0)

    return {
        "mr_stft_db": mr_stft_db,
        "mfcc_l2": mfcc_l2,
        "log_env_db": log_env_db,
        "band_bal_db": band_bal_db,
        "hi_excess_db": hi_excess_db,
        "flat_err_db": flat_err_db,
        "harm_ref_db": hr,
        "harm_cand_db": hc,
        "harm_err_db": harm_err_db,
        "wobble_ref_c": wr,
        "wobble_cand_c": wc,
        "wobble_excess_c": wobble_excess,
    }


def make_dummy_baselines(ref, midi):
    rng = np.random.default_rng(12345)
    # Smooth amplitude envelope of ref (15 ms RMS)
    win = int(0.015 * SR)
    ker = np.ones(win) / win
    env = np.sqrt(np.convolve(ref ** 2, ker, mode="same") + 1e-12)
    # Dummy A: white noise x true envelope
    noise = rng.standard_normal(len(ref)) * env
    # Dummy B: pure sine(f0) x true envelope
    f0 = 440.0 * (2.0 ** ((midi - 69.0) / 12.0))
    t = np.arange(len(ref)) / SR
    sine = np.sin(2.0 * math.pi * f0 * t) * env
    return align_and_norm(noise), align_and_norm(sine)


def score_calibrated(syn_m, ceil_m, noise_m, sine_m, pitched):
    """Calibrate each metric linearly between Floor=0 (BEST of noise/sine dummies) and Ceiling=100 (real sibling)."""
    keys = [
        ("mr_stft_db",  0.26),
        ("mfcc_l2",     0.26),
        ("log_env_db",  0.14),
        ("band_bal_db", 0.16),
        ("flat_err_db", 0.10),
    ]
    if pitched:
        keys.append(("harm_err_db", 0.18))
    wsum = sum(w for _, w in keys)
    sub = {}
    total = 0.0
    for k, w in keys:
        c = ceil_m[k]
        # Floor = best (lowest error) of the two trivial dummies, guaranteed > c + min_span
        if k == "log_env_db":
            # Dummies share exact true envelope, so anchor log_env_db directly: <= 3 dB -> 100, >= 16 dB -> 0
            fl = 16.0
            c_eff = max(c, 2.5)
        elif k == "harm_err_db":
            # Pure sine has infinite harmonic clarity; anchor harm_err_db directly: <= 2 dB -> 100, >= 16 dB -> 0
            fl = 16.0
            c_eff = max(c, 2.0)
        else:
            fl = min(noise_m[k], sine_m[k])
            # Ensure non-degenerate span
            min_span = {"mr_stft_db": 4.0, "mfcc_l2": 8.0, "band_bal_db": 4.0, "flat_err_db": 4.0}[k]
            c_eff = c
            fl = max(fl, c_eff + min_span)
        s = 100.0 * (fl - syn_m[k]) / max(fl - c_eff, 1e-6)
        s = float(np.clip(s, 0.0, 100.0))
        sub[k] = round(s, 1)
        total += (w / wsum) * s

    # Penalty for excessive wobble ("modulated delay line")
    wob_pen = min(25.0, max(0.0, syn_m["wobble_excess_c"] - 10.0) * 0.45)
    total = float(np.clip(total - wob_pen, 0.0, 100.0))
    sub["wobble_pen"] = round(wob_pen, 1)
    return round(total, 1), sub


def letter_grade(score):
    if score >= 85: return "A"
    if score >= 70: return "B"
    if score >= 50: return "C"
    if score >= 25: return "D"
    return "F"


def diagnose(case, m, ceil_m, nearest_id):
    issues = []
    if m["mfcc_l2"] > ceil_m["mfcc_l2"] + 8.0 or m["mr_stft_db"] > ceil_m["mr_stft_db"] + 6.0:
        issues.append(f"bad_timbre(STFT {m['mr_stft_db']:.1f}dB MFCC {m['mfcc_l2']:.0f})")
    if case.pitched and m["harm_err_db"] > 6.0:
        issues.append(f"smear(HNR {m['harm_cand_db']:+.1f} vs {m['harm_ref_db']:+.1f}dB)")
    if m["hi_excess_db"] > 6.0:
        issues.append(f"too_bright/metallic(+{m['hi_excess_db']:.1f}dB hi)")
    elif m["hi_excess_db"] < -8.0:
        issues.append(f"dull({m['hi_excess_db']:.1f}dB hi)")
    if m["log_env_db"] > 8.0:
        issues.append(f"bad_env({m['log_env_db']:.1f}dB)")
    if m["flat_err_db"] > 5.0:
        issues.append(f"wrong_noisiness({m['flat_err_db']:.1f}dB)")
    if m["wobble_excess_c"] > 15.0:
        issues.append(f"wobble({m['wobble_cand_c']:.0f}c)")
    if nearest_id != case.id:
        issues.append(f"sounds_like:{nearest_id}")
    return ", ".join(issues) if issues else "clean"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--instrument", default="Synths/Fossil")
    ap.add_argument("--out-dir", default=".local/benchmarks/fossil-realism")
    ap.add_argument("--tag", default="baseline")
    args = ap.parse_args()

    wav_dir = os.path.join(args.out_dir, "wavs")
    os.makedirs(wav_dir, exist_ok=True)

    refs_a, refs_b, syns, reps = {}, {}, {}, {}
    ref_embs, sib_embs, syn_embs = {}, {}, {}
    noise_embs, sine_embs = {}, {}

    print(f"=== HONEST ACOUSTIC REALISM BENCHMARK ({args.instrument} | tag={args.tag}) ===")
    print("Rendering 12 live presets via instrument_probe @ 44.1 kHz & calibrating against real siblings + dummy floors...\n")

    for c in CASES:
        ra = align_and_norm(load_wav_mono(c.ref_a))
        rb = align_and_norm(load_wav_mono(c.ref_b, shift_st=c.ref_b_shift_st))
        raw, rep = render_synth(args.instrument, c.preset, c.midi, c.gate_sec)
        sy = align_and_norm(raw)

        refs_a[c.id], refs_b[c.id], syns[c.id], reps[c.id] = ra, rb, sy, rep
        ref_embs[c.id] = acoustic_embedding(ra)
        sib_embs[c.id] = acoustic_embedding(rb)
        syn_embs[c.id] = acoustic_embedding(sy)

        dn, ds = make_dummy_baselines(ra, c.midi)
        noise_embs[c.id] = (dn, ds)

        write_wav16(os.path.join(wav_dir, f"{c.id}_1_ref.wav"), ra)
        write_wav16(os.path.join(wav_dir, f"{c.id}_2_real_sibling.wav"), rb)
        write_wav16(os.path.join(wav_dir, f"{c.id}_3_synth_{args.tag}.wav"), sy)

    # Corpus identification matrix (L2 distance in acoustic embedding space)
    ids = [c.id for c in CASES]
    Rmat = np.stack([ref_embs[i] for i in ids])

    def nearest_ref(emb):
        dists = np.linalg.norm(Rmat - emb[None, :], axis=1)
        order = np.argsort(dists)
        return ids[int(order[0])], [ids[int(k)] for k in order[:3]], float(dists[order[0]])

    rows = []
    sib_correct = 0
    syn_correct = 0
    noise_scores, sine_scores, ceil_scores = [], [], []

    hdr = f"{'Case':14s} | {'Score':>5s} {'Gr':>2s} | {'STFT':>5s} {'MFCC':>5s} {'Env':>5s} {'Band':>5s} {'Smear':>5s} {'Wob':>4s} | {'Nearest Ref':14s} | Diagnosis"
    print(hdr)
    print("-" * len(hdr))

    for c in CASES:
        ra, rb, sy = refs_a[c.id], refs_b[c.id], syns[c.id]
        dn, ds = noise_embs[c.id]

        m_syn = compare_pair(ra, sy, c.midi, c.pitched)
        m_cil = compare_pair(ra, rb, c.midi, c.pitched)
        m_noi = compare_pair(ra, dn, c.midi, c.pitched)
        m_sin = compare_pair(ra, ds, c.midi, c.pitched)

        sc_syn, sub_syn = score_calibrated(m_syn, m_cil, m_noi, m_sin, c.pitched)
        sc_cil, _ = score_calibrated(m_cil, m_cil, m_noi, m_sin, c.pitched)
        sc_noi, _ = score_calibrated(m_noi, m_cil, m_noi, m_sin, c.pitched)
        sc_sin, _ = score_calibrated(m_sin, m_cil, m_noi, m_sin, c.pitched)

        ceil_scores.append(sc_cil)
        noise_scores.append(sc_noi)
        sine_scores.append(sc_sin)

        sib_nn, _, _ = nearest_ref(sib_embs[c.id])
        syn_nn, syn_top3, _ = nearest_ref(syn_embs[c.id])
        if sib_nn == c.id: sib_correct += 1
        if syn_nn == c.id: syn_correct += 1

        diag = diagnose(c, m_syn, m_cil, syn_nn)
        gr = letter_grade(sc_syn)
        sm_str = f"{m_syn['harm_err_db']:5.1f}" if c.pitched else f"{m_syn['flat_err_db']:5.1f}"
        print(
            f"{c.label:14s} | {sc_syn:5.1f}  {gr:1s} | "
            f"{m_syn['mr_stft_db']:5.1f} {m_syn['mfcc_l2']:5.1f} {m_syn['log_env_db']:5.1f} "
            f"{m_syn['band_bal_db']:5.1f} {sm_str:>5s} {m_syn['wobble_cand_c']:4.0f} | "
            f"{syn_nn:14s} | {diag}"
        )
        rows.append({
            "id": c.id,
            "label": c.label,
            "midi": c.midi,
            "pitched": c.pitched,
            "score": sc_syn,
            "grade": gr,
            "subscores": sub_syn,
            "metrics_synth": m_syn,
            "metrics_ceiling": m_cil,
            "metrics_noise_dummy": m_noi,
            "metrics_sine_dummy": m_sin,
            "nearest_ref": syn_nn,
            "top3_refs": syn_top3,
            "id_correct": syn_nn == c.id,
            "raw_peak": reps[c.id]["peak"],
            "raw_rms": reps[c.id]["rms"],
            "non_finite": reps[c.id]["non_finite_samples"],
            "diagnosis": diag,
        })

    # Bonus wobble check on cross-wired Glass x Cello Body (user flagged as "modulated delay line")
    raw_gc, rep_gc = render_synth(args.instrument, "glass_in_cello", 60, 1.40)
    wob_gc = partial_wobble_cents(align_and_norm(raw_gc))

    mean_syn = float(np.mean([r["score"] for r in rows]))
    mean_pitched = float(np.mean([r["score"] for r in rows if r["pitched"]]))
    mean_unpitched = float(np.mean([r["score"] for r in rows if not r["pitched"]]))
    mean_cil = float(np.mean(ceil_scores))
    mean_noi = float(np.mean(noise_scores))
    mean_sin = float(np.mean(sine_scores))

    print("\n=== SUMMARY SCOREBOARD ===")
    print(f"  REAL SIBLING CEILING (same instrument, diff recording) : {mean_cil:5.1f} / 100  (Corpus Top-1 ID: {sib_correct}/{len(CASES)} = {100*sib_correct/len(CASES):.0f}%)")
    print(f"  DUMMY FLOOR A (White Noise x true envelope)            : {mean_noi:5.1f} / 100")
    print(f"  DUMMY FLOOR B (Pure Sine(f0) x true envelope)          : {mean_sin:5.1f} / 100")
    print(f"  ---------------------------------------------------------------------------")
    print(f"  CURRENT SYNTH ({args.instrument}, tag={args.tag:10s})        : {mean_syn:5.1f} / 100  [{letter_grade(mean_syn)}]  (Corpus Top-1 ID: {syn_correct}/{len(CASES)} = {100*syn_correct/len(CASES):.0f}%)")
    print(f"    - Pitched Acoustic (Cello/Violin/Harp/Marimba/Timp)  : {mean_pitched:5.1f} / 100  [{letter_grade(mean_pitched)}]")
    print(f"    - Metallic & Foley (Bell/Gong/Chimes/Snare/Glass/..) : {mean_unpitched:5.1f} / 100  [{letter_grade(mean_unpitched)}]")
    print(f"  Wobble stress check (Glass x Cello Body)               : {wob_gc:5.1f} cents frame-to-frame jitter")

    out_json = os.path.join(args.out_dir, f"report_{args.tag}.json")
    with open(out_json, "w") as f:
        json.dump({
            "instrument": args.instrument,
            "tag": args.tag,
            "overall_score": round(mean_syn, 2),
            "overall_grade": letter_grade(mean_syn),
            "pitched_score": round(mean_pitched, 2),
            "unpitched_score": round(mean_unpitched, 2),
            "corpus_top1_acc": round(syn_correct / len(CASES), 4),
            "ceiling_score": round(mean_cil, 2),
            "ceiling_top1_acc": round(sib_correct / len(CASES), 4),
            "noise_dummy_score": round(mean_noi, 2),
            "sine_dummy_score": round(mean_sin, 2),
            "glass_in_cello_wobble_cents": round(wob_gc, 2),
            "cases": rows,
        }, f, indent=2)
    print(f"\nSaved full report -> {out_json}")
    print(f"Saved A/B/C WAVs  -> {wav_dir}/")


if __name__ == "__main__":
    main()
