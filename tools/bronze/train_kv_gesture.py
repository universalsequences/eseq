"""Train Bronze's @hop 512 2-Layer Causal FiLM Split-Half RoPE SwiGLU KV-Cache Gesture Transformer.

Trained purely on the 48 real VSCO-2-CE studio-recorded metallic gesture clips (29,003 @hop 512 frames)
spanning 8 gesture families:
  0: Gong Roll | 1: Gong Scrape | 2: Bowed Cymbal | 3: Cymbal Roll
  4: Cymbal Scrape | 5: Wind Chimes | 6: Bell Tree | 7: Triangle Roll

Architecture (100% bit-for-bit DGenLisp parity):
  - N_LAYERS = 2, D_MODEL = 32, N_HEADS = 4, D_HEAD = 8, D_FF = 64, C_EMB = 24
  - StreamingLLM KV-cache: T_CACHE = 32 slots, N_SINKS = 4 (@hop 512 = 86.13 Hz, 371 ms window)
  - Input token [9]: prev_ctrl[6] + closed-loop live plate feedback [plate_rms, plate_bright, low_rms]
  - Conditioning [21]: gesture_weights[8] + multi-scale clock[13] (onset, 4 exp rises, 4 sin/cos cycles)
  - Output [6]: sigmoid([strike_rate, strike_vel, bow_scrape, pos_sweep, plate_energy, brightness])

Exports all weights & parity verification vectors to content/instruments/Synths/Bronze/weights/.
"""

import json
import math
import os
import time

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

IN_NPZ = ".local/datasets/bronze_gestures/gestures.npz"
IN_META = ".local/datasets/bronze_gestures/meta.json"
W_DIR = "content/instruments/Synths/Bronze/weights"
os.makedirs(W_DIR, exist_ok=True)

N_LAYERS = 2
D_MODEL = 32
N_HEADS = 4
D_HEAD = 8
D_FF = 64
C_EMB = 24
N_GEST = 8
CTRL_DIM = 6
FB_DIM = 3
IN_DIM = CTRL_DIM + FB_DIM  # 9
T_CACHE = 32
N_SINKS = 4
SEQ_LEN = 128
HOP = 512
SR = 44100
HOP_DT = HOP / float(SR)

EXP_PERIODS = np.array([0.05, 0.22, 0.80, 2.50], dtype=np.float32)
SIN_PERIODS = np.array([0.14, 0.42, 1.15, 3.10], dtype=np.float32)
CLK_DIM = 1 + len(EXP_PERIODS) + 2 * len(SIN_PERIODS)  # 13
COND_DIM = N_GEST + CLK_DIM  # 21


def save_json_tensor(path, arr):
    flat = [round(float(x), 6) for x in np.asarray(arr, dtype=np.float64).ravel()]
    with open(path, "w") as f:
        json.dump(flat, f, separators=(",", ":"))


def build_clock_matrix(T=SEQ_LEN):
    t = np.arange(T, dtype=np.float32) * HOP_DT
    clk = np.zeros((T, CLK_DIM), dtype=np.float32)
    clk[0, 0] = 1.0
    for j, p in enumerate(EXP_PERIODS):
        clk[:, 1 + j] = 1.0 - np.exp(-t / p)
    for j, p in enumerate(SIN_PERIODS):
        clk[:, 5 + j] = np.sin(2.0 * math.pi * t / p)
        clk[:, 9 + j] = np.sin(2.0 * math.pi * t / p + 1.5707963)
    return clk


def apply_rope(x, positions, base=10000.0):
    """Exact bit-for-bit DGenLisp split-half RoPE: x [B, H, T, DH], positions [T]."""
    DH = x.shape[-1]
    half = DH // 2
    idx = torch.arange(half, device=x.device, dtype=x.dtype)
    inv_freq = 1.0 / (base ** (2.0 * idx / float(DH)))
    ang = positions.unsqueeze(-1) * inv_freq.unsqueeze(0)
    c = torch.cos(ang).view(1, 1, -1, half)
    s = torch.sin(ang).view(1, 1, -1, half)
    x1, x2 = x[..., :half], x[..., half:]
    return torch.cat([x1 * c - x2 * s, x2 * c + x1 * s], dim=-1)


