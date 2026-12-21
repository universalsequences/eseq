#!/usr/bin/env python3
"""Train Tessera: a FiLM-conditioned causal transformer that plays back analysed sounds as
phase-coherent token streams (see tessera_core.py for the token layout).

Runtime parity with DGenLisp (content/instruments/Synths/Tessera/dsp.lisp):
  rms-norm eps 1e-5, FiLM (1 + gamma) * norm + beta, half-split rope base 10000,
  kv-cache-update @sinks 4 with T = 48, sdpa with 4 heads of 32, SwiGLU d_ff 256.

Conditioning (COND_DIM = N_SOUNDS + 21): one-hot sound, then
  is_onset, 1-exp(-age/0.035), 1-exp(-age/0.2), 1-exp(-age/1.0), 1-exp(-age/4.0),
  then sin/cos(2 pi age / P) for 8 periods P geometric from 0.03 s to 8 s (a precise clock,
  so a one-shot's token is nearly a function of (sound, age) and open-loop rollout can't drift).
There is no pitch input: harmonic tokens are pitch-relative, so the instrument transposes
like a sampler and the model never sees an unseen pitch value.
"""

import argparse
import json
import math
import os
import sys
import time

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import tessera_core as tc  # noqa: E402

TOKEN_DIM = tc.TOKEN_DIM
N_FOURIER = tc.N_FOURIER
FOURIER_PERIODS = tc.FOURIER_PERIODS
N_SCALARS = tc.N_SCALARS
COND_EMB_DIM = tc.COND_EMB_DIM
D_MODEL = tc.D_MODEL
N_HEADS = tc.N_HEADS
HEAD_DIM = tc.HEAD_DIM
D_FF = tc.D_FF
N_LAYERS = tc.N_LAYERS
CACHE_LEN = tc.CACHE_LEN
N_SINKS = tc.N_SINKS
WINDOW_LEN = tc.WINDOW_LEN
ROPE_BASE = tc.ROPE_BASE
AGE_TAUS = tc.AGE_TAUS
DT = tc.HOP / tc.SR
SIL = tc.silence_token()


def cond_scalars(ages, onset):
    a = np.asarray(ages, dtype=np.float32)
    out = [np.asarray(onset, dtype=np.float32)]
    out += [1.0 - np.exp(-a / tau) for tau in AGE_TAUS]
    for P in FOURIER_PERIODS:
        out += [np.sin(2.0 * np.pi * a / P), np.cos(2.0 * np.pi * a / P)]
    return np.stack(out, axis=-1).astype(np.float32)


def build_streaming_mask(T, device):
    t = torch.arange(T, device=device)[:, None]
    j = torch.arange(T, device=device)[None, :]
    allowed = (j <= t) & ((j < N_SINKS) | ((t - j) < WINDOW_LEN))
    return torch.where(allowed, torch.zeros(1, device=device), torch.full((1,), -1e9, device=device)).view(1, 1, T, T)


def apply_rope(x, pos):
    """x [B, H, T, Dh]; pos [T] or [B, T]."""
    dh = x.shape[-1]
    half = dh // 2
    idx = torch.arange(half, device=x.device, dtype=x.dtype)
    inv = ROPE_BASE ** (-2.0 * idx / dh)
    if pos.ndim == 1:
        ang = (pos[:, None] * inv[None, :])[None, None]
    else:
        ang = pos[:, None, :, None] * inv[None, None, None, :]
    c, s = torch.cos(ang), torch.sin(ang)
    x1, x2 = x[..., :half], x[..., half:]
    return torch.cat([x1 * c - x2 * s, x2 * c + x1 * s], dim=-1)


class RMSNorm(nn.Module):
    def __init__(self, d, eps=1e-5):
        super().__init__()
        self.eps = eps
        self.weight = nn.Parameter(torch.ones(d))

    def forward(self, x):
        return x * torch.rsqrt(x.pow(2).mean(-1, keepdim=True) + self.eps) * self.weight


