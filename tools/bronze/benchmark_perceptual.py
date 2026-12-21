"""Honest Neural-Perceptual Acoustic Realism Benchmark (LAION-CLAP + 3-Slice Bark + Modulation Spectrum).

Built specifically to eliminate every blind spot of naive frame-aligned STFT/MFCC benchmarks:
  1. LAION-CLAP (laion/clap-htsat-unfused @ 48 kHz) audio-to-audio cosine similarity —
     calibrated between Floor (best of noise*env, sine*env) and Ceiling (real sibling recording).
     Time/vibrato-invariant so a static N64 synth can NEVER outscore a real recording!
  2. LAION-CLAP zero-shot Real-vs-Synthetic text margin (real acoustic recording vs
     "synthetic video game soundfont / filtered white noise modulated by an LFO / dry click").
  3. 3-Slice 24-Bark Spectral Evolution (Attack 0-120ms, Swell/Body 120-650ms, Tail 650-1800ms) —
     explicitly captures tam-tam gong high-frequency swell, bowed attack, and bell decay!
  4. 8-Band Modulation Spectrum (2-120 Hz envelope spectrum per band) + Sub-band Crest/Kurtosis —
     immediately exposes `noise() * lfo()`, dead static synths, and missing bell doublet beating!
  5. CLAP 512-dim Nearest-Neighbor Corpus Identification (Top-1 accuracy).

Supports:
  - `--sanity-check-fossil`: Grades saved Fossil v1_current, v2_live, and wavs_gate1 WAVs to
    verify the judge aligns with human ears before trusting it on any new synth.
  - `--suite bronze`: Grades live `instrument_probe` renders of the Nonlinear Plates, Bells,
    Gongs, Cymbals, Chimes & Struck Bars suite!
"""

import argparse
import json
import math
import os
import subprocess
import tempfile
import warnings
import wave
from dataclasses import dataclass

import numpy as np
import torch
from scipy.io import wavfile
from scipy.signal import resample_poly
from transformers import ClapModel, ClapProcessor

warnings.filterwarnings("ignore", category=wavfile.WavFileWarning)

SR = 44100
CLAP_SR = 48000
EVAL_SEC = 1.80
EVAL_N = int(SR * EVAL_SEC)

VSCO = ".local/datasets/tecton/raw/vsco/VSCO-2-CE-1.1.0"
ESC = ".local/datasets/tecton/raw/esc50/ESC-50-master/audio"

SYNTH_NEG_PROMPTS = [
    "a cheap low-fi synthetic Nintendo 64 video game soundfont synthesizer",
    "filtered white noise modulated by an LFO",
    "a dry synthetic digital click or reverb impulse response",
    "a harsh artificial computer beep or electronic test tone",
]


@dataclass
class PerceptualCase:
    id: str
    label: str
    preset: str
    ref_a: str
    ref_b: str
    midi: int
    gate_sec: float
    pos_prompt: str
    ref_b_shift_st: float = 0.0


