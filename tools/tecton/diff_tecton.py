"""DiffTecton: Differentiable 3-D Finite-Element Modalys Forward Engine in PyTorch.

Exact structural parity with content/instruments/Synths/Tecton/dsp.lisp:
  - Uses Tecton's solved 12 3-D FE & continuum bodies (64 modes x 16 surface points)
    and 5 coupled secondary bodies (32 modes x 8 surface points).
  - Synthesizes 1.486s (64 hops @ 43.07 Hz) directly from Tecton's 8 physical
    gesture controls:
      u[..., 0]: c_morph  (-1..+1)  Body A <-> Body B log-eigenfreq & shape melt
      u[..., 1]: c_hitx   (-1..+1)  3-D FE excitation surface point
      u[..., 2]: c_micx   (-1..+1)  3-D FE pickup surface point
      u[..., 3]: c_rgap   (-1..+1)  one-sided rattle / Body B contact coupling
      u[..., 4]: c_diff   (-1..+1)  Modalys diffraction stretch rho
      u[..., 5]: c_swm    ( 0..+1)  rebounding micro-mallet swarm burst drive
      u[..., 6]: c_srate  (-1..+1)  micro-mallet pulse rate contour (6.8..28.8 Hz)
      u[..., 7]: c_fb     (-1..+1)  finite-width bow / feedback sustain drive
  - Exposes exact Multi-Resolution STFT + envelope + flux loss for end-to-end
    analysis-by-synthesis inverse physics on real open acoustic recordings.
"""

import json
import math
import os
import torch
import torch.nn as nn
import torch.nn.functional as F

D_DIR = "content/instruments/Synths/Tecton/data"
N_FRAMES = 64
SIM_SR = 22050          # 0..11,025 Hz covers all musical modal fundamentals & harmonics
SIM_HOP = 512           # 22050 / 512 = 43.0664 Hz (exact match to 44100 / 1024!)
SIM_LEN = N_FRAMES * SIM_HOP  # 32,768 samples = 1.48608s
HOP_DT = SIM_HOP / float(SIM_SR)


