#!/usr/bin/env python3
"""
Train Mnemosyne v2: 3-Layer FiLM-Conditioned Causal Autoregressive Acoustic Transformer
with StreamingLLM Attention Sinks (S=4) + Rolling KV Cache (W=44, T=48), RoPE, RMSNorm,
and SwiGLU across 34 instruments (TinySOL + Omnisphere + Fairlight CMI) on Apple MPS.

Exact mathematical parity with DGenLisp runtime primitives:
  - rms-norm (eps = 1e-5) + per-layer FiLM conditioning (1 + gamma) * norm + beta
  - rope (half-split rotate_half, base = 10000.0)
  - kv-cache-update (@sinks 4, T = 48)
  - sdpa (4 heads, head_dim = 24)
  - silu SwiGLU FFN (d_model = 96, d_ff = 192)

Key v2 training upgrades:
  1. Per-layer FiLM conditioning from a 32-dim learned instrument/performance embedding
     so every attention head and FFN block stays locked to the target instrument's exact
     acoustic identity (eliminates v1's instrument collapse!).
  2. Perceptually balanced multi-component loss:
     - Log-magnitude L1+L2 + Linear-amplitude spectral shape loss (preserves formants!)
     - 3.5x onset-transient weighting on frames 0..15 (first 93 ms)
     - High-priority residual noise loss (1.4x) + physical parameter loss (inharmonicity,
       ensemble spread, grit, micro-pitch)
     - Temporal delta loss for crisp attacks, vibrato, and natural decay slopes
  3. Scheduled sampling (2-pass autoregressive self-feeding + prev-token jitter) so live
     open-loop KV-cache rollouts never drift off-manifold.
  4. Physically realistic velocity-tilt augmentation for single-velocity Omnisphere &
     Fairlight samples so MIDI velocity responds expressively across all 34 instruments.
"""

import argparse
import json
import math
import os
import time

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

SR = 44100
HOP = 256
N_HARMS = 48
N_BANDS = 16
TOKEN_DIM = N_HARMS + N_BANDS + 4  # 68: 48 harm + 16 noise + pitch_dev + inharm_u + spread + grit
N_INST = 34
COND_DIM = N_INST + 9  # 43: 34 inst + 9 performance scalars
COND_EMB_DIM = 32

D_MODEL = 96
N_HEADS = 4
HEAD_DIM = 24
D_FF = 192
N_LAYERS = 3
CACHE_LEN = 48
N_SINKS = 4
WINDOW_LEN = CACHE_LEN - N_SINKS  # 44
ROPE_BASE = 10000.0

LOG_EPS = 1e-5
LOG_BIAS = 6.0
LOG_SCALE = 5.0
SILENCE_VAL = (math.log(LOG_EPS) + LOG_BIAS) / LOG_SCALE  # -1.10258509...
PITCH_DEV_MAX = 0.8


def amp_to_neural(amp: np.ndarray) -> np.ndarray:
    return (np.log(np.clip(amp, 0.0, 2.5) + LOG_EPS) + LOG_BIAS) / LOG_SCALE


def neural_to_amp_torch(u: torch.Tensor) -> torch.Tensor:
    return torch.clamp(torch.exp(torch.clamp(u, -1.3, 1.3) * LOG_SCALE - LOG_BIAS) - LOG_EPS, min=0.0)


def neural_to_amp_np(u: np.ndarray) -> np.ndarray:
    return np.maximum(0.0, np.exp(np.clip(u, -1.3, 1.3) * LOG_SCALE - LOG_BIAS) - LOG_EPS)


def build_streaming_mask(seq_len: int, device: torch.device) -> torch.Tensor:
    """Exact StreamingLLM attention mask matching DGenLisp kv-cache-update(T=48, S=4)."""
    t = torch.arange(seq_len, device=device)[:, None]
    j = torch.arange(seq_len, device=device)[None, :]
    allowed = (j <= t) & ((j < N_SINKS) | ((t - j) < WINDOW_LEN))
    bias = torch.where(allowed, torch.zeros(1, device=device), torch.full((1,), -1e9, device=device))
    return bias.view(1, 1, seq_len, seq_len)


def apply_rope(x: torch.Tensor, pos: torch.Tensor, base: float = ROPE_BASE) -> torch.Tensor:
    """Half-split RoPE matching DGenLazy.rope exactly: x [B, H, T, Dh], pos [T] or [B, T]."""
    dh = x.shape[-1]
    half = dh // 2
    idx = torch.arange(half, device=x.device, dtype=x.dtype)
    inv_freq = base ** (-2.0 * idx / dh)
    if pos.ndim == 1:
        angles = (pos[:, None] * inv_freq[None, :])[None, None, :, :]
    else:
        angles = pos[:, None, :, None] * inv_freq[None, None, None, :]
    c = torch.cos(angles)
    s = torch.sin(angles)
    x1 = x[..., :half]
    x2 = x[..., half:]
    return torch.cat([x1 * c - x2 * s, x2 * c + x1 * s], dim=-1)


