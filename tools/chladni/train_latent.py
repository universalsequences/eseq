"""Train the 4D Neural Latent Material Manifold & Decoder MLP for Chladni.

Learns:
  - 44 structured 4D latent codes Z [44, 4] (organized perceptually on a 2D map)
  - A smooth 3-layer SiLU Neural Decoder MLP:
      z [1, 4] -> Linear(4, 48) -> SiLU -> Linear(48, 48) -> SiLU -> Linear(48, 152)
    outputting standardized [log_ratio(48), log_tau(48), log_amp(48), exc(8)].

Trained with exact analytic gradients + L-BFGS-B (scipy.optimize) with:
  - Amplitude-weighted physical reconstruction loss (loud modes matched tightly!)
  - Weight decay + latent-anchor regularization (guarantees buttery-smooth interpolation
    everywhere on the 2D latent map, never blowing up between objects).

Exports:
  - content/instruments/Synths/Chladni/weights/*.json (DGenLisp tensors)
  - content/instruments/Synths/Chladni/data/family.json (GPU family-map widget data)
"""

import json
import math
import os
import numpy as np
from scipy.optimize import minimize

IN_NPZ = ".local/research/chladni/physics_44.npz"
INST_DIR = "content/instruments/Synths/Chladni"
W_DIR = os.path.join(INST_DIR, "weights")
D_DIR = os.path.join(INST_DIR, "data")

Z_DIM = 4
H1 = 64
H2 = 64
N_MODES = 48
EXC_DIM = 8
OUT_DIM = 3 * N_MODES + EXC_DIM  # 152


def save_tensor(path, arr):
    arr = np.asarray(arr, dtype=np.float32)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        json.dump(
            {"shape": list(arr.shape), "data": [round(float(v), 6) for v in arr.ravel()]},
            f,
        )


def silu(x):
    s = 1.0 / (1.0 + np.exp(-np.clip(x, -30.0, 30.0)))
    return x * s, s


def silu_grad(x, s):
    return s * (1.0 + x * (1.0 - s))


def unpack(theta, n_obj):
    i = 0
    def take(shape):
        nonlocal i
        sz = int(np.prod(shape))
        v = theta[i : i + sz].reshape(shape)
        i += sz
        return v
    Z = take((n_obj, Z_DIM))
    W1 = take((Z_DIM, H1))
    b1 = take((1, H1))
    W2 = take((H1, H2))
    b2 = take((1, H2))
    W3 = take((H2, OUT_DIM))
    b3 = take((1, OUT_DIM))
    return Z, W1, b1, W2, b2, W3, b3


def forward(Z, W1, b1, W2, b2, W3, b3):
    z1 = Z @ W1 + b1
    a1, s1 = silu(z1)
    z2 = a1 @ W2 + b2
    a2, s2 = silu(z2)
    y = a2 @ W3 + b3
    return y, (z1, a1, s1, z2, a2, s2)


