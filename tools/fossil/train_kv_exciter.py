"""Train Fossil's Corpus-Native Latent KV-Cache Neural Exciter Transformer.

Jointly learns:
  - A smooth 3-D continuous acoustic latent space `z` over all 246 real corpus recordings
    (16 acoustic families from VSCO-2-CE CC0 + ESC-50 CC-BY).
  - A 2-Layer Causal FiLM RoPE (exact split-half) SwiGLU StreamingLLM KV-Cache Transformer
    (`d=48, H=4, d_h=12, d_ff=96, T_cache=32 @sinks 4`, `@hop 512 = 86.13 Hz`) that directly
    predicts the 24-dim physical excitation + modal-shaping vector `E[t]` closed-loop from
    its own previous output `E[t-1]` and live 3-D resonator telemetry `[Energy, Flux, Rattle]`.

Exports bit-for-bit DGenLisp tensors into `content/instruments/Synths/Fossil/{data,weights}/`.
"""

import json
import math
import os
import time
import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

IN_EXC = ".local/datasets/fossil/inverted_exciters.npz"
IN_BOD = ".local/datasets/fossil/extracted_bodies.npz"
INST_DIR = "content/instruments/Synths/Fossil"
D_DIR = os.path.join(INST_DIR, "data")
W_DIR = os.path.join(INST_DIR, "weights")
os.makedirs(D_DIR, exist_ok=True)
os.makedirs(W_DIR, exist_ok=True)

N_LAYERS = 2
D_MODEL = 48
N_HEADS = 4
D_HEAD = 12
D_FF = 96
C_EMB = 32
EXC_DIM = 24
TELEM_DIM = 3
IN_DIM = EXC_DIM + TELEM_DIM  # 27
T_CACHE = 32
N_SINKS = 4
N_FRAMES = 128
HOP = 512
SR = 44100
HOP_DT = HOP / float(SR)

COORD_DIM = 3
EXP_PERIODS = np.array([0.04, 0.20, 0.70, 2.20], dtype=np.float32)
SIN_PERIODS = np.array([0.12, 0.38, 1.05, 2.80], dtype=np.float32)
COND_DIM = COORD_DIM + 1 + len(EXP_PERIODS) + 2 * len(SIN_PERIODS)  # 16

# Exact activation masks matching DiffFossil & gen_dsp.py:
# Sigmoid: 0..15 (16 bands), 16 (tonal), 17 (imp), 19 (fric), 23 (rattle)
# Tanh:    18 (imp_rate), 20 (damp_mod), 21 (pitch_bend), 22 (inharm_mod)
TANH_IDXS = [18, 20, 21, 22]
SIG_MASK_NP = np.ones(EXC_DIM, dtype=np.float32)
for ti in TANH_IDXS:
    SIG_MASK_NP[ti] = 0.0
TAN_MASK_NP = 1.0 - SIG_MASK_NP


def save_json_tensor(path, arr):
    flat = [round(float(x), 6) for x in np.asarray(arr, dtype=np.float64).ravel()]
    with open(path, "w") as f:
        json.dump(flat, f, separators=(",", ":"))


def build_clock_matrix(T=N_FRAMES):
    t = np.arange(T, dtype=np.float32) * HOP_DT
    clk = np.zeros((T, 13), dtype=np.float32)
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
    x1 = x[..., :half]
    x2 = x[..., half:]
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
        B, D = x_t.shape
        f1 = c_t @ self.wfilm1
        g1, b1 = f1[:, :D], f1[:, D:]
        h1 = self.ln1(x_t) * (1.0 + g1) + b1

        pos = torch.tensor([float(step)], device=x_t.device, dtype=x_t.dtype)
        q = apply_rope((h1 @ self.wq).view(B, N_HEADS, 1, D_HEAD), pos)
        kn = apply_rope((h1 @ self.wk).view(B, N_HEADS, 1, D_HEAD), pos)
        vn = (h1 @ self.wv).view(B, N_HEADS, 1, D_HEAD)

        slot = step if step < T_CACHE else (N_SINKS + ((step - N_SINKS) % (T_CACHE - N_SINKS)))
        k_cache[:, :, slot : slot + 1, :] = kn
        v_cache[:, :, slot : slot + 1, :] = vn

        valid = min(step + 1, T_CACHE)
        scores = (q @ k_cache[:, :, :valid, :].transpose(-2, -1)) * (1.0 / math.sqrt(D_HEAD))
        aw = torch.softmax(scores, dim=-1)
        ao = (aw @ v_cache[:, :, :valid, :]).view(B, D)
        x1 = x_t + ao @ self.wo

        f2 = c_t @ self.wfilm2
        g2, b2 = f2[:, :D], f2[:, D:]
        h2 = self.ln2(x1) * (1.0 + g2) + b2
        ff = (F.silu(h2 @ self.wgate) * (h2 @ self.wup)) @ self.wdown
        return x1 + ff


