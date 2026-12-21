"""Train Crucible's 2-Layer Causal FiLM Split-Half RoPE SwiGLU StreamingLLM KV-Cache Overtone Transformer.

Architecture (designed for exact bit-for-bit DGenLisp parity at @hop 512 = 86.13 Hz):
  - Input token  [1, 27]: [prev_out(24), live_feedback(3)]
  - Conditioning [1, 23]: [regime_onehot(8), solid_xy(2), clock(13)] -> FiLM c_emb [1, 32]
  - 2 Layers: d_model=48, n_heads=4, d_head=12, d_ff=96, T_cache=32 (@sinks 4)
  - Output       [1, 24] in [0, 1] via sigmoid:
      0..15 : 16-band real acoustic overtone-evolution trajectory
      16..21: 6 continuous physical exciter controls [rate, vel, bow, pos, wash, brt]
      22..23: 2 macro-physics controls [inharm_flux, plate_bloom]

Trained with 55% feedback dropout, teacher-forced sequence loss, AND explicit 24-step
closed-loop autoregressive unroll loss so free-running generation stays alive, sharp, and
material-specific for all 8 solids in Strike Bloom AND all 7 continuous metallic gestures!
"""

import json
import math
import os
import time

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

DATA_DIR = ".local/datasets/crucible_overtone"
OUT_DIR = "content/instruments/Synths/Crucible/weights"

SR = 44100.0
HOP = 512.0
DT = HOP / SR

N_REGIMES = 8
OUT_DIM = 24
FB_DIM = 3
IN_DIM = OUT_DIM + FB_DIM  # 27
COND_DIM = N_REGIMES + 2 + 13  # 23
C_EMB = 32
D_MODEL = 48
N_HEADS = 4
D_HEAD = 12
D_FF = 96
T_CACHE = 32
N_SINKS = 4
SEQ_LEN = 48

EXP_PERIODS = [0.05, 0.22, 0.80, 2.50]
SIN_PERIODS = [0.14, 0.42, 1.15, 3.10]


def make_clock_vec(age_sec: torch.Tensor, is_onset: torch.Tensor) -> torch.Tensor:
    parts = [is_onset.unsqueeze(-1)]
    for p in EXP_PERIODS:
        parts.append((1.0 - torch.exp(-age_sec / p)).unsqueeze(-1))
    for p in SIN_PERIODS:
        parts.append(torch.sin(2.0 * math.pi * age_sec / p).unsqueeze(-1))
    for p in SIN_PERIODS:
        parts.append(torch.cos(2.0 * math.pi * age_sec / p).unsqueeze(-1))
    return torch.cat(parts, dim=-1)


def apply_split_rope(x: torch.Tensor, pos: torch.Tensor) -> torch.Tensor:
    """Split-half RoPE matching DGenLisp exactly: x [..., D_HEAD], pos broadcastable."""
    half = D_HEAD // 2
    idx = torch.arange(half, device=x.device, dtype=x.dtype)
    inv_freq = 10000.0 ** (-2.0 * idx / D_HEAD)
    ang = pos.unsqueeze(-1) * inv_freq
    c = torch.cos(ang)
    s = torch.sin(ang)
    x0 = x[..., :half]
    x1 = x[..., half:]
    return torch.cat([x0 * c - x1 * s, x0 * s + x1 * c], dim=-1)


class SafeRMSNorm(nn.Module):
    def __init__(self, dim: int, eps: float = 1e-5):
        super().__init__()
        self.weight = nn.Parameter(torch.ones(dim))
        self.eps = eps

    def forward(self, x: torch.Tensor) -> torch.Tensor:
        ms = torch.mean(x * x, dim=-1, keepdim=True)
        return x * torch.rsqrt(ms + self.eps) * self.weight