class Block(nn.Module):
    def __init__(self):
        super().__init__()
        D = D_MODEL
        self.ln1 = RMSNorm(D)
        self.w_film1 = nn.Linear(COND_EMB_DIM, 2 * D, bias=False)
        self.wq = nn.Linear(D, D, bias=False)
        self.wk = nn.Linear(D, D, bias=False)
        self.wv = nn.Linear(D, D, bias=False)
        self.wo = nn.Linear(D, D, bias=False)
        self.ln2 = RMSNorm(D)
        self.w_film2 = nn.Linear(COND_EMB_DIM, 2 * D, bias=False)
        self.w_gate = nn.Linear(D, D_FF, bias=False)
        self.w_up = nn.Linear(D, D_FF, bias=False)
        self.w_down = nn.Linear(D_FF, D, bias=False)

    def _pre(self, ln, film, x, c):
        f = film(c)
        return ln(x) * (1.0 + f[..., :D_MODEL]) + f[..., D_MODEL:]

    def _ffn(self, x, c):
        h = self._pre(self.ln2, self.w_film2, x, c)
        return x + self.w_down(F.silu(self.w_gate(h)) * self.w_up(h))

    def forward(self, x, c, pos, mask):
        B, T, D = x.shape
        h = self._pre(self.ln1, self.w_film1, x, c)
        q = apply_rope(self.wq(h).view(B, T, N_HEADS, HEAD_DIM).transpose(1, 2), pos)
        k = apply_rope(self.wk(h).view(B, T, N_HEADS, HEAD_DIM).transpose(1, 2), pos)
        v = self.wv(h).view(B, T, N_HEADS, HEAD_DIM).transpose(1, 2)
        w = F.softmax(q @ k.transpose(-2, -1) / math.sqrt(HEAD_DIM) + mask, dim=-1)
        x = x + self.wo((w @ v).transpose(1, 2).reshape(B, T, D))
        return self._ffn(x, c)

    @torch.no_grad()
    def step(self, x, c, pos, slot, kc, vc, valid_bias):
        B, _, D = x.shape
        h = self._pre(self.ln1, self.w_film1, x, c)
        p = torch.tensor([pos], device=x.device, dtype=x.dtype)
        q = apply_rope(self.wq(h).view(B, 1, N_HEADS, HEAD_DIM).transpose(1, 2), p)
        kn = apply_rope(self.wk(h).view(B, 1, N_HEADS, HEAD_DIM).transpose(1, 2), p)
        vn = self.wv(h).view(B, 1, N_HEADS, HEAD_DIM).transpose(1, 2)
        kc[:, :, slot:slot + 1] = kn
        vc[:, :, slot:slot + 1] = vn
        w = F.softmax(q @ kc.transpose(-2, -1) / math.sqrt(HEAD_DIM) + valid_bias, dim=-1)
        x = x + self.wo((w @ vc).transpose(1, 2).reshape(B, 1, D))
        return self._ffn(x, c), w


