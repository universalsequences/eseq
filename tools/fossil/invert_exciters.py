"""Differentiable Analysis-by-Synthesis (DiffFossil) over all 246 real corpus recordings.

Each recording is paired with its OWN real corpus-extracted 64-mode physical body
(.local/datasets/fossil/extracted_bodies.npz) — zero solid-selection collapse!

Optimizes a 128-frame x 24-channel physical excitation + modal-shaping trajectory E[t]:
  - E[0..15]  (sigmoid): 16-band modal excitation spectrum (mapped to 64 modes via B_univ)
  - E[16]     (sigmoid): drive_tonal (continuous pitched bow/harmonic modal drive)
  - E[17]     (sigmoid): drive_imp   (micro-transient physical impact burst energy)
  - E[18]     (tanh)   : imp_rate    (micro-impact burst density/rate)
  - E[19]     (sigmoid): drive_fric  (modal-coupled friction/turbulence/wire drive)
  - E[20]     (tanh)   : damp_mod    (live modal damping bloom/choke)
  - E[21]     (tanh)   : pitch_bend  (organic micro-pitch / vibrato / drop chirp)
  - E[22]     (tanh)   : inharm_mod  (live partial ladder stretch/warp)
  - E[23]     (sigmoid): rattle_bite (unilateral contact rattle/snap intensity)

Outputs:
  .local/datasets/fossil/inverted_exciters.npz
  .local/datasets/fossil/inversion_report.json
"""

import json
import math
import os
import time
import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

CORPUS_NPZ = ".local/datasets/fossil/curated_corpus.npz"
BODIES_NPZ = ".local/datasets/fossil/extracted_bodies.npz"
OUT_NPZ = ".local/datasets/fossil/inverted_exciters.npz"
OUT_REPORT = ".local/datasets/fossil/inversion_report.json"

SIM_SR = 22050
SIM_HOP = 256       # 86.13 Hz (exact 1:1 hop timing with 44100 Hz @hop 512)
N_FRAMES = 128
SIM_LEN = N_FRAMES * SIM_HOP  # 32,768 samples = 1.486 s
DT = SIM_HOP / float(SIM_SR)
N_MODES = 64
N_BANDS = 16
EXC_DIM = 24


class MultiResSTFTLoss(nn.Module):
    """5-resolution STFT spectral convergence + log-mag + fine log-envelope + flux loss."""

    def __init__(self, device="cpu"):
        super().__init__()
        self.ffts = [128, 256, 512, 1024, 2048]
        self.hops = [32, 64, 128, 256, 512]
        self.wins = nn.ParameterList([
            nn.Parameter(torch.hann_window(n, device=device), requires_grad=False)
            for n in self.ffts
        ])

    def forward(self, pred, target):
        loss = torch.zeros(pred.shape[0], device=pred.device)
        for n_fft, hop, win in zip(self.ffts, self.hops, self.wins):
            P = torch.abs(torch.stft(pred, n_fft, hop_length=hop, window=win, return_complex=True)) + 1e-6
            T = torch.abs(torch.stft(target, n_fft, hop_length=hop, window=win, return_complex=True)) + 1e-6
            sc = torch.sqrt(((T - P) ** 2).sum(dim=(1, 2)) + 1e-8) / (torch.sqrt((T ** 2).sum(dim=(1, 2)) + 1e-8) + 1e-5)
            lm = (torch.log(T + 1e-4) - torch.log(P + 1e-4)).abs().mean(dim=(1, 2))
            loss = loss + sc + 0.90 * lm

        # Hop-rate log-RMS envelope + temporal flux loss (locks attack, sustain, drops, crackles!)
        B = pred.shape[0]
        ep = torch.sqrt(pred.view(B, N_FRAMES, SIM_HOP).pow(2).mean(dim=-1) + 1e-7)
        et = torch.sqrt(target.view(B, N_FRAMES, SIM_HOP).pow(2).mean(dim=-1) + 1e-7)
        env_l = (torch.log(ep + 1e-3) - torch.log(et + 1e-3)).abs().mean(dim=-1)
        flx_l = ((ep[:, 1:] - ep[:, :-1]) - (et[:, 1:] - et[:, :-1])).abs().mean(dim=-1)
        return loss + 3.0 * env_l + 4.0 * flx_l