class FiLMBlock(nn.Module):
    def __init__(self):
        super().__init__()
        self.ln1 = SafeRMSNorm(D_MODEL)
        self.wf1 = nn.Linear(C_EMB, 2 * D_MODEL, bias=False)
        self.wq = nn.Linear(D_MODEL, D_MODEL, bias=False)
        self.wk = nn.Linear(D_MODEL, D_MODEL, bias=False)
        self.wv = nn.Linear(D_MODEL, D_MODEL, bias=False)
        self.wo = nn.Linear(D_MODEL, D_MODEL, bias=False)

        self.ln2 = SafeRMSNorm(D_MODEL)
        self.wf2 = nn.Linear(C_EMB, 2 * D_MODEL, bias=False)
        self.wg = nn.Linear(D_MODEL, D_FF, bias=False)
        self.wu = nn.Linear(D_MODEL, D_FF, bias=False)
        self.wd = nn.Linear(D_FF, D_MODEL, bias=False)

    def forward_seq(self, x: torch.Tensor, c_emb: torch.Tensor, pos: torch.Tensor) -> torch.Tensor:
        B, T, _ = x.shape
        f1 = self.wf1(c_emb)
        g1, b1 = f1[..., :D_MODEL], f1[..., D_MODEL:]
        h1 = self.ln1(x) * (1.0 + g1) + b1

        q = self.wq(h1).view(B, T, N_HEADS, D_HEAD).transpose(1, 2)
        k = self.wk(h1).view(B, T, N_HEADS, D_HEAD).transpose(1, 2)
        v = self.wv(h1).view(B, T, N_HEADS, D_HEAD).transpose(1, 2)

        p = pos.unsqueeze(1)  # [B, 1, T]
        q = apply_split_rope(q, p)
        k = apply_split_rope(k, p)

        # StreamingLLM causal attention mask (attend to sinks [0..3] + most recent 28 slots)
        idx = torch.arange(T, device=x.device)
        q_i = idx[:, None]
        k_i = idx[None, :]
        causal = k_i <= q_i
        in_window = (k_i < N_SINKS) | ((q_i - k_i) < (T_CACHE - N_SINKS))
        mask = causal & in_window

        scores = torch.matmul(q, k.transpose(-2, -1)) * (1.0 / math.sqrt(D_HEAD))
        scores = scores.masked_fill(~mask[None, None, :, :], -1e9)
        aw = F.softmax(scores, dim=-1)
        attn_out = torch.matmul(aw, v).transpose(1, 2).contiguous().view(B, T, D_MODEL)
        x1 = x + self.wo(attn_out)

        f2 = self.wf2(c_emb)
        g2, b2 = f2[..., :D_MODEL], f2[..., D_MODEL:]
        h2 = self.ln2(x1) * (1.0 + g2) + b2
        x2 = x1 + self.wd(F.silu(self.wg(h2)) * self.wu(h2))
        return x2

    def step_kv(self, x: torch.Tensor, c_emb: torch.Tensor, step_idx: int,
                k_cache: torch.Tensor, v_cache: torch.Tensor):
        """Exact single-step StreamingLLM KV update matching DGenLisp bit-for-bit."""
        B = x.shape[0]
        f1 = self.wf1(c_emb)
        g1, b1 = f1[:, :D_MODEL], f1[:, D_MODEL:]
        h1 = self.ln1(x) * (1.0 + g1) + b1

        q = self.wq(h1).view(B, N_HEADS, 1, D_HEAD)
        k = self.wk(h1).view(B, N_HEADS, 1, D_HEAD)
        v = self.wv(h1).view(B, N_HEADS, 1, D_HEAD)

        p = torch.full((B, 1, 1), float(step_idx), device=x.device, dtype=x.dtype)
        q = apply_split_rope(q, p)
        k = apply_split_rope(k, p)

        slot = step_idx if step_idx < N_SINKS else (N_SINKS + ((step_idx - N_SINKS) % (T_CACHE - N_SINKS)))
        k_new = k_cache.clone()
        v_new = v_cache.clone()
        k_new[:, :, slot:slot + 1, :] = k
        v_new[:, :, slot:slot + 1, :] = v

        valid = torch.arange(T_CACHE, device=x.device) <= step_idx
        scores = torch.matmul(q, k_new.transpose(-2, -1)) * (1.0 / math.sqrt(D_HEAD))
        scores = scores.masked_fill(~valid[None, None, None, :], -1e9)
        aw = F.softmax(scores, dim=-1)
        attn_out = torch.matmul(aw, v_new).view(B, D_MODEL)
        x1 = x + self.wo(attn_out)

        f2 = self.wf2(c_emb)
        g2, b2 = f2[:, :D_MODEL], f2[:, D_MODEL:]
        h2 = self.ln2(x1) * (1.0 + g2) + b2
        x2 = x1 + self.wd(F.silu(self.wg(h2)) * self.wu(h2))
        return x2, k_new, v_new, aw


