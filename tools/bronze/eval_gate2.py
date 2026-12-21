"""Gate 2 Continuous Metallic Gesture LAION-CLAP Benchmark & Broken-KV Multi-Octave Safety Check."""

import os
import sys

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from benchmark_perceptual import (
    ClapJudge, SR, VSCO, align_and_norm, load_wav_mono, render_synth, write_wav16,
)

OUT_DIR = ".local/benchmarks/bronze-perceptual/wavs_gate2_gestures"

GESTURE_CASES = [
    ("kv_gong_roll", 38, "VSCO 1 Percussion/varMetal/Gong/gong_roll_long_f.wav",
     "a realistic acoustic studio recording of a continuous orchestral tam-tam gong roll swelling with mallets"),
    ("kv_gong_scrape", 38, "Percussion/gongscrape_mf.wav",
     "a realistic acoustic studio recording of a large bronze gong being scraped with a mallet or metal rod"),
    ("kv_bowed_cymbal", 55, "Percussion/susCymb1-bow-1.wav",
     "a realistic acoustic studio recording of a suspended bronze cymbal bowed with a cello bow producing singing harmonics"),
    ("kv_cymbal_roll", 55, "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll1.wav",
     "a realistic acoustic studio recording of a continuous orchestral suspended cymbal roll swelling with soft mallets"),
    ("kv_cymbal_scrape", 55, "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_1.wav",
     "a realistic acoustic studio recording of a bronze cymbal scraped across its edge grooves with a metal beater"),
    ("kv_wind_chimes", 60, "VSCO 1 Percussion/varMetal/various/windchimes_asc1.wav",
     "a realistic acoustic studio recording of delicate metallic wind chimes sparkling and shimmering in a breeze"),
    ("kv_bell_tree", 67, "Percussion/BellTree_Stroke1_v1_Sum.wav",
     "a realistic acoustic studio recording of a bright brass bell tree glissando cascading upward"),
    ("kv_triangle_roll", 79, "VSCO 1 Percussion/varMetal/triangle/1/triangle1_roll.wav",
     "a realistic acoustic studio recording of an orchestral steel triangle playing a fast bright continuous trill roll"),
]

BROKEN_KV = ["ae_frozen_plate", "ae_reverse_gong", "ae_glitch_anvil", "ae_liquid_marimba"]


def main():
    os.makedirs(OUT_DIR, exist_ok=True)
    judge = ClapJudge()
    eval_n = int(SR * 2.4)
    print("\n=== GATE 2 CONTINUOUS METALLIC GESTURES (LIVE KV-CACHE @hop 512) ===")
    print(f"{'Preset':18s} | {'CLAP':>5s} | {'Real%':>5s} | {'Peak':>5s} | {'RMS':>5s} | {'NaN':>3s}")
    claps, reals = [], []
    for pid, midi, rel_ref, prompt in GESTURE_CASES:
        ref_path = os.path.join(VSCO, rel_ref)
        ref = align_and_norm(load_wav_mono(ref_path), n=eval_n)
        raw, meta = render_synth("Synths/Bronze", pid, midi, gate_sec=2.15, frames=int(SR * 2.5))
        write_wav16(os.path.join(OUT_DIR, f"{pid}.wav"), raw)
        write_wav16(os.path.join(OUT_DIR, f"{pid}_ref.wav"), ref)
        syn = align_and_norm(raw, n=eval_n)
        embs = judge.embed_audios([ref, syn])
        e_ref, e_syn = embs[0], embs[1]
        pos_emb = judge.embed_texts([prompt])[0]
        csim = float(np.dot(e_ref, e_syn))
        real_p, _, _ = judge.real_vs_synth_prob(e_syn, pos_emb)
        pk = float(meta["peak"])
        rms = float(meta["rms"])
        nf = int(meta.get("non_finite_samples", meta.get("non_finite", int(np.sum(~np.isfinite(raw))))))
        claps.append(csim)
        reals.append(real_p)
        print(f"{pid:18s} | {csim:5.2f} | {real_p*100:4.0f}% | {pk:5.2f} | {rms:5.2f} | {nf:3d}", flush=True)
    print(f"{'MEAN':18s} | {np.mean(claps):5.2f} | {np.mean(reals)*100:4.0f}%")

    print("\n=== BROKEN-KV CYBERNETIC PRESETS (C1 / C3 / C5 SAFETY & WAV EXPORT) ===")
    for pid in BROKEN_KV:
        pks, rmss, nans = [], [], 0
        for midi in (24, 48, 72):
            raw, meta = render_synth("Synths/Bronze", pid, midi, gate_sec=2.2, frames=int(SR * 2.6))
            pks.append(round(float(meta["peak"]), 2))
            rmss.append(round(float(meta["rms"]), 2))
            nans += int(meta.get("non_finite_samples", meta.get("non_finite", int(np.sum(~np.isfinite(raw))))))
            if midi == 48:
                write_wav16(os.path.join(OUT_DIR, f"{pid}_C3.wav"), raw)
        print(f"  {pid:18s} | C1/C3/C5 pk={pks} rms={rmss} | NaN={nans}", flush=True)


if __name__ == "__main__":
    main()