class RMSNorm(nn.Module):
    def __init__(self, dim: int, eps: float = 1e-5):
        super().__init__()
        self.eps = eps
        self.weight = nn.Parameter(torch.ones(dim))

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        inv_rms = torch.rsqrt(x.pow(2).mean(dim=-1, keepdim=True) + self.eps)
        return x * inv_rms * self.weight


class FiLMTransformerBlock(nn.Module):
    def __init__(self, d_model: int, n_heads: int, d_ff: int, cond_emb_dim: int):
        super().__init__()
        self.d_model = d_model
        self.n_heads = n_heads
        self.head_dim = d_model // n_heads
        self.ln1 = RMSNorm(d_model)
        self.w_film1 = nn.Linear(cond_emb_dim, 2 * d_model, bias=False)
        self.wq = nn.Linear(d_model, d_model, bias=False)
        self.wk = nn.Linear(d_model, d_model, bias=False)
        self.wv = nn.Linear(d_model, d_model, bias=False)
        self.wo = nn.Linear(d_model, d_model, bias=False)
        self.ln2 = RMSNorm(d_model)
        self.w_film2 = nn.Linear(cond_emb_dim, 2 * d_model, bias=False)
        self.w_gate = nn.Linear(d_model, d_ff, bias=False)
        self.w_up = nn.Linear(d_model, d_ff, bias=False)
        self.w_down = nn.Linear(d_ff, d_model, bias=False)

    def forward(self, x: torch.Tensor, c_emb: torch.Tensor, pos: torch.Tensor, attn_mask: torch.Tensor) -> torch.Tensor:
        B, T, D = x.shape
        f1 = self.w_film1(c_emb)
        g1, b1 = f1[..., :D], f1[..., D:]
        h = self.ln1(x) * (1.0 + g1) + b1

        q = self.wq(h).view(B, T, self.n_heads, self.head_dim).transpose(1, 2)
        k = self.wk(h).view(B, T, self.n_heads, self.head_dim).transpose(1, 2)
        v = self.wv(h).view(B, T, self.n_heads, self.head_dim).transpose(1, 2)
        q = apply_rope(q, pos)
        k = apply_rope(k, pos)

        scores = torch.matmul(q, k.transpose(-2, -1)) / math.sqrt(self.head_dim)
        scores = scores + attn_mask
        weights = F.softmax(scores, dim=-1)
        attn_out = torch.matmul(weights, v).transpose(1, 2).contiguous().view(B, T, D)
        x = x + self.wo(attn_out)

        f2 = self.w_film2(c_emb)
        g2, b2 = f2[..., :D], f2[..., D:]
        h2 = self.ln2(x) * (1.0 + g2) + b2
        ffn = self.w_down(F.silu(self.w_gate(h2)) * self.w_up(h2))
        return x + ffn

    @torch.no_grad()
    def step_kv(
        self,
        x: torch.Tensor,          # [B, 1, D]
        c_emb: torch.Tensor,      # [B, 1, C]
        pos: float,
        step_idx: int,
        k_cache: torch.Tensor,    # [B, H, CACHE_LEN, Dh]
        v_cache: torch.Tensor,    # [B, H, CACHE_LEN, Dh]
        valid_mask: torch.Tensor, # [B, 1, 1, CACHE_LEN]
        write_en: bool = True,
        temp: float = 1.0,
    ):
        B, _, D = x.shape
        f1 = self.w_film1(c_emb)
        g1, b1 = f1[..., :D], f1[..., D:]
        h = self.ln1(x) * (1.0 + g1) + b1

        q = self.wq(h).view(B, 1, self.n_heads, self.head_dim).transpose(1, 2)
        k_new = self.wk(h).view(B, 1, self.n_heads, self.head_dim).transpose(1, 2)
        v_new = self.wv(h).view(B, 1, self.n_heads, self.head_dim).transpose(1, 2)
        pos_t = torch.tensor([pos], device=x.device, dtype=x.dtype)
        q = apply_rope(q, pos_t)
        k_new = apply_rope(k_new, pos_t)

        if write_en:
            slot = step_idx if step_idx < N_SINKS else N_SINKS + ((step_idx - N_SINKS) % WINDOW_LEN)
            k_cache[:, :, slot : slot + 1, :] = k_new
            v_cache[:, :, slot : slot + 1, :] = v_new

        scores = torch.matmul(q, k_cache.transpose(-2, -1)) / (math.sqrt(self.head_dim) * max(temp, 0.05))
        scores = scores + valid_mask
        weights = F.softmax(scores, dim=-1)
        attn_out = torch.matmul(weights, v_cache).transpose(1, 2).contiguous().view(B, 1, D)
        x = x + self.wo(attn_out)

        f2 = self.w_film2(c_emb)
        g2, b2 = f2[..., :D], f2[..., D:]
        h2 = self.ln2(x) * (1.0 + g2) + b2
        ffn = self.w_down(F.silu(self.w_gate(h2)) * self.w_up(h2))
        return x + ffn, weights