class CrucibleOvertoneKV(nn.Module):
    def __init__(self):
        super().__init__()
        self.wc1 = nn.Linear(COND_DIM, C_EMB, bias=True)
        self.win = nn.Linear(IN_DIM, D_MODEL, bias=True)
        self.l0 = FiLMBlock()
        self.l1 = FiLMBlock()
        self.lnf = SafeRMSNorm(D_MODEL)
        self.wout = nn.Linear(D_MODEL, OUT_DIM, bias=True)

    def forward_seq(self, in_tok: torch.Tensor, cond: torch.Tensor, pos: torch.Tensor) -> torch.Tensor:
        c_emb = F.silu(self.wc1(cond))
        x = self.win(in_tok)
        x = self.l0.forward_seq(x, c_emb, pos)
        x = self.l1.forward_seq(x, c_emb, pos)
        logits = torch.clamp(self.wout(self.lnf(x)), -12.0, 12.0)
        return torch.sigmoid(logits)

    def step_kv(self, in_tok: torch.Tensor, cond: torch.Tensor, step_idx: int, state):
        k0, v0, k1, v1 = state
        c_emb = F.silu(self.wc1(cond))
        x = self.win(in_tok)
        x, k0, v0, aw0 = self.l0.step_kv(x, c_emb, step_idx, k0, v0)
        x, k1, v1, aw1 = self.l1.step_kv(x, c_emb, step_idx, k1, v1)
        logits = torch.clamp(self.wout(self.lnf(x)), -12.0, 12.0)
        out = torch.sigmoid(logits)
        return out, (k0, v0, k1, v1), aw1


def export_weights(model: CrucibleOvertoneKV, meta: dict):
    os.makedirs(OUT_DIR, exist_ok=True)

    def dump(name, tensor):
        arr = tensor.detach().cpu().numpy().astype(np.float64)
        with open(os.path.join(OUT_DIR, f"{name}.json"), "w") as f:
            json.dump([round(float(v), 7) for v in arr.ravel()], f, separators=(",", ":"))

    dump("wc1", model.wc1.weight.T)
    dump("bc1", model.wc1.bias)
    dump("win", model.win.weight.T)
    dump("bin", model.win.bias)
    dump("lnf", model.lnf.weight)
    dump("wout", model.wout.weight.T)
    dump("bout", model.wout.bias)

    for li, blk in enumerate([model.l0, model.l1]):
        p = f"l{li}_"
        dump(p + "ln1", blk.ln1.weight)
        dump(p + "wf1", blk.wf1.weight.T)
        dump(p + "wq", blk.wq.weight.T)
        dump(p + "wk", blk.wk.weight.T)
        dump(p + "wv", blk.wv.weight.T)
        dump(p + "wo", blk.wo.weight.T)
        dump(p + "ln2", blk.ln2.weight)
        dump(p + "wf2", blk.wf2.weight.T)
        dump(p + "wg", blk.wg.weight.T)
        dump(p + "wu", blk.wu.weight.T)
        dump(p + "wd", blk.wd.weight.T)

    wmeta = {
        "n_layers": 2, "d_model": D_MODEL, "n_heads": N_HEADS, "d_head": D_HEAD,
        "d_ff": D_FF, "c_emb": C_EMB, "t_cache": T_CACHE, "n_sinks": N_SINKS,
        "hop": int(HOP), "out_dim": OUT_DIM, "fb_dim": FB_DIM, "in_dim": IN_DIM,
        "cond_dim": COND_DIM, "exp_periods": EXP_PERIODS, "sin_periods": SIN_PERIODS,
        "regimes": meta["regimes"],
    }
    with open(os.path.join(OUT_DIR, "overtone_meta.json"), "w") as f:
        json.dump(wmeta, f, indent=2)
    print(f"Exported Crucible KV weights -> {OUT_DIR}/")


