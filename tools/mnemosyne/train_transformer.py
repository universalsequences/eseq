#!/usr/bin/env python3
"""
Train Mnemosyne: a 3-layer Causal Autoregressive DDSP Transformer with
StreamingLLM Attention Sinks (S=4) + Rolling KV Cache (W=44, T=48), RoPE,
RMSNorm, and SwiGLU on all 14 TinySOL orchestral instruments using Apple MPS.

Exact mathematical parity with DGenLisp runtime primitives:
  - rms-norm (eps = 1e-5)
  - rope (half-split rotate_half, base = 10000.0)
  - kv-cache-update (@sinks 4, T = 48)
  - sdpa (4 heads, head_dim = 16)
  - silu SwiGLU FFN (d_model = 64, d_ff = 128)

Exports row-major JSON weight tensors directly consumable by DGenLisp +
a reference step-by-step trace for bit-accurate parity verification against
the compiled DGen C dylib.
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
from scipy.io import wavfile

SR = 44100
HOP = 256
N_HARMS = 48
N_BANDS = 16
TOKEN_DIM = N_HARMS + N_BANDS + 1  # 65
N_INST = 14
COND_DIM = N_INST + 8  # 22

D_MODEL = 64
N_HEADS = 4
HEAD_DIM = 16
D_FF = 128
N_LAYERS = 3
CACHE_LEN = 48
N_SINKS = 4
WINDOW_LEN = CACHE_LEN - N_SINKS  # 44
ROPE_BASE = 10000.0

LOG_EPS = 1e-5
LOG_BIAS = 6.0
LOG_SCALE = 5.0
SILENCE_VAL = (math.log(LOG_EPS) + LOG_BIAS) / LOG_SCALE  # -1.102585...
PITCH_DEV_MAX = 0.8

INSTRUMENT_NAMES = [
    "Violin", "Viola", "Cello", "Contrabass",
    "Flute", "Oboe", "Clarinet", "Bassoon", "Alto Sax",
    "Trumpet", "French Horn", "Trombone", "Tuba", "Accordion",
]


def amp_to_neural(amp: np.ndarray) -> np.ndarray:
    return (np.log(np.clip(amp, 0.0, 2.0) + LOG_EPS) + LOG_BIAS) / LOG_SCALE


def neural_to_amp(u: np.ndarray) -> np.ndarray:
    return np.maximum(0.0, np.exp(np.clip(u, -1.3, 1.3) * LOG_SCALE - LOG_BIAS) - LOG_EPS)


def build_streaming_mask(seq_len: int, device: torch.device) -> torch.Tensor:
    """
    Exact StreamingLLM attention mask matching DGenLisp kv-cache-update(T=48, S=4):
    Query at step t can attend to key at step j iff:
      j <= t  AND  (j < N_SINKS  OR  t - j < WINDOW_LEN)
    Returns additive bias [1, 1, seq_len, seq_len] with 0.0 (allowed) and -1e9 (masked).
    """
    t = torch.arange(seq_len, device=device)[:, None]
    j = torch.arange(seq_len, device=device)[None, :]
    causal = j <= t
    in_sink = j < N_SINKS
    in_window = (t - j) < WINDOW_LEN
    allowed = causal & (in_sink | in_window)
    bias = torch.where(allowed, torch.zeros(1, device=device), torch.full((1,), -1e9, device=device))
    return bias.view(1, 1, seq_len, seq_len)


def apply_rope(x: torch.Tensor, pos: torch.Tensor, base: float = ROPE_BASE) -> torch.Tensor:
    """
    Half-split RoPE matching DGenLazy.rope exactly:
      x: [B, H, T, Dh]
      pos: [T] or [B, T]
    """
    dh = x.shape[-1]
    half = dh // 2
    idx = torch.arange(half, device=x.device, dtype=x.dtype)
    inv_freq = base ** (-2.0 * idx / dh)  # [half]
    if pos.ndim == 1:
        angles = pos[:, None] * inv_freq[None, :]  # [T, half]
        angles = angles[None, None, :, :]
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


class TransformerBlock(nn.Module):
    def __init__(self, d_model: int, n_heads: int, d_ff: int):
        super().__init__()
        self.n_heads = n_heads
        self.head_dim = d_model // n_heads
        self.ln1 = RMSNorm(d_model)
        self.wq = nn.Linear(d_model, d_model, bias=False)
        self.wk = nn.Linear(d_model, d_model, bias=False)
        self.wv = nn.Linear(d_model, d_model, bias=False)
        self.wo = nn.Linear(d_model, d_model, bias=False)
        self.ln2 = RMSNorm(d_model)
        self.w_gate = nn.Linear(d_model, d_ff, bias=False)
        self.w_up = nn.Linear(d_model, d_ff, bias=False)
        self.w_down = nn.Linear(d_ff, d_model, bias=False)

    def forward(self, x: torch.Tensor, pos: torch.Tensor, attn_mask: torch.Tensor) -> torch.Tensor:
        B, T, D = x.shape
        h = self.ln1(x)
        q = self.wq(h).view(B, T, self.n_heads, self.head_dim).transpose(1, 2)
        k = self.wk(h).view(B, T, self.n_heads, self.head_dim).transpose(1, 2)
        v = self.wv(h).view(B, T, self.n_heads, self.head_dim).transpose(1, 2)
        q = apply_rope(q, pos)
        k = apply_rope(k, pos)

        scores = torch.matmul(q, k.transpose(-2, -1)) / math.sqrt(self.head_dim)
        scores = scores + attn_mask
        weights = F.softmax(scores, dim=-1)
        attn_out = torch.matmul(weights, v)
        attn_out = attn_out.transpose(1, 2).contiguous().view(B, T, D)
        x = x + self.wo(attn_out)

        h2 = self.ln2(x)
        ffn = self.w_down(F.silu(self.w_gate(h2)) * self.w_up(h2))
        return x + ffn

    @torch.no_grad()
    def step_kv(
        self,
        x: torch.Tensor,           # [B, 1, D]
        pos: float,
        step_idx: int,
        k_cache: torch.Tensor,     # [B, H, CACHE_LEN, Dh]
        v_cache: torch.Tensor,     # [B, H, CACHE_LEN, Dh]
        valid_mask: torch.Tensor,  # [B, 1, 1, CACHE_LEN] (0 or -1e9)
        write_en: bool = True,
        temp: float = 1.0,
    ):
        """Exact single-step KV-cache inference mirroring DGenLisp kv-cache-update + sdpa."""
        B, _, D = x.shape
        h = self.ln1(x)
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
        attn_out = torch.matmul(weights, v_cache)
        attn_out = attn_out.transpose(1, 2).contiguous().view(B, 1, D)
        x = x + self.wo(attn_out)

        h2 = self.ln2(x)
        ffn = self.w_down(F.silu(self.w_gate(h2)) * self.w_up(h2))
        return x + ffn, weights


class MnemosyneTransformer(nn.Module):
    def __init__(self):
        super().__init__()
        self.w_prev = nn.Linear(TOKEN_DIM, D_MODEL, bias=False)
        self.w_cond = nn.Linear(COND_DIM, D_MODEL, bias=True)
        self.layers = nn.ModuleList([
            TransformerBlock(D_MODEL, N_HEADS, D_FF) for _ in range(N_LAYERS)
        ])
        self.ln_f = RMSNorm(D_MODEL)
        self.w_out = nn.Linear(D_MODEL, TOKEN_DIM, bias=True)
        self._init_weights()

    def _init_weights(self):
        for m in self.modules():
            if isinstance(m, nn.Linear):
                nn.init.normal_(m.weight, mean=0.0, std=0.04)
                if m.bias is not None:
                    nn.init.zeros_(m.bias)
        # Initialize output bias near quiet acoustic floor so step 0 starts calm
        with torch.no_grad():
            self.w_out.bias[:64].fill_(-0.7)
            self.w_out.bias[64] = 0.0

    def squash_output(self, raw: torch.Tensor) -> torch.Tensor:
        # Smoothly bound log-amplitudes to [-1.3, +1.3] and pitch_dev to [-0.8, +0.8]
        # using exact tanh forms trivial to mirror in DGenLisp!
        spec = 1.3 * torch.tanh(raw[..., :64] / 1.3)
        pdev = PITCH_DEV_MAX * torch.tanh(raw[..., 64:65])
        return torch.cat([spec, pdev], dim=-1)

    def forward(self, prev_tok: torch.Tensor, cond: torch.Tensor, pos: torch.Tensor, attn_mask: torch.Tensor) -> torch.Tensor:
        x = self.w_prev(prev_tok) + self.w_cond(cond)
        for layer in self.layers:
            x = layer(x, pos, attn_mask)
        x = self.ln_f(x)
        return self.squash_output(self.w_out(x))

    @torch.no_grad()
    def generate_note_kv(
        self,
        inst_vec: torch.Tensor,   # [N_INST]
        midi: float,
        velocity: float,
        n_steps: int,
        gate_steps: int = None,
        freeze_at: int = None,
        temp: float = 1.0,
    ):
        """Autoregressive generation using the exact StreamingLLM KV cache."""
        device = next(self.parameters()).device
        if gate_steps is None:
            gate_steps = n_steps
        k_caches = [torch.zeros(1, N_HEADS, CACHE_LEN, HEAD_DIM, device=device) for _ in range(N_LAYERS)]
        v_caches = [torch.zeros(1, N_HEADS, CACHE_LEN, HEAD_DIM, device=device) for _ in range(N_LAYERS)]
        valid = torch.zeros(1, 1, 1, CACHE_LEN, device=device)

        prev = torch.full((1, 1, TOKEN_DIM), SILENCE_VAL, device=device)
        prev[..., 64] = 0.0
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
                    1.0 - math.exp(-age / 0.05),
                    1.0 - math.exp(-age / 0.30),
                    math.sin(2.0 * math.pi * age * 5.5),
                    math.cos(2.0 * math.pi * age * 5.5),
                ]]],
                device=device,
            )
            cond = torch.cat([inst_vec, scalars], dim=-1)
            write_en = (freeze_at is None) or (t < freeze_at)
            if write_en:
                slot = cache_step if cache_step < N_SINKS else N_SINKS + ((cache_step - N_SINKS) % WINDOW_LEN)
                valid[:, :, :, slot] = 1.0
            valid_bias = (1.0 - valid) * (-1e9)

            x = self.w_prev(prev) + self.w_cond(cond)
            last_w = None
            for l_idx, layer in enumerate(self.layers):
                x, w = layer.step_kv(
                    x, pos=float(t), step_idx=cache_step,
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


class TinySOLSequenceDataset:
    """Fast in-RAM GPU-ready sequence sampler over extracted TinySOL trajectories."""

    def __init__(self, npz_path: str, seq_len: int = 96):
        d = np.load(npz_path)
        self.offsets = d["offsets"]
        self.inst_ids = d["inst_ids"]
        self.midis = d["midis"]
        self.vels = d["vels"]
        self.seq_len = seq_len
        self.n_notes = len(self.inst_ids)

        harm_log = amp_to_neural(d["harm_amps"]).astype(np.float32)
        noise_log = amp_to_neural(d["noise_envs"]).astype(np.float32)
        pdev = np.clip(d["pitch_dev"], -PITCH_DEV_MAX, PITCH_DEV_MAX).astype(np.float32)[:, None]
        self.tokens = np.concatenate([harm_log, noise_log, pdev], axis=1)  # [TotalF, 65]

        # Precompute per-instrument note index lists for balanced sampling!
        # (Accordion has 689 notes while Trumpet has 96 -> balanced sampling gives
        # every single orchestral instrument equal fidelity!)
        self.by_inst = [np.where(self.inst_ids == i)[0] for i in range(N_INST)]
        self.dt = HOP / SR
        self.sil_tok = np.full((TOKEN_DIM,), SILENCE_VAL, dtype=np.float32)
        self.sil_tok[64] = 0.0

        # Precompute harmonic Nyquist valid mask helper
        self.k_vec = np.arange(1, N_HARMS + 1, dtype=np.float32)

    def sample_batch(self, batch_size: int, rng: np.random.Generator, device: torch.device):
        T = self.seq_len
        prev_b = np.zeros((batch_size, T, TOKEN_DIM), dtype=np.float32)
        targ_b = np.zeros((batch_size, T, TOKEN_DIM), dtype=np.float32)
        cond_b = np.zeros((batch_size, T, COND_DIM), dtype=np.float32)
        nyq_mask_b = np.ones((batch_size, T, N_HARMS), dtype=np.float32)
        valid_len_b = np.ones((batch_size, T), dtype=np.float32)

        # Balanced instrument sampling
        chosen_insts = rng.integers(0, N_INST, size=batch_size)
        for b in range(batch_size):
            inst = int(chosen_insts[b])
            pool = self.by_inst[inst]
            note_idx = int(pool[rng.integers(0, len(pool))])
            s0 = int(self.offsets[note_idx])
            s1 = int(self.offsets[note_idx + 1])
            n_f = s1 - s0
            midi = float(self.midis[note_idx])
            vel = float(self.vels[note_idx])
            f0 = 440.0 * (2.0 ** ((midi - 69.0) / 12.0))

            # Construct sequence of length T starting at onset (frame 0) 75% of the time,
            # OR onset sinks (0..3) + mid-sustain slice 25% of the time so the model
            # masters StreamingLLM infinite sustain with pinned attack sinks!
            seq = np.tile(self.sil_tok, (T, 1))
            ages = np.arange(T, dtype=np.float32) * self.dt
            is_onset = np.zeros(T, dtype=np.float32)
            is_onset[0] = 1.0

            if n_f > T + 16 and rng.random() < 0.25:
                # StreamingLLM sink + mid-sustain continuation:
                # first 4 frames are true onset (0..3), remaining T-4 frames are a slice starting at offset k
                max_start = n_f - (T - N_SINKS)
                start_k = int(rng.integers(N_SINKS, max(N_SINKS + 1, max_start)))
                seq[:N_SINKS] = self.tokens[s0 : s0 + N_SINKS]
                seq[N_SINKS:] = self.tokens[s0 + start_k : s0 + start_k + (T - N_SINKS)]
                ages[:N_SINKS] = np.arange(N_SINKS, dtype=np.float32) * self.dt
                ages[N_SINKS:] = (start_k + np.arange(T - N_SINKS, dtype=np.float32)) * self.dt
                copy_len = T
            else:
                copy_len = min(n_f, T)
                seq[:copy_len] = self.tokens[s0 : s0 + copy_len]
                # If clip is shorter than T, decay gracefully into silence floor (gate = 0 after copy_len)
                if copy_len < T:
                    valid_len_b[b, copy_len:] = 0.25  # still supervise release-to-silence!

            targ_b[b] = seq
            prev_b[b, 0] = self.sil_tok
            prev_b[b, 1:] = seq[:-1]

            # Conditioning
            cond_b[b, :, inst] = 1.0
            cond_b[b, :, N_INST + 0] = (midi - 60.0) / 24.0
            cond_b[b, :, N_INST + 1] = vel
            gate_arr = np.ones(T, dtype=np.float32)
            if copy_len < T:
                gate_arr[copy_len:] = 0.0
            cond_b[b, :, N_INST + 2] = gate_arr
            cond_b[b, :, N_INST + 3] = is_onset
            cond_b[b, :, N_INST + 4] = 1.0 - np.exp(-ages / 0.05)
            cond_b[b, :, N_INST + 5] = 1.0 - np.exp(-ages / 0.30)
            cond_b[b, :, N_INST + 6] = np.sin(2.0 * math.pi * ages * 5.5)
            cond_b[b, :, N_INST + 7] = np.cos(2.0 * math.pi * ages * 5.5)

            # Weight active sub-Nyquist harmonics higher than silent above-Nyquist bins
            sub_nyq = (self.k_vec * f0 < 0.45 * SR).astype(np.float32)
            nyq_mask_b[b] = 0.25 + 0.75 * sub_nyq[None, :]

        return (
            torch.from_numpy(prev_b).to(device),
            torch.from_numpy(targ_b).to(device),
            torch.from_numpy(cond_b).to(device),
            torch.from_numpy(nyq_mask_b).to(device),
            torch.from_numpy(valid_len_b).to(device),
        )


def compute_loss(pred, targ, nyq_mask, valid_w):
    # Harmonic log-magnitude loss (L1 + L2)
    h_err = pred[..., :N_HARMS] - targ[..., :N_HARMS]
    h_loss = ((h_err.abs() + 0.5 * h_err.pow(2)) * nyq_mask * valid_w[..., None]).mean()

    # Noise 16-band log-magnitude loss
    n_err = pred[..., N_HARMS:64] - targ[..., N_HARMS:64]
    n_loss = ((n_err.abs() + 0.5 * n_err.pow(2)) * valid_w[..., None]).mean()

    # Micro-pitch deviation loss (weighted where harmonic energy is audible)
    active = (targ[..., :6].max(dim=-1).values > -0.75).float() * valid_w
    p_err = pred[..., 64] - targ[..., 64]
    p_loss = (p_err.abs() * active).sum() / (active.sum() + 1.0)

    # Temporal delta loss (keeps attacks crisp and vibrato alive!)
    d_pred = pred[:, 1:, :64] - pred[:, :-1, :64]
    d_targ = targ[:, 1:, :64] - targ[:, :-1, :64]
    d_loss = (d_pred - d_targ).abs().mean()

    return h_loss + 0.7 * n_loss + 0.35 * p_loss + 0.45 * d_loss, (
        float(h_loss), float(n_loss), float(p_loss), float(d_loss)
    )


def save_json_tensor(path: str, arr: np.ndarray):
    arr = np.ascontiguousarray(arr, dtype=np.float32)
    # Round gently to 6 sig figs to keep JSON compact without losing audible precision
    flat = [round(float(v), 6) for v in arr.ravel()]
    with open(path, "w") as f:
        json.dump({"shape": list(arr.shape), "data": flat}, f, separators=(",", ":"))


def export_weights(model: MnemosyneTransformer, out_dir: str):
    """Export all weights in DGenLisp row-major y = x @ W + b convention (note transpose of nn.Linear!)."""
    w_dir = os.path.join(out_dir, "weights")
    os.makedirs(w_dir, exist_ok=True)

    # nn.Linear stores [out, in]; DGenLisp matmul does x[1, in] @ W[in, out] -> transpose!
    save_json_tensor(os.path.join(w_dir, "w_prev.json"), model.w_prev.weight.detach().cpu().numpy().T)
    save_json_tensor(os.path.join(w_dir, "w_cond.json"), model.w_cond.weight.detach().cpu().numpy().T)
    save_json_tensor(os.path.join(w_dir, "b_in.json"), model.w_cond.bias.detach().cpu().numpy().reshape(1, D_MODEL))

    for i, layer in enumerate(model.layers):
        p = f"l{i}"
        save_json_tensor(os.path.join(w_dir, f"{p}_ln1.json"), layer.ln1.weight.detach().cpu().numpy().reshape(D_MODEL))
        save_json_tensor(os.path.join(w_dir, f"{p}_wq.json"), layer.wq.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wk.json"), layer.wk.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wv.json"), layer.wv.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wo.json"), layer.wo.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_ln2.json"), layer.ln2.weight.detach().cpu().numpy().reshape(D_MODEL))
        save_json_tensor(os.path.join(w_dir, f"{p}_wgate.json"), layer.w_gate.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wup.json"), layer.w_up.weight.detach().cpu().numpy().T)
        save_json_tensor(os.path.join(w_dir, f"{p}_wdown.json"), layer.w_down.weight.detach().cpu().numpy().T)

    save_json_tensor(os.path.join(w_dir, "ln_f.json"), model.ln_f.weight.detach().cpu().numpy().reshape(D_MODEL))
    save_json_tensor(os.path.join(w_dir, "w_out.json"), model.w_out.weight.detach().cpu().numpy().T)
    save_json_tensor(os.path.join(w_dir, "b_out.json"), model.w_out.bias.detach().cpu().numpy().reshape(1, TOKEN_DIM))
    print(f"Exported weights to {w_dir} ({sum(p.numel() for p in model.parameters()):,} params)")


def synth_preview_wav(tokens: np.ndarray, midi: float, path: str):
    """Quick additive + noise preview synthesizer for sanity checking trained rollouts."""
    n_steps = len(tokens)
    n_samples = n_steps * HOP
    f0_nom = 440.0 * (2.0 ** ((midi - 69.0) / 12.0))
    harm_amps = neural_to_amp(tokens[:, :N_HARMS])
    noise_envs = neural_to_amp(tokens[:, N_HARMS:64])
    pdev = np.clip(tokens[:, 64], -PITCH_DEV_MAX, PITCH_DEV_MAX)

    # Upsample smoothly per sample
    t_hop = np.arange(n_steps) * HOP
    t_samp = np.arange(n_samples)
    f0_s = f0_nom * (2.0 ** (np.interp(t_samp, t_hop, pdev) / 12.0))
    base_phase = np.cumsum(f0_s / SR)
    y = np.zeros(n_samples, dtype=np.float64)
    for k in range(1, N_HARMS + 1):
        if k * f0_nom >= 0.45 * SR:
            break
        a_s = np.interp(t_samp, t_hop, harm_amps[:, k - 1])
        y += a_s * np.sin(2.0 * math.pi * k * base_phase)

    # Add broad filtered noise approximation for preview
    from extract_tinysol import build_rbj_bandpass_bank
    from scipy.signal import sosfilt
    soses, norms = build_rbj_bandpass_bank(SR)
    rng = np.random.default_rng(7)
    white = rng.uniform(-1.0, 1.0, size=n_samples) * math.sqrt(3.0)
    for b in range(N_BANDS):
        nb = sosfilt(soses[b], white) * norms[b]
        env_b = np.interp(t_samp, t_hop, noise_envs[:, b])
        y += nb * env_b

    peak = float(np.max(np.abs(y)))
    if peak > 0.95:
        y = y * (0.95 / peak)
    wavfile.write(path, SR, (y * 32767.0).astype(np.int16))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--data", default=".local/research/mnemosyne/tinysol_features.npz")
    parser.add_argument("--out-dir", default=".local/research/mnemosyne/run1")
    parser.add_argument("--export-dir", default="content/instruments/Synths/Mnemosyne")
    parser.add_argument("--steps", type=int, default=4500)
    parser.add_argument("--batch-size", type=int, default=64)
    parser.add_argument("--seq-len", type=int, default=96)
    parser.add_argument("--lr", type=float, default=2.5e-3)
    args = parser.parse_args()

    os.makedirs(args.out_dir, exist_ok=True)
    device = torch.device("mps" if torch.backends.mps.is_available() else "cpu")
    print(f"Training Mnemosyne Transformer on {device} (steps={args.steps}, batch={args.batch_size}, seq={args.seq_len})")

    ds = TinySOLSequenceDataset(args.data, seq_len=args.seq_len)
    model = MnemosyneTransformer().to(device)
    n_params = sum(p.numel() for p in model.parameters())
    print(f"Model params: {n_params:,} (L={N_LAYERS}, D={D_MODEL}, H={N_HEADS}, d_ff={D_FF}, T={CACHE_LEN}, S={N_SINKS})")

    opt = torch.optim.AdamW(model.parameters(), lr=args.lr, weight_decay=1e-4)
    sched = torch.optim.lr_scheduler.CosineAnnealingLR(opt, T_max=args.steps, eta_min=8e-5)

    attn_mask = build_streaming_mask(args.seq_len, device)
    pos = torch.arange(args.seq_len, device=device, dtype=torch.float32)
    rng = np.random.default_rng(42)

    t0 = time.time()
    best_loss = 1e9
    for step in range(1, args.steps + 1):
        prev_tok, targ_tok, cond, nyq_mask, valid_w = ds.sample_batch(args.batch_size, rng, device)

        # Exposure-bias robustness:
        # 1) Mild Gaussian perturbation on prev_tok (except onset frame 0)
        # 2) After step 35% of training, 2-pass scheduled sampling mixes model's own
        #    predictions into prev_tok so free-running autoregressive generation is rock-solid!
        progress = step / args.steps
        if progress > 0.30:
            ss_prob = min(0.80, (progress - 0.30) / 0.50 * 0.80)
            with torch.no_grad():
                pred1 = model(prev_tok, cond, pos, attn_mask)
            # Shift pred1 right by 1 to form autoregressive prev_tok
            ar_prev = torch.cat([prev_tok[:, :1, :], pred1[:, :-1, :]], dim=1)
            mix_mask = (torch.rand(args.batch_size, args.seq_len, 1, device=device) < ss_prob).float()
            mix_mask[:, 0, :] = 0.0  # frame 0 is always clean onset
            prev_in = prev_tok * (1.0 - mix_mask) + ar_prev * mix_mask
        else:
            prev_in = prev_tok

        noise_std = 0.035 * (1.0 - 0.5 * progress)
        noise = torch.randn_like(prev_in) * noise_std
        noise[:, 0, :] = 0.0
        prev_in = prev_in + noise

        opt.zero_grad(set_to_none=True)
        pred = model(prev_in, cond, pos, attn_mask)
        loss, (hl, nl, pl, dl) = compute_loss(pred, targ_tok, nyq_mask, valid_w)
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        opt.step()
        sched.step()

        lv = float(loss.item())
        if lv < best_loss:
            best_loss = lv

        if step % 250 == 0 or step == 1 or step == args.steps:
            elapsed = time.time() - t0
            lr_now = sched.get_last_lr()[0]
            print(
                f"  step {step:4d}/{args.steps} | loss={lv:.4f} (h={hl:.4f} n={nl:.4f} p={pl:.4f} d={dl:.4f}) "
                f"| lr={lr_now:.5f} | {elapsed:.1f}s",
                flush=True,
            )

    # Save PyTorch checkpoint
    ckpt_path = os.path.join(args.out_dir, "mnemosyne.pt")
    torch.save(model.state_dict(), ckpt_path)

    # Export JSON weights for DGenLisp
    os.makedirs(args.export_dir, exist_ok=True)
    export_weights(model, args.export_dir)

    # Generate reference rollout + parity trace + audition preview WAVs
    model.eval()
    prev_dir = os.path.join(args.out_dir, "previews")
    os.makedirs(prev_dir, exist_ok=True)

    # 1. Exact KV-cache parity reference (Violin A4=69, vel=0.8, 32 hops)
    inst_violin = torch.zeros(N_INST)
    inst_violin[0] = 1.0
    ref_tokens, ref_attn = model.generate_note_kv(inst_violin, midi=69.0, velocity=0.8, n_steps=32)
    with open(os.path.join(args.out_dir, "kv_parity_ref.json"), "w") as f:
        json.dump({
            "inst_id": 0,
            "midi": 69.0,
            "velocity": 0.8,
            "n_steps": 32,
            "tokens": ref_tokens.tolist(),
        }, f)

    # 2. Audition WAVs across distinct instruments + morph + KV freeze!
    test_cases = [
        ("01_violin_A4", {0: 1.0}, 69.0, 0.85, 200, None, 1.0),
        ("02_cello_C3", {2: 1.0}, 48.0, 0.85, 200, None, 1.0),
        ("03_flute_C5", {4: 1.0}, 72.0, 0.75, 200, None, 1.0),
        ("04_clarinet_D4", {6: 1.0}, 62.0, 0.80, 200, None, 1.0),
        ("05_trumpet_G4", {9: 1.0}, 67.0, 0.90, 200, None, 1.0),
        ("06_horn_F3", {10: 1.0}, 53.0, 0.80, 200, None, 1.0),
        ("07_accordion_E4", {13: 1.0}, 64.0, 0.80, 200, None, 1.0),
        ("08_morph_flute_cello_A3", {4: 0.5, 2: 0.5}, 57.0, 0.85, 200, None, 1.0),
        ("09_violin_kv_freeze_at_8", {0: 1.0}, 69.0, 0.85, 200, 8, 1.0),
        ("10_trumpet_low_temp_0.3", {9: 1.0}, 67.0, 0.90, 200, None, 0.3),
    ]
    print("\nGenerating autoregressive KV-cache validation previews:")
    for name, mix, midi, vel, n_steps, freeze_at, temp in test_cases:
        iv = torch.zeros(N_INST)
        for k, v in mix.items():
            iv[k] = v
        toks, _ = model.generate_note_kv(iv, midi=midi, velocity=vel, n_steps=n_steps, freeze_at=freeze_at, temp=temp)
        wav_path = os.path.join(prev_dir, f"{name}.wav")
        synth_preview_wav(toks, midi, wav_path)
        amps = neural_to_amp(toks[:, :N_HARMS])
        n_amps = neural_to_amp(toks[:, N_HARMS:64])
        print(
            f"  {name:28s}: harm_rms={float(np.sqrt(np.mean(amps**2))):.4f} "
            f"noise_rms={float(np.sqrt(np.mean(n_amps**2))):.4f} "
            f"pdev_std={float(np.std(toks[:, 64])):.4f} st"
        )

    print(f"\nDone! Checkpoint: {ckpt_path}")


if __name__ == "__main__":
    main()