class MnemosyneV2Transformer(nn.Module):
    def __init__(self):
        super().__init__()
        self.w_c1 = nn.Linear(COND_DIM, COND_EMB_DIM, bias=True)
        self.w_prev = nn.Linear(TOKEN_DIM, D_MODEL, bias=False)
        self.w_cin = nn.Linear(COND_EMB_DIM, D_MODEL, bias=True)
        self.layers = nn.ModuleList([
            FiLMTransformerBlock(D_MODEL, N_HEADS, D_FF, COND_EMB_DIM) for _ in range(N_LAYERS)
        ])
        self.ln_f = RMSNorm(D_MODEL)
        self.w_out = nn.Linear(D_MODEL, TOKEN_DIM, bias=True)
        self._init_weights()

    def _init_weights(self):
        for m in self.modules():
            if isinstance(m, nn.Linear):
                nn.init.normal_(m.weight, mean=0.0, std=0.035)
                if m.bias is not None:
                    nn.init.zeros_(m.bias)
        # Initialize FiLM projections small so layers start near identity RMSNorm
        for layer in self.layers:
            nn.init.normal_(layer.w_film1.weight, mean=0.0, std=0.015)
            nn.init.normal_(layer.w_film2.weight, mean=0.0, std=0.015)
        with torch.no_grad():
            self.w_out.bias[:64].fill_(-0.7)
            self.w_out.bias[64] = 0.0
            self.w_out.bias[65:68].fill_(-1.5)  # start near low inharm/spread/grit

    def squash_output(self, raw: torch.Tensor) -> torch.Tensor:
        spec = 1.3 * torch.tanh(raw[..., :64] / 1.3)
        pdev = PITCH_DEV_MAX * torch.tanh(raw[..., 64:65])
        phys = torch.sigmoid(raw[..., 65:68])
        return torch.cat([spec, pdev, phys], dim=-1)

    def forward(self, prev_tok: torch.Tensor, cond: torch.Tensor, pos: torch.Tensor, attn_mask: torch.Tensor) -> torch.Tensor:
        c_emb = F.silu(self.w_c1(cond))
        x = self.w_prev(prev_tok) + self.w_cin(c_emb)
        for layer in self.layers:
            x = layer(x, c_emb, pos, attn_mask)
        return self.squash_output(self.w_out(self.ln_f(x)))

    @torch.no_grad()
    def generate_note_kv(
        self,
        inst_vec: torch.Tensor,
        midi: float,
        velocity: float,
        n_steps: int,
        gate_steps: int = None,
        freeze_at: int = None,
        temp: float = 1.0,
    ):
        device = next(self.parameters()).device
        if gate_steps is None:
            gate_steps = n_steps
        k_caches = [torch.zeros(1, N_HEADS, CACHE_LEN, HEAD_DIM, device=device) for _ in range(N_LAYERS)]
        v_caches = [torch.zeros(1, N_HEADS, CACHE_LEN, HEAD_DIM, device=device) for _ in range(N_LAYERS)]
        valid = torch.zeros(1, 1, 1, CACHE_LEN, device=device)

        prev = torch.full((1, 1, TOKEN_DIM), SILENCE_VAL, device=device)
        prev[..., 64:] = 0.0
        inst_vec = inst_vec.to(device).view(1, 1, N_INST)
        pitch_norm = (midi - 60.0) / 24.0
        dt = HOP / SR

        preds = []
        attn_trace = []
        cache_step = 0
        for t in range(n_steps):
            age = t * dt
            gate = 1.0 if t < gate_steps else 0.0
            is_onset = 1.0 if t == 0 else 0.0
            scalars = torch.tensor(
                [[[
                    pitch_norm,
                    velocity,
                    gate,
                    is_onset,
                    1.0 - math.exp(-age / 0.035),
                    1.0 - math.exp(-age / 0.20),
                    1.0 - math.exp(-age / 1.00),
                    math.sin(2.0 * math.pi * age * 5.5),
                    math.cos(2.0 * math.pi * age * 5.5),
                ]]],
                device=device,
            )
            cond = torch.cat([inst_vec, scalars], dim=-1)
            c_emb = F.silu(self.w_c1(cond))
            write_en = (freeze_at is None) or (t < freeze_at)
            if write_en:
                slot = cache_step if cache_step < N_SINKS else N_SINKS + ((cache_step - N_SINKS) % WINDOW_LEN)
                valid[:, :, :, slot] = 1.0
            valid_bias = (1.0 - valid) * (-1e9)

            x = self.w_prev(prev) + self.w_cin(c_emb)
            last_w = None
            for l_idx, layer in enumerate(self.layers):
                x, w = layer.step_kv(
                    x, c_emb, pos=float(t), step_idx=cache_step,
                    k_cache=k_caches[l_idx], v_cache=v_caches[l_idx],
                    valid_mask=valid_bias, write_en=write_en, temp=temp,
                )
                last_w = w
            if write_en:
                cache_step += 1
            out = self.squash_output(self.w_out(self.ln_f(x)))
            preds.append(out[0, 0].cpu().numpy())
            attn_trace.append(last_w[0, :, 0, :].cpu().numpy())
            prev = out
        return np.stack(preds, axis=0), np.stack(attn_trace, axis=0)