class DiffTecton(nn.Module):
    def __init__(self, data_dir=D_DIR, device="cpu"):
        super().__init__()
        self.device = torch.device(device)
        m = json.load(open(os.path.join(data_dir, "manifest.json")))
        NA, MA, PA = m["n_bodies_a"], m["n_modes_a"], m["n_pts_a"]
        NB, MB, PB = m["n_bodies_b"], m["n_modes_b"], m["n_pts_b"]
        self.NA, self.MA, self.PA = NA, MA, PA
        self.NB, self.MB, self.PB = NB, MB, PB

        ratios_a = torch.tensor(json.load(open(os.path.join(data_dir, "body_ratios.json"))), dtype=torch.float32).view(NA, MA)
        losses_a = torch.tensor(json.load(open(os.path.join(data_dir, "body_losses.json"))), dtype=torch.float32).view(NA, MA)
        shapes_a = torch.tensor(json.load(open(os.path.join(data_dir, "body_shapes.json"))), dtype=torch.float32).view(NA, PA, MA)

        ratios_b = torch.tensor(json.load(open(os.path.join(data_dir, "sec_ratios.json"))), dtype=torch.float32).view(NB, MB)
        losses_b = torch.tensor(json.load(open(os.path.join(data_dir, "sec_losses.json"))), dtype=torch.float32).view(NB, MB)
        shapes_b = torch.tensor(json.load(open(os.path.join(data_dir, "sec_shapes.json"))), dtype=torch.float32).view(NB, PB, MB)

        self.register_buffer("ratios_a", ratios_a)
        self.register_buffer("log_ratios_a", torch.log(torch.clamp(ratios_a, min=1.0)))
        self.register_buffer("losses_a", losses_a)
        self.register_buffer("shapes_a", shapes_a)
        self.register_buffer("mode_nz_a", torch.tensor([0.0] + [1.0] * (MA - 1), dtype=torch.float32))

        self.register_buffer("ratios_b", ratios_b)
        self.register_buffer("losses_b", losses_b)
        self.register_buffer("shapes_b", shapes_b)
        self.register_buffer("sec_mass", torch.tensor([6.0, 3.5, 1.0, 1.0, 1.0], dtype=torch.float32))

        # Fixed deterministic high-frequency modal phases for rattle micro-impacts
        g = torch.Generator().manual_seed(2026)
        self.register_buffer("phi_rand_a", torch.rand(1, 1, MA, generator=g) * (2.0 * math.pi))
        self.register_buffer("phi_rand_b", torch.rand(1, 1, MB, generator=g) * (2.0 * math.pi))
        self.to(self.device)

    def surf_a(self, body_idx, pos01):
        """Differentiable linear interpolation over 16 3-D FE surface points.
        body_idx: [B] long, pos01: [B, T] float in [0, 1] -> [B, T, MA].
        """
        B, T = pos01.shape
        u = torch.clamp(pos01, 0.0, 0.999) * (self.PA - 1)
        i0 = torch.floor(u).long()
        i1 = torch.clamp(i0 + 1, max=self.PA - 1)
        frac = (u - i0.float()).unsqueeze(-1)  # [B, T, 1]
        # Gather shapes_a[body_idx, i0/i1, :]
        b_idx = body_idx.view(B, 1).expand(B, T)
        s0 = self.shapes_a[b_idx, i0]  # [B, T, MA]
        s1 = self.shapes_a[b_idx, i1]  # [B, T, MA]
        return (1.0 - frac) * s0 + frac * s1

    def forward(
        self,
        u_ctrl,         # [B, 64, 8] raw or squashed controls: c0..4,6,7 in [-1,1], c5 in [0,1]
        body_a,         # [B] long
        body_b,         # [B] long
        sec_body,       # [B] long
        f0,             # [B] Hz
        base_morph,     # [B] in [0, 1]
        base_damp,      # [B] in [-1, 1]
        base_spos,      # [B] in [0, 1]
        base_mpos,      # [B] in [0, 1]
        base_sec_ratio, # [B] in [0.15, 3.0]
        mallet_lvl,     # [B] in [0, 1.5]
        mallet_hard,    # [B] in [0, 1]
        bow_base,       # [B] in [0, 1.5]
        rattle_base,    # [B] in [0, 1]
        swarm_base,     # [B] in [0, 1]
        gain,           # [B] > 0
        return_telemetry=False,
    ):
        B, T, _ = u_ctrl.shape
        c_morph = u_ctrl[:, :, 0]
        c_hitx  = u_ctrl[:, :, 1]
        c_micx  = u_ctrl[:, :, 2]
        c_rgap  = u_ctrl[:, :, 3]
        c_diff  = u_ctrl[:, :, 4]
        c_swm   = u_ctrl[:, :, 5]
        c_srate = u_ctrl[:, :, 6]
        c_fb    = u_ctrl[:, :, 7]

        # Exact Tecton DSP parameter mapping (matches tools/tecton/gen_dsp.py!)
        morph = torch.clamp(base_morph.unsqueeze(1) + 0.42 * c_morph, 0.0, 1.0)      # [B, T]
        diff  = torch.clamp(0.38 * c_diff, -0.85, 0.85)                              # [B, T]
        spos  = torch.clamp(base_spos.unsqueeze(1) + 0.35 * c_hitx, 0.02, 0.98)      # [B, T]
        mpos  = torch.clamp(base_mpos.unsqueeze(1) + 0.35 * c_micx, 0.02, 0.98)      # [B, T]
        cplp  = (spos + 0.37) % 0.90 + 0.05

        # Body A eigenfrequencies, losses & 3-D shapes
        lr_a = self.log_ratios_a[body_a].unsqueeze(1)   # [B, 1, MA]
        lr_b = self.log_ratios_a[body_b].unsqueeze(1)
        l_a  = self.losses_a[body_a].unsqueeze(1)
        l_b  = self.losses_a[body_b].unsqueeze(1)

        m_u = morph.unsqueeze(-1)
        log_r_melt = (1.0 - m_u) * lr_a + m_u * lr_b
        rho = torch.clamp(1.0 + 0.85 * diff, 0.18, 2.1).unsqueeze(-1)
        r_eff = torch.exp(log_r_melt * rho * self.mode_nz_a.view(1, 1, self.MA))
        f0_u = f0.view(B, 1, 1)
        freqs_raw_a = f0_u * r_eff
        freqs_a = torch.clamp(freqs_raw_a, 20.0, 0.44 * SIM_SR)
        nyq_a = torch.clamp((0.44 * SIM_SR - freqs_raw_a) / (0.08 * SIM_SR), 0.0, 1.0)

        damp_mul = torch.exp(-2.0 * base_damp).view(B, 1, 1)
        air_loss_a = (freqs_a * freqs_a) * 1.8e-7
        sigma_a = torch.clamp(((1.0 - m_u) * l_a + m_u * l_b) * damp_mul + air_loss_a, 0.08, 260.0)

        phi_hit = ((1.0 - m_u) * self.surf_a(body_a, spos) + m_u * self.surf_a(body_b, spos)) * nyq_a
        phi_mic = ((1.0 - m_u) * self.surf_a(body_a, mpos) + m_u * self.surf_a(body_b, mpos)) * nyq_a
        phi_cpl = ((1.0 - m_u) * self.surf_a(body_a, cplp) + m_u * self.surf_a(body_b, cplp)) * nyq_a

        # Finite-width rosin bow ribbon aperture (exact match to gen_dsp.py!)
        bow_fc = torch.clamp(f0_u * 2.5, 260.0, 1650.0)
        bow_fr = freqs_a / bow_fc
        bow_ap = 1.0 / torch.sqrt(1.0 + bow_fr.pow(4))
        phi_bow = (phi_hit + 0.55 * (1.0 - self.mode_nz_a.view(1, 1, self.MA)) * torch.sign(phi_hit + 1e-6)) * bow_ap * nyq_a

        # Mallet hardness spectral rolloff (soft felt rolls off high modes, hard mallet excites full spectrum)
        mal_fc = (320.0 * torch.exp(mallet_hard * 3.4)).view(B, 1, 1)
        mal_lpf = 1.0 / torch.sqrt(1.0 + (freqs_a / mal_fc).pow(2))

        # Body B (secondary coupled resonator)
        f0_b = torch.clamp(f0 * base_sec_ratio, 18.0, 0.40 * SIM_SR).view(B, 1, 1)
        freqs_raw_b = f0_b * self.ratios_b[sec_body].unsqueeze(1)
        freqs_b = torch.clamp(freqs_raw_b, 18.0, 0.44 * SIM_SR)
        nyq_b = torch.clamp((0.44 * SIM_SR - freqs_raw_b) / (0.08 * SIM_SR), 0.0, 1.0)
        sigma_b = torch.clamp(self.losses_b[sec_body].unsqueeze(1) + (freqs_b * freqs_b) * 1.8e-7, 0.10, 260.0)
        # Fixed coupling & mic points on Body B (0.37 & 0.72 -> indices 2.6 & 5.0)
        phi_b_cpl = (0.4 * self.shapes_b[sec_body, 2] + 0.6 * self.shapes_b[sec_body, 3]).unsqueeze(1) * nyq_b
        phi_b_mic = self.shapes_b[sec_body, 5].unsqueeze(1) * nyq_b

        # Excitation drives at hop rate [B, T]
        sw_amt = torch.clamp(swarm_base.unsqueeze(1) * 0.45 + 0.85 * c_swm, 0.0, 1.0)
        sw_hz  = torch.clamp(14.0 * torch.exp(0.72 * c_srate), 4.0, 48.0)
        # Bow / sustained feedback drive (smooth positive drive)
        bow_drv = torch.clamp(bow_base.unsqueeze(1) * 0.5 + F.softplus(2.2 * c_fb - 0.5) * 0.55, 0.0, 1.5)
        # Rattle coupling intensity (negative c_rgap closes gap -> stronger rattle)
        rat_drv = torch.clamp(rattle_base.unsqueeze(1) * 0.4 + 0.75 * torch.sigmoid(-3.0 * c_rgap), 0.0, 1.2)

        # Hop-rate exact modal amplitude envelope recursion (64 steps — fast & fully differentiable!)
        decay_a = torch.exp(-sigma_a * HOP_DT)  # [B, T, MA]
        decay_b = torch.exp(-sigma_b * HOP_DT)  # [B, T, MB]

        # Resonant admittance weighting for continuous bow/feedback drive
        adm_a = 1.0 / (sigma_a + 1.5)

        e_a_list = []
        e_b_list = []
        rat_f_list = []
        ea = torch.zeros(B, self.MA, device=self.device)
        eb = torch.zeros(B, self.MB, device=self.device)

        # Initial thrown mallet impulse at t=0
        mal_init = mallet_lvl.view(B, 1) * torch.abs(phi_hit[:, 0, :]) * mal_lpf[:, 0, :]

        for t in range(T):
            # Decay existing modal energy
            ea = ea * decay_a[:, t, :]
            eb = eb * decay_b[:, 0, :]

            if t == 0:
                ea = ea + mal_init

            # Swarm micro-mallet burst injection (crisp broadband excitation at hit_x)
            sw_in = (sw_amt[:, t : t + 1] * 0.42) * torch.abs(phi_hit[:, t, :]) * (0.35 + 0.65 * mal_lpf[:, t, :])
            # Bow / feedback continuous resonant drive through finite-width bow aperture
            bow_in = (bow_drv[:, t : t + 1] * 0.28) * torch.abs(phi_bow[:, t, :]) * adm_a[:, t, :] * 3.0
            ea = ea + sw_in + bow_in

            # Coupled Body B excitation via bridge + one-sided rattle contact force
            a_cpl_en = torch.sqrt(torch.mean((ea * phi_cpl[:, t, :]).pow(2), dim=-1, keepdim=True) + 1e-8)
            rat_contact = rat_drv[:, t : t + 1] * a_cpl_en
            eb = eb + (rat_contact * 1.45) * torch.abs(phi_b_cpl[:, 0, :])

            # Soft physical energy cap (matches nonlinear contact saturation)
            ea = 2.5 * torch.tanh(ea / 2.5)
            eb = 2.5 * torch.tanh(eb / 2.5)

            e_a_list.append(ea)
            e_b_list.append(eb)
            rat_f_list.append(rat_contact.squeeze(-1))

        E_A = torch.stack(e_a_list, dim=1)       # [B, T, MA]
        E_B = torch.stack(e_b_list, dim=1)       # [B, T, MB]
        rat_hop = torch.stack(rat_f_list, dim=1) # [B, T]

        # Fine temporal modulation inside each hop for swarm micro-mallet pulse rate `sw_hz(t)`!
        # Upsample sw_hz & sw_amt to audio rate [B, SIM_LEN]
        sw_hz_a = F.interpolate(sw_hz.unsqueeze(1), size=SIM_LEN, mode="linear", align_corners=False).squeeze(1)
        sw_amt_a = F.interpolate(sw_amt.unsqueeze(1), size=SIM_LEN, mode="linear", align_corners=False).squeeze(1)
        sw_ph = torch.cumsum(2.0 * math.pi * sw_hz_a / float(SIM_SR), dim=-1)
        # Sharp raised-cosine rhythmic micro-mallet envelope (0.25..1.0) when swarm is active!
        sw_pulse = 1.0 - 0.65 * sw_amt_a * (1.0 - (0.5 * (1.0 + torch.cos(sw_ph))).pow(3))

        # Synthesize audio-rate waveform for Body A (64 modes) + Body B (32 modes)
        # Upsample amplitudes [B, MA, T] -> [B, MA, SIM_LEN]
        amp_a = F.interpolate((E_A * phi_mic).transpose(1, 2), size=SIM_LEN, mode="linear", align_corners=False)  # [B, MA, L]
        frq_a = F.interpolate(freqs_a.transpose(1, 2), size=SIM_LEN, mode="linear", align_corners=False)          # [B, MA, L]
        ph_a = torch.cumsum(2.0 * math.pi * frq_a / float(SIM_SR), dim=-1) + self.phi_rand_a.transpose(1, 2)
        sig_a = torch.sum(amp_a * torch.sin(ph_a), dim=1) * sw_pulse  # [B, L]

        amp_b = F.interpolate((E_B * phi_b_mic).transpose(1, 2), size=SIM_LEN, mode="linear", align_corners=False)
        frq_b = freqs_b.transpose(1, 2).expand(B, self.MB, SIM_LEN)
        ph_b = torch.cumsum(2.0 * math.pi * frq_b / float(SIM_SR), dim=-1) + self.phi_rand_b.transpose(1, 2)
        sig_b = torch.sum(amp_b * torch.sin(ph_b), dim=1)

        # Normalize & apply gentle output saturation matching Tecton's output stage
        raw = (sig_a + 0.55 * sig_b) * gain.view(B, 1)
        audio = 1.15 * torch.tanh(0.85 * raw)

        if not return_telemetry:
            return audio

        # Compute exact closed-loop telemetry [B, T, 3] = [Energy A, Rattle F, Flux] matching dsp.lisp!
        audio_frames = audio.view(B, T, SIM_HOP)
        rms_t = torch.sqrt(torch.mean(audio_frames.pow(2), dim=-1) + 1e-8)
        en_t = torch.tanh(2.4 * rms_t)
        # Slow envelope (tau ~ 140 ms ~ 6 hops) for spectral/energy flux
        slow = torch.zeros_like(en_t)
        s_cur = en_t[:, 0]
        alpha_s = 1.0 - math.exp(-HOP_DT / 0.14)
        for t in range(T):
            s_cur = s_cur + alpha_s * (en_t[:, t] - s_cur)
            slow[:, t] = s_cur
        flx_t = torch.tanh(5.0 * (en_t - slow))
        rat_t = torch.tanh(3.5 * rat_hop)
        telem = torch.stack([en_t, rat_t, flx_t], dim=-1)
        return audio, telem