def streaming_llm_mask(T, t_cache=T_CACHE, n_sinks=N_SINKS, device="cpu"):
    mask = torch.full((T, T), float("-inf"), device=device)
    roll = t_cache - n_sinks
    for t in range(T):
        if t < t_cache:
            mask[t, : t + 1] = 0.0
        else:
            mask[t, :n_sinks] = 0.0
            mask[t, t - roll + 1 : t + 1] = 0.0
    return mask


class RMSNorm(nn.Module):
    def __init__(self, dim, eps=1e-5):
        super().__init__()
        self.eps = eps
        self.weight = nn.Parameter(torch.ones(dim))

    def forward(self, x):
        rms = torch.rsqrt(x.pow(2).mean(dim=-1, keepdim=True) + self.eps)
        return x * rms * self.weight


class FiLMRoPELayer(nn.Module):
    def __init__(self):
        super().__init__()
        self.ln1 = RMSNorm(D_MODEL)
        self.wfilm1 = nn.Parameter(torch.zeros(C_EMB, 2 * D_MODEL))
        self.wq = nn.Parameter(torch.randn(D_MODEL, D_MODEL) * (1.0 / math.sqrt(D_MODEL)))
        self.wk = nn.Parameter(torch.randn(D_MODEL, D_MODEL) * (1.0 / math.sqrt(D_MODEL)))
        self.wv = nn.Parameter(torch.randn(D_MODEL, D_MODEL) * (1.0 / math.sqrt(D_MODEL)))
        self.wo = nn.Parameter(torch.randn(D_MODEL, D_MODEL) * (0.5 / math.sqrt(D_MODEL)))
        self.ln2 = RMSNorm(D_MODEL)
        self.wfilm2 = nn.Parameter(torch.zeros(C_EMB, 2 * D_MODEL))
        self.wgate = nn.Parameter(torch.randn(D_MODEL, D_FF) * (1.0 / math.sqrt(D_MODEL)))
        self.wup   = nn.Parameter(torch.randn(D_MODEL, D_FF) * (1.0 / math.sqrt(D_MODEL)))
        self.wdown = nn.Parameter(torch.randn(D_FF, D_MODEL) * (0.5 / math.sqrt(D_FF)))

    def forward(self, x, c_emb, attn_mask):
        B, T, D = x.shape
        f1 = c_emb @ self.wfilm1
        g1, b1 = f1[..., :D], f1[..., D:]
        h1 = self.ln1(x) * (1.0 + g1) + b1

        pos = torch.arange(T, device=x.device, dtype=x.dtype)
        q = apply_rope((h1 @ self.wq).view(B, T, N_HEADS, D_HEAD).transpose(1, 2), pos)
        k = apply_rope((h1 @ self.wk).view(B, T, N_HEADS, D_HEAD).transpose(1, 2), pos)
        v = (h1 @ self.wv).view(B, T, N_HEADS, D_HEAD).transpose(1, 2)

        scores = (q @ k.transpose(-2, -1)) * (1.0 / math.sqrt(D_HEAD)) + attn_mask.view(1, 1, T, T)
        aw = torch.softmax(scores, dim=-1)
        ao = (aw @ v).transpose(1, 2).contiguous().view(B, T, D)
        x1 = x + ao @ self.wo

        f2 = c_emb @ self.wfilm2
        g2, b2 = f2[..., :D], f2[..., D:]
        h2 = self.ln2(x1) * (1.0 + g2) + b2
        ff = (F.silu(h2 @ self.wgate) * (h2 @ self.wup)) @ self.wdown
        return x1 + ff

    def step_kv(self, x_t, c_t, step, k_cache, v_cache):
        """Exact 1-step StreamingLLM KV-cache update (bit-for-bit identical to DGenLisp kv-cache-update @sinks 4!)."""
        B, D = x_t.shape
        f1 = c_t @ self.wfilm1
        g1, b1 = f1[:, :D], f1[:, D:]
        h1 = self.ln1(x_t) * (1.0 + g1) + b1

        pos = torch.tensor([float(step)], device=x_t.device, dtype=x_t.dtype)
        q = apply_rope((h1 @ self.wq).view(B, 1, N_HEADS, D_HEAD).transpose(1, 2), pos)
        k_new = apply_rope((h1 @ self.wk).view(B, 1, N_HEADS, D_HEAD).transpose(1, 2), pos)
        v_new = (h1 @ self.wv).view(B, 1, N_HEADS, D_HEAD).transpose(1, 2)

        slot = step if step < T_CACHE else (N_SINKS + ((step - N_SINKS) % (T_CACHE - N_SINKS)))
        k_cache = k_cache.clone()
        v_cache = v_cache.clone()
        k_cache[:, :, slot : slot + 1, :] = k_new
        v_cache[:, :, slot : slot + 1, :] = v_new

        valid = torch.arange(T_CACHE, device=x_t.device) <= step
        bias = torch.where(valid, torch.zeros(T_CACHE, device=x_t.device), torch.full((T_CACHE,), -1e9, device=x_t.device))
        scores = (q @ k_cache.transpose(-2, -1)) * (1.0 / math.sqrt(D_HEAD)) + bias.view(1, 1, 1, T_CACHE)
        aw = torch.softmax(scores, dim=-1)
        ao = (aw @ v_cache).transpose(1, 2).contiguous().view(B, D)
        x1 = x_t + ao @ self.wo

        f2 = c_t @ self.wfilm2
        g2, b2 = f2[:, :D], f2[:, D:]
        h2 = self.ln2(x1) * (1.0 + g2) + b2
        ff = (F.silu(h2 @ self.wgate) * (h2 @ self.wup)) @ self.wdown
        return x1 + ff, k_cache, v_cache