class Tessera(nn.Module):
    def __init__(self, n_sounds):
        super().__init__()
        self.n_sounds = n_sounds
        self.cond_dim = n_sounds + N_SCALARS
        self.w_c1 = nn.Linear(self.cond_dim, COND_EMB_DIM)
        self.w_prev = nn.Linear(TOKEN_DIM, D_MODEL, bias=False)
        self.w_cin = nn.Linear(COND_EMB_DIM, D_MODEL)
        self.layers = nn.ModuleList([Block() for _ in range(N_LAYERS)])
        self.ln_f = RMSNorm(D_MODEL)
        self.w_out = nn.Linear(D_MODEL, TOKEN_DIM)
        for m in self.modules():
            if isinstance(m, nn.Linear):
                nn.init.normal_(m.weight, 0.0, 0.03)
                if m.bias is not None:
                    nn.init.zeros_(m.bias)
        for l in self.layers:
            nn.init.normal_(l.w_film1.weight, 0.0, 0.012)
            nn.init.normal_(l.w_film2.weight, 0.0, 0.012)
        with torch.no_grad():
            b = self.w_out.bias
            b[tc.I_AMP].fill_(-0.7)
            b[tc.I_COS].fill_(0.5)
            b[tc.I_UP].fill_(-0.9)
            b[tc.I_NZ].fill_(-0.9)
            b[tc.I_SIDE].fill_(-1.5)
            b[tc.I_FAMP].fill_(-0.9)

    @staticmethod
    def squash(raw):
        spec = lambda r: tc.CODE_MAX * torch.tanh(r / tc.CODE_MAX)
        return torch.cat([
            spec(raw[..., tc.I_AMP]),
            torch.tanh(raw[..., tc.I_COS]),
            torch.tanh(raw[..., tc.I_SIN]),
            spec(raw[..., tc.I_UP]),
            spec(raw[..., tc.I_NZ]),
            torch.tanh(raw[..., tc.I_PDEV:tc.I_PDEV + 1]),
            torch.sigmoid(raw[..., tc.I_SIDE]),
            torch.tanh(raw[..., tc.I_PAN]),
            spec(raw[..., tc.I_FAMP]),
            torch.tanh(raw[..., tc.I_FRAT]),
        ], dim=-1)

    @staticmethod
    def normalize_phase(tok):
        """Unit-normalise each (cos, sin) pair: what the synth hears, and what feeds back."""
        c, s = tok[..., tc.I_COS], tok[..., tc.I_SIN]
        inv = torch.rsqrt(c * c + s * s + 1e-6)
        return torch.cat([tok[..., :tc.I_COS.start], c * inv, s * inv, tok[..., tc.I_SIN.stop:]], dim=-1)

    def forward(self, prev, cond, pos, mask):
        c = F.silu(self.w_c1(cond))
        x = self.w_prev(prev) + self.w_cin(c)
        for l in self.layers:
            x = l(x, c, pos, mask)
        return self.squash(self.w_out(self.ln_f(x)))

    @torch.no_grad()
    def generate(self, sound_vec, n_steps, temp_unused=1.0):
        dev = next(self.parameters()).device
        kcs = [torch.zeros(1, N_HEADS, CACHE_LEN, HEAD_DIM, device=dev) for _ in range(N_LAYERS)]
        vcs = [torch.zeros(1, N_HEADS, CACHE_LEN, HEAD_DIM, device=dev) for _ in range(N_LAYERS)]
        valid = torch.zeros(1, 1, 1, CACHE_LEN, device=dev)
        prev = torch.from_numpy(SIL).to(dev).view(1, 1, TOKEN_DIM)
        sv = sound_vec.to(dev).view(1, 1, -1)
        out = []
        for t in range(n_steps):
            sc = torch.from_numpy(cond_scalars([t * DT], [1.0 if t == 0 else 0.0])).to(dev).view(1, 1, N_SCALARS)
            c = F.silu(self.w_c1(torch.cat([sv, sc], -1)))
            slot = t if t < N_SINKS else N_SINKS + (t - N_SINKS) % WINDOW_LEN
            valid[..., slot] = 1.0
            vb = (1.0 - valid) * -1e9
            x = self.w_prev(prev) + self.w_cin(c)
            for i, l in enumerate(self.layers):
                x, _ = l.step(x, c, float(t), slot, kcs[i], vcs[i], vb)
            tok = self.normalize_phase(self.squash(self.w_out(self.ln_f(x))))
            out.append(tok[0, 0].cpu().numpy())
            prev = tok
        return np.stack(out)


