"""Invert all 245 verified 44.1 kHz corpus recordings through exact-parity DiffFossilV2.

Each clip is inverted into a 128-frame x 36-dim physical trajectory E[t] at @hop 512 (86.13 Hz)
using MultiResPerceptualLoss (4-res STFT + 40-mel + log-RMS envelope), plus closed-loop 3-dim
telemetry [energy, flux, noise_energy] for KV-cache Transformer training.
"""

import argparse
import json
import os
import time
import numpy as np
import torch

from tools.fossil.synth_v2 import (
    DiffFossilV2, MultiResPerceptualLoss, SIM_LEN, N_FRAMES, EXC_DIM, N_BODIES,
)
from tools.fossil.curate_corpus_v2 import FAMILIES

CORPUS_NPZ = ".local/datasets/fossil_v2/curated_corpus_v2.npz"
OUT_NPZ = ".local/datasets/fossil_v2/inverted_v2.npz"
OUT_REP = ".local/datasets/fossil_v2/inversion_v2_report.json"


def norm_target_rms(x_batch, target_rms=0.14, max_pk=0.82):
    """RMS-balance targets (capped at max_pk) so impulsive hits & foley get full gradient weight!"""
    out = x_batch.astype(np.float32).copy()
    rms = np.sqrt(np.mean(out * out, axis=1, keepdims=True)) + 1e-9
    out = out * (target_rms / rms)
    pk = np.max(np.abs(out), axis=1, keepdims=True) + 1e-9
    out = out * np.minimum(1.0, max_pk / pk)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--families", default="", help="Comma-separated family IDs to re-invert and merge")
    args = ap.parse_args()
    only_fams = {int(x) for x in args.families.split(",") if x.strip()} if args.families else None

    device = "mps" if torch.backends.mps.is_available() else "cpu"
    print(f"=== Fossil v2 Full Corpus Inversion (device={device}, only_fams={only_fams}) ===", flush=True)
    t0 = time.time()

    cd = np.load(CORPUS_NPZ, allow_pickle=True)
    audio = cd["audio"]
    fam_id = cd["family_id"]
    f0 = cd["f0"]
    titles = cd["titles"]
    sources = cd["sources"]

    batch_size = 32 if device == "mps" else 12
    steps = 180

    # Keep up to 12 diverse clips per family
    keep = []
    for fid in range(N_BODIES):
        idxs = np.where(fam_id == fid)[0]
        if len(idxs) > 12:
            pick = np.linspace(0, len(idxs) - 1, 12).round().astype(int)
            idxs = idxs[pick]
        keep.extend(idxs.tolist())
    keep = np.array(keep, dtype=np.int64)
    audio = audio[keep]
    fam_id = fam_id[keep]
    f0 = f0[keep]
    titles = titles[keep]
    sources = sources[keep]
    N = len(audio)

    # Load existing inverted_v2.npz if merging a subset of families
    prev_map = {}
    if only_fams and os.path.exists(OUT_NPZ):
        prev = np.load(OUT_NPZ, allow_pickle=True)
        for pi in range(len(prev["titles"])):
            key = (int(prev["family_id"][pi]), str(prev["titles"][pi]))
            prev_map[key] = (
                prev["E"][pi], prev["telem"][pi],
                float(prev["init_loss"][pi]), float(prev["final_loss"][pi]),
            )

    synth = DiffFossilV2(CORPUS_NPZ, device=device)
    loss_fn = MultiResPerceptualLoss(device=device)

    E_all = np.zeros((N, N_FRAMES, EXC_DIM), dtype=np.float32)
    telem_all = np.zeros((N, N_FRAMES, 3), dtype=np.float32)
    init_losses = np.zeros(N, dtype=np.float32)
    final_losses = np.zeros(N, dtype=np.float32)

    to_run = []
    for i in range(N):
        key = (int(fam_id[i]), str(titles[i]))
        if only_fams is not None and int(fam_id[i]) not in only_fams and key in prev_map:
            E_all[i], telem_all[i], init_losses[i], final_losses[i] = prev_map[key]
        else:
            to_run.append(i)

    print(f"Inverting {len(to_run)}/{N} clips ({steps} steps, batch={batch_size}, reused={N - len(to_run)})...", flush=True)

    for b0 in range(0, len(to_run), batch_size):
        b_idx = to_run[b0:b0 + batch_size]
        B = len(b_idx)
        tgt_np = norm_target_rms(audio[b_idx])

        tgt = torch.tensor(tgt_np, dtype=torch.float32, device=device)
        fam_t = torch.tensor(fam_id[b_idx], dtype=torch.long, device=device)
        f0_t = torch.tensor(f0[b_idx], dtype=torch.float32, device=device)

        raw = torch.zeros(B, N_FRAMES, EXC_DIM, device=device)
        raw[:, :, :34] = -1.2
        raw[:, :, 34] = -2.0
        raw[:, :, 35] = 0.0
        raw.requires_grad_(True)

        opt = torch.optim.Adam([raw], lr=0.09)
        sched = torch.optim.lr_scheduler.CosineAnnealingLR(opt, T_max=steps, eta_min=0.008)

        for st in range(steps):
            opt.zero_grad()
            E = synth.decode_raw(raw)
            pred = synth(E, fam_t, f0_t)
            loss = loss_fn(pred, tgt)
            pb = E[:, :, 35]
            loss = loss + 0.18 * torch.mean((pb[:, 1:] - pb[:, :-1]) ** 2) + 0.05 * torch.mean(pb ** 2)
            if st == 0:
                init_losses[b_idx] = float(loss.item())
            loss.backward()
            torch.nn.utils.clip_grad_norm_([raw], 4.0)
            opt.step()
            sched.step()

        with torch.no_grad():
            E_fin = synth.decode_raw(raw)
            pred, tel = synth(E_fin, fam_t, f0_t, return_telem=True)
            for j, gi in enumerate(b_idx):
                final_losses[gi] = float(loss_fn(pred[j:j+1], tgt[j:j+1]).item())
            E_all[b_idx] = E_fin.cpu().numpy()
            telem_all[b_idx] = tel.cpu().numpy()

        print(f"  batch {b0:3d}..{b0+B:3d}/{len(to_run)} | init={init_losses[b_idx[0]]:.2f} -> final={final_losses[b_idx].mean():.2f} | elapsed={time.time()-t0:.1f}s", flush=True)

    np.savez(
        OUT_NPZ,
        E=E_all,
        telem=telem_all,
        audio=audio,
        family_id=fam_id,
        f0=f0,
        titles=titles,
        sources=sources,
        init_loss=init_losses,
        final_loss=final_losses,
    )

    fam_rep = []
    print("\n=== PER-FAMILY INVERSION SUMMARY ===")
    for fid, sname, fname, mtype, _, _ in FAMILIES:
        m = (fam_id == fid)
        fl = float(final_losses[m].mean())
        il = float(init_losses[m].mean())
        # Medoid clip (lowest final loss among typical clips)
        idxs = np.where(m)[0]
        best_i = int(idxs[int(np.argmin(final_losses[idxs]))])
        fam_rep.append({
            "id": fid, "short_name": sname, "count": int(m.sum()),
            "mean_init_loss": round(il, 3), "mean_final_loss": round(fl, 3),
            "best_clip": str(titles[best_i]),
            "mean_modal_lvl": round(float(E_all[m, :, 32].mean()), 3),
            "mean_noise_lvl": round(float(E_all[m, :, 33].mean()), 3),
            "mean_crackle": round(float(E_all[m, :, 34].mean()), 3),
        })
        print(f"  [{fid:2d}] {sname:14s} (n={int(m.sum()):2d}) | loss {il:5.2f} -> {fl:5.2f} | mod={E_all[m,:,32].mean():.2f} noi={E_all[m,:,33].mean():.2f} crk={E_all[m,:,34].mean():.2f}")

    with open(OUT_REP, "w") as f:
        json.dump({
            "device": device, "n_clips": N, "steps": steps,
            "elapsed_sec": round(time.time() - t0, 1),
            "mean_init_loss": round(float(init_losses.mean()), 3),
            "mean_final_loss": round(float(final_losses.mean()), 3),
            "families": fam_rep,
        }, f, indent=2)
    print(f"\nSaved {OUT_NPZ} + {OUT_REP} in {time.time()-t0:.1f}s")


if __name__ == "__main__":
    main()