class BronzeGestureTransformer(nn.Module):
    def __init__(self):
        super().__init__()
        self.wc1 = nn.Parameter(torch.randn(COND_DIM, C_EMB) * (1.0 / math.sqrt(COND_DIM)))
        self.bc1 = nn.Parameter(torch.zeros(C_EMB))
        self.win = nn.Parameter(torch.randn(IN_DIM, D_MODEL) * (1.0 / math.sqrt(IN_DIM)))
        self.bin = nn.Parameter(torch.zeros(D_MODEL))
        self.layers = nn.ModuleList([FiLMRoPELayer() for _ in range(N_LAYERS)])
        self.ln_f = RMSNorm(D_MODEL)
        self.wout = nn.Parameter(torch.randn(D_MODEL, CTRL_DIM) * (0.35 / math.sqrt(D_MODEL)))
        self.bout = nn.Parameter(torch.zeros(CTRL_DIM))

    def forward(self, in_tok, cond, attn_mask):
        c_emb = F.silu(cond @ self.wc1 + self.bc1)
        x = in_tok @ self.win + self.bin
        for lyr in self.layers:
            x = lyr(x, c_emb, attn_mask)
        logits = self.ln_f(x) @ self.wout + self.bout
        return torch.sigmoid(logits)

    def rollout_kv(self, g_oh, fb_seq, clk_mat):
        """Autoregressive closed-loop KV-cache rollout matching DGenLisp exactly!"""
        B, T, _ = fb_seq.shape
        device = fb_seq.device
        ks = [torch.zeros(B, N_HEADS, T_CACHE, D_HEAD, device=device) for _ in range(N_LAYERS)]
        vs = [torch.zeros(B, N_HEADS, T_CACHE, D_HEAD, device=device) for _ in range(N_LAYERS)]
        prev = torch.zeros(B, CTRL_DIM, device=device)
        outs = []
        for t in range(T):
            cond_t = torch.cat([g_oh, clk_mat[t : t + 1].expand(B, -1)], dim=-1)
            c_t = F.silu(cond_t @ self.wc1 + self.bc1)
            in_t = torch.cat([prev, fb_seq[:, t, :]], dim=-1)
            x = in_t @ self.win + self.bin
            for li, lyr in enumerate(self.layers):
                x, ks[li], vs[li] = lyr.step_kv(x, c_t, t, ks[li], vs[li])
            y = torch.sigmoid(self.ln_f(x) @ self.wout + self.bout)
            outs.append(y)
            prev = y
        return torch.stack(outs, dim=1)


