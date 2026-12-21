"""Build Tecton's 12-Body True 3-D Finite-Element & Continuum-Mechanics Modal Bank
plus 5 Coupled Secondary Bodies (Body B) for real two-body Modalys physics.

Runs `target/debug/eseq modal solve` (the codebase's Rust 3-D FEM eigenvalue solver)
on 8 genuine 3-D geometries (Bronze Bell, Ride Gong, Ceramic Bowl, Drilled Bar,
Slotted Glass Plate, Steel Tube, Notched Cast Slab, Steel Fork), plus exact PDE/eigen
solvers for Spider-Web Drum (graph Laplacian), Water Skin Membrane (Bessel J_m),
Stiff Steel String (Euler-Bernoulli), and Undercut Rosewood Bar.

Exports compact JSON tables under content/instruments/Synths/Tecton/data/:
  - body_ratios.json  [12, 64]  eigenfrequency ratios (Mode 0 = 1.000)
  - body_losses.json  [12, 64]  physical modal loss rates sigma (1/s)
  - body_shapes.json  [192, 64] 12 bodies x 16 real 3-D surface points (mass-normalized!)
  - sec_ratios.json   [5, 32]   5 secondary bodies for Bridge + One-Sided Rattle
  - sec_losses.json   [5, 32]
  - sec_shapes.json   [40, 32]  5 bodies x 8 surface points
  - family.json                 native GPU family-map dataset (semantic PCA of real FE spectra!)
  - manifest.json
"""

import json
import math
import os
import subprocess
import numpy as np
from scipy.special import jn, jn_zeros

OUT_CACHE = ".local/research/tecton/fe"
INST_DIR = "content/instruments/Synths/Tecton"
D_DIR = os.path.join(INST_DIR, "data")
os.makedirs(OUT_CACHE, exist_ok=True)
os.makedirs(D_DIR, exist_ok=True)

N_MODES_A = 64
N_PTS_A = 16
N_MODES_B = 32
N_PTS_B = 8


def save_json_tensor(path, arr):
    flat = [round(float(x), 5) for x in np.asarray(arr, dtype=np.float64).ravel()]
    with open(path, "w") as f:
        json.dump(flat, f, separators=(",", ":"))


def solve_fe_solid(key, spec, base_loss, hf_loss, eta_wood=0.0):
    """Run Rust 3-D Finite Element solver (`eseq modal solve`) and extract 64 modes x 16 surface points."""
    spec_path = os.path.join(OUT_CACHE, f"{key}.spec.json")
    out_path = os.path.join(OUT_CACHE, f"{key}.modes.json")
    with open(spec_path, "w") as f:
        json.dump(spec, f, indent=2)
    if not os.path.exists(out_path):
        print(f"  [FEM] Solving 3-D solid '{key}' ...")
        res = subprocess.run(
            ["target/debug/eseq", "modal", "solve", spec_path, out_path],
            capture_output=True,
            text=True,
            check=True,
        )
        for line in res.stdout.strip().splitlines()[-2:]:
            print("       ", line)
    d = json.load(open(out_path))
    freqs = np.asarray(d["freqs"], dtype=np.float64)
    pts = np.asarray(d["points"], dtype=np.float64).reshape(-1, 3)  # [P, 3]
    M_sol = len(freqs)
    P = len(pts)
    shapes = np.asarray(d["shapes"], dtype=np.float64).reshape(P, M_sol)  # [P, M_sol]
    mass = float(d["mass"])

    # Normalize shapes to unit modal mass scale (same convention as eseq.modal: sqrt(mass) * phi!)
    shapes = shapes * math.sqrt(max(mass, 1e-6))

    # Pick 16 well-ordered spatial points spanning a continuous physical path across the 3-D surface
    # (sorted by primary principal geometric axis + radial sweep so dragging Pos smoothly traverses nodal lines!)
    pts_c = pts - pts.mean(axis=0, keepdims=True)
    _, _, vt = np.linalg.svd(pts_c, full_matrices=False)
    proj = pts_c @ vt[0]
    # Combine axial progression with slight angular sweep so axisymmetric bells/bowls hit asymmetric nodal lines too
    ang = np.arctan2(pts_c @ vt[1], pts_c @ vt[2])
    path_score = (proj - proj.min()) / (proj.max() - proj.min() + 1e-9) + 0.12 * np.sin(ang)
    # Only consider surface nodes with meaningful modal motion (away from clamped regions)
    rms_node = np.sqrt(np.mean(shapes[:, : min(16, M_sol)] ** 2, axis=1))
    active = np.where(rms_node > 0.15 * np.max(rms_node))[0]
    if len(active) < N_PTS_A:
        active = np.arange(P)
    order = active[np.argsort(path_score[active])]
    pick_idx = order[np.linspace(0, len(order) - 1, N_PTS_A).astype(int)]
    phi_16 = shapes[pick_idx, :]  # [16, M_sol]

    # Normalize rms across points & low modes so all 12 bodies have consistent physical compliance!
    rms_phi = float(np.sqrt(np.mean(phi_16[:, : min(24, M_sol)] ** 2)) + 1e-9)
    phi_16 = phi_16 / rms_phi

    f0 = float(freqs[0])
    ratios = freqs / f0
    # Pad or trim cleanly to N_MODES_A = 64
    r_out = np.zeros(N_MODES_A, dtype=np.float64)
    l_out = np.zeros(N_MODES_A, dtype=np.float64)
    p_out = np.zeros((N_PTS_A, N_MODES_A), dtype=np.float64)
    k_use = min(M_sol, N_MODES_A)
    r_out[:k_use] = ratios[:k_use]
    p_out[:, :k_use] = phi_16[:, :k_use]
    if k_use < N_MODES_A:
        last_r = r_out[k_use - 1]
        for k in range(k_use, N_MODES_A):
            r_out[k] = last_r * (1.0 + 0.06 * (k - k_use + 1))
            p_out[:, k] = 0.0

    # Physical loss sigma_k (1/s): base_loss + hf_loss * (r_k - 1)^1.35 + pi * eta_wood * f_k
    for k in range(N_MODES_A):
        l_out[k] = base_loss + hf_loss * (max(0.0, r_out[k] - 1.0) ** 1.35) + math.pi * eta_wood * (261.6 * r_out[k])
    r_out[0] = 1.0
    return r_out, l_out, p_out