# ---- Suite 1: Nonlinear Metallic & Struck Solids (Bronze target suite!) ----
BRONZE_CASES = [
    PerceptualCase(
        "bronze_bell", "Bronze Bell", "bronze_bell",
        os.path.join(VSCO, "Miscellania Raw/Misc 2/NepaleseBells/fx2_short_r03_main.wav"),
        os.path.join(VSCO, "Miscellania Raw/Misc 2/NepaleseBells/fx2_short_r01_main.wav"),
        midi=72, gate_sec=1.65,
        pos_prompt="a realistic acoustic studio recording of a resonant cast bronze bell ringing with shimmering overtones",
    ),
    PerceptualCase(
        "tam_tam_gong", "Tam-Tam Gong", "tam_tam_gong",
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Gong/gong_hit_f.wav"),
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Gong/gong_hit_ff.wav"),
        midi=38, gate_sec=1.70,
        pos_prompt="a realistic acoustic studio recording of a large orchestral tam-tam gong struck with a mallet, swelling with metallic shimmer and wash",
    ),
    PerceptualCase(
        "crash_cymbal", "Crash Cymbal", "crash_cymbal",
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Cymbals/clash/crash_hit_ff_loose.wav"),
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/Cymbals/clash/crash_hit_fff_loose.wav"),
        midi=55, gate_sec=1.65,
        pos_prompt="a realistic acoustic studio recording of orchestral bronze crash cymbals shimmering and decaying",
    ),
    PerceptualCase(
        "wind_chimes", "Wind Chimes", "wind_chimes",
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/various/windchimes_random.wav"),
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/various/windchimes_asc1.wav"),
        midi=60, gate_sec=1.65,
        pos_prompt="a realistic acoustic studio recording of delicate metallic wind chimes sparkling and tinkling",
    ),
    PerceptualCase(
        "glockenspiel", "Glockenspiel", "glockenspiel",
        os.path.join(VSCO, "Percussion/Glock/glock_medium_C5.wav"),
        os.path.join(VSCO, "Percussion/Glock/glock_medium_G5.wav"),
        midi=84, gate_sec=1.50, ref_b_shift_st=-7.0,
        pos_prompt="a realistic acoustic studio recording of a bright steel glockenspiel bell bar struck with a mallet",
    ),
    PerceptualCase(
        "marimba_bar", "Marimba Bar", "marimba_bar",
        os.path.join(VSCO, "Percussion/Marimba/Marimba_hit_Outrigger_C4_loud_01.wav"),
        os.path.join(VSCO, "Percussion/Marimba/Marimba_hit_Outrigger_G4_loud_01.wav"),
        midi=72, gate_sec=1.35, ref_b_shift_st=-7.0,
        pos_prompt="a realistic acoustic studio recording of a warm wooden rosewood marimba bar struck with a yarn mallet",
    ),
    PerceptualCase(
        "triangle_ring", "Steel Triangle", "triangle_ring",
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/triangle/1/triangle1_hit_mf_pt2.wav"),
        os.path.join(VSCO, "VSCO 1 Percussion/varMetal/triangle/1/triangle1_hit_mp.wav"),
        midi=79, gate_sec=1.60,
        pos_prompt="a realistic acoustic studio recording of an orchestral steel triangle ringing clearly",
    ),
    PerceptualCase(
        "anvil_clang", "Anvil & Brake", "anvil_clang",
        os.path.join(VSCO, "Percussion/BrakeDrum1_Hammer_v2_Sum.wav"),
        os.path.join(VSCO, "Percussion/BrakeDrum1_Hammer_v3_Sum.wav"),
        midi=60, gate_sec=1.40,
        pos_prompt="a realistic acoustic studio recording of a heavy steel brake drum or iron anvil struck with a metal hammer",
    ),
]

# ---- Suite 2: Fossil Sanity Check Prompts (matching saved v1/v2/gate1 WAVs!) ----
FOSSIL_PROMPTS = {
    "cello_arco":     "a realistic acoustic studio recording of a warm bowed cello string sustaining smoothly",
    "violin_tremolo": "a realistic acoustic studio recording of a solo violin playing tremolo with a bow",
    "concert_harp":   "a realistic acoustic studio recording of a plucked orchestral concert harp string",
    "marimba_wood":   "a realistic acoustic studio recording of a warm wooden rosewood marimba bar struck with a mallet",
    "timpani_skin":   "a realistic acoustic studio recording of a deep orchestral timpani kettledrum hit",
    "church_bell":    "a realistic acoustic studio recording of a resonant cast bronze bell ringing",
    "tam_tam_gong":   "a realistic acoustic studio recording of a large orchestral tam-tam gong swelling and shimmering",
    "wind_chimes":    "a realistic acoustic studio recording of delicate metallic wind chimes sparkling",
    "snare_wire":     "a realistic acoustic studio recording of a crisp orchestral snare drum hit with snare wires",
    "glass_shatter":  "a realistic field recording of glass shattering and breaking into sharp shards",
    "pouring_water":  "a realistic field recording of liquid water pouring and bubbling into a container",
    "fire_crackle":   "a realistic field recording of a wood fire crackling and popping",
}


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
    # Trim around onset before resampling so 30s gongs stay fast!
    pk = float(np.max(np.abs(x)) + 1e-12)
    hits = np.where(np.abs(x) >= pk * 0.03)[0]
    s0 = max(0, int(hits[0]) - int(0.01 * sr)) if len(hits) else 0
    x = x[s0:s0 + int(3.0 * sr)]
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
        raise RuntimeError(f"instrument_probe failed on {instrument}/{preset}: {r.stderr[:400]}")
    raw = np.fromfile(raw_path, dtype=np.float32).astype(np.float64)
    os.unlink(raw_path)
    lines = [l for l in r.stdout.strip().splitlines() if l.startswith("{")]
    return raw, json.loads(lines[-1])