class Data:
    def __init__(self, path, seq_len):
        d = np.load(path)
        self.tok = d["tokens"].astype(np.float32)
        self.off = d["offsets"]
        self.f0 = d["f0"]
        self.B = d["B"]
        self.n = len(self.off) - 1
        self.T = seq_len
        ks = tc.k_stretched(0.0, tc.N_LOW)
        self.nyq = np.stack([(tc.k_stretched(self.B[i], tc.N_LOW) * self.f0[i] < tc.NYQ_FRAC * tc.SR).astype(np.float32) for i in range(self.n)])
        del ks

    def batch(self, bs, rng, dev):
        T = self.T
        prev = np.zeros((bs, T, TOKEN_DIM), np.float32)
        targ = np.zeros((bs, T, TOKEN_DIM), np.float32)
        cond = np.zeros((bs, T, self.n + N_SCALARS), np.float32)
        pos = np.zeros((bs, T), np.float32)
        nyq = np.zeros((bs, T, tc.N_LOW), np.float32)
        wv = np.ones((bs, T), np.float32)
        wo = np.ones((bs, T), np.float32)
        for b in range(bs):
            i = int(rng.integers(0, self.n))
            s0, s1 = int(self.off[i]), int(self.off[i + 1])
            note = self.tok[s0:s1]
            nf = len(note)
            seq = np.tile(SIL, (T, 1))
            steps = np.arange(T, dtype=np.float32)
            onset = np.zeros(T, np.float32)
            onset[0] = 1.0
            if nf > T + 8 and rng.random() < 0.55:
                # sinks + a later slice: positions and ages are the true ones
                k0 = int(rng.integers(N_SINKS, nf - (T - N_SINKS) + 1))
                seq[:N_SINKS] = note[:N_SINKS]
                seq[N_SINKS:] = note[k0:k0 + T - N_SINKS]
                steps[N_SINKS:] = k0 + np.arange(T - N_SINKS)
                # frames between the sinks and the slice never existed in this window:
                # the slice's first WINDOW_LEN frames can't see real history, so down-weight them
                wv[:, ] = wv[:, ]
                wv[b, N_SINKS:N_SINKS + 12] = 0.25
            else:
                L = min(nf, T)
                seq[:L] = note[:L]
                if L < T:
                    wv[b, L:] = 0.35          # decay to silence is still supervised
                wo[b, :16] = np.linspace(3.0, 1.0, 16)
            targ[b] = seq
            prev[b, 0] = SIL
            prev[b, 1:] = seq[:-1]
            cond[b, :, i] = 1.0
            cond[b, :, self.n:] = cond_scalars(steps * DT, onset)
            pos[b] = steps
            nyq[b] = self.nyq[i][None, :]
        f = lambda a: torch.from_numpy(a).to(dev)
        return f(prev), f(targ), f(cond), f(pos), f(nyq), f(wv), f(wo)


def code_to_amp_t(u):
    return torch.clamp(torch.exp(torch.clamp(u, -tc.CODE_MAX, tc.CODE_MAX) * tc.LOG_SCALE - tc.LOG_BIAS) - tc.LOG_EPS, min=0.0)