class MultiResSTFTLoss(nn.Module):
    """Multi-resolution STFT loss (spectral convergence + log-magnitude + RMS envelope + flux)."""

    def __init__(self, ffts=(128, 256, 512, 1024, 2048), device="cpu"):
        super().__init__()
        self.ffts = ffts
        self.device = torch.device(device)
        for n in ffts:
            self.register_buffer(f"win_{n}", torch.hann_window(n))
        self.to(self.device)

    def forward(self, pred, target):
        # pred, target: [B, L]
        loss_sc = 0.0
        loss_log = 0.0
        for n in self.ffts:
            hop = n // 4
            win = getattr(self, f"win_{n}")
            sp = torch.stft(pred, n_fft=n, hop_length=hop, win_length=n, window=win, return_complex=True)
            st = torch.stft(target, n_fft=n, hop_length=hop, win_length=n, window=win, return_complex=True)
            mp = torch.sqrt(sp.real.pow(2) + sp.imag.pow(2) + 1e-7)
            mt = torch.sqrt(st.real.pow(2) + st.imag.pow(2) + 1e-7)
            # Spectral convergence
            sc = torch.norm(mt - mp, p="fro", dim=(-2, -1)) / (torch.norm(mt, p="fro", dim=(-2, -1)) + 1e-5)
            # Log-magnitude L1
            lm = F.l1_loss(torch.log(mp + 1e-5), torch.log(mt + 1e-5), reduction="none").mean(dim=(-2, -1))
            loss_sc = loss_sc + sc
            loss_log = loss_log + lm
        loss_stft = (loss_sc + loss_log) / float(len(self.ffts))

        # Hop-rate RMS envelope + temporal flux loss (critical for percussive rebounds & swells!)
        B = pred.shape[0]
        ep = torch.sqrt(pred.view(B, N_FRAMES, SIM_HOP).pow(2).mean(dim=-1) + 1e-7)
        et = torch.sqrt(target.view(B, N_FRAMES, SIM_HOP).pow(2).mean(dim=-1) + 1e-7)
        loss_env = F.l1_loss(torch.log(ep + 1e-4), torch.log(et + 1e-4), reduction="none").mean(dim=-1)
        dp = ep[:, 1:] - ep[:, :-1]
        dt = et[:, 1:] - et[:, :-1]
        loss_flx = F.l1_loss(dp, dt, reduction="none").mean(dim=-1) * 4.0

        return loss_stft + 0.6 * loss_env + 0.5 * loss_flx