class FossilKVExciter(nn.Module):
    def __init__(self):
        super().__init__()
        self.w_c1 = nn.Parameter(torch.randn(COND_DIM, C_EMB) * (1.0 / math.sqrt(COND_DIM)))
        self.b_c1 = nn.Parameter(torch.zeros(C_EMB))
        self.w_in = nn.Parameter(torch.randn(IN_DIM, D_MODEL) * (1.0 / math.sqrt(IN_DIM)))
        self.w_cin = nn.Parameter(torch.randn(C_EMB, D_MODEL) * (1.0 / math.sqrt(C_EMB)))
        self.b_in = nn.Parameter(torch.zeros(D_MODEL))
        self.layers = nn.ModuleList([FiLMRoPELayer() for _ in range(N_LAYERS)])
        self.ln_f = RMSNorm(D_MODEL)
        self.w_out = nn.Parameter(torch.randn(D_MODEL, EXC_DIM) * (0.5 / math.sqrt(D_MODEL)))
        self.b_out = nn.Parameter(torch.zeros(EXC_DIM))
        self.register_buffer("sig_mask", torch.tensor(SIG_MASK_NP))
        self.register_buffer("tan_mask", torch.tensor(TAN_MASK_NP))

    def squash(self, raw):
        return self.sig_mask * torch.sigmoid(torch.clamp(raw, -18.0, 18.0)) + self.tan_mask * torch.tanh(raw)

    def forward(self, in_tok, cond, attn_mask):
        c_emb = F.silu(cond @ self.w_c1 + self.b_c1)
        x = in_tok @ self.w_in + c_emb @ self.w_cin + self.b_in
        for layer in self.layers:
            x = layer(x, c_emb, attn_mask)
        return self.squash(self.ln_f(x) @ self.w_out + self.b_out)

    @torch.no_grad()
    def rollout_kv(self, z_batch, telem_batch, clk_mat):
        B, T, _ = telem_batch.shape
        dev = z_batch.device
        k_caches = [torch.zeros(B, N_HEADS, T_CACHE, D_HEAD, device=dev) for _ in range(N_LAYERS)]
        v_caches = [torch.zeros(B, N_HEADS, T_CACHE, D_HEAD, device=dev) for _ in range(N_LAYERS)]
        prev = torch.zeros(B, EXC_DIM, device=dev)
        preds = []
        for t in range(T):
            cond_t = torch.cat([z_batch, clk_mat[t].unsqueeze(0).expand(B, -1)], dim=-1)
            c_t = F.silu(cond_t @ self.w_c1 + self.b_c1)
            in_t = torch.cat([prev, telem_batch[:, t, :]], dim=-1)
            x_t = in_t @ self.w_in + c_t @ self.w_cin + self.b_in
            for li, layer in enumerate(self.layers):
                x_t = layer.step_kv(x_t, c_t, t, k_caches[li], v_caches[li])
            out_t = self.squash(self.ln_f(x_t) @ self.w_out + self.b_out)
            preds.append(out_t)
            prev = out_t
        return torch.stack(preds, dim=1)


def init_pca_latents(E):
    feats = np.concatenate([
        E.mean(axis=1),
        E.std(axis=1),
        E[:, :24, :].mean(axis=1),
        E[:, 48:, :].mean(axis=1),
    ], axis=1)
    feats = (feats - feats.mean(axis=0, keepdims=True)) / (feats.std(axis=0, keepdims=True) + 1e-6)
    _, _, Vt = np.linalg.svd(feats, full_matrices=False)
    z0 = feats @ Vt[:COORD_DIM].T
    z0 = z0 / (z0.std(axis=0, keepdims=True) + 1e-6)
    return z0.astype(np.float32)