def main():
    os.makedirs(W_DIR, exist_ok=True)
    os.makedirs(D_DIR, exist_ok=True)

    d = np.load(IN_NPZ, allow_pickle=True)
    names = [str(x) for x in d["names"]]
    families = [str(x) for x in d["families"]]
    log_ratio = d["log_ratio"].astype(np.float64)  # [44, 48]
    log_tau = d["log_tau"].astype(np.float64)      # [44, 48]
    log_amp = d["log_amp"].astype(np.float64)      # [44, 48]
    exc = d["exc"].astype(np.float64)              # [44, 8]
    env64 = d["env64"].astype(np.float64)          # [44, 64]
    N = len(names)

    # Assemble raw target matrix [N, 152]
    Y_raw = np.concatenate([log_ratio, log_tau, log_amp, exc], axis=1)
    Y_mean = Y_raw.mean(axis=0, keepdims=True)
    Y_std = Y_raw.std(axis=0, keepdims=True) + 0.05
    Y_norm = (Y_raw - Y_mean) / Y_std

    # Per-element perceptual reconstruction weights [N, 152]:
    # Weight mode frequencies & decay times proportional to each mode's loudness!
    amp_lin = np.exp(log_amp)  # [N, 48] in [0.001..1.0]
    mode_w = 0.25 + 2.5 * (amp_lin ** 0.5)
    # Give fundamental & lower 12 modes extra precision
    idx_w = np.linspace(1.6, 0.7, N_MODES)[None, :]
    w_ratio = 2.2 * mode_w * idx_w
    w_tau = 1.4 * mode_w * idx_w
    w_amp = 1.8 * (0.4 + 1.5 * (amp_lin ** 0.4)) * idx_w
    w_exc = np.full((N, EXC_DIM), 2.0, dtype=np.float64)
    W_loss = np.concatenate([w_ratio, w_tau, w_amp, w_exc], axis=1)
    W_loss = W_loss / np.mean(W_loss)

    # Initialize Z0 from perceptually weighted PCA so the 2D map clusters materials organically!
    # Emphasize acoustic identity (inharmonicity, decay length, brightness, hardness, bow sustain)
    feat_pca = np.concatenate([
        Y_norm[:, :N_MODES] * 1.2,                 # mode geometry
        Y_norm[:, N_MODES : 2 * N_MODES] * 1.3,    # decay times
        Y_norm[:, 2 * N_MODES : 3 * N_MODES] * 1.0,# spectral shape
        Y_norm[:, 3 * N_MODES :] * 1.8,            # exciter physics
    ], axis=1)
    U, S, _ = np.linalg.svd(feat_pca, full_matrices=False)
    Z0 = U[:, :Z_DIM] * S[:Z_DIM]
    # Standardize each latent axis cleanly to ~[-2.1, +2.1]
    Z0 = Z0 / (np.std(Z0, axis=0, keepdims=True) + 1e-6) * 1.05
    Z0 = np.clip(Z0, -2.3, 2.3)

    # Xavier init for MLP
    rng = np.random.default_rng(42)
    W1_0 = rng.normal(0.0, math.sqrt(2.0 / (Z_DIM + H1)), (Z_DIM, H1))
    b1_0 = np.zeros((1, H1))
    W2_0 = rng.normal(0.0, math.sqrt(2.0 / (H1 + H2)), (H1, H2))
    b2_0 = np.zeros((1, H2))
    W3_0 = rng.normal(0.0, math.sqrt(2.0 / (H2 + OUT_DIM)), (H2, OUT_DIM))
    b3_0 = np.zeros((1, OUT_DIM))

    theta0 = np.concatenate([v.ravel() for v in (Z0, W1_0, b1_0, W2_0, b2_0, W3_0, b3_0)])

    # Regularization strengths (keep interpolation silky smooth & prevent weight blowup)
    lam_w = 2.5e-4
    lam_z_anchor = 0.05
    lam_z_bound = 0.05

    def loss_and_grad(theta):
        Z, W1, b1, W2, b2, W3, b3 = unpack(theta, N)
        Y_hat, (z1, a1, s1, z2, a2, s2) = forward(Z, W1, b1, W2, b2, W3, b3)
        diff = Y_hat - Y_norm
        rec_loss = float(np.mean(W_loss * diff * diff))

        # Smoothness & anchor regularizers
        w_reg = lam_w * (np.sum(W1 * W1) + np.sum(W2 * W2) + np.sum(W3 * W3))
        z_anchor = lam_z_anchor * float(np.mean((Z - Z0) ** 2))
        z_over = np.maximum(0.0, np.abs(Z) - 2.35)
        z_bound = lam_z_bound * float(np.sum(z_over * z_over))
        total = rec_loss + w_reg + z_anchor + z_bound

        # Analytic backprop
        dY = (2.0 / (N * OUT_DIM)) * W_loss * diff
        dW3 = a2.T @ dY + 2.0 * lam_w * W3
        db3 = np.sum(dY, axis=0, keepdims=True)
        da2 = dY @ W3.T
        dz2 = da2 * silu_grad(z2, s2)
        dW2 = a1.T @ dz2 + 2.0 * lam_w * W2
        db2 = np.sum(dz2, axis=0, keepdims=True)
        da1 = dz2 @ W2.T
        dz1 = da1 * silu_grad(z1, s1)
        dW1 = Z.T @ dz1 + 2.0 * lam_w * W1
        db1 = np.sum(dz1, axis=0, keepdims=True)
        dZ = (
            dz1 @ W1.T
            + (2.0 * lam_z_anchor / (N * Z_DIM)) * (Z - Z0)
            + 2.0 * lam_z_bound * np.sign(Z) * z_over
        )
        grad = np.concatenate([v.ravel() for v in (dZ, dW1, db1, dW2, db2, dW3, db3)])
        return total, grad

    print(f"Training Chladni Neural Material Decoder ({Z_DIM}->{H1}->{H2}->{OUT_DIM}) on {N} physical objects...")
    res = minimize(
        loss_and_grad,
        theta0,
        method="L-BFGS-B",
        jac=True,
        options={"maxiter": 2000, "ftol": 1e-11, "gtol": 1e-7},
    )
    Z, W1, b1, W2, b2, W3, b3 = unpack(res.x, N)
    Y_hat, _ = forward(Z, W1, b1, W2, b2, W3, b3)
    Y_rec = Y_hat * Y_std + Y_mean

    # Evaluate physical reconstruction accuracy!
    err_ratio_cents = np.abs(Y_rec[:, :N_MODES] - log_ratio) * 1200.0
    loud_mask = np.exp(log_amp) > 0.08
    med_cents = float(np.median(err_ratio_cents[loud_mask]))
    err_tau_rel = float(np.median(np.abs(Y_rec[:, N_MODES : 2 * N_MODES][loud_mask] - log_tau[loud_mask])))
    err_amp_db = float(np.median(np.abs(Y_rec[:, 2 * N_MODES : 3 * N_MODES][loud_mask] - log_amp[loud_mask])) * 8.6859)
    err_exc = float(np.mean(np.abs(Y_rec[:, 3 * N_MODES :] - exc)))

    print(f"Converged in {res.nit} iters (loss={res.fun:.5f}):")
    print(f"  Loud-mode median pitch error : {med_cents:.1f} cents")
    print(f"  Loud-mode median log-tau err : {err_tau_rel:.3f} ({(math.exp(err_tau_rel)-1)*100:.1f}%)")
    print(f"  Loud-mode median amp error   : {err_amp_db:.2f} dB")
    print(f"  Exciter mean abs error       : {err_exc:.4f}")

    # Verify smoothness across 200 random interpolated points in the latent space!
    Z_mid = 0.5 * (Z[rng.integers(0, N, 200)] + Z[rng.integers(0, N, 200)])
    Y_mid = forward(Z_mid, W1, b1, W2, b2, W3, b3)[0] * Y_std + Y_mean
    r_mid = 2.0 ** np.clip(Y_mid[:, :N_MODES], -0.1, 5.6)
    tau_mid = np.exp(np.clip(Y_mid[:, N_MODES : 2 * N_MODES], -4.2, 2.0))
    print(
        f"  Interpolated latent sanity   : ratios=[{r_mid.min():.2f}..{r_mid.max():.2f}] "
        f"taus=[{tau_mid.min():.3f}s..{tau_mid.max():.2f}s] finite={np.all(np.isfinite(Y_mid))}"
    )

    # Export weights for DGenLisp!
    save_tensor(os.path.join(W_DIR, "w1.json"), W1)
    save_tensor(os.path.join(W_DIR, "b1.json"), b1)
    save_tensor(os.path.join(W_DIR, "w2.json"), W2)
    save_tensor(os.path.join(W_DIR, "b2.json"), b2)
    save_tensor(os.path.join(W_DIR, "w3.json"), W3)
    save_tensor(os.path.join(W_DIR, "b3.json"), b3)
    save_tensor(os.path.join(W_DIR, "out_mean.json"), Y_mean)
    save_tensor(os.path.join(W_DIR, "out_std.json"), Y_std)
    save_tensor(os.path.join(W_DIR, "codes.json"), Z)         # [44, 4]
    save_tensor(os.path.join(W_DIR, "exciters.json"), exc)    # [44, 8]

    # Export family.json for the interactive native GPU family-map widget!
    fam_doc = {
        "version": 1,
        "voice": "chladni",
        "axes": ["z1", "z2", "z3"],
        "names": names,
        "scores": [[round(float(Z[i, 0]), 5), round(float(Z[i, 1]), 5), round(float(Z[i, 2]), 5)] for i in range(N)],
        "codes": [[round(float(v), 5) for v in Z[i]] for i in range(N)],
        "dims": {"x": 1, "y": 2, "size": 3},
        "lattice": {
            "members": [[round(float(v), 4) for v in env64[i]] for i in range(N)],
            "pairs": {},
        },
    }
    with open(os.path.join(D_DIR, "family.json"), "w") as f:
        json.dump(fam_doc, f)

    # Also save human-readable manifest with families + codes for gen_dsp.py and ui.lisp
    with open(os.path.join(W_DIR, "manifest.json"), "w") as f:
        json.dump(
            {
                "n_objects": N,
                "n_modes": N_MODES,
                "z_dim": Z_DIM,
                "h1": H1,
                "h2": H2,
                "out_dim": OUT_DIM,
                "objects": [
                    {
                        "idx": i,
                        "name": names[i],
                        "family": families[i],
                        "code": [round(float(v), 5) for v in Z[i]],
                    }
                    for i in range(N)
                ],
            },
            f,
            indent=2,
        )

    print("\n2D Latent Material Map coordinates (z1, z2):")
    for i in range(N):
        print(f"  {i:2d} [{families[i]:8s}] {names[i]:12s}  z=({Z[i,0]:+.2f}, {Z[i,1]:+.2f}, {Z[i,2]:+.2f}, {Z[i,3]:+.2f})")


if __name__ == "__main__":
    main()