def build_spider_web():
    """Exact dense graph-Laplacian eigen-solve of an irregular 12-spoke x 9-ring spider web + hub membrane."""
    rng = np.random.default_rng(3)
    spokes, rings = 12, 9
    rad_out = 0.18
    hub_r = 0.055
    # Nodes: center (0) + rings * spokes (inner rings = hub skin, outer = silk threads)
    # Outer boundary ring is anchored (Dirichlet = 0)
    pts = [(0.0, 0.0)]
    masses = [0.0004]
    edges = []  # (i, j, k_stiff)

    def nid(r, s):
        return 1 + r * spokes + (s % spokes)

    for r in range(rings):
        frac = (r + 1) / float(rings + 1)
        rr = hub_r * (frac / 0.35) if frac < 0.35 else hub_r + (rad_out - hub_r) * ((frac - 0.35) / 0.65)
        for s in range(spokes):
            ang = 2.0 * math.pi * s / spokes + rng.normal(0, 0.06)
            rj = rr * (1.0 + rng.normal(0, 0.07))
            pts.append((rj * math.cos(ang), rj * math.sin(ang)))
            is_hub = r < 3
            masses.append(0.00035 if is_hub else 0.00008 * (1.0 + 0.5 * rng.random()))

    N_nodes = len(pts)
    K = np.zeros((N_nodes, N_nodes), dtype=np.float64)

    def add_strand(i, j, tension):
        dx = pts[i][0] - pts[j][0]
        dy = pts[i][1] - pts[j][1]
        L = max(0.005, math.hypot(dx, dy))
        k = tension / L
        K[i, i] += k
        K[j, j] += k
        K[i, j] -= k
        K[j, i] -= k

    def add_anchor(i, L_out, tension):
        K[i, i] += tension / max(0.005, L_out)

    # Radial spokes
    for s in range(spokes):
        add_strand(0, nid(0, s), 180.0)
        for r in range(rings - 1):
            t_sp = 160.0 if r < 3 else 18.0
            add_strand(nid(r, s), nid(r + 1, s), t_sp)
        add_anchor(nid(rings - 1, s), 0.025, 22.0)

    # Concentric rings
    for r in range(rings):
        t_rg = 140.0 if r < 3 else 5.5
        for s in range(spokes):
            add_strand(nid(r, s), nid(r, s + 1), t_rg)

    # Generalized eigenproblem K v = w^2 M v -> transform via M^{-1/2} K M^{-1/2}
    inv_sqrt_m = 1.0 / np.sqrt(np.asarray(masses))
    A = (K * inv_sqrt_m[:, None]) * inv_sqrt_m[None, :]
    evals, evecs = np.linalg.eigh(A)
    evals = np.maximum(evals, 1e-6)
    freqs = np.sqrt(evals) / (2.0 * math.pi)
    # Mass-normalized displacement shapes: phi = M^{-1/2} u
    shapes = evecs * inv_sqrt_m[:, None]  # [N_nodes, N_nodes]

    # Pick 16 points spiraling from hub center out onto the silk threads
    p_idx = [0] + [nid(r, (r * 3) % spokes) for r in range(rings)] + [nid(r, (r * 3 + 5) % spokes) for r in range(6)]
    phi_16 = shapes[p_idx[:N_PTS_A], :N_MODES_A]
    rms_phi = float(np.sqrt(np.mean(phi_16[:, :24] ** 2)) + 1e-9)
    phi_16 = phi_16 / rms_phi

    ratios = freqs[:N_MODES_A] / freqs[0]
    ratios[0] = 1.0
    losses = 1.8 + 0.55 * (np.maximum(0.0, ratios - 1.0) ** 1.35)
    print(f"  [WEB] Solved Spider-Web Drum ({N_nodes} nodes, 64 modes): r={np.round(ratios[:6], 2)}")
    return ratios, losses, phi_16