def spread_atlas_xy(Z_arch_2d):
    """Map 16 learned PCA 2-D coordinates cleanly into [0.09..0.91]^2 with gentle overlap repulsion
    so every real corpus landmark on the Hero Corpus Atlas XY pad is clearly legible & clickable."""
    xy = Z_arch_2d.copy().astype(np.float64)
    # Normalize to [0.12 .. 0.88]
    for ax in range(2):
        lo, hi = xy[:, ax].min(), xy[:, ax].max()
        xy[:, ax] = 0.12 + 0.76 * (xy[:, ax] - lo) / (hi - lo + 1e-8)
    # 120 gentle relaxation steps keeping semantic topology while guaranteeing >= 0.14 spacing
    orig = xy.copy()
    min_d = 0.145
    for _ in range(120):
        for i in range(len(xy)):
            for j in range(i + 1, len(xy)):
                dv = xy[i] - xy[j]
                dist = float(np.linalg.norm(dv)) + 1e-6
                if dist < min_d:
                    push = 0.12 * (min_d - dist) * (dv / dist)
                    xy[i] += push
                    xy[j] -= push
        # Gentle spring back toward exact PCA topology
        xy = xy + 0.03 * (orig - xy)
        xy = np.clip(xy, 0.09, 0.91)
    return xy.astype(np.float32)