def sample_batch(clips_ctrl, clips_fb, gids, clk_np, batch_size=64, rng=None):
    in_b = np.zeros((batch_size, SEQ_LEN, IN_DIM), dtype=np.float32)
    tgt_b = np.zeros((batch_size, SEQ_LEN, CTRL_DIM), dtype=np.float32)
    cond_b = np.zeros((batch_size, SEQ_LEN, COND_DIM), dtype=np.float32)
    fb_b = np.zeros((batch_size, SEQ_LEN, FB_DIM), dtype=np.float32)
    g_b = np.zeros((batch_size, N_GEST), dtype=np.float32)

    # Balanced class sampling across all 8 gesture classes!
    by_class = [[] for _ in range(N_GEST)]
    for i, g in enumerate(gids):
        by_class[int(g)].append(i)

    for b in range(batch_size):
        gid = b % N_GEST
        ci = by_class[gid][int(rng.integers(0, len(by_class[gid])))]
        c_arr = clips_ctrl[ci]
        f_arr = clips_fb[ci]
        L = len(c_arr)
        # 35% start at onset, 65% active interior window (learns expressive rolls/swells/bows cleanly!)
        if L <= SEQ_LEN:
            pad = SEQ_LEN - L
            c_seq = np.pad(c_arr, ((0, pad), (0, 0)), mode="edge")
            f_seq = np.pad(f_arr, ((0, pad), (0, 0)), mode="edge")
        elif rng.random() < 0.35:
            c_seq = c_arr[:SEQ_LEN].copy()
            f_seq = f_arr[:SEQ_LEN].copy()
        else:
            s0 = int(rng.integers(0, L - SEQ_LEN + 1))
            c_seq = c_arr[s0 : s0 + SEQ_LEN].copy()
            f_seq = f_arr[s0 : s0 + SEQ_LEN].copy()

        # 1-step causal feedback + 50% feedback dropout so the transformer learns rich autonomous
        # roll/scrape/bow trajectories from its KV cache (never collapsing when fb=0 at note onset!)
        prev = np.zeros_like(c_seq)
        prev[1:] = c_seq[:-1]
        prev = np.clip(prev + rng.normal(0.0, 0.035, prev.shape).astype(np.float32), 0.0, 1.0)
        f_prev = np.zeros_like(f_seq)
        f_prev[1:] = f_seq[:-1]
        f_aug = np.clip(f_prev * rng.uniform(0.5, 1.2) + rng.normal(0.0, 0.025, f_seq.shape).astype(np.float32), 0.0, 1.0)
        if rng.random() < 0.55:
            f_aug *= 0.0

        in_b[b] = np.concatenate([prev, f_aug], axis=-1)
        tgt_b[b] = c_seq
        fb_b[b] = f_seq
        g_b[b, gid] = 1.0
        cond_b[b, :, gid] = 1.0
        cond_b[b, :, N_GEST:] = clk_np

    return (
        torch.tensor(in_b),
        torch.tensor(tgt_b),
        torch.tensor(cond_b),
        torch.tensor(fb_b),
        torch.tensor(g_b),
    )