# ---- Neural Perceptual Judge (LAION-CLAP) ----

class ClapJudge:
    def __init__(self, device="cpu"):
        self.device = torch.device(device)
        self.model = ClapModel.from_pretrained("laion/clap-htsat-unfused", local_files_only=True).to(self.device).eval()
        self.proc = ClapProcessor.from_pretrained("laion/clap-htsat-unfused", local_files_only=True)
        self._neg_emb = self.embed_texts(SYNTH_NEG_PROMPTS)  # [4, 512]

    def _to_48k(self, x):
        # Quantize identically to the 16-bit WAV format written to disk (and matching studio WAV refs)
        # so CLAP's -100 dB log-mel does not penalize float32 silence below -90 dB!
        x = np.asarray(x, dtype=np.float64)
        pk = float(np.max(np.abs(x)) + 1e-9)
        if pk > 0.95:
            x = x * (0.92 / pk)
        x = np.round(np.clip(x * 32767.0, -32768.0, 32767.0)) / 32767.0
        g = math.gcd(SR, CLAP_SR)
        y = resample_poly(x, CLAP_SR // g, SR // g).astype(np.float32)
        pk2 = float(np.max(np.abs(y)) + 1e-9)
        if pk2 > 0.95:
            y = y * (0.90 / pk2)
        return y

    @torch.no_grad()
    def embed_audios(self, wav_list):
        a48 = [self._to_48k(w) for w in wav_list]
        inp = self.proc(audio=a48, sampling_rate=CLAP_SR, return_tensors="pt", padding=True)
        inp = {k: v.to(self.device) for k, v in inp.items()}
        out = self.model.get_audio_features(**inp)
        emb = out.pooler_output if hasattr(out, "pooler_output") else out
        emb = emb / (emb.norm(dim=-1, keepdim=True) + 1e-9)
        return emb.cpu().numpy()

    @torch.no_grad()
    def embed_texts(self, texts):
        inp = self.proc(text=texts, return_tensors="pt", padding=True)
        inp = {k: v.to(self.device) for k, v in inp.items()}
        out = self.model.get_text_features(**inp)
        emb = out.pooler_output if hasattr(out, "pooler_output") else out
        emb = emb / (emb.norm(dim=-1, keepdim=True) + 1e-9)
        return emb.cpu().numpy()

    def real_vs_synth_prob(self, audio_emb, pos_text_emb):
        """Zero-shot probability that CLAP classifies audio as real instrument vs synthetic artifacts."""
        # Cosine similarities scaled by CLAP temperature (~14.0)
        s_pos = float(np.dot(audio_emb, pos_text_emb))
        s_negs = np.dot(self._neg_emb, audio_emb)
        # Compare positive prompt against the STRONGEST matching synthetic-artifact prompt!
        s_neg_max = float(np.max(s_negs))
        logit = (s_pos - s_neg_max) * 14.0
        return float(1.0 / (1.0 + math.exp(-np.clip(logit, -20.0, 20.0)))), s_pos, s_neg_max


# ---- Fine-Structure Acoustic Metrics (3-Slice Bark + 8-Band Modulation Spectrum + Crest/Env) ----

def _stft_power(x, n_fft=2048, hop=512):
    win = np.hanning(n_fft)
    n_f = 1 + max(0, (len(x) - n_fft) // hop)
    idx = np.arange(n_fft)[None, :] + (np.arange(n_f) * hop)[:, None]
    return np.abs(np.fft.rfft(x[idx] * win[None, :], axis=1)).T ** 2  # [F, T]


def bark_3slice_db(x):
    """24-band log-Bark power spectrum across 3 physical phases: Attack (0-120ms), Body/Swell (120-650ms), Tail (650-1800ms)."""
    S = _stft_power(x, 2048, 256)
    f = np.fft.rfftfreq(2048, 1.0 / SR)
    t = (np.arange(S.shape[1]) * 256 + 1024) / SR
    edges = np.geomspace(50.0, 15000.0, 25)
    slices = [(0.0, 0.12), (0.12, 0.65), (0.65, EVAL_SEC)]
    out = []
    for t0, t1 in slices:
        tm = (t >= t0) & (t < t1)
        P = S[:, tm].mean(axis=1) if np.any(tm) else S.mean(axis=1)
        vec = []
        for b in range(24):
            fm = (f >= edges[b]) & (f < edges[b + 1])
            e = float(P[fm].mean()) if np.any(fm) else 1e-12
            vec.append(10.0 * math.log10(max(e, 1e-10)))
        out.append(vec)
    return np.array(out)  # [3, 24]


def modulation_spectrum_db(x):
    """8-band amplitude modulation spectrum (2..85 Hz) — catches noise()*lfo(), missing bell beating, & missing gong shimmer!"""
    S = np.sqrt(_stft_power(x, 1024, 128) + 1e-12)  # hop = 2.9 ms => 344.5 Hz env rate!
    f = np.fft.rfftfreq(1024, 1.0 / SR)
    edges = [50, 250, 600, 1200, 2500, 4500, 7500, 11000, 15000]
    mod_specs = []
    crests = []
    n_t = S.shape[1]
    win = np.hanning(n_t)
    mf = np.fft.rfftfreq(n_t, 128.0 / SR)
    # 12 log modulation-frequency bins from 2 Hz to 100 Hz
    m_edges = np.geomspace(2.0, 100.0, 13)
    for b in range(8):
        fm = (f >= edges[b]) & (f < edges[b + 1])
        env = S[fm, :].mean(axis=0) if np.any(fm) else np.zeros(n_t)
        # Normalize envelope per band so mod_spec measures modulation TEXTURE (not static loudness!)
        mu = float(np.mean(env) + 1e-9)
        env_n = (env - mu) / mu
        # Band crest factor (max / rms of envelope -> captures discrete spikes/chimes/crackles vs smooth noise!)
        crest = float(np.max(env) / (np.sqrt(np.mean(env ** 2)) + 1e-9))
        crests.append(20.0 * math.log10(max(crest, 1.0)))
        M = np.abs(np.fft.rfft(env_n * win)) / math.sqrt(max(n_t, 1))
        mvec = []
        for k in range(12):
            mm = (mf >= m_edges[k]) & (mf < m_edges[k + 1])
            val = float(M[mm].mean()) if np.any(mm) else 1e-6
            mvec.append(20.0 * math.log10(max(val, 1e-4)))
        mod_specs.append(mvec)
    return np.array(mod_specs), np.array(crests)  # [8, 12], [8]


def log_env_db(x, win=882, hop=441):
    n_f = 1 + max(0, (len(x) - win) // hop)
    idx = np.arange(win)[None, :] + (np.arange(n_f) * hop)[:, None]
    rms = np.sqrt(np.mean(x[idx] ** 2, axis=1) + 1e-12)
    return 20.0 * np.log10(np.maximum(rms, 1e-4))


def make_dummy_baselines(ref, midi):
    rng = np.random.default_rng(12345)
    win = int(0.015 * SR)
    env = np.sqrt(np.convolve(ref ** 2, np.ones(win) / win, mode="same") + 1e-12)
    noise = rng.standard_normal(len(ref)) * env
    f0 = 440.0 * (2.0 ** ((midi - 69.0) / 12.0))
    t = np.arange(len(ref)) / SR
    sine = np.sin(2.0 * math.pi * f0 * t) * env
    return align_and_norm(noise, n=len(ref)), align_and_norm(sine, n=len(ref))


def acoustic_diffs(ref, cand):
    b_r, b_c = bark_3slice_db(ref), bark_3slice_db(cand)
    ltas_atk = float(np.mean(np.abs(b_r[0] - b_c[0])))
    ltas_body = float(np.mean(np.abs(b_r[1] - b_c[1])))
    ltas_tail = float(np.mean(np.abs(b_r[2] - b_c[2])))
    ltas_3 = (ltas_atk + ltas_body + ltas_tail) / 3.0

    # Swell delta: how much high-band (>2kHz, bark 13..23) rises from Attack -> Body/Tail relative to ref!
    swell_r = float(b_r[1:, 13:].mean() - b_r[0, 13:].mean())
    swell_c = float(b_c[1:, 13:].mean() - b_c[0, 13:].mean())

    m_r, c_r = modulation_spectrum_db(ref)
    m_c, c_c = modulation_spectrum_db(cand)
    mod_db = float(np.mean(np.abs(m_r - m_c)))
    crest_db = float(np.mean(np.abs(c_r - c_c)))

    env_db = float(np.mean(np.abs(log_env_db(ref) - log_env_db(cand))))
    return {
        "ltas_3_db": ltas_3,
        "ltas_atk_db": ltas_atk,
        "ltas_body_db": ltas_body,
        "ltas_tail_db": ltas_tail,
        "swell_err_db": abs(swell_c - swell_r),
        "mod_db": mod_db,
        "crest_db": crest_db,
        "env_db": env_db,
    }


def score_perceptual(clap_sim, clap_real, ref_real, ad, cil_sim, cil_ad, fl_sim, fl_ad):
    """Brutally honest perceptual score (0..100) heavily anchored by LAION-CLAP."""
    # 1. CLAP Audio-to-Audio Similarity (45% weight)
    sim_span = max(cil_sim - fl_sim, 0.12)
    s_clap = float(np.clip(100.0 * (clap_sim - fl_sim) / sim_span, 0.0, 100.0))

    # 2. CLAP Real-vs-Synthetic Probability (20% weight)
    s_real = float(np.clip(100.0 * clap_real / max(ref_real, 0.65), 0.0, 100.0))

    # 3. 3-Slice 24-Bark Spectral Evolution (15% weight)
    ltas_fl = max(fl_ad["ltas_3_db"], cil_ad["ltas_3_db"] + 6.0)
    s_ltas = float(np.clip(100.0 * (ltas_fl - ad["ltas_3_db"]) / max(ltas_fl - max(cil_ad["ltas_3_db"], 2.5), 4.0), 0.0, 100.0))

    # 4. 8-Band Modulation Spectrum + Crest (12% weight)
    mod_fl = max(fl_ad["mod_db"], cil_ad["mod_db"] + 4.0)
    s_mod = float(np.clip(100.0 * (mod_fl - ad["mod_db"]) / max(mod_fl - max(cil_ad["mod_db"], 2.0), 3.0), 0.0, 100.0))
    s_cr = float(np.clip(100.0 * (6.0 - ad["crest_db"]) / 4.5, 0.0, 100.0))
    s_tex = 0.65 * s_mod + 0.35 * s_cr

    # 5. Log-dB Envelope (8% weight)
    s_env = float(np.clip(100.0 * (15.0 - ad["env_db"]) / 12.5, 0.0, 100.0))

    raw = 0.45 * s_clap + 0.20 * s_real + 0.15 * s_ltas + 0.12 * s_tex + 0.08 * s_env

    # Hard CLAP realism gate: if CLAP similarity < 0.60, cap score so an N64 synth can NEVER get A/B!
    if clap_sim < 0.60:
        raw = min(raw, 45.0 * (clap_sim / 0.60))
    elif clap_sim < 0.72:
        raw = min(raw, 45.0 + 25.0 * ((clap_sim - 0.60) / 0.12))

    return round(float(np.clip(raw, 0.0, 100.0)), 1), {
        "clap_sim": round(s_clap, 1),
        "clap_real": round(s_real, 1),
        "ltas_3": round(s_ltas, 1),
        "mod_tex": round(s_tex, 1),
        "env": round(s_env, 1),
    }


def grade(s):
    if s >= 85: return "A"
    if s >= 70: return "B"
    if s >= 50: return "C"
    if s >= 25: return "D"
    return "F"


def run_fossil_sanity_check(judge):
    """Sanity-check the new CLAP judge on our previously saved Fossil WAVs (v1_current, v2_live, wavs_gate1)!"""
    print("=== SANITY CHECK: NEW LAION-CLAP JUDGE ON SAVED FOSSIL WAVS ===")
    print("Goal: Verify this benchmark HONESTLY flunks the N64-sounding gate1 & broken v1/v2 renders!\n")
    wdir = ".local/benchmarks/fossil-realism/wavs"
    gdir = ".local/benchmarks/fossil-realism/wavs_gate1"
    ids = list(FOSSIL_PROMPTS.keys())

    # Load refs, siblings, v1, v2, gate1
    ra_list, rb_list, v1_list, v2_list, g1_list = [], [], [], [], []
    dn_list, ds_list = [], []
    for cid in ids:
        ra = align_and_norm(load_wav_mono(os.path.join(wdir, f"{cid}_1_ref.wav")), n=int(1.5 * SR))
        rb = align_and_norm(load_wav_mono(os.path.join(wdir, f"{cid}_2_real_sibling.wav")), n=int(1.5 * SR))
        v1 = align_and_norm(load_wav_mono(os.path.join(wdir, f"{cid}_3_synth_v1_current.wav")), n=int(1.5 * SR))
        v2 = align_and_norm(load_wav_mono(os.path.join(wdir, f"{cid}_3_synth_v2_live.wav")), n=int(1.5 * SR))
        g1 = align_and_norm(load_wav_mono(os.path.join(gdir, f"{cid}_gate1.wav")), n=int(1.5 * SR))
        dn, ds = make_dummy_baselines(ra, 60)
        ra_list.append(ra); rb_list.append(rb); v1_list.append(v1); v2_list.append(v2); g1_list.append(g1)
        dn_list.append(dn); ds_list.append(ds)

    print("Computing LAION-CLAP embeddings (48 kHz)...", flush=True)
    E_ra = judge.embed_audios(ra_list)
    E_rb = judge.embed_audios(rb_list)
    E_v1 = judge.embed_audios(v1_list)
    E_v2 = judge.embed_audios(v2_list)
    E_g1 = judge.embed_audios(g1_list)
    E_dn = judge.embed_audios(dn_list)
    E_ds = judge.embed_audios(ds_list)
    T_pos = judge.embed_texts([FOSSIL_PROMPTS[c] for c in ids])

    def eval_set(label, W_list, E_set):
        scores = []
        id_ok = 0
        print(f"\n--- {label} ---")
        print(f"{'Case':14s} | {'Score':>5s} {'Gr':>2s} | {'CLAP':>5s} {'(Ceil)':>6s} | {'Real%':>5s} | {'LTAS':>5s} {'Mod':>5s} {'Env':>5s} | {'CLAP Nearest'}")
        for i, cid in enumerate(ids):
            sim = float(np.dot(E_set[i], E_ra[i]))
            cil_sim = float(np.dot(E_rb[i], E_ra[i]))
            fl_sim = max(float(np.dot(E_dn[i], E_ra[i])), float(np.dot(E_ds[i], E_ra[i])))
            rp, _, _ = judge.real_vs_synth_prob(E_set[i], T_pos[i])
            ref_rp, _, _ = judge.real_vs_synth_prob(E_ra[i], T_pos[i])
            ad = acoustic_diffs(ra_list[i], W_list[i])
            cil_ad = acoustic_diffs(ra_list[i], rb_list[i])
            dn_ad = acoustic_diffs(ra_list[i], dn_list[i])
            ds_ad = acoustic_diffs(ra_list[i], ds_list[i])
            fl_ad = {k: min(dn_ad[k], ds_ad[k]) for k in dn_ad}
            sc, _ = score_perceptual(sim, rp, ref_rp, ad, cil_sim, cil_ad, fl_sim, fl_ad)
            nn = ids[int(np.argmax(E_ra @ E_set[i]))]
            if nn == cid:
                id_ok += 1
            scores.append(sc)
            print(f"{cid:14s} | {sc:5.1f}  {grade(sc):1s} | {sim:5.2f} ({cil_sim:4.2f}) | {100*rp:4.0f}% | {ad['ltas_3_db']:5.1f} {ad['mod_db']:5.1f} {ad['env_db']:5.1f} | {nn}")
        m = float(np.mean(scores))
        print(f"==> {label:22s}: MEAN = {m:5.1f} / 100 [{grade(m)}] | CLAP Top-1 ID = {id_ok}/{len(ids)} ({100*id_ok/len(ids):.0f}%)")
        return m, id_ok

    eval_set("REAL SIBLING CEILING", rb_list, E_rb)
    eval_set("Fossil v1_current", v1_list, E_v1)
    eval_set("Fossil v2_live", v2_list, E_v2)
    eval_set("Fossil Gate-1 Oracle", g1_list, E_g1)


def run_suite(judge, instrument, cases, out_dir, tag):
    os.makedirs(os.path.join(out_dir, "wavs"), exist_ok=True)
    ra_list, rb_list, sy_list, dn_list, ds_list, reps = [], [], [], [], [], []
    print(f"=== NEURAL-PERCEPTUAL BENCHMARK ({instrument} | tag={tag}) ===")
    for c in cases:
        ra = align_and_norm(load_wav_mono(c.ref_a))
        rb = align_and_norm(load_wav_mono(c.ref_b, shift_st=c.ref_b_shift_st))
        raw, rep = render_synth(instrument, c.preset, c.midi, c.gate_sec)
        sy = align_and_norm(raw)
        dn, ds = make_dummy_baselines(ra, c.midi)
        ra_list.append(ra); rb_list.append(rb); sy_list.append(sy); dn_list.append(dn); ds_list.append(ds); reps.append(rep)
        write_wav16(os.path.join(out_dir, "wavs", f"{c.id}_1_ref.wav"), ra)
        write_wav16(os.path.join(out_dir, "wavs", f"{c.id}_2_real_sibling.wav"), rb)
        write_wav16(os.path.join(out_dir, "wavs", f"{c.id}_3_synth_{tag}.wav"), sy)

    E_ra = judge.embed_audios(ra_list)
    E_rb = judge.embed_audios(rb_list)
    E_sy = judge.embed_audios(sy_list)
    E_dn = judge.embed_audios(dn_list)
    E_ds = judge.embed_audios(ds_list)
    T_pos = judge.embed_texts([c.pos_prompt for c in cases])

    ids = [c.id for c in cases]
    rows = []
    syn_scores, ceil_scores, noise_scores, sine_scores = [], [], [], []
    syn_id_ok, sib_id_ok = 0, 0

    hdr = f"{'Case':14s} | {'Score':>5s} {'Gr':>2s} | {'CLAP':>5s} {'(Ceil)':>6s} | {'Real%':>5s} | {'LTAS':>5s} {'Swl':>5s} {'Mod':>5s} {'Env':>5s} | {'CLAP Nearest':14s} | Peak"
    print(hdr)
    print("-" * len(hdr))

    for i, c in enumerate(cases):
        sim = float(np.dot(E_sy[i], E_ra[i]))
        cil_sim = float(np.dot(E_rb[i], E_ra[i]))
        dn_sim = float(np.dot(E_dn[i], E_ra[i]))
        ds_sim = float(np.dot(E_ds[i], E_ra[i]))
        fl_sim = max(dn_sim, ds_sim)

        rp, _, _ = judge.real_vs_synth_prob(E_sy[i], T_pos[i])
        ref_rp, _, _ = judge.real_vs_synth_prob(E_ra[i], T_pos[i])
        cil_rp, _, _ = judge.real_vs_synth_prob(E_rb[i], T_pos[i])
        dn_rp, _, _ = judge.real_vs_synth_prob(E_dn[i], T_pos[i])
        ds_rp, _, _ = judge.real_vs_synth_prob(E_ds[i], T_pos[i])

        ad = acoustic_diffs(ra_list[i], sy_list[i])
        cil_ad = acoustic_diffs(ra_list[i], rb_list[i])
        dn_ad = acoustic_diffs(ra_list[i], dn_list[i])
        ds_ad = acoustic_diffs(ra_list[i], ds_list[i])
        fl_ad = {k: min(dn_ad[k], ds_ad[k]) for k in dn_ad}

        sc, sub = score_perceptual(sim, rp, ref_rp, ad, cil_sim, cil_ad, fl_sim, fl_ad)
        sc_cil, _ = score_perceptual(cil_sim, cil_rp, ref_rp, cil_ad, cil_sim, cil_ad, fl_sim, fl_ad)
        sc_dn, _ = score_perceptual(dn_sim, dn_rp, ref_rp, dn_ad, cil_sim, cil_ad, fl_sim, fl_ad)
        sc_ds, _ = score_perceptual(ds_sim, ds_rp, ref_rp, ds_ad, cil_sim, cil_ad, fl_sim, fl_ad)

        nn = ids[int(np.argmax(E_ra @ E_sy[i]))]
        sib_nn = ids[int(np.argmax(E_ra @ E_rb[i]))]
        if nn == c.id: syn_id_ok += 1
        if sib_nn == c.id: sib_id_ok += 1

        syn_scores.append(sc); ceil_scores.append(sc_cil); noise_scores.append(sc_dn); sine_scores.append(sc_ds)
        print(
            f"{c.label:14s} | {sc:5.1f}  {grade(sc):1s} | {sim:5.2f} ({cil_sim:4.2f}) | {100*rp:4.0f}% | "
            f"{ad['ltas_3_db']:5.1f} {ad['swell_err_db']:5.1f} {ad['mod_db']:5.1f} {ad['env_db']:5.1f} | "
            f"{nn:14s} | {reps[i]['peak']:.2f}"
        )
        rows.append({
            "id": c.id, "label": c.label, "score": sc, "grade": grade(sc),
            "clap_sim": round(sim, 4), "clap_ceiling": round(cil_sim, 4),
            "clap_real_prob": round(rp, 4), "clap_ref_real_prob": round(ref_rp, 4),
            "subscores": sub, "acoustic_diffs": ad, "nearest_ref": nn,
            "id_correct": nn == c.id, "raw_peak": reps[i]["peak"],
            "raw_rms": reps[i]["rms"], "non_finite": reps[i]["non_finite_samples"],
        })

    mean_syn = float(np.mean(syn_scores))
    print("\n=== NEURAL-PERCEPTUAL SCOREBOARD ===")
    print(f"  REAL SIBLING CEILING : {float(np.mean(ceil_scores)):5.1f} / 100  (CLAP Top-1 ID: {sib_id_ok}/{len(cases)} = {100*sib_id_ok/len(cases):.0f}%)")
    print(f"  DUMMY NOISE FLOOR    : {float(np.mean(noise_scores)):5.1f} / 100")
    print(f"  DUMMY SINE FLOOR     : {float(np.mean(sine_scores)):5.1f} / 100")
    print(f"  ------------------------------------------------------------------")
    print(f"  LIVE SYNTH ({tag:10s}): {mean_syn:5.1f} / 100  [{grade(mean_syn)}]  (CLAP Top-1 ID: {syn_id_ok}/{len(cases)} = {100*syn_id_ok/len(cases):.0f}%)")

    rep_path = os.path.join(out_dir, f"report_{tag}.json")
    with open(rep_path, "w") as f:
        json.dump({
            "instrument": instrument, "tag": tag,
            "overall_score": round(mean_syn, 2), "overall_grade": grade(mean_syn),
            "clap_top1_acc": round(syn_id_ok / len(cases), 4),
            "ceiling_score": round(float(np.mean(ceil_scores)), 2),
            "ceiling_top1_acc": round(sib_id_ok / len(cases), 4),
            "cases": rows,
        }, f, indent=2)
    print(f"\nSaved report -> {rep_path}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--sanity-check-fossil", action="store_true")
    ap.add_argument("--instrument", default="Synths/Bronze")
    ap.add_argument("--out-dir", default=".local/benchmarks/bronze-perceptual")
    ap.add_argument("--tag", default="v1")
    args = ap.parse_args()

    judge = ClapJudge(device="cpu")
    if args.sanity_check_fossil:
        run_fossil_sanity_check(judge)
    else:
        run_suite(judge, args.instrument, BRONZE_CASES, args.out_dir, args.tag)


if __name__ == "__main__":
    main()