def loss_fn(pred, targ, nyq, wv, wo):
    wt = (wv * wo)[..., None]
    # harmonic amplitudes (log + linear)
    e = pred[..., tc.I_AMP] - targ[..., tc.I_AMP]
    l_amp = ((e.abs() + 0.5 * e * e) * nyq * wt).mean()
    a_p, a_t = code_to_amp_t(pred[..., tc.I_AMP]), code_to_amp_t(targ[..., tc.I_AMP])
    l_alin = ((a_p - a_t).abs() * nyq * wt).mean() * 14.0
    # phase: 1 - cos(angle difference), weighted by each harmonic's share of the frame's level
    pc, ps = pred[..., tc.I_COS], pred[..., tc.I_SIN]
    tcn, tsn = targ[..., tc.I_COS], targ[..., tc.I_SIN]
    nrm = torch.rsqrt(pc * pc + ps * ps + 1e-6)
    dot = (pc * tcn + ps * tsn) * nrm
    share = a_t / (a_t.amax(-1, keepdim=True) + 1e-4)
    w_ph = torch.sqrt(share) * nyq * wt
    l_ph = ((1.0 - dot) * w_ph).sum() / (w_ph.sum() + 1.0)
    l_pmag = ((pc * pc + ps * ps - 1.0) ** 2 * nyq).mean() * 0.1
    # upper envelope, noise
    e = pred[..., tc.I_UP] - targ[..., tc.I_UP]
    l_up = ((e.abs() + 0.5 * e * e) * wt).mean()
    e = pred[..., tc.I_NZ] - targ[..., tc.I_NZ]
    l_nz = ((e.abs() + 0.5 * e * e) * wt).mean()
    l_nlin = ((code_to_amp_t(pred[..., tc.I_NZ]) - code_to_amp_t(targ[..., tc.I_NZ])).abs() * wt).mean() * 12.0
    # pitch, stereo
    l_pd = ((pred[..., tc.I_PDEV] - targ[..., tc.I_PDEV]).abs() * wv).mean() * 4.0
    l_sd = ((pred[..., tc.I_SIDE] - targ[..., tc.I_SIDE]).abs() * wv[..., None]).mean()
    l_sd = l_sd + ((pred[..., tc.I_PAN] - targ[..., tc.I_PAN]).abs() * wv[..., None]).mean()
    # free partials: level (log + linear) and frequency ratio where the partial exists
    e = pred[..., tc.I_FAMP] - targ[..., tc.I_FAMP]
    l_fa = ((e.abs() + 0.5 * e * e) * wt).mean()
    l_fa = l_fa + ((code_to_amp_t(pred[..., tc.I_FAMP]) - code_to_amp_t(targ[..., tc.I_FAMP])).abs() * wt).mean() * 12.0
    present = (targ[..., tc.I_FAMP] > -0.85).float()
    l_fr = ((pred[..., tc.I_FRAT] - targ[..., tc.I_FRAT]).abs() * present * wv[..., None]).sum() / (present.sum() + 1.0) * 20.0
    # temporal deltas of the spectral codes
    sl = slice(0, tc.I_AMP.stop)
    dp = pred[:, 1:, sl] - pred[:, :-1, sl]
    dt_ = targ[:, 1:, sl] - targ[:, :-1, sl]
    l_dt = ((dp - dt_).abs() * wo[:, 1:, None]).mean()
    total = l_amp + 0.85 * l_alin + 1.2 * l_ph + l_pmag + 0.8 * l_up + 1.0 * l_nz + 0.6 * l_nlin + 0.4 * l_pd + 0.5 * l_sd + 0.5 * l_dt + 0.8 * l_fa + 0.5 * l_fr
    return total, dict(amp=float(l_amp), alin=float(l_alin), ph=float(l_ph), up=float(l_up), nz=float(l_nz), pd=float(l_pd), sd=float(l_sd), fa=float(l_fa), fr=float(l_fr))


def save_json_tensor(path, arr):
    arr = np.ascontiguousarray(arr, dtype=np.float32)
    with open(path, "w") as f:
        json.dump({"shape": list(arr.shape), "data": [round(float(v), 6) for v in arr.ravel()]}, f, separators=(",", ":"))