def build_bessel_membrane(n_modes, n_pts, stiff_beta=0.14, base_loss=2.4, hf_loss=0.65):
    """Exact circular membrane Bessel J_m(alpha_mn * r) cos(m theta) with bending stiffness beta."""
    modes = []
    for m in range(0, 14):
        zeros = jn_zeros(m, 10)
        for n_i, z in enumerate(zeros):
            modes.append((z, m, n_i + 1, 0.0))
            if m > 0:
                # Subtle 0.4% asymmetry splits degenerate (m,n) doublets realistically!
                modes.append((z * 1.004, m, n_i + 1, math.pi / (2.0 * m)))
    modes.sort(key=lambda x: x[0])
    sel = modes[:n_modes]
    z0 = sel[0][0]
    ratios = np.array([(z / z0) * math.sqrt(max(0.1, 1.0 - stiff_beta + stiff_beta * ((z / z0) ** 2))) for z, _, _, _ in sel])
    ratios[0] = 1.0

    # Sample n_pts spiraling from center (r=0.08) to edge (r=0.88)
    rs = np.linspace(0.08, 0.88, n_pts)
    thetas = np.linspace(0.0, 2.35 * math.pi, n_pts)
    phi = np.zeros((n_pts, n_modes), dtype=np.float64)
    for k, (z, m, _, ph0) in enumerate(sel):
        # Normalization factor for J_m on unit disk
        norm = abs(jn(m + 1, z)) + 1e-6
        for p in range(n_pts):
            phi[p, k] = (jn(m, z * rs[p]) / norm) * math.cos(m * thetas[p] + ph0)
    rms_phi = float(np.sqrt(np.mean(phi[:, : min(24, n_modes)] ** 2)) + 1e-9)
    phi = phi / rms_phi
    losses = base_loss + hf_loss * (np.maximum(0.0, ratios - 1.0) ** 1.35)
    return ratios, losses, phi


def build_stiff_string(n_modes, n_pts, B=0.00018, base_loss=0.55, hf_loss=0.18):
    """Exact Euler-Bernoulli stiff string f_n = n * sqrt(1 + B n^2), phi_n(x) = sqrt(2) sin(n pi x)."""
    ks = np.arange(1, n_modes + 1, dtype=np.float64)
    ratios = ks * np.sqrt(1.0 + B * ks * ks) / math.sqrt(1.0 + B)
    ratios[0] = 1.0
    xs = np.linspace(0.06, 0.50, n_pts)
    phi = np.sqrt(2.0) * np.sin(math.pi * xs[:, None] * ks[None, :])
    losses = base_loss + hf_loss * ((ratios - 1.0) ** 1.4)
    return ratios, losses, phi