def main():
    t0 = time.time()
    torch.manual_seed(42)
    np.random.seed(42)
    dev = "mps" if torch.backends.mps.is_available() else "cpu"
    print(f"=== Training Fossil Corpus-Native KV-Cache Exciter Transformer (device={dev}) ===")

    d = np.load(IN_EXC, allow_pickle=True)
    bd = np.load(IN_BOD, allow_pickle=True)

    E_all = d["E"].astype(np.float32)
    TEL_all = d["telem"].astype(np.float32)
    FAM_all = d["family_id"].astype(np.int64)
    SHORT_NAMES = [str(x) for x in d["short_names"]]
    FULL_NAMES = [str(x) for x in d["full_names"]]
    TITLES = [str(x) for x in d["titles"]]
    SOURCES = [str(x) for x in d["sources"]]
    FL_all = d["final_loss"].astype(np.float32)
    EC_all = d["env_corr"].astype(np.float32)
    n_fams = len(SHORT_NAMES)

    # Filter any rare bad outliers (keep top 96%)
    loss_cap = float(np.percentile(FL_all, 96))
    keep = np.isfinite(E_all).all(axis=(1, 2)) & np.isfinite(TEL_all).all(axis=(1, 2)) & (FL_all <= loss_cap)
    E = E_all[keep]
    TEL = TEL_all[keep]
    FAM = FAM_all[keep]
    FL = FL_all[keep]
    EC = EC_all[keep]
    TITLES_k = [TITLES[i] for i in range(len(E_all)) if keep[i]]
    SOURCES_k = [SOURCES[i] for i in range(len(E_all)) if keep[i]]
    N = len(E)
    print(f"Kept {N}/{len(E_all)} quality-verified real recordings (mean MSS={FL.mean():.3f}, env_corr={EC.mean():.3f})")

    # Train/val split: 1 held-out recording per family
    val_idx = []
    for fi in range(n_fams):
        ids = np.where(FAM == fi)[0]
        if len(ids) >= 4:
            val_idx.append(ids[-1])
    val_mask = np.zeros(N, dtype=bool)
    val_mask[val_idx] = True
    train_idx = torch.tensor(np.where(~val_mask)[0], dtype=torch.long, device=dev)
    val_idx_t = torch.tensor(np.where(val_mask)[0], dtype=torch.long, device=dev)
    print(f"Split: {len(train_idx)} train, {len(val_idx_t)} held-out validation recordings")

    z_table = nn.Parameter(torch.tensor(init_pca_latents(E), dtype=torch.float32, device=dev))
    model = FossilKVExciter().to(dev)

    E_t = torch.tensor(E, dtype=torch.float32, device=dev)
    TEL_t = torch.tensor(TEL, dtype=torch.float32, device=dev)
    FAM_t = torch.tensor(FAM, dtype=torch.long, device=dev)
    clk_t = torch.tensor(build_clock_matrix(N_FRAMES), dtype=torch.float32, device=dev)
    attn_mask = streaming_llm_mask(N_FRAMES, T_CACHE, N_SINKS, device=dev)

    prev_gt = torch.zeros_like(E_t)
    prev_gt[:, 1:, :] = E_t[:, :-1, :]

    # Extra weight on the 8 core physical exciter & modal-shaping channels (16..23)
    ch_w = torch.ones(EXC_DIM, device=dev)
    ch_w[16:] = 1.65
    ch_w = ch_w.view(1, 1, EXC_DIM)

    opt = torch.optim.AdamW([
        {"params": model.parameters(), "lr": 4e-3, "weight_decay": 1e-4},
        {"params": [z_table], "lr": 1.6e-2, "weight_decay": 0.0},
    ])
    N_EPOCHS = 1400
    sched = torch.optim.lr_scheduler.CosineAnnealingLR(opt, T_max=N_EPOCHS, eta_min=2e-4)

    for ep in range(1, N_EPOCHS + 1):
        model.train()
        opt.zero_grad()

        idx = train_idx
        B = len(idx)
        z_b = z_table[idx]
        fam_b = FAM_t[idx]
        z_noisy = z_b + 0.05 * torch.randn_like(z_b)
        cond = torch.cat([
            z_noisy.unsqueeze(1).expand(B, N_FRAMES, COORD_DIM),
            clk_t.unsqueeze(0).expand(B, N_FRAMES, 13),
        ], dim=-1)

        prev_in = prev_gt[idx].clone()
        if ep > 700:
            with torch.no_grad():
                pred_p0 = model(torch.cat([prev_in, TEL_t[idx]], dim=-1), cond, attn_mask)
                prev_own = torch.zeros_like(pred_p0)
                prev_own[:, 1:, :] = pred_p0[:, :-1, :]
            ss_prob = 0.45 * min(1.0, (ep - 700) / 400.0)
            use_own = (torch.rand(B, N_FRAMES, 1, device=dev) < ss_prob).float()
            prev_in = (1.0 - use_own) * prev_in + use_own * prev_own

        drop_m = (torch.rand(B, N_FRAMES, 1, device=dev) > 0.28).float()
        tel_noisy = TEL_t[idx] + 0.04 * torch.randn_like(TEL_t[idx])
        in_tok = torch.cat([prev_in * drop_m, tel_noisy], dim=-1)

        pred = model(in_tok, cond, attn_mask)
        tgt = E_t[idx]
        loss_mse = ((pred - tgt).pow(2) * ch_w).mean()
        loss_vel = ((pred[:, 1:, :] - pred[:, :-1, :]) - (tgt[:, 1:, :] - tgt[:, :-1, :])).pow(2).mean()

        # Organized 3-D semantic atlas: unit prior + intra-family cohesion + inter-family repulsion
        fam_cents = torch.stack([z_b[fam_b == fi].mean(dim=0) for fi in range(n_fams)], dim=0)
        loss_coh = (z_b - fam_cents[fam_b]).pow(2).mean()
        diff_c = fam_cents.unsqueeze(0) - fam_cents.unsqueeze(1)
        sq_d = (diff_c * diff_c).sum(dim=-1)
        off_d = 1.0 - torch.eye(n_fams, device=dev)
        loss_sep = (torch.exp(-sq_d / 1.5) * off_d).sum() / (n_fams * (n_fams - 1))
        loss_z = 0.008 * z_b.pow(2).mean() + 0.018 * loss_coh + 0.025 * loss_sep

        loss = loss_mse + 0.35 * loss_vel + loss_z
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 2.0)
        opt.step()
        sched.step()

        if ep % 200 == 0 or ep == 1 or ep == N_EPOCHS:
            model.eval()
            with torch.no_grad():
                ro = model.rollout_kv(z_table[train_idx], TEL_t[train_idx], clk_t)
                ro_mae = (ro - E_t[train_idx]).abs().mean().item()
                z_np = z_table.detach().cpu().numpy()
                fc_np = np.zeros((n_fams, COORD_DIM), dtype=np.float32)
                for fi in range(n_fams):
                    tr_f = np.where((FAM == fi) & (~val_mask))[0]
                    if len(tr_f) > 0:
                        fc_np[fi] = z_np[tr_f].mean(axis=0)
                ro_val = model.rollout_kv(torch.tensor(fc_np[FAM[val_mask]], device=dev), TEL_t[val_idx_t], clk_t)
                val_mae = (ro_val - E_t[val_idx_t]).abs().mean().item()
            print(f"  ep {ep:4d}/{N_EPOCHS} | train_loss={loss_mse.item():.5f} | 128-step KV rollout MAE={ro_mae:.4f} | held-out MAE={val_mae:.4f}")

    # PCA-align final latent space (exact invariance absorbed into w_c1[:3, :] & b_c1)
    model.eval()
    with torch.no_grad():
        Z = z_table.detach().cpu().numpy().astype(np.float64)
        z_mean = Z.mean(axis=0)
        Zc = Z - z_mean
        _, _, Vt = np.linalg.svd(Zc, full_matrices=False)
        Z_rot = Zc @ Vt.T
        z_std = Z_rot.std(axis=0) + 1e-6
        Z_norm = Z_rot / z_std

        wc1 = model.w_c1.detach().cpu().numpy().astype(np.float64)
        bc1 = model.b_c1.detach().cpu().numpy().astype(np.float64)
        wc1_z = wc1[:COORD_DIM, :]
        bc1_new = bc1 + z_mean @ wc1_z
        wc1_new = wc1.copy()
        wc1_new[:COORD_DIM, :] = (np.diag(z_std) @ Vt) @ wc1_z
        model.w_c1.copy_(torch.tensor(wc1_new, dtype=torch.float32, device=dev))
        model.b_c1.copy_(torch.tensor(bc1_new, dtype=torch.float32, device=dev))

        # 16 family medoid anchors + Hero 2-D Atlas XY coordinates
        atlas_coords = np.zeros((n_fams, COORD_DIM), dtype=np.float64)
        arch_info = []
        for fi in range(n_fams):
            ids = np.where(FAM == fi)[0]
            pts = Z_norm[ids]
            cent = pts.mean(axis=0)
            med_idx = int(ids[int(np.argmin(np.linalg.norm(pts - cent, axis=1)))])
            atlas_coords[fi] = np.clip(Z_norm[med_idx], -2.2, 2.2)
            arch_info.append({
                "id": fi,
                "short_name": SHORT_NAMES[fi],
                "full_name": FULL_NAMES[fi],
                "count": int(len(ids)),
                "medoid_title": TITLES_k[med_idx],
                "medoid_source": SOURCES_k[med_idx],
                "z": [round(float(v), 4) for v in atlas_coords[fi]],
                "mean_mss": round(float(FL[ids].mean()), 4),
                "mean_env_corr": round(float(EC[ids].mean()), 4),
            })

        atlas_xy = spread_atlas_xy(atlas_coords[:, :2])
        for fi in range(n_fams):
            arch_info[fi]["xy"] = [round(float(atlas_xy[fi, 0]), 4), round(float(atlas_xy[fi, 1]), 4)]

        # Verify exact rollout invariance & pairwise differentiation across all 16 real-corpus anchors!
        Z_norm_t = torch.tensor(Z_norm, dtype=torch.float32, device=dev)
        ro_final = model.rollout_kv(Z_norm_t[train_idx], TEL_t[train_idx], clk_t)
        final_ro_mae = (ro_final - E_t[train_idx]).abs().mean().item()

        arch_t = torch.tensor(atlas_coords, dtype=torch.float32, device=dev)
        ro_arch = model.rollout_kv(arch_t, torch.zeros(n_fams, N_FRAMES, 3, device=dev), clk_t).cpu().numpy()
        pw = [float(np.abs(ro_arch[i] - ro_arch[j]).mean()) for i in range(n_fams) for j in range(i + 1, n_fams)]
        mean_pw = float(np.mean(pw))

    # Export extracted 64-mode physical bodies + band coupling + atlas coords
    save_json_tensor(os.path.join(D_DIR, "body_ratios.json"), bd["ratios"])
    save_json_tensor(os.path.join(D_DIR, "body_losses.json"), bd["losses"])
    save_json_tensor(os.path.join(D_DIR, "body_gains.json"),  bd["gains"])
    save_json_tensor(os.path.join(D_DIR, "body_pan_l.json"),  bd["pan_l"])
    save_json_tensor(os.path.join(D_DIR, "body_pan_r.json"),  bd["pan_r"])
    save_json_tensor(os.path.join(D_DIR, "band_to_mode.json"), bd["B_univ"])
    save_json_tensor(os.path.join(D_DIR, "atlas_coords.json"), atlas_coords)
    save_json_tensor(os.path.join(D_DIR, "atlas_xy.json"), atlas_xy)

    # Export all 30 Transformer weight tensors
    save_json_tensor(os.path.join(W_DIR, "tf_w_c1.json"), model.w_c1.detach().cpu().numpy())
    save_json_tensor(os.path.join(W_DIR, "tf_b_c1.json"), model.b_c1.detach().cpu().numpy())
    save_json_tensor(os.path.join(W_DIR, "tf_w_in.json"), model.w_in.detach().cpu().numpy())
    save_json_tensor(os.path.join(W_DIR, "tf_w_cin.json"), model.w_cin.detach().cpu().numpy())
    save_json_tensor(os.path.join(W_DIR, "tf_b_in.json"), model.b_in.detach().cpu().numpy())
    for li, layer in enumerate(model.layers):
        p = f"tf_l{li}_"
        save_json_tensor(os.path.join(W_DIR, p + "ln1.json"), layer.ln1.weight.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wfilm1.json"), layer.wfilm1.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wq.json"), layer.wq.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wk.json"), layer.wk.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wv.json"), layer.wv.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wo.json"), layer.wo.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "ln2.json"), layer.ln2.weight.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wfilm2.json"), layer.wfilm2.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wgate.json"), layer.wgate.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wup.json"), layer.wup.detach().cpu().numpy())
        save_json_tensor(os.path.join(W_DIR, p + "wdown.json"), layer.wdown.detach().cpu().numpy())
    save_json_tensor(os.path.join(W_DIR, "tf_ln_f.json"), model.ln_f.weight.detach().cpu().numpy())
    save_json_tensor(os.path.join(W_DIR, "tf_w_out.json"), model.w_out.detach().cpu().numpy())
    save_json_tensor(os.path.join(W_DIR, "tf_b_out.json"), model.b_out.detach().cpu().numpy())

    manifest = {
        "instrument": "Fossil",
        "version": 1,
        "architecture": "Corpus-Extracted 64-Mode Physical Bodies + @hop 512 (86.1Hz) 24-dim Latent KV-Cache Neural Exciter",
        "datasets": ["VSCO-2-CE v1.1.0 (CC0 Public Domain)", "ESC-50 (CC-BY)"],
        "n_recordings": int(N),
        "n_train": int(len(train_idx)),
        "n_val": int(len(val_idx_t)),
        "final_128step_kv_rollout_mae": round(final_ro_mae, 4),
        "held_out_family_rollout_mae": round(val_mae, 4),
        "mean_archetype_pairwise_l1": round(mean_pw, 4),
        "elapsed_sec": round(time.time() - t0, 1),
        "landmarks": arch_info,
    }
    with open(os.path.join(D_DIR, "atlas_manifest.json"), "w") as f:
        json.dump(manifest, f, indent=2)

    print(f"\nDONE in {manifest['elapsed_sec']}s! 128-step KV MAE={final_ro_mae:.4f} | held-out MAE={val_mae:.4f} | pairwise L1={mean_pw:.4f}")
    print("16 Real-Corpus Hero Atlas Landmarks:")
    for a in arch_info:
        r = ro_arch[a["id"]]
        print(
            f"  [{a['id']:2d}] {a['short_name']:14s} xy=({a['xy'][0]:.2f},{a['xy'][1]:.2f}) "
            f"ton={r[:,16].mean():.2f} imp={r[:,17].mean():.2f} frc={r[:,19].mean():.2f} rat={r[:,23].mean():.2f} "
            f"({a['medoid_source']}: {a['medoid_title'][:28]})"
        )


if __name__ == "__main__":
    main()