def main():
    torch.manual_seed(42)
    np.random.seed(42)
    device = torch.device("mps" if torch.backends.mps.is_available() else "cpu")
    print(f"Training Crucible Overtone KV Transformer on {device}...")

    meta = json.load(open(os.path.join(DATA_DIR, "meta.json")))
    raw = np.load(os.path.join(DATA_DIR, "overtone_dataset.npz"))
    n_clips = int(raw["n_clips"])
    rids = raw["rids"]
    sids = raw["sids"]
    sxys = raw["sxys"]
    solid_xy = raw["solid_xy"]

    clips = []
    by_rid = {r: [] for r in range(N_REGIMES)}
    for i in range(n_clips):
        c = torch.tensor(raw[f"ctrl_{i}"], dtype=torch.float32)
        fb = torch.tensor(raw[f"fb_{i}"], dtype=torch.float32)
        rid = int(rids[i])
        sid = int(sids[i])
        sxy = torch.tensor(sxys[i], dtype=torch.float32)
        clips.append((c, fb, rid, sid, sxy))
        by_rid[rid].append(i)

    def sample_batch(batch_size: int, seq_len: int, from_onset_prob: float = 0.45):
        # Balanced sampling across all 8 regimes (and balanced across all 8 solids inside Strike Bloom!)
        in_list, tgt_list, cond_list, pos_list = [], [], [], []
        for b in range(batch_size):
            rid = b % N_REGIMES
            pool = by_rid[rid]
            ci = pool[np.random.randint(len(pool))]
            c, fb, rid, sid, sxy = clips[ci]
            T = c.shape[0]
            if T <= seq_len:
                pad_n = seq_len - T
                c_seg = torch.cat([c, c[-1:].repeat(pad_n, 1)], dim=0)
                fb_seg = torch.cat([fb, fb[-1:].repeat(pad_n, 1)], dim=0)
                s0 = 0
            else:
                if np.random.rand() < from_onset_prob:
                    s0 = 0
                else:
                    s0 = np.random.randint(0, T - seq_len)
                c_seg = c[s0:s0 + seq_len]
                fb_seg = fb[s0:s0 + seq_len]

            prev_c = torch.zeros_like(c_seg)
            if s0 == 0:
                prev_c[1:] = c_seg[:-1]
            else:
                prev_c[0] = c[s0 - 1]
                prev_c[1:] = c_seg[:-1]

            # 55% feedback dropout so closed-loop and zero-feedback both stay rock-solid!
            r_fb = np.random.rand()
            if r_fb < 0.55:
                fb_in = torch.zeros_like(fb_seg)
            elif r_fb < 0.80:
                fb_in = torch.clamp(fb_seg * (0.5 + np.random.rand()) + 0.04 * torch.randn_like(fb_seg), 0.0, 1.0)
            else:
                fb_in = fb_seg

            # Add mild autoregressive input noise on prev_c so free-running rollout is rock-steady
            prev_in = torch.clamp(prev_c + 0.025 * torch.randn_like(prev_c), 0.0, 1.0)
            if s0 == 0:
                prev_in[0] = 0.0

            in_tok = torch.cat([prev_in, fb_in], dim=-1)
            steps = torch.arange(seq_len, dtype=torch.float32)
            age_sec = (s0 + steps) * DT
            is_onset = ((s0 + steps) == 0).float()
            clk = make_clock_vec(age_sec, is_onset)
            r_oh = F.one_hot(torch.tensor(rid), N_REGIMES).float().unsqueeze(0).repeat(seq_len, 1)
            xy_rep = sxy.unsqueeze(0).repeat(seq_len, 1)
            cond = torch.cat([r_oh, xy_rep, clk], dim=-1)

            in_list.append(in_tok)
            tgt_list.append(c_seg)
            cond_list.append(cond)
            pos_list.append(steps)

        return (
            torch.stack(in_list).to(device),
            torch.stack(tgt_list).to(device),
            torch.stack(cond_list).to(device),
            torch.stack(pos_list).to(device),
        )

    model = CrucibleOvertoneKV().to(device)
    n_params = sum(p.numel() for p in model.parameters())
    print(f"Model params: {n_params:,} (d={D_MODEL}, H={N_HEADS}, d_h={D_HEAD}, d_ff={D_FF}, out={OUT_DIM})")

    opt = torch.optim.AdamW(model.parameters(), lr=3e-3, weight_decay=1e-4)
    n_steps = 1800
    sched = torch.optim.lr_scheduler.CosineAnnealingLR(opt, T_max=n_steps, eta_min=1.5e-4)

    # Channel weights: emphasize 16 overtone bands + bow/rate/flux/bloom cleanly
    ch_w = torch.ones(OUT_DIM, device=device)
    ch_w[:16] = 1.25
    ch_w[16] = 1.6  # rate
    ch_w[18] = 1.8  # bow
    ch_w[22] = 1.5  # inharm_flux
    ch_w[23] = 1.5  # plate_bloom

    t0 = time.time()
    for step in range(1, n_steps + 1):
        opt.zero_grad()
        in_tok, tgt, cond, pos = sample_batch(64, SEQ_LEN, from_onset_prob=0.45)
        pred = model.forward_seq(in_tok, cond, pos)
        # Level + velocity (delta) loss so spectral/overtone motion stays crisp and dynamic!
        loss_tf = torch.mean(torch.abs(pred - tgt) * ch_w)
        loss_vel = torch.mean(torch.abs((pred[:, 1:] - pred[:, :-1]) - (tgt[:, 1:] - tgt[:, :-1])) * ch_w)
        loss = loss_tf + 0.65 * loss_vel

        # Explicit 24-step closed-loop zero-feedback autoregressive unroll from step 300 onward!
        if step >= 300 and (step % 3 == 0):
            B_ar = 24
            T_ar = 24
            _, tgt_ar, cond_ar, _ = sample_batch(B_ar, T_ar, from_onset_prob=0.85)
            prev = torch.zeros((B_ar, OUT_DIM), device=device)
            z_fb = torch.zeros((B_ar, FB_DIM), device=device)
            state = (
                torch.zeros((B_ar, N_HEADS, T_CACHE, D_HEAD), device=device),
                torch.zeros((B_ar, N_HEADS, T_CACHE, D_HEAD), device=device),
                torch.zeros((B_ar, N_HEADS, T_CACHE, D_HEAD), device=device),
                torch.zeros((B_ar, N_HEADS, T_CACHE, D_HEAD), device=device),
            )
            preds_ar = []
            for t in range(T_ar):
                tok = torch.cat([prev, z_fb], dim=-1)
                out_t, state, _ = model.step_kv(tok, cond_ar[:, t, :], t, state)
                preds_ar.append(out_t)
                prev = out_t
            pred_ar = torch.stack(preds_ar, dim=1)
            loss_ar = torch.mean(torch.abs(pred_ar - tgt_ar) * ch_w)
            loss = loss + 0.90 * loss_ar

        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        opt.step()
        sched.step()

        if step % 300 == 0 or step == 1:
            print(f"  step {step:4d}/{n_steps} | tf_mae={loss_tf.item():.4f} | total={loss.item():.4f} | {time.time()-t0:.1f}s", flush=True)

    model = model.cpu().eval()

    # 1. Verify exact parallel vs StreamingLLM KV step-by-step parity over 40 steps!
    with torch.no_grad():
        in_test = torch.rand(2, 40, IN_DIM)
        cond_test = torch.rand(2, 40, COND_DIM)
        pos_test = torch.arange(40, dtype=torch.float32).unsqueeze(0).repeat(2, 1)
        out_par = model.forward_seq(in_test, cond_test, pos_test)
        st = tuple(torch.zeros(2, N_HEADS, T_CACHE, D_HEAD) for _ in range(4))
        outs_kv = []
        for t in range(40):
            ot, st, _ = model.step_kv(in_test[:, t, :], cond_test[:, t, :], t, st)
            outs_kv.append(ot)
        out_kv = torch.stack(outs_kv, dim=1)
        kv_diff = float(torch.max(torch.abs(out_par - out_kv)))
        print(f"\nParallel vs StreamingLLM KV 40-step max_abs_diff = {kv_diff:.3e}")

        # 2. Verify free-running 64-step zero-feedback rollouts across Strike Bloom (all 8 solids!) & Gestures
        print("\nFree-running 64-step zero-feedback rollout check (Strike Bloom across 8 solids):")
        for sid in range(8):
            sxy = torch.tensor(solid_xy[sid], dtype=torch.float32)
            prev = torch.zeros(1, OUT_DIM)
            zfb = torch.zeros(1, FB_DIM)
            st = tuple(torch.zeros(1, N_HEADS, T_CACHE, D_HEAD) for _ in range(4))
            seq = []
            for t in range(64):
                age = torch.tensor([t * DT])
                ons = torch.tensor([1.0 if t == 0 else 0.0])
                clk = make_clock_vec(age, ons)
                r_oh = F.one_hot(torch.tensor([0]), N_REGIMES).float()
                cond = torch.cat([r_oh, sxy.unsqueeze(0), clk], dim=-1)
                ot, st, _ = model.step_kv(torch.cat([prev, zfb], dim=-1), cond, t, st)
                seq.append(ot[0].numpy())
                prev = ot
            arr = np.array(seq)
            spec_dyn = float(np.mean(np.std(arr[:, :16], axis=0)))
            print(f"  Solid {sid} | spec16_range=[{arr[:,:16].min():.2f},{arr[:,:16].max():.2f}] dyn={spec_dyn:.3f} | "
                  f"flux={arr[:,22].mean():.2f} bloom={arr[:,23].mean():.2f}")

        print("\nFree-running 64-step zero-feedback rollout check (Continuous Regimes 1..7):")
        for r in meta["regimes"][1:]:
            rid = r["id"]
            home_sid = next(c["sid"] for c in meta["clips"] if c["rid"] == rid)
            sxy = torch.tensor(solid_xy[home_sid], dtype=torch.float32)
            prev = torch.zeros(1, OUT_DIM)
            zfb = torch.zeros(1, FB_DIM)
            st = tuple(torch.zeros(1, N_HEADS, T_CACHE, D_HEAD) for _ in range(4))
            seq = []
            for t in range(64):
                age = torch.tensor([t * DT])
                ons = torch.tensor([1.0 if t == 0 else 0.0])
                clk = make_clock_vec(age, ons)
                r_oh = F.one_hot(torch.tensor([rid]), N_REGIMES).float()
                cond = torch.cat([r_oh, sxy.unsqueeze(0), clk], dim=-1)
                ot, st, _ = model.step_kv(torch.cat([prev, zfb], dim=-1), cond, t, st)
                seq.append(ot[0].numpy())
                prev = ot
            arr = np.array(seq)
            print(f"  [{rid}] {r['label']:14s} | rate={arr[:,16].mean():.2f} vel={arr[:,17].mean():.2f} "
                  f"bow={arr[:,18].mean():.2f} pos={arr[:,19].mean():.2f} bloom={arr[:,23].mean():.2f}")

    export_weights(model, meta)
    torch.save(model.state_dict(), os.path.join(DATA_DIR, "crucible_kv.pt"))


if __name__ == "__main__":
    main()