class MnemosyneV2Dataset:
    def __init__(self, npz_path: str, seq_len: int = 112):
        d = np.load(npz_path)
        self.offsets = d["offsets"]
        self.inst_ids = d["inst_ids"]
        self.corpus_ids = d["corpus_ids"]
        self.midis = d["midis"]
        self.vels = d["vels"]
        self.seq_len = seq_len

        self.harm_amps = d["harm_amps"].astype(np.float32)
        self.noise_envs = d["noise_envs"].astype(np.float32)
        self.pitch_dev = np.clip(d["pitch_dev"], -PITCH_DEV_MAX, PITCH_DEV_MAX).astype(np.float32)
        self.inharm_u = np.clip(d["inharm_u"], 0.0, 1.0).astype(np.float32)
        self.spread = np.clip(d["spread"], 0.0, 1.0).astype(np.float32)
        self.grit = np.clip(d["grit"], 0.0, 1.0).astype(np.float32)

        self.by_inst = [np.where(self.inst_ids == i)[0] for i in range(N_INST)]
        self.valid_insts = [i for i in range(N_INST) if len(self.by_inst[i]) > 0]
        self.dt = HOP / SR
        self.sil_tok = np.full((TOKEN_DIM,), SILENCE_VAL, dtype=np.float32)
        self.sil_tok[64:] = 0.0
        self.k_vec = np.arange(1, N_HARMS + 1, dtype=np.float32)

    def sample_batch(self, batch_size: int, rng: np.random.Generator, device: torch.device):
        T = self.seq_len
        prev_b = np.zeros((batch_size, T, TOKEN_DIM), dtype=np.float32)
        targ_b = np.zeros((batch_size, T, TOKEN_DIM), dtype=np.float32)
        cond_b = np.zeros((batch_size, T, COND_DIM), dtype=np.float32)
        nyq_mask_b = np.ones((batch_size, T, N_HARMS), dtype=np.float32)
        valid_len_b = np.ones((batch_size, T), dtype=np.float32)
        onset_w_b = np.ones((batch_size, T), dtype=np.float32)

        # Balanced sampling across all 34 instruments!
        chosen_insts = rng.choice(self.valid_insts, size=batch_size, replace=True)

        for b in range(batch_size):
            inst = int(chosen_insts[b])
            pool = self.by_inst[inst]
            note_idx = int(pool[rng.integers(0, len(pool))])
            s0 = int(self.offsets[note_idx])
            s1 = int(self.offsets[note_idx + 1])
            n_f = s1 - s0
            midi = float(self.midis[note_idx])
            vel = float(self.vels[note_idx])
            corpus = int(self.corpus_ids[note_idx])

            # Gather raw slice (with mild velocity-tilt augmentation for single-velocity Omnisphere/Fairlight!)
            h_raw = self.harm_amps[s0:s1].copy()
            n_raw = self.noise_envs[s0:s1].copy()
            p_raw = self.pitch_dev[s0:s1]
            in_raw = self.inharm_u[s0:s1]
            sp_raw = self.spread[s0:s1]
            gr_raw = self.grit[s0:s1]

            if corpus != 0 and rng.random() < 0.70:
                # Continuous MIDI velocity expressiveness for Omnisphere & Fairlight:
                # softer notes attenuate amplitude AND tilt higher harmonics gently darker
                vel_aug = float(rng.uniform(0.32, 1.00))
                scale = (vel_aug / vel) ** 0.85
                tilt = self.k_vec ** (-0.28 * max(0.0, 0.85 - vel_aug))
                h_raw *= scale * tilt[None, :]
                n_raw *= scale * (0.7 + 0.3 * vel_aug)
                vel = vel_aug

            # Gentle pitch-context jitter (±1.5 semitones) on small Fairlight/Omnisphere pools
            # helps smooth interpolation across notes without distorting harmonic formants!
            midi_cond = midi
            if len(pool) < 25 and rng.random() < 0.45:
                midi_cond = midi + float(rng.uniform(-1.5, 1.5))

            f0 = 440.0 * (2.0 ** ((midi - 69.0) / 12.0))

            tok_note = np.empty((n_f, TOKEN_DIM), dtype=np.float32)
            tok_note[:, :N_HARMS] = amp_to_neural(h_raw)
            tok_note[:, N_HARMS:64] = amp_to_neural(n_raw)
            tok_note[:, 64] = p_raw
            tok_note[:, 65] = in_raw
            tok_note[:, 66] = sp_raw
            tok_note[:, 67] = gr_raw

            seq = np.tile(self.sil_tok, (T, 1))
            ages = np.arange(T, dtype=np.float32) * self.dt
            is_onset = np.zeros(T, dtype=np.float32)
            is_onset[0] = 1.0

            if n_f > T + 12 and rng.random() < 0.25:
                # StreamingLLM sink + mid-sustain slice (teaches infinite sustain with pinned Attack Sinks!)
                max_start = n_f - (T - N_SINKS)
                start_k = int(rng.integers(N_SINKS, max(N_SINKS + 1, max_start)))
                seq[:N_SINKS] = tok_note[:N_SINKS]
                seq[N_SINKS:] = tok_note[start_k : start_k + (T - N_SINKS)]
                ages[:N_SINKS] = np.arange(N_SINKS, dtype=np.float32) * self.dt
                ages[N_SINKS:] = (start_k + np.arange(T - N_SINKS, dtype=np.float32)) * self.dt
                copy_len = T
            else:
                copy_len = min(n_f, T)
                seq[:copy_len] = tok_note[:copy_len]
                if copy_len < T:
                    # Keep supervising natural decay-to-silence (critical for plucks/pizzicato/bells!)
                    valid_len_b[b, copy_len:] = 0.40
                    # Keep phys parameters steady during tail silence so they don't snap
                    seq[copy_len:, 65:68] = tok_note[copy_len - 1, 65:68]

            # Boost attack-transient loss weight on frames 0..15 (first 93 ms)!
            onset_w_b[b, :16] = np.linspace(3.5, 1.0, 16, dtype=np.float32)

            targ_b[b] = seq
            prev_b[b, 0] = self.sil_tok
            prev_b[b, 1:] = seq[:-1]

            cond_b[b, :, inst] = 1.0
            cond_b[b, :, N_INST + 0] = (midi_cond - 60.0) / 24.0
            cond_b[b, :, N_INST + 1] = vel
            gate_arr = np.ones(T, dtype=np.float32)
            # Only drop gate on sustained instruments when clip ended early; plucks naturally decay with gate=1!
            if copy_len < T and n_f > 90:
                gate_arr[copy_len:] = 0.0
            cond_b[b, :, N_INST + 2] = gate_arr
            cond_b[b, :, N_INST + 3] = is_onset
            cond_b[b, :, N_INST + 4] = 1.0 - np.exp(-ages / 0.035)
            cond_b[b, :, N_INST + 5] = 1.0 - np.exp(-ages / 0.20)
            cond_b[b, :, N_INST + 6] = 1.0 - np.exp(-ages / 1.00)
            cond_b[b, :, N_INST + 7] = np.sin(2.0 * math.pi * ages * 5.5)
            cond_b[b, :, N_INST + 8] = np.cos(2.0 * math.pi * ages * 5.5)

            sub_nyq = (self.k_vec * f0 < 0.45 * SR).astype(np.float32)
            nyq_mask_b[b] = 0.20 + 0.80 * sub_nyq[None, :]

        return (
            torch.from_numpy(prev_b).to(device),
            torch.from_numpy(targ_b).to(device),
            torch.from_numpy(cond_b).to(device),
            torch.from_numpy(nyq_mask_b).to(device),
            torch.from_numpy(valid_len_b).to(device),
            torch.from_numpy(onset_w_b).to(device),
        )