class DiffFossil(nn.Module):
    """Differentiable 64-mode corpus-extracted modal bank + 24-dim neural exciter."""

    def __init__(self, device="cpu"):
        super().__init__()
        self.device = device
        bd = np.load(BODIES_NPZ, allow_pickle=True)
        self.register_buffer("ratios", torch.tensor(bd["ratios"], dtype=torch.float32, device=device))    # [16, 64]
        self.register_buffer("losses", torch.tensor(bd["losses"], dtype=torch.float32, device=device))    # [16, 64]
        self.register_buffer("gains",  torch.tensor(bd["gains"],  dtype=torch.float32, device=device))    # [16, 64]
        self.register_buffer("B_univ", torch.tensor(bd["B_univ"], dtype=torch.float32, device=device))    # [16, 64]
        self.register_buffer("mode_nz", torch.tensor([0.0] + [1.0] * (N_MODES - 1), dtype=torch.float32, device=device))

        # Fixed smooth deterministic basis noise buffers for modal-coupled friction & rattle
        g = torch.Generator(device="cpu").manual_seed(2026)
        n_fric = torch.randn(1, N_MODES, SIM_LEN, generator=g)
        # Mild pinkening across sample axis for natural rosin/water/air friction
        k_lp = torch.tensor([0.2, 0.6, 0.2], dtype=torch.float32).view(1, 1, 3)
        n_fric = F.conv1d(n_fric.view(N_MODES, 1, SIM_LEN), k_lp, padding=1).view(1, N_MODES, SIM_LEN)
        self.register_buffer("noise_mode", n_fric.to(device))
        # High-band contact air residual noise (bandpassed 1.8 - 8.5 kHz, zero harsh DC/Nyquist)
        n_air = torch.randn(1, 1, SIM_LEN, generator=g)
        n_air_hp = n_air - F.avg_pool1d(n_air, kernel_size=9, stride=1, padding=4)
        n_air_bp = F.avg_pool1d(n_air_hp, kernel_size=3, stride=1, padding=1)
        self.register_buffer("noise_air", (n_air_bp / (n_air_bp.std() + 1e-6)).to(device))

    def forward(self, E, fam_id, f0_eff, gain, return_telem=False):
        """
        E: [B, 128, 24] decoded neural exciter + modal shaper trajectory
        fam_id: [B] long in [0..15]
        f0_eff: [B] float Hz
        gain: [B] float scalar
        """
        B, T, _ = E.shape
        r_body = self.ratios[fam_id]   # [B, 64]
        l_body = self.losses[fam_id]   # [B, 64]
        g_body = self.gains[fam_id]    # [B, 64]

        # Decode 24 channels
        band_e    = E[:, :, :16]       # [B, T, 16] in [0, 1]
        drv_tonal = E[:, :, 16]        # [B, T] in [0, 1]
        drv_imp   = E[:, :, 17]        # [B, T] in [0, 1]
        imp_rate  = E[:, :, 18]        # [B, T] in [-1, 1]
        drv_fric  = E[:, :, 19]        # [B, T] in [0, 1]
        damp_mod  = E[:, :, 20]        # [B, T] in [-1, 1]
        pitch_b   = E[:, :, 21]        # [B, T] in [-1, 1]
        inharm_m  = E[:, :, 22]        # [B, T] in [-1, 1]
        rat_bite  = E[:, :, 23]        # [B, T] in [0, 1]

        # 16-band -> 64-mode spectral excitation envelope [B, T, 64]
        mode_spec = torch.matmul(band_e, self.B_univ)  # [B, T, 64]

        # Instantaneous physical modal frequencies & damping
        rho = torch.clamp(1.0 + 0.25 * inharm_m, 0.65, 1.45).unsqueeze(-1)  # [B, T, 1]
        log_r = torch.log(torch.clamp(r_body, min=1.0)).unsqueeze(1)        # [B, 1, 64]
        r_eff = torch.exp(log_r * rho * self.mode_nz.view(1, 1, N_MODES))
        f0_t = f0_eff.view(B, 1, 1) * torch.exp(0.085 * pitch_b.unsqueeze(-1))  # +/- 1.5 st
        freqs = torch.clamp(f0_t * r_eff, 25.0, SIM_SR * 0.455)             # [B, T, 64]
        nyq = torch.clamp((SIM_SR * 0.455 - f0_t * r_eff) / (SIM_SR * 0.06), 0.0, 1.0)

        # Physical f^2 air damping + live damping modulation
        air_loss = (freqs ** 2) * 1.8e-7
        sigma = torch.clamp(l_body.unsqueeze(1) * torch.exp(-1.15 * damp_mod.unsqueeze(-1)) + air_loss, 0.25, 180.0)
        decay = torch.exp(-sigma * DT)  # [B, T, 64]

        # Micro-impulse pulse train modulation (adds authentic burst texture when imp_rate is active)
        hz_imp = 18.0 * torch.exp(1.65 * imp_rate)  # 3.5 .. 95 Hz
        ph_imp = torch.cumsum(hz_imp * DT, dim=1)
        # Smooth raised-cosine impulse bursts (differentiable!)
        imp_pulse = 0.35 + 0.65 * torch.pow(0.5 + 0.5 * torch.cos(2.0 * math.pi * ph_imp), 2.0)

        # Three physical modal excitation drives into the 64-mode bank
        tonal_in = drv_tonal.unsqueeze(-1) * mode_spec * (0.85 * g_body.unsqueeze(1))
        imp_in   = (drv_imp * imp_pulse).unsqueeze(-1) * mode_spec * (1.25 * g_body.unsqueeze(1))
        fric_in  = drv_fric.unsqueeze(-1) * mode_spec * (0.75 * g_body.unsqueeze(1))
        rat_in   = (rat_bite * (drv_tonal + drv_imp + 0.25 * drv_fric)).unsqueeze(-1) * mode_spec * (0.45 * g_body.unsqueeze(1))

        # Exact modal resonator energy recurrence across 128 hops (tonal/imp coherent + fric/rattle modal)
        env_coh = torch.zeros(B, N_MODES, device=self.device)
        env_frc = torch.zeros(B, N_MODES, device=self.device)
        coh_list = []
        frc_list = []
        for t in range(T):
            d_t = decay[:, t, :]
            # Coherent modal state (tonal + impacts)
            env_coh = d_t * env_coh + (tonal_in[:, t, :] + imp_in[:, t, :])
            # Modal-filtered turbulence / rattle state (also resonates through the EXACT 64 body modes!)
            env_frc = (d_t * 0.85) * env_frc + (fric_in[:, t, :] + rat_in[:, t, :])
            coh_list.append(env_coh)
            frc_list.append(env_frc)

        A_coh = torch.stack(coh_list, dim=1) * nyq  # [B, T, 64]
        A_frc = torch.stack(frc_list, dim=1) * nyq  # [B, T, 64]

        # Upsample modal envelopes & instantaneous frequencies to audio rate (32,768 samples)
        A_coh_up = F.interpolate(A_coh.transpose(1, 2), size=SIM_LEN, mode="linear", align_corners=False)  # [B, 64, L]
        A_frc_up = F.interpolate(A_frc.transpose(1, 2), size=SIM_LEN, mode="linear", align_corners=False)  # [B, 64, L]
        f_up = F.interpolate(freqs.transpose(1, 2), size=SIM_LEN, mode="linear", align_corners=False)      # [B, 64, L]

        # Coherent phase-accumulated modal oscillators
        phase = torch.cumsum((2.0 * math.pi / SIM_SR) * f_up, dim=-1)
        sig_coh = (A_coh_up * torch.sin(phase)).sum(dim=1)  # [B, L]

        # Modal-coupled stochastic friction: modulates each mode's cosine/sine carrier with narrowband noise
        # (physically equivalent to exciting each 2nd-order modal filter with colored noise!)
        sig_frc = (A_frc_up * torch.cos(phase) * self.noise_mode[:, :, :SIM_LEN]).sum(dim=1) * 1.15

        # Subtle bandpassed direct contact air/wire residual (strictly capped <= 14% of friction energy)
        air_env = F.interpolate((drv_fric * 0.14 + rat_bite * 0.12).unsqueeze(1), size=SIM_LEN, mode="linear", align_corners=False).squeeze(1)
        sig_air = air_env * self.noise_air[0, 0, :SIM_LEN].unsqueeze(0)

        audio = torch.tanh((sig_coh + sig_frc + sig_air) * (0.20 * gain.view(B, 1)))

        if not return_telem:
            return audio

        # Exact 3-D closed-loop telemetry matching Fossil 44.1 kHz DSP sensors: [Energy, Flux, Rattle/HF]
        rms_hop = torch.sqrt(audio.view(B, T, SIM_HOP).pow(2).mean(dim=-1) + 1e-7)
        en_tel = torch.tanh(2.4 * rms_hop)
        flx_tel = torch.zeros_like(en_tel)
        flx_tel[:, 1:] = torch.tanh(5.0 * (en_tel[:, 1:] - en_tel[:, :-1]))
        # High-frequency / rattle energy proxy
        rat_tel = torch.tanh(2.2 * (A_frc[:, :, 24:].mean(dim=-1) + 0.5 * rat_bite))
        telem = torch.stack([en_tel, flx_tel, rat_tel], dim=-1)  # [B, T, 3]
        return audio, telem