def main():
    t0 = time.time()
    torch.manual_seed(42)
    rng = np.random.default_rng(42)
    data = np.load(IN_NPZ)
    meta = json.load(open(IN_META))
    n_clips = int(data["n_clips"])
    gids = data["gids"]
    xy = data["xy"]
    clips_ctrl = [data[f"ctrl_{i}"] for i in range(n_clips)]
    clips_fb = [data[f"fb_{i}"] for i in range(n_clips)]

    clk_np = build_clock_matrix(SEQ_LEN)
    clk_t = torch.tensor(clk_np)
    device = torch.device("mps" if torch.backends.mps.is_available() else "cpu")
    print(f"Training Bronze 2-Layer KV-Cache Gesture Transformer on {device} ({n_clips} clips, 8 gestures)...", flush=True)

    model = BronzeGestureTransformer().to(device)
    attn_mask = streaming_llm_mask(SEQ_LEN, device=device)
    opt = torch.optim.AdamW(model.parameters(), lr=3.5e-3, weight_decay=1e-4)
    n_steps = 900
    sched = torch.optim.lr_scheduler.CosineAnnealingLR(opt, T_max=n_steps, eta_min=2e-4)

    for st in range(1, n_steps + 1):
        in_b, tgt_b, cond_b, fb_b, g_b = sample_batch(clips_ctrl, clips_fb, gids, clk_np, batch_size=64, rng=rng)
        in_b, tgt_b, cond_b = in_b.to(device), tgt_b.to(device), cond_b.to(device)

        # Scheduled sampling + 2-pass self-feeding + explicit closed-loop 32-step zero-fb unroll!
        if st > 150 and (st % 2 == 0):
            with torch.no_grad():
                pred0 = model(in_b, cond_b, attn_mask)
            in_ss = in_b.clone()
            in_ss[:, 1:, :CTRL_DIM] = 0.75 * pred0[:, :-1, :] + 0.25 * in_b[:, 1:, :CTRL_DIM]
            in_ss[:, :, CTRL_DIM:] = 0.0  # force autonomous closed-loop recovery!
            pred = model(in_ss, cond_b, attn_mask)
        else:
            pred = model(in_b, cond_b, attn_mask)

        # Trajectory + velocity + temporal-std preservation loss (prevents flat mean-collapse!)
        l_mae = F.l1_loss(pred, tgt_b)
        l_mse = F.mse_loss(pred, tgt_b)
        l_vel = F.l1_loss(pred[:, 1:] - pred[:, :-1], tgt_b[:, 1:] - tgt_b[:, :-1])
        l_std = F.l1_loss(pred.std(dim=1), tgt_b.std(dim=1))
        loss = l_mae + 0.5 * l_mse + 0.65 * l_vel + 0.35 * l_std

        # Every 6th step: true 24-step autoregressive closed-loop KV unroll loss (zero fb)!
        if st > 200 and (st % 6 == 0):
            sub_b = 16
            g_sub = g_b[:sub_b].to(device)
            fb_z = torch.zeros(sub_b, 24, FB_DIM, device=device)
            y_ar = model.rollout_kv(g_sub, fb_z, clk_t[:24].to(device))
            loss = loss + 0.65 * F.l1_loss(y_ar, tgt_b[:sub_b, :24, :]) + 0.30 * F.l1_loss(y_ar.std(dim=1), tgt_b[:sub_b, :24, :].std(dim=1))

        opt.zero_grad()
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        opt.step()
        sched.step()

        if st % 150 == 0 or st == n_steps:
            print(f"  step {st:4d}/{n_steps} | loss={loss.item():.4f} (mae={l_mae.item():.4f}, vel={l_vel.item():.4f}) | {time.time()-t0:.1f}s", flush=True)

    # Evaluate free-running 128-step StreamingLLM KV-cache rollout on CPU (bit-for-bit DGenLisp reference!)
    model_cpu = model.to("cpu").eval()
    mask_cpu = streaming_llm_mask(SEQ_LEN, device="cpu")
    with torch.no_grad():
        # Verify parallel forward == sequential step_kv on same teacher-forced sequence!
        in_test, tgt_test, cond_test, fb_test, g_test = sample_batch(clips_ctrl, clips_fb, gids, clk_np, batch_size=8, rng=np.random.default_rng(99))
        y_par = model_cpu(in_test, cond_test, mask_cpu)
        # Sequential KV teacher-forced parity check
        ks = [torch.zeros(8, N_HEADS, T_CACHE, D_HEAD) for _ in range(N_LAYERS)]
        vs = [torch.zeros(8, N_HEADS, T_CACHE, D_HEAD) for _ in range(N_LAYERS)]
        seq_outs = []
        for t in range(SEQ_LEN):
            c_t = F.silu(cond_test[:, t, :] @ model_cpu.wc1 + model_cpu.bc1)
            x = in_test[:, t, :] @ model_cpu.win + model_cpu.bin
            for li, lyr in enumerate(model_cpu.layers):
                x, ks[li], vs[li] = lyr.step_kv(x, c_t, t, ks[li], vs[li])
            seq_outs.append(torch.sigmoid(model_cpu.ln_f(x) @ model_cpu.wout + model_cpu.bout))
        y_seq = torch.stack(seq_outs, dim=1)
        kv_tf_diff = float((y_par - y_seq).abs().max().item())

        # Free-running 128-step closed-loop KV rollout across all 8 gesture classes!
        g_eye = torch.eye(N_GEST)
        fb_zero = torch.zeros(N_GEST, SEQ_LEN, FB_DIM)
        y_roll = model_cpu.rollout_kv(g_eye, fb_zero, clk_t)
        print(f"\nTeacher-forced parallel vs KV-cache max abs diff: {kv_tf_diff:.2e}")
        print("Free-running 128-step KV rollout (zero external feedback) per gesture:")
        for g in range(N_GEST):
            m_g = y_roll[g].mean(dim=0).numpy()
            s_g = y_roll[g].std(dim=0).numpy()
            lbl = meta["classes"][g]["label"]
            print(f"  {g} {lbl:14s}: mean=[{m_g[0]:.2f} {m_g[1]:.2f} {m_g[2]:.2f} {m_g[3]:.2f} {m_g[4]:.2f} {m_g[5]:.2f}] std=[{s_g[0]:.2f} {s_g[1]:.2f} {s_g[2]:.2f} {s_g[3]:.2f}]")

        # Save 40-step zero-feedback golden parity trajectory for exact DGenLisp parity test!
        parity_ref = y_roll[:, :40, :].numpy()  # [8, 40, 6]
        np.save(os.path.join(W_DIR, "parity_ref_40.npy"), parity_ref)

    # Export all DGenLisp JSON weight tensors!
    save_json_tensor(os.path.join(W_DIR, "wc1.json"), model_cpu.wc1.detach().numpy())
    save_json_tensor(os.path.join(W_DIR, "bc1.json"), model_cpu.bc1.detach().numpy())
    save_json_tensor(os.path.join(W_DIR, "win.json"), model_cpu.win.detach().numpy())
    save_json_tensor(os.path.join(W_DIR, "bin.json"), model_cpu.bin.detach().numpy())
    save_json_tensor(os.path.join(W_DIR, "lnf.json"), model_cpu.ln_f.weight.detach().numpy())
    save_json_tensor(os.path.join(W_DIR, "wout.json"), model_cpu.wout.detach().numpy())
    save_json_tensor(os.path.join(W_DIR, "bout.json"), model_cpu.bout.detach().numpy())

    for li, lyr in enumerate(model_cpu.layers):
        p = f"l{li}_"
        save_json_tensor(os.path.join(W_DIR, p + "ln1.json"), lyr.ln1.weight.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wf1.json"), lyr.wfilm1.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wq.json"), lyr.wq.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wk.json"), lyr.wk.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wv.json"), lyr.wv.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wo.json"), lyr.wo.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "ln2.json"), lyr.ln2.weight.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wf2.json"), lyr.wfilm2.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wg.json"), lyr.wgate.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wu.json"), lyr.wup.detach().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wd.json"), lyr.wdown.detach().numpy())

    # Save gesture metadata + 2D PCA coordinates for UI & DSP!
    save_json_tensor(os.path.join(W_DIR, "gest_x.json"), xy[:, 0])
    save_json_tensor(os.path.join(W_DIR, "gest_y.json"), xy[:, 1])
    with open(os.path.join(W_DIR, "gesture_meta.json"), "w") as f:
        json.dump({
            "n_layers": N_LAYERS, "d_model": D_MODEL, "n_heads": N_HEADS, "d_head": D_HEAD,
            "d_ff": D_FF, "c_emb": C_EMB, "t_cache": T_CACHE, "n_sinks": N_SINKS,
            "hop": HOP, "ctrl_dim": CTRL_DIM, "fb_dim": FB_DIM, "cond_dim": COND_DIM,
            "exp_periods": EXP_PERIODS.tolist(), "sin_periods": SIN_PERIODS.tolist(),
            "classes": meta["classes"],
        }, f, indent=2)
    print(f"\nExported 2-Layer KV-Cache Gesture Transformer weights -> {W_DIR}/ ({time.time()-t0:.1f}s total)")


if __name__ == "__main__":
    main()