def compute_loss(pred, targ, nyq_mask, valid_w, onset_w):
    w_time = (valid_w * onset_w)[..., None]  # [B, T, 1]

    # 1. Harmonic log-magnitude loss (L1 + L2)
    h_err = pred[..., :N_HARMS] - targ[..., :N_HARMS]
    h_log_loss = ((h_err.abs() + 0.5 * h_err.pow(2)) * nyq_mask * w_time).mean()

    # 2. Linear-amplitude spectral shape loss (prevents loud dominant formants from averaging out!)
    h_lin_pred = neural_to_amp_torch(pred[..., :N_HARMS])
    h_lin_targ = neural_to_amp_torch(targ[..., :N_HARMS])
    h_lin_loss = ((h_lin_pred - h_lin_targ).abs() * nyq_mask * w_time).mean() * 14.0

    # 3. Noise 16-band log-magnitude + linear transient loss (keeps rosin, chiff, pluck, Fairlight grit!)
    n_err = pred[..., N_HARMS:64] - targ[..., N_HARMS:64]
    n_log_loss = ((n_err.abs() + 0.5 * n_err.pow(2)) * w_time).mean()
    n_lin_pred = neural_to_amp_torch(pred[..., N_HARMS:64])
    n_lin_targ = neural_to_amp_torch(targ[..., N_HARMS:64])
    n_lin_loss = ((n_lin_pred - n_lin_targ).abs() * w_time).mean() * 12.0

    # 4. Micro-pitch deviation loss (active frames)
    active = (targ[..., :8].max(dim=-1).values > -0.80).float() * valid_w
    p_loss = ((pred[..., 64] - targ[..., 64]).abs() * active).sum() / (active.sum() + 1.0)

    # 5. Physical parameters loss (inharmonicity_u, spread, grit)
    phys_err = pred[..., 65:68] - targ[..., 65:68]
    phys_loss = ((phys_err.abs() + phys_err.pow(2)) * valid_w[..., None]).mean()

    # 6. Temporal delta loss (keeps attacks crisp, vibrato alive, and pluck decays accurate!)
    d_pred = pred[:, 1:, :64] - pred[:, :-1, :64]
    d_targ = targ[:, 1:, :64] - targ[:, :-1, :64]
    d_loss = ((d_pred - d_targ).abs() * onset_w[:, 1:, None]).mean()

    total = (
        h_log_loss
        + 0.85 * h_lin_loss
        + 1.15 * n_log_loss
        + 0.70 * n_lin_loss
        + 0.35 * p_loss
        + 0.90 * phys_loss
        + 0.50 * d_loss
    )
    return total, (
        float(h_log_loss),
        float(h_lin_loss),
        float(n_log_loss),
        float(phys_loss),
        float(d_loss),
    )