def export(model, out_dir):
    wd = os.path.join(out_dir, "weights")
    os.makedirs(wd, exist_ok=True)
    g = lambda t: t.detach().cpu().numpy()
    save_json_tensor(f"{wd}/w_c1.json", g(model.w_c1.weight).T)
    save_json_tensor(f"{wd}/b_c1.json", g(model.w_c1.bias).reshape(1, -1))
    save_json_tensor(f"{wd}/w_prev.json", g(model.w_prev.weight).T)
    save_json_tensor(f"{wd}/w_cin.json", g(model.w_cin.weight).T)
    save_json_tensor(f"{wd}/b_in.json", g(model.w_cin.bias).reshape(1, -1))
    for i, l in enumerate(model.layers):
        for name, t in [("ln1", l.ln1.weight), ("ln2", l.ln2.weight)]:
            save_json_tensor(f"{wd}/l{i}_{name}.json", g(t).reshape(-1))
        for name, lin in [("wfilm1", l.w_film1), ("wq", l.wq), ("wk", l.wk), ("wv", l.wv), ("wo", l.wo),
                          ("wfilm2", l.w_film2), ("wgate", l.w_gate), ("wup", l.w_up), ("wdown", l.w_down)]:
            save_json_tensor(f"{wd}/l{i}_{name}.json", g(lin.weight).T)
    save_json_tensor(f"{wd}/ln_f.json", g(model.ln_f.weight).reshape(-1))
    save_json_tensor(f"{wd}/w_out.json", g(model.w_out.weight).T)
    save_json_tensor(f"{wd}/b_out.json", g(model.w_out.bias).reshape(1, -1))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", default=".local/research/tessera/features.npz")
    ap.add_argument("--out-dir", default=".local/research/tessera/run1")
    ap.add_argument("--steps", type=int, default=8000)
    ap.add_argument("--batch", type=int, default=32)
    ap.add_argument("--seq", type=int, default=192)
    ap.add_argument("--lr", type=float, default=1.5e-3)
    ap.add_argument("--seed", type=int, default=7)
    ap.add_argument("--resume", default=None)
    ap.add_argument("--prev-drop", type=float, default=0.1)
    ap.add_argument("--prev-noise", type=float, default=0.04)
    ap.add_argument("--ss-iter", type=int, default=1, help="scheduled-sampling passes (2 = feed on predictions made from predictions)")
    a = ap.parse_args()
    os.makedirs(a.out_dir, exist_ok=True)
    torch.manual_seed(a.seed)
    rng = np.random.default_rng(a.seed)
    dev = torch.device("mps" if torch.backends.mps.is_available() else "cpu")
    data = Data(a.data, a.seq)
    model = Tessera(data.n).to(dev)
    sil_t = torch.from_numpy(SIL).to(dev).view(1, 1, TOKEN_DIM)
    if a.resume:
        model.load_state_dict(torch.load(a.resume, map_location=dev)["model"])
    npar = sum(p.numel() for p in model.parameters())
    print(f"Tessera: {data.n} sounds, {len(data.tok)} frames, {npar:,} params, device {dev}", flush=True)
    opt = torch.optim.AdamW(model.parameters(), lr=a.lr, weight_decay=1e-4, betas=(0.9, 0.98))
    mask = build_streaming_mask(a.seq, dev)
    t0 = time.time()
    ema = None
    for step in range(1, a.steps + 1):
        lr = a.lr * step / 300 if step < 300 else a.lr * (0.03 + 0.97 * 0.5 * (1 + math.cos(math.pi * (step - 300) / max(1, a.steps - 300))))
        for pg in opt.param_groups:
            pg["lr"] = lr
        prev, targ, cond, pos, nyq, wv, wo = data.batch(a.batch, rng, dev)
        ss = 0.0 if step < 1500 else min(0.6, 0.6 * (step - 1500) / max(1, a.steps * 0.6 - 1500))
        if ss > 0 and rng.random() < 0.75:
            pin = prev
            for _ in range(a.ss_iter):
                with torch.no_grad():
                    p1 = model.normalize_phase(model(pin, cond, pos, mask))
                use = (torch.rand(a.batch, a.seq - 1, 1, device=dev) < ss).float()
                nxt = prev.clone()
                nxt[:, 1:] = use * p1[:, :-1] + (1 - use) * prev[:, 1:]
                pin = nxt
        else:
            pin = prev + torch.randn_like(prev) * (a.prev_noise if step > 500 else 0.01)
            pin[:, 0] = prev[:, 0]
            pin = model.normalize_phase(pin)
        if a.prev_drop > 0:
            # randomly blank the previous token so the model learns to recover from (sound, age)
            drop = (torch.rand(a.batch, a.seq, 1, device=dev) < a.prev_drop).float()
            drop[:, 0] = 0.0
            pin = drop * sil_t + (1 - drop) * pin
        pred = model(pin, cond, pos, mask)
        loss, parts = loss_fn(pred, targ, nyq, wv, wo)
        opt.zero_grad(set_to_none=True)
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        opt.step()
        lv = float(loss)
        ema = lv if ema is None else 0.97 * ema + 0.03 * lv
        if step % 200 == 0 or step == 1:
            print(f"step {step:5d} lr {lr:.5f} ss {ss:.2f} loss {lv:.4f} ema {ema:.4f} | " +
                  " ".join(f"{k} {v:.3f}" for k, v in parts.items()) + f" | {time.time() - t0:.0f}s", flush=True)
        if step % 2000 == 0 or step == a.steps:
            torch.save({"model": model.state_dict(), "n_sounds": data.n, "args": vars(a)}, os.path.join(a.out_dir, "tessera.pt"))
    print("saved", os.path.join(a.out_dir, "tessera.pt"))


if __name__ == "__main__":
    main()