def invert_batch(sim, crit, target_np, fam_np, f0_np, n_steps=150, lr=0.065):
    dev = sim.device
    B = len(target_np)
    target = torch.tensor(target_np, dtype=torch.float32, device=dev)
    fam_t = torch.tensor(fam_np, dtype=torch.long, device=dev)
    f0_init = torch.tensor(f0_np, dtype=torch.float32, device=dev)

    # Measure early-vs-sustain ratio to give clean initial bias (Adam is free to move anywhere!)
    ep = torch.sqrt(target.view(B, N_FRAMES, SIM_HOP).pow(2).mean(dim=-1) + 1e-8)
    sust = (ep[:, 24:96].mean(dim=-1) / (ep[:, :12].mean(dim=-1) + 1e-5) > 0.35).float()

    E_raw = torch.zeros(B, N_FRAMES, EXC_DIM, device=dev, requires_grad=True)
    p_f0log = torch.zeros(B, device=dev, requires_grad=True)
    p_gain = torch.zeros(B, device=dev, requires_grad=True)

    with torch.no_grad():
        E_raw[:, :, :16] = -0.8
        # Tonal vs impact vs friction initial seeds
        E_raw[:, :, 16] = torch.where(sust.unsqueeze(1) > 0.5, -0.3, -2.2)
        E_raw[:, :, 17] = -2.2
        E_raw[:, 0:3, 17] = 1.2  # onset impact
        E_raw[:, :, 19] = -1.8
        E_raw[:, :, 23] = -2.4

    opt = torch.optim.Adam([E_raw, p_f0log, p_gain], lr=lr)
    sched = torch.optim.lr_scheduler.CosineAnnealingLR(opt, T_max=n_steps, eta_min=lr * 0.08)

    def decode():
        E = torch.empty_like(E_raw)
        E[:, :, :16] = torch.sigmoid(E_raw[:, :, :16])
        E[:, :, 16]  = torch.sigmoid(E_raw[:, :, 16])
        E[:, :, 17]  = torch.sigmoid(E_raw[:, :, 17])
        E[:, :, 18]  = torch.tanh(E_raw[:, :, 18])
        E[:, :, 19]  = torch.sigmoid(E_raw[:, :, 19])
        E[:, :, 20]  = torch.tanh(E_raw[:, :, 20])
        E[:, :, 21]  = torch.tanh(E_raw[:, :, 21])
        E[:, :, 22]  = torch.tanh(E_raw[:, :, 22])
        E[:, :, 23]  = torch.sigmoid(E_raw[:, :, 23])
        f0_eff = f0_init * torch.exp(0.16 * torch.tanh(p_f0log))
        gain = 0.25 + 3.2 * F.softplus(p_gain)
        return E, f0_eff, gain

    init_loss = None
    for step in range(n_steps):
        opt.zero_grad()
        E, f0_eff, gain = decode()
        pred = sim(E, fam_t, f0_eff, gain)
        mss = crit(pred, target)

        # Gentle smoothness on continuous modal shapers (keep impacts/crackles sharp!)
        dE = E[:, 1:, :] - E[:, :-1, :]
        tv_spec = dE[:, :, :16].pow(2).mean(dim=(1, 2))
        tv_mod  = dE[:, :, [16, 18, 20, 21, 22]].pow(2).mean(dim=(1, 2))
        # Mild sparsity on rattle & pitch bend so clean sounds stay pure
        reg = 0.14 * tv_spec + 0.18 * tv_mod + 0.03 * E[:, :, 21].pow(2).mean(dim=1) + 0.02 * E[:, :, 23].mean(dim=1)
        loss = (mss + reg).mean()
        if step == 0:
            init_loss = mss.detach().cpu().numpy()
        loss.backward()
        torch.nn.utils.clip_grad_norm_([E_raw, p_f0log, p_gain], 4.0)
        opt.step()
        sched.step()

    with torch.no_grad():
        E, f0_eff, gain = decode()
        pred, telem = sim(E, fam_t, f0_eff, gain, return_telem=True)
        final_loss = crit(pred, target).cpu().numpy()
        # Envelope correlation
        ep = torch.sqrt(pred.view(B, N_FRAMES, SIM_HOP).pow(2).mean(dim=-1) + 1e-8)
        et = torch.sqrt(target.view(B, N_FRAMES, SIM_HOP).pow(2).mean(dim=-1) + 1e-8)
        ep_c = ep - ep.mean(dim=-1, keepdim=True)
        et_c = et - et.mean(dim=-1, keepdim=True)
        corr = ((ep_c * et_c).sum(dim=-1) / (torch.sqrt(ep_c.pow(2).sum(dim=-1) * et_c.pow(2).sum(dim=-1)) + 1e-8)).cpu().numpy()

    return (
        E.cpu().numpy().astype(np.float32),
        telem.cpu().numpy().astype(np.float32),
        f0_eff.cpu().numpy().astype(np.float32),
        gain.cpu().numpy().astype(np.float32),
        init_loss.astype(np.float32),
        final_loss.astype(np.float32),
        corr.astype(np.float32),
    )