if __name__ == "__main__":
    import time
    dev = "mps" if torch.backends.mps.is_available() else "cpu"
    print(f"Testing DiffTecton on device={dev}")
    sim = DiffTecton(device=dev)
    crit = MultiResSTFTLoss(device=dev)
    B = 8
    u = torch.zeros(B, N_FRAMES, 8, device=dev, requires_grad=True)
    ba = torch.arange(B, device=dev) % 12
    bb = (ba + 3) % 12
    sb = torch.arange(B, device=dev) % 5
    f0 = torch.full((B,), 220.0, device=dev)
    z05 = torch.full((B,), 0.5, device=dev)
    z00 = torch.zeros(B, device=dev)
    z10 = torch.ones(B, device=dev)
    target = torch.randn(B, SIM_LEN, device=dev) * 0.1
    t0 = time.time()
    aud, tel = sim(u, ba, bb, sb, f0, z00, z00, z05, z05, z05, z10, z05, z00, z05, z05, z10, return_telemetry=True)
    loss = crit(aud, target).mean()
    loss.backward()
    dt = time.time() - t0
    print(f"Forward+Backward B={B}: {dt*1000:.1f} ms | loss={loss.item():.4f} | grad_norm={u.grad.norm().item():.4f} | telem={tuple(tel.shape)}")