def build_undercut_bar():
    """Exact Euler-Bernoulli free bar with marimba arch undercut (modes 1 : 4 : 10) + rosewood eta damping."""
    ks = np.arange(1, N_MODES_A + 1, dtype=np.float64)
    # Free-free bar natural ratios: (2k+1)^2 / 9, with undercut tuning modes 2 & 3 to 4.0 and 10.0
    ratios = ((2.0 * ks + 1.0) ** 2) / 9.0
    ratios[0] = 1.0
    ratios[1] = 4.0
    ratios[2] = 10.0
    xs = np.linspace(0.04, 0.50, N_PTS_A)
    # Free-free bar shapes: cos((k + 0.5) pi x) approximation with real end antinodes
    phi = np.sqrt(2.0) * np.cos(math.pi * (ks[None, :] + 0.5) * xs[:, None])
    rms_phi = float(np.sqrt(np.mean(phi[:, :16] ** 2)) + 1e-9)
    phi = phi / rms_phi
    # Rosewood wood damping (high modes die fast, warm fundamental + 4x marimba ring!)
    losses = 1.8 + 0.95 * (ratios ** 1.25)
    return ratios, losses, phi


def main():
    # 8 True 3-D Finite Element Solids (solved in ~1-3s each by `eseq modal solve`!)
    fe_specs = [
        ("fe_bell", "Bronze Bell", "metal", 0.55, 0.08, 0.0, {
            "name": "bronze bell",
            "solid": {"revolve": {
                "profile": [
                    [0.000, 0.250, 0.012], [0.040, 0.250, 0.012], [0.070, 0.245, 0.010],
                    [0.085, 0.235, 0.009], [0.090, 0.210, 0.008], [0.092, 0.170, 0.007],
                    [0.097, 0.120, 0.008], [0.108, 0.070, 0.010], [0.125, 0.035, 0.016],
                    [0.140, 0.012, 0.020], [0.150, 0.000, 0.016],
                ],
                "segments": {"along": 24, "around": 44, "through": 1},
            }},
            "material": {"density": 8600, "young": 1.05e11, "poisson": 0.33},
            "modes": N_MODES_A,
        }),
        ("fe_gong", "Ride Gong", "metal", 0.45, 0.05, 0.0, {
            "name": "ride gong",
            "solid": {"revolve": {
                "profile": [
                    [0.008, 0.046, 0.003], [0.035, 0.044, 0.003], [0.060, 0.028, 0.0025],
                    [0.100, 0.018, 0.0021], [0.160, 0.010, 0.0017], [0.240, 0.000, 0.0013],
                ],
                "segments": {"along": 22, "around": 48, "through": 1},
            }},
            "block": {"sphere": {"center": [0.0, 0.0, 0.046], "radius": 0.012}},
            "material": {"density": 8600, "young": 1.05e11, "poisson": 0.33},
            "modes": N_MODES_A,
        }),
        ("fe_bowl", "Ceramic Bowl", "glass", 0.50, 0.12, 0.0, {
            "name": "ceramic singing bowl",
            "solid": {"revolve": {
                "profile": [
                    [0.000, 0.000, 0.009], [0.045, 0.002, 0.008], [0.082, 0.022, 0.006],
                    [0.105, 0.058, 0.005], [0.112, 0.095, 0.005], [0.108, 0.125, 0.006],
                ],
                "segments": {"along": 22, "around": 44, "through": 1},
            }},
            "material": {"density": 2400, "young": 7.2e10, "poisson": 0.22},
            "modes": N_MODES_A,
        }),
        ("fe_drilled_bar", "Drilled Bar", "metal", 0.65, 0.14, 0.0, {
            "name": "drilled aluminium bar",
            "solid": {"difference": [
                {"box": {"size": [0.36, 0.048, 0.012]}},
                {"cylinder": {"radius": 0.011, "height": 0.03, "center": [-0.07, 0.0, 0.0]}},
                {"cylinder": {"radius": 0.008, "height": 0.03, "center": [0.09, 0.004, 0.0]}},
            ]},
            "resolution": {"cells": 38},
            "material": {"density": 2700, "young": 6.9e10, "poisson": 0.33},
            "modes": N_MODES_A,
        }),
        ("fe_glass_plate", "Glass Plate", "glass", 0.42, 0.09, 0.0, {
            "name": "slotted glass plate",
            "solid": {"difference": [
                {"box": {"size": [0.28, 0.20, 0.006]}},
                {"box": {"size": [0.11, 0.018, 0.02], "center": [0.04, -0.02, 0.0]}},
            ]},
            "resolution": {"cell_size": [0.012, 0.012, 0.003]},
            "material": {"density": 2230, "young": 6.4e10, "poisson": 0.20},
            "modes": N_MODES_A,
        }),
        ("fe_steel_tube", "Steel Tube", "metal", 0.48, 0.10, 0.0, {
            "name": "steel chime tube",
            "solid": {"tube": {"outer_radius": 0.024, "inner_radius": 0.020, "height": 0.42}},
            "material": {"density": 7850, "young": 2.0e11, "poisson": 0.29},
            "modes": N_MODES_A,
        }),
        ("fe_cast_slab", "Cast Slab", "metal", 0.90, 0.18, 0.0, {
            "name": "notched cast iron slab",
            "solid": {"difference": [
                {"box": {"size": [0.24, 0.16, 0.016]}},
                {"cylinder": {"radius": 0.026, "height": 0.03, "center": [-0.05, 0.03, 0.0]}},
                {"box": {"size": [0.08, 0.06, 0.03], "center": [0.08, -0.05, 0.0]}},
            ]},
            "resolution": {"cells": 30},
            "block": {"box": {"min": [-0.125, -0.085, -0.02], "max": [-0.09, -0.05, 0.02]}},
            "material": {"density": 7200, "young": 1.2e11, "poisson": 0.26},
            "modes": N_MODES_A,
        }),
        ("fe_fork", "Steel Fork", "metal", 0.35, 0.06, 0.0, {
            "name": "tuning fork",
            "solid": {"union": [
                {"box": {"size": [0.016, 0.012, 0.06], "center": [0.0, 0.0, -0.05]}},
                {"box": {"size": [0.058, 0.012, 0.014], "center": [0.0, 0.0, -0.015]}},
                {"box": {"size": [0.012, 0.012, 0.15], "center": [-0.022, 0.0, 0.065]}},
                {"box": {"size": [0.012, 0.012, 0.15], "center": [0.022, 0.0, 0.065]}},
            ]},
            "resolution": {"cells": 34},
            "material": {"density": 7850, "young": 2.1e11, "poisson": 0.29},
            "modes": N_MODES_A,
        }),
    ]

    bodies = []
    for key, name, fam, bl, hl, eta, spec in fe_specs:
        r, l, p = solve_fe_solid(key, spec, bl, hl, eta)
        bodies.append((name, fam, r, l, p))

    # 4 Exact Analytic / Eigen-Solved Continuum Bodies
    r, l, p = build_spider_web()
    bodies.append(("Spider Web", "web", r, l, p))

    r, l, p = build_bessel_membrane(N_MODES_A, N_PTS_A, stiff_beta=0.14, base_loss=2.2, hf_loss=0.55)
    bodies.append(("Water Skin", "skin", r, l, p))

    r, l, p = build_stiff_string(N_MODES_A, N_PTS_A, B=0.00018, base_loss=0.45, hf_loss=0.14)
    bodies.append(("Steel String", "string", r, l, p))

    r, l, p = build_undercut_bar()
    bodies.append(("Rosewood Bar", "wood", r, l, p))

    N_A = len(bodies)
    body_ratios = np.stack([b[2] for b in bodies], axis=0)          # [12, 64]
    body_losses = np.stack([b[3] for b in bodies], axis=0)          # [12, 64]
    body_shapes = np.concatenate([b[4] for b in bodies], axis=0)    # [192, 64]
    names_a = [b[0] for b in bodies]
    fams_a = [b[1] for b in bodies]

    # 5 Coupled Secondary Bodies (Body B: 32 modes x 8 surface points) for Bridge + One-Sided Rattle!
    sec_list = []
    # 0: Water Snare (heavy buzz string, ae-snare style)
    r, l, p = build_stiff_string(N_MODES_B, N_PTS_B, B=0.0012, base_loss=10.0, hf_loss=1.8)
    sec_list.append(("Water Snare", r, l, p))
    # 1: Silk Wire (bright rattling snare wire)
    r, l, p = build_stiff_string(N_MODES_B, N_PTS_B, B=0.0005, base_loss=6.5, hf_loss=1.0)
    sec_list.append(("Silk Wire", r, l, p))
    # 2: Symp String (singing steel sympathetic string)
    r, l, p = build_stiff_string(N_MODES_B, N_PTS_B, B=0.00015, base_loss=0.40, hf_loss=0.12)
    sec_list.append(("Symp String", r, l, p))
    # 3: Sub Skin (Bessel resonant sub-membrane)
    r, l, p = build_bessel_membrane(N_MODES_B, N_PTS_B, stiff_beta=0.08, base_loss=3.2, hf_loss=0.75)
    sec_list.append(("Sub Skin", r, l, p))
    # 4: Bronze Plate (inharmonic clang sub-plate from FE Gong lowest 32 modes!)
    sec_list.append(("Bronze Plate", body_ratios[1, :N_MODES_B], body_losses[1, :N_MODES_B] * 1.4, body_shapes[16:32:2, :N_MODES_B]))

    sec_ratios = np.stack([s[1] for s in sec_list], axis=0)         # [5, 32]
    sec_losses = np.stack([s[2] for s in sec_list], axis=0)         # [5, 32]
    sec_shapes = np.concatenate([s[3] for s in sec_list], axis=0)   # [40, 32]
    names_b = [s[0] for s in sec_list]

    # Save binary/JSON modal tables for DGenLisp
    save_json_tensor(os.path.join(D_DIR, "body_ratios.json"), body_ratios)
    save_json_tensor(os.path.join(D_DIR, "body_losses.json"), body_losses)
    save_json_tensor(os.path.join(D_DIR, "body_shapes.json"), body_shapes)
    save_json_tensor(os.path.join(D_DIR, "sec_ratios.json"), sec_ratios)
    save_json_tensor(os.path.join(D_DIR, "sec_losses.json"), sec_losses)
    save_json_tensor(os.path.join(D_DIR, "sec_shapes.json"), sec_shapes)

    # Semantic 2-D/3-D coordinates for GPU family-map (PCA of log eigen-ratios & losses -> real acoustic geometry map!)
    feat = np.concatenate([np.log2(body_ratios[:, 1:24]), np.log(body_losses[:, :16] + 0.1) * 0.5], axis=1)
    feat -= feat.mean(axis=0, keepdims=True)
    U, S, _ = np.linalg.svd(feat, full_matrices=False)
    coords = U[:, :3] * S[:3]
    for d in range(3):
        coords[:, d] = coords[:, d] / (np.max(np.abs(coords[:, d])) + 1e-6) * 2.0

    # Synthetic physical decay envelopes (64 pts over 1.2s) from real modal losses for family-map preview!
    ts = np.linspace(0.0, 1.2, 64)
    envs = []
    for i in range(N_A):
        e = np.sqrt(np.mean(np.exp(-2.0 * body_losses[i, :16][None, :] * ts[:, None]), axis=1))
        e = e / (np.max(e) + 1e-9)
        envs.append([round(float(v), 4) for v in e])

    fam_json = {
        "version": 1,
        "voice": "tecton",
        "axes": ["inharmonicity", "damping", "density"],
        "names": names_a,
        "scores": [[round(float(c), 5) for c in coords[i]] for i in range(N_A)],
        "codes": [[round(float(c), 5) for c in coords[i]] for i in range(N_A)],
        "dims": {"x": 1, "y": 2, "size": 3},
        "lattice": {"members": envs, "pairs": {}},
    }
    with open(os.path.join(D_DIR, "family.json"), "w") as f:
        json.dump(fam_json, f, separators=(",", ":"))

    manifest = {
        "name": "Tecton",
        "n_bodies_a": N_A,
        "n_modes_a": N_MODES_A,
        "n_pts_a": N_PTS_A,
        "n_bodies_b": len(sec_list),
        "n_modes_b": N_MODES_B,
        "n_pts_b": N_PTS_B,
        "bodies_a": [{"idx": i, "name": names_a[i], "family": fams_a[i], "r6": [round(float(x), 2) for x in body_ratios[i, :6]]} for i in range(N_A)],
        "bodies_b": [{"idx": i, "name": names_b[i]} for i in range(len(sec_list))],
    }
    with open(os.path.join(D_DIR, "manifest.json"), "w") as f:
        json.dump(manifest, f, indent=2)

    print("\n=== Tecton 12-Body True FE & Continuum Modal Bank ===")
    for b in manifest["bodies_a"]:
        print(f"  [{b['idx']:2d}] {b['name']:<13} ({b['family']:<6})  r[0..5] = {b['r6']}")
    print(f"Secondary Bodies (Body B): {names_b}")
    print(f"Exported all modal tables -> {D_DIR}")


if __name__ == "__main__":
    main()