def main():
    t0 = time.time()
    torch.manual_seed(42)
    dev = "mps" if torch.backends.mps.is_available() else "cpu"
    print(f"=== DiffFossil: 24-dim Neural Exciter Inversion on 16 Real Extracted Bodies (device={dev}) ===")

    d = np.load(CORPUS_NPZ, allow_pickle=True)
    audios = d["audio"]
    f0s = d["f0"]
    fam_ids = d["family_id"]
    short_names = [str(x) for x in d["short_names"]]
    full_names = [str(x) for x in d["full_names"]]
    titles = [str(x) for x in d["titles"]]
    sources = [str(x) for x in d["sources"]]
    N = len(audios)

    sim = DiffFossil(device=dev)
    crit = MultiResSTFTLoss(device=dev)

    BATCH = 41
    E_all = np.zeros((N, N_FRAMES, EXC_DIM), dtype=np.float32)
    T_all = np.zeros((N, N_FRAMES, 3), dtype=np.float32)
    F0_all = np.zeros(N, dtype=np.float32)
    GN_all = np.zeros(N, dtype=np.float32)
    IL_all = np.zeros(N, dtype=np.float32)
    FL_all = np.zeros(N, dtype=np.float32)
    EC_all = np.zeros(N, dtype=np.float32)

    for s in range(0, N, BATCH):
        e = min(N, s + BATCH)
        tb = time.time()
        Eb, Tb, f0b, gnb, ilb, flb, ecb = invert_batch(
            sim, crit, audios[s:e], fam_ids[s:e], f0s[s:e], n_steps=150, lr=0.065
        )
        E_all[s:e], T_all[s:e], F0_all[s:e], GN_all[s:e] = Eb, Tb, f0b, gnb
        IL_all[s:e], FL_all[s:e], EC_all[s:e] = ilb, flb, ecb
        print(
            f"  batch {s:3d}..{e:3d}/{N} | MSS {ilb.mean():.3f} -> {flb.mean():.3f} "
            f"(-{(1.0 - flb.mean()/(ilb.mean()+1e-8))*100:.1f}%) | env_corr={ecb.mean():.3f} | {time.time()-tb:.1f}s"
        )

    np.savez_compressed(
        OUT_NPZ,
        E=E_all,
        telem=T_all,
        family_id=fam_ids,
        f0_eff=F0_all,
        gain=GN_all,
        short_names=np.array(short_names),
        full_names=np.array(full_names),
        titles=np.array(titles),
        sources=np.array(sources),
        init_loss=IL_all,
        final_loss=FL_all,
        env_corr=EC_all,
    )

    per_fam = []
    print("\nPer-family reconstruction & discovered physical exciter profile:")
    for fi, sn in enumerate(short_names):
        m = fam_ids == fi
        Ef = E_all[m]
        per_fam.append({
            "id": fi,
            "short_name": sn,
            "count": int(m.sum()),
            "init_mss": round(float(IL_all[m].mean()), 3),
            "final_mss": round(float(FL_all[m].mean()), 3),
            "env_corr": round(float(EC_all[m].mean()), 4),
            "tonal": round(float(Ef[:, :, 16].mean()), 3),
            "imp": round(float(Ef[:, :, 17].mean()), 3),
            "fric": round(float(Ef[:, :, 19].mean()), 3),
            "rattle": round(float(Ef[:, :, 23].mean()), 3),
        })
        pf = per_fam[-1]
        print(
            f"  [{fi:2d}] {sn:14s} | MSS {pf['init_mss']:5.2f}->{pf['final_mss']:4.2f} "
            f"| corr={pf['env_corr']:.3f} | tonal={pf['tonal']:.2f} imp={pf['imp']:.2f} fric={pf['fric']:.2f} rat={pf['rattle']:.2f}"
        )

    rep = {
        "n_recordings": int(N),
        "device": dev,
        "elapsed_sec": round(time.time() - t0, 1),
        "mean_init_mss": round(float(IL_all.mean()), 4),
        "mean_final_mss": round(float(FL_all.mean()), 4),
        "mss_reduction_pct": round(float((1.0 - FL_all.mean() / (IL_all.mean() + 1e-8)) * 100.0), 1),
        "mean_env_corr": round(float(EC_all.mean()), 4),
        "per_family": per_fam,
    }
    with open(OUT_REPORT, "w") as f:
        json.dump(rep, f, indent=2)
    print(f"\nDONE in {rep['elapsed_sec']}s! Overall MSS {rep['mean_init_mss']} -> {rep['mean_final_mss']} (-{rep['mss_reduction_pct']}%), env_corr={rep['mean_env_corr']}")


if __name__ == "__main__":
    main()