def save_json_tensor(path: str, arr: np.ndarray):
    arr = np.ascontiguousarray(arr, dtype=np.float32)
    flat = [round(float(v), 6) for v in arr.ravel()]
    with open(path, "w") as f:
        json.dump({"shape": list(arr.shape), "data": flat}, f, separators=(",", ":"))


def export_weights(model: MnemosyneV2Transformer, out_dir: str):
    """Export all weights in DGenLisp row-major y = x @ W + b convention."""
    w_dir = os.path.join(out_dir, "weights")
    os.makedirs(w_dir, exist_ok=True)
    # Remove any stale v1 weight files that don't belong to v2
    for stale in ("w_cond.json",):
        sp = os.path.join(w_dir, stale)
        if os.path.exists(sp):
            os.remove(sp)

    save_json_tensor(os.path.join(w_dir, "w_c1.json"), model.w_c1.weight.detach().cpu().numpy().T)
    save_json_tensor(os.path.join(w_dir, "b_c1.json"), model.w_c1.bias.detach().cpu().numpy().reshape(1, COND_EMB_DIM))
    save_json_tensor(os.path.join(w_dir, "w_prev.json"), model.w_prev.weight.detach().cpu().numpy().T)
    save_json_tensor(os.path.join(w_dir, "w_cin.json"), model.w_cin.weight.detach().cpu().numpy().T)
    save_json_tensor(os.path.join(w_dir, "b_in.json"), model.w_cin.bias.detach().cpu().numpy().reshape(1, D_MODEL))

    for i, layer in enumerate(model.layers):
        p = f"l{i}"
        save_json_tensor(os.path.join(w_dir, f"{p}_ln1.json"), layer.ln1.weight.detach().cpu().numpy().reshape(D_MODEL))
        save_json_tensor(os.path.join(w_dir, f"{p}_wfilm1.json"), layer.w_film1.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wq.json"), layer.wq.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wk.json"), layer.wk.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wv.json"), layer.wv.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wo.json"), layer.wo.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_ln2.json"), layer.ln2.weight.detach().cpu().numpy().reshape(D_MODEL))
        save_json_tensor(os.path.join(w_dir, f"{p}_wfilm2.json"), layer.w_film2.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wgate.json"), layer.w_gate.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wup.json"), layer.w_up.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wdown.json"), layer.w_down.weight.detach().cpu().numpy().T)

    save_json_tensor(os.path.join(w_dir, "ln_f.json"), model.ln_f.weight.detach().cpu().numpy().reshape(D_MODEL))
    save_json_tensor(os.path.join(w_dir, "w_out.json"), model.w_out.weight.detach().cpu().numpy().T)
    save_json_tensor(os.path.join(w_dir, "b_out.json"), model.w_out.bias.detach().cpu().numpy().reshape(1, TOKEN_DIM))
    print(f"Exported v2 weights to {w_dir} ({sum(p.numel() for p in model.parameters()):,} params)")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--data", default=".local/research/mnemosyne_v2/v2_features.npz")
    parser.add_argument("--out-dir", default=".local/research/mnemosyne_v2/run1")
    parser.add_argument("--export-dir", default="content/instruments/Synths/Mnemosyne")
    parser.add_argument("--steps", type=int, default=6500)
    parser.add_argument("--batch-size", type=int, default=48)
    parser.add_argument("--seq-len", type=int, default=112)
    parser.add_argument("--lr", type=float, default=2.2e-3)
    parser.add_argument("--seed", type=int, default=42)
    args = parser.parse_args()

    os.makedirs(args.out_dir, exist_ok=True)
    torch.manual_seed(args.seed)
    rng = np.random.default_rng(args.seed)

    if torch.backends.mps.is_available():
        device = torch.device("mps")
    elif torch.cuda.is_available():
        device = torch.device("cuda")
    else:
        device = torch.device("cpu")
    print(f"Training Mnemosyne v2 on {device} ...")

    ds = MnemosyneV2Dataset(args.data, seq_len=args.seq_len)
    model = MnemosyneV2Transformer().to(device)
    n_params = sum(p.numel() for p in model.parameters())
    print(f"Model: {N_LAYERS}L FiLM-Transformer d={D_MODEL} h={N_HEADS} dh={HEAD_DIM} ff={D_FF} "
          f"c_emb={COND_EMB_DIM} inst={N_INST} tok={TOKEN_DIM} ({n_params:,} params)")

    opt = torch.optim.AdamW(model.parameters(), lr=args.lr, weight_decay=1e-4, betas=(0.9, 0.98))
    pos = torch.arange(args.seq_len, device=device, dtype=torch.float32)
    attn_mask = build_streaming_mask(args.seq_len, device)

    t0 = time.time()
    ema_loss = None

    for step in range(1, args.steps + 1):
        # Warmup + cosine LR schedule
        if step < 250:
            lr = args.lr * (step / 250.0)
        else:
            prog = (step - 250) / max(1, args.steps - 250)
            lr = args.lr * (0.04 + 0.96 * 0.5 * (1.0 + math.cos(math.pi * prog)))
        for pg in opt.param_groups:
            pg["lr"] = lr

        prev_b, targ_b, cond_b, nyq_b, valid_b, onset_b = ds.sample_batch(args.batch_size, rng, device)

        # Scheduled sampling + autoregressive error-recovery training (ramps from 0 -> 0.55 after step 1200)
        ss_prob = 0.0 if step < 1200 else min(0.55, 0.55 * (step - 1200) / max(1, args.steps - 1800))
        if ss_prob > 0.0 and rng.random() < 0.70:
            with torch.no_grad():
                pred1 = model(prev_b, cond_b, pos, attn_mask)
            # Mix predicted previous tokens into prev_b[:, 1:] so model masters open-loop self-correction!
            use_pred = (torch.rand((args.batch_size, args.seq_len - 1, 1), device=device) < ss_prob).float()
            prev_in = prev_b.clone()
            prev_in[:, 1:] = use_pred * pred1[:, :-1] + (1.0 - use_pred) * prev_b[:, 1:]
        else:
            # Small Gaussian perturbation on prev_tok builds manifold stability even during teacher forcing
            noise_std = 0.025 if step > 500 else 0.01
            prev_in = prev_b + torch.randn_like(prev_b) * noise_std
            prev_in[:, 0] = prev_b[:, 0]  # keep onset silence token exact

        pred = model(prev_in, cond_b, pos, attn_mask)
        loss, (hl, hlin, nl, phl, dl) = compute_loss(pred, targ_b, nyq_b, valid_b, onset_b)

        opt.zero_grad(set_to_none=True)
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        opt.step()

        lv = float(loss.item())
        ema_loss = lv if ema_loss is None else 0.95 * ema_loss + 0.05 * lv

        if step % 250 == 0 or step == 1 or step == args.steps:
            elapsed = time.time() - t0
            print(
                f"step {step:4d}/{args.steps} | lr={lr:.5f} ss={ss_prob:.2f} | "
                f"loss={lv:.4f} (ema={ema_loss:.4f}) | "
                f"hlog={hl:.3f} hlin={hlin:.3f} nlog={nl:.3f} phys={phl:.3f} dt={dl:.3f} | {elapsed:.1f}s",
                flush=True,
            )

    ckpt_path = os.path.join(args.out_dir, "mnemosyne_v2.pt")
    torch.save({"model": model.state_dict(), "args": vars(args)}, ckpt_path)
    print(f"Saved checkpoint: {ckpt_path}")

    # Export weights to instrument directory
    export_weights(model, args.export_dir)

    # Save exact reference KV-cache parity trace (32 steps on Violin C4) for C dylib verification!
    model.eval()
    inst0 = torch.zeros(N_INST)
    inst0[0] = 1.0
    trace_preds, trace_attn = model.generate_note_kv(inst0, midi=60.0, velocity=0.80, n_steps=32, temp=1.0)
    np.savez(
        os.path.join(args.out_dir, "reference_kv_trace.npz"),
        tokens=trace_preds,
        attn_l2=trace_attn,
        inst_id=0,
        midi=60.0,
        velocity=0.80,
    )
    print(f"Saved 32-step reference KV trace to {args.out_dir}/reference_kv_trace.npz")

    # Quantitative acoustic distinctness check across diverse instruments right after training!
    print("\n=== POST-TRAINING ACOUSTIC DISTINCTNESS CHECK (open-loop KV rollout, 120 steps) ===")
    with open(os.path.join(os.path.dirname(args.data), "dataset_meta.json")) as f:
        meta = json.load(f)
    inst_names = meta["instruments"]
    k_vec = np.arange(1, N_HARMS + 1)
    check_ids = [
        (0, 60),   # Violin C4
        (4, 72),   # Flute C5
        (6, 60),   # Clarinet C4
        (9, 60),   # Trumpet C4
        (10, 60),  # French Horn C4
        (12, 41),  # Tuba F2
        (14, 60),  # Flamenco Guitar C4
        (18, 84),  # Glockenspiel C6
        (20, 48),  # Water Marimba C3
        (23, 60),  # Rhodes Beads C4
        (24, 48),  # Analog Triumph C3
        (28, 48),  # Agape Warmth C3
        (29, 60),  # CMI Strings C4
        (30, 60),  # CMI Pizzicato C4
        (32, 60),  # CMI Clav & Keys C4
        (33, 60),  # CMI Bells & Synth C4
    ]
    print(f"{'Instrument':20s} {'MIDI':>4s} {'AtkH':>6s} {'SusH':>6s} {'Decay':>5s} {'AtkN':>6s} {'Cent':>6s} {'InhB':>5s} {'Sprd':>5s} {'Grit':>5s}")
    for iid, midi in check_ids:
        iv = torch.zeros(N_INST)
        iv[iid] = 1.0
        toks, _ = model.generate_note_kv(iv, midi=float(midi), velocity=0.80, n_steps=120, temp=1.0)
        h = neural_to_amp_np(toks[:, :N_HARMS])
        n = neural_to_amp_np(toks[:, N_HARMS:64])
        f0 = 440.0 * 2.0 ** ((midi - 69.0) / 12.0)
        h_rms_t = np.sqrt(np.sum(h ** 2, axis=1) * 0.5)
        n_rms_t = np.sqrt(np.sum(n ** 2, axis=1))
        atk_h = float(np.max(h_rms_t[:16]))
        sus_h = float(np.mean(h_rms_t[70:110]))
        atk_n = float(np.max(n_rms_t[:16]))
        # Spectral centroid in Hz at peak/mid
        h_mean = np.mean(h[4:40], axis=0)
        cent = float(np.sum(h_mean * k_vec * f0) / (np.sum(h_mean) + 1e-9))
        inh = float(np.mean(toks[4:60, 65]))
        spr = float(np.mean(toks[4:60, 66]))
        grt = float(np.mean(toks[4:60, 67]))
        dec = sus_h / (atk_h + 1e-6)
        print(f"{inst_names[iid]:20s} {midi:4d} {atk_h:6.3f} {sus_h:6.3f} {dec:5.2f} {atk_n:6.3f} {cent:6.0f} {inh:5.2f} {spr:5.2f} {grt:5.2f}")


if __name__ == "__main__":
    main()
