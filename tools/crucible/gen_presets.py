"""Generate 24 curated presets for content/instruments/Synths/Crucible.presets.

Preset banks:
  1..8  : Pure Studio Solids (kv_warp = 0, gest_amt = 0 -> identical Gate-1 acoustic realism!)
  9..16 : Inside-Out Single-Strike Cybernetic & Alien Ambient (gest_amt = 0.0! Pure single-strike
          128-mode attention sculpting, Freeze E-bow halos, Reverse plate collapses, Glitch
          overtone shearing, and autonomous 2D material morphing!)
  17..24: Hybrid Cybernetic Bronze (KV Overtone Mutation + KV Continuous Exciter together!)
"""

import json

OUT_PRESETS = "content/instruments/Synths/Crucible.presets"

BASE = {
    "solid.body": 0.0, "solid.body_b": 1.0, "solid.morph": 0.0,
    "solid.solid_x": 0.0, "solid.solid_y": 0.0,
    "solid.inharm": 0.0, "solid.damp": 0.0, "solid.bright": 0.0, "solid.doublet": 0.0, "solid.tune": 0.0,
    "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
    "mallet.chime": 0.0, "mallet.chime_hz": 36.0,
    "plate.nl_swell": 0.0, "plate.shimmer": 0.65,
    "plate.plate_mix": 0.0, "plate.plate_size": 0.35, "plate.plate_decay": 0.78,
    "plate.plate_damp": 0.35, "plate.plate_lo": 0.25, "plate.spread": 0.65,
    "kv.regime": 0.0, "kv.kv_mode": 0.0, "kv.kv_warp": 0.0, "kv.kv_freeze": 0.0, "kv.gest_amt": 0.0,
    "kv.gest_rate": 1.0, "kv.cyber_fb": 0.75, "kv.kv_temp": 0.30, "kv.kv_chaos": 0.0,
    "space.space_mix": 0.14, "space.space_size": 0.48, "space.space_decay": 0.58,
    "space.vel_sens": 0.65, "space.level": 1.0,
    "env.amp_attack_ms": 1.0, "env.amp_decay_ms": 800.0, "env.amp_sustain": 1.0, "env.amp_release_ms": 4200.0,
}


def mk(pid, name, ov):
    p = dict(BASE)
    p.update(ov)
    return {"id": pid, "name": name, "base_note_offset": 0.0, "params": p}


def main():
    presets = [
        # ---- 1..8: Pure Studio Solids (Zero Gate 1 Regression baseline!) ----
        mk("bronze_bell", "Bronze Bell (Studio)", {
            "solid.body": 0.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
            "plate.spread": 0.45, "space.space_mix": 0.08, "space.space_size": 0.45, "space.space_decay": 0.50,
            "env.amp_release_ms": 4800.0,
        }),
        mk("tam_tam_gong", "Tam-Tam Gong (Studio)", {
            "solid.body": 1.0, "mallet.hardness": 0.18, "mallet.strike_lvl": 0.60, "mallet.contact": 0.0,
            "plate.nl_swell": 1.00, "plate.shimmer": 0.92,
            "plate.plate_mix": 1.0, "plate.plate_size": 0.68, "plate.plate_decay": 0.70,
            "plate.plate_damp": 0.70, "plate.plate_lo": 0.14, "plate.spread": 0.82,
            "space.space_mix": 0.14, "space.space_size": 0.55, "space.space_decay": 0.62,
            "env.amp_release_ms": 6000.0,
        }),
        mk("crash_cymbal", "Crash Cymbal (Studio)", {
            "solid.body": 2.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 0.75, "mallet.contact": 0.0,
            "plate.nl_swell": 0.85, "plate.shimmer": 0.96,
            "plate.plate_mix": 1.0, "plate.plate_size": 0.38, "plate.plate_decay": 0.70,
            "plate.plate_damp": 0.44, "plate.plate_lo": 0.58, "plate.spread": 0.88,
            "space.space_mix": 0.08, "space.space_size": 0.44, "space.space_decay": 0.50,
            "env.amp_release_ms": 4200.0,
        }),
        mk("wind_chimes", "Wind Chimes (Studio)", {
            "solid.body": 3.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 0.10, "mallet.contact": 0.0,
            "mallet.chime": 1.0, "mallet.chime_hz": 46.0, "plate.spread": 0.90,
            "space.space_mix": 0.18, "space.space_size": 0.45, "space.space_decay": 0.52,
            "env.amp_release_ms": 3800.0,
        }),
        mk("glockenspiel", "Glockenspiel (Studio)", {
            "solid.body": 4.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
            "plate.spread": 0.30, "space.space_mix": 0.12, "space.space_size": 0.40, "space.space_decay": 0.48,
            "env.amp_release_ms": 2800.0,
        }),
        mk("marimba_bar", "Marimba Bar (Studio)", {
            "solid.body": 5.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
            "plate.spread": 0.20, "space.space_mix": 0.08, "space.space_size": 0.36, "space.space_decay": 0.42,
            "env.amp_release_ms": 3500.0,
        }),
        mk("triangle_ring", "Steel Triangle (Studio)", {
            "solid.body": 6.0, "solid.doublet": 0.28, "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
            "plate.spread": 0.55, "space.space_mix": 0.14, "space.space_size": 0.44, "space.space_decay": 0.52,
            "env.amp_release_ms": 3600.0,
        }),
        mk("anvil_clang", "Anvil & Brake (Studio)", {
            "solid.body": 7.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 0.72, "mallet.contact": 0.75,
            "plate.spread": 0.40, "space.space_mix": 0.08, "space.space_size": 0.38, "space.space_decay": 0.44,
            "env.amp_release_ms": 1600.0,
        }),

        # ---- 9..16: Inside-Out Single-Strike Cybernetic & Ambient (ZERO continuous roll! gest_amt = 0.0!) ----
        mk("cr_frozen_cathedral", "Frozen Bronze Halo (1-Hit Freeze)", {
            "solid.body": 0.0, "solid.body_b": 1.0, "solid.morph": 0.25, "solid.damp": -0.25,
            "mallet.hardness": 0.55, "mallet.strike_lvl": 1.0, "mallet.contact": 0.45,
            "plate.nl_swell": 0.65, "plate.shimmer": 0.92, "plate.plate_mix": 0.48, "plate.plate_size": 0.74,
            "plate.plate_decay": 0.86, "plate.plate_damp": 0.38, "plate.plate_lo": 0.22, "plate.spread": 0.95,
            "kv.regime": 0.0, "kv.kv_mode": 1.0, "kv.kv_warp": 0.92, "kv.kv_freeze": 0.90, "kv.gest_amt": 0.0,
            "kv.gest_rate": 0.55, "kv.cyber_fb": 1.15, "kv.kv_temp": 0.18, "kv.kv_chaos": 0.32,
            "space.space_mix": 0.34, "space.space_size": 0.74, "space.space_decay": 0.80,
            "env.amp_attack_ms": 12.0, "env.amp_release_ms": 7000.0,
        }),
        mk("cr_reverse_tam", "Reverse Tam-Tam Collapse (1-Hit Rev)", {
            "solid.body": 1.0, "solid.body_b": 2.0, "solid.morph": 0.20,
            "mallet.hardness": 0.32, "mallet.strike_lvl": 0.85, "mallet.contact": 0.15,
            "plate.nl_swell": 1.15, "plate.shimmer": 0.95, "plate.plate_mix": 0.90, "plate.plate_size": 0.68,
            "plate.plate_decay": 0.80, "plate.plate_damp": 0.50, "plate.plate_lo": 0.20, "plate.spread": 0.92,
            "kv.regime": 0.0, "kv.kv_mode": 2.0, "kv.kv_warp": 0.95, "kv.gest_amt": 0.0,
            "kv.gest_rate": 1.20, "kv.cyber_fb": 1.10, "kv.kv_temp": 0.25, "kv.kv_chaos": 0.45,
            "space.space_mix": 0.24, "space.space_size": 0.62, "space.space_decay": 0.70,
            "env.amp_release_ms": 5800.0,
        }),
        mk("cr_glitch_overtones", "Elseq Overtone Fracture (Dry Glitch)", {
            "solid.body": 7.0, "solid.body_b": 0.0, "solid.morph": 0.0, "solid.inharm": 0.12,
            "mallet.hardness": 0.95, "mallet.strike_lvl": 1.15, "mallet.contact": 0.85,
            "plate.nl_swell": 0.0, "plate.shimmer": 0.85, "plate.plate_mix": 0.0, "plate.spread": 0.95,
            "kv.regime": 0.0, "kv.kv_mode": 3.0, "kv.kv_warp": 1.00, "kv.gest_amt": 0.0,
            "kv.gest_rate": 1.85, "kv.cyber_fb": 1.20, "kv.kv_temp": 0.12, "kv.kv_chaos": 0.92,
            "space.space_mix": 0.14, "space.space_size": 0.42, "space.space_decay": 0.52,
            "env.amp_release_ms": 4800.0,
        }),
        mk("cr_marimba_to_bell", "Rosewood -> Cast Bronze (Dry Morph)", {
            "solid.body": 5.0, "solid.body_b": 0.0, "solid.morph": 0.0,
            "mallet.hardness": 0.82, "mallet.strike_lvl": 1.15, "mallet.contact": 0.85,
            "plate.nl_swell": 0.0, "plate.shimmer": 0.80, "plate.plate_mix": 0.0, "plate.spread": 0.88,
            "kv.regime": 0.0, "kv.kv_mode": 0.0, "kv.kv_warp": 0.95, "kv.gest_amt": 0.0,
            "kv.gest_rate": 0.95, "kv.cyber_fb": 1.05, "kv.kv_temp": 0.20, "kv.kv_chaos": 0.45,
            "space.space_mix": 0.14, "space.space_size": 0.48, "space.space_decay": 0.58,
            "env.amp_release_ms": 5200.0,
        }),
        mk("cr_liquid_glock", "Liquid Glass Lattice (Dry Freeze)", {
            "solid.body": 4.0, "solid.body_b": 6.0, "solid.morph": 0.0, "solid.doublet": 0.30,
            "mallet.hardness": 0.90, "mallet.strike_lvl": 1.10, "mallet.contact": 0.65,
            "plate.nl_swell": 0.0, "plate.shimmer": 0.90, "plate.plate_mix": 0.0, "plate.spread": 0.96,
            "kv.regime": 2.0, "kv.kv_mode": 1.0, "kv.kv_warp": 0.98, "kv.kv_freeze": 0.92, "kv.gest_amt": 0.0,
            "kv.gest_rate": 0.60, "kv.cyber_fb": 1.20, "kv.kv_temp": 0.14, "kv.kv_chaos": 0.55,
            "space.space_mix": 0.22, "space.space_size": 0.68, "space.space_decay": 0.76, "space.level": 1.30,
            "env.amp_release_ms": 7500.0,
        }),
        mk("cr_alien_anvil_bass", "Riveted Anvil Jawari (Dry Glitch)", {
            "solid.body": 7.0, "solid.body_b": 1.0, "solid.morph": 0.0, "solid.inharm": -0.18, "solid.tune": -12.0,
            "mallet.hardness": 0.95, "mallet.strike_lvl": 1.15, "mallet.contact": 0.85,
            "plate.nl_swell": 0.0, "plate.shimmer": 0.85, "plate.plate_mix": 0.0, "plate.spread": 0.90,
            "kv.regime": 4.0, "kv.kv_mode": 3.0, "kv.kv_warp": 1.00, "kv.gest_amt": 0.0,
            "kv.gest_rate": 1.50, "kv.cyber_fb": 1.15, "kv.kv_temp": 0.16, "kv.kv_chaos": 0.88,
            "space.space_mix": 0.12, "space.space_size": 0.38, "space.space_decay": 0.48,
            "env.amp_release_ms": 3800.0,
        }),
        mk("cr_chime_prism", "Prismatic Chime Prism (1-Hit Rev)", {
            "solid.body": 3.0, "solid.body_b": 4.0, "solid.morph": 0.30,
            "mallet.hardness": 0.95, "mallet.strike_lvl": 0.90, "mallet.contact": 0.45,
            "plate.nl_swell": 0.40, "plate.shimmer": 0.95, "plate.plate_mix": 0.32, "plate.plate_size": 0.52,
            "plate.plate_decay": 0.82, "plate.plate_damp": 0.20, "plate.plate_lo": 0.62, "plate.spread": 0.96,
            "kv.regime": 5.0, "kv.kv_mode": 2.0, "kv.kv_warp": 0.90, "kv.gest_amt": 0.0,
            "kv.gest_rate": 1.10, "kv.cyber_fb": 1.05, "kv.kv_temp": 0.20, "kv.kv_chaos": 0.60,
            "space.space_mix": 0.30, "space.space_size": 0.68, "space.space_decay": 0.76,
            "env.amp_release_ms": 6200.0,
        }),
        mk("cr_living_bronze_pad", "Molten Crucible Drone (1-Hit Live)", {
            "solid.body": 1.0, "solid.body_b": 0.0, "solid.morph": 0.45, "solid.damp": -0.30,
            "mallet.hardness": 0.24, "mallet.strike_lvl": 0.95, "mallet.contact": 0.10,
            "plate.nl_swell": 0.95, "plate.shimmer": 0.94, "plate.plate_mix": 0.78, "plate.plate_size": 0.80,
            "plate.plate_decay": 0.88, "plate.plate_damp": 0.52, "plate.plate_lo": 0.16, "plate.spread": 0.95,
            "kv.regime": 2.0, "kv.kv_mode": 0.0, "kv.kv_warp": 0.92, "kv.kv_freeze": 0.72, "kv.gest_amt": 0.0,
            "kv.gest_rate": 0.50, "kv.cyber_fb": 1.30, "kv.kv_temp": 0.35, "kv.kv_chaos": 0.28,
            "space.space_mix": 0.38, "space.space_size": 0.78, "space.space_decay": 0.84,
            "env.amp_attack_ms": 45.0, "env.amp_release_ms": 8000.0,
        }),

        # ---- 17..24: Hybrid Cybernetic Bronze (KV Overtone Mutation + KV Continuous Exciter!) ----
        mk("hy_bowed_halo", "Bowed Cymbal Halo (KV Bow + Warp)", {
            "solid.body": 2.0, "solid.body_b": 0.0, "solid.morph": 0.28, "solid.damp": -0.20,
            "mallet.hardness": 0.25, "mallet.strike_lvl": 0.08, "mallet.contact": 0.0,
            "plate.nl_swell": 0.70, "plate.shimmer": 0.94, "plate.plate_mix": 0.72, "plate.plate_size": 0.52,
            "plate.plate_decay": 0.82, "plate.plate_damp": 0.38, "plate.plate_lo": 0.42, "plate.spread": 0.92,
            "kv.regime": 2.0, "kv.kv_mode": 0.0, "kv.kv_warp": 0.65, "kv.gest_amt": 0.95,
            "kv.gest_rate": 0.85, "kv.cyber_fb": 0.95, "kv.kv_temp": 0.28, "kv.kv_chaos": 0.22,
            "space.space_mix": 0.28, "space.space_size": 0.64, "space.space_decay": 0.74, "space.level": 1.35,
            "env.amp_attack_ms": 80.0, "env.amp_release_ms": 6000.0,
        }),
        mk("hy_gong_storm", "Tam-Tam Roll Storm (KV Roll + Warp)", {
            "solid.body": 1.0, "solid.body_b": 2.0, "solid.morph": 0.12,
            "mallet.hardness": 0.20, "mallet.strike_lvl": 0.20, "mallet.contact": 0.0,
            "plate.nl_swell": 1.05, "plate.shimmer": 0.92, "plate.plate_mix": 0.95, "plate.plate_size": 0.72,
            "plate.plate_decay": 0.76, "plate.plate_damp": 0.64, "plate.plate_lo": 0.14, "plate.spread": 0.88,
            "kv.regime": 1.0, "kv.kv_mode": 0.0, "kv.kv_warp": 0.55, "kv.gest_amt": 0.95,
            "kv.gest_rate": 1.05, "kv.cyber_fb": 0.90, "kv.kv_temp": 0.30, "kv.kv_chaos": 0.20,
            "space.space_mix": 0.20, "space.space_size": 0.58, "space.space_decay": 0.66,
            "env.amp_attack_ms": 30.0, "env.amp_release_ms": 5800.0,
        }),
        mk("hy_cymbal_swell", "Cymbal Swell Cloud (KV Roll + Warp)", {
            "solid.body": 2.0, "mallet.hardness": 0.45, "mallet.strike_lvl": 0.14, "mallet.contact": 0.0,
            "plate.nl_swell": 0.90, "plate.shimmer": 0.96, "plate.plate_mix": 1.0, "plate.plate_size": 0.42,
            "plate.plate_decay": 0.74, "plate.plate_damp": 0.40, "plate.plate_lo": 0.52, "plate.spread": 0.92,
            "kv.regime": 3.0, "kv.kv_mode": 0.0, "kv.kv_warp": 0.50, "kv.gest_amt": 0.95,
            "kv.gest_rate": 1.15, "kv.cyber_fb": 0.85, "kv.kv_temp": 0.30, "kv.kv_chaos": 0.18,
            "space.space_mix": 0.18, "space.space_size": 0.52, "space.space_decay": 0.60, "space.level": 1.30,
            "env.amp_attack_ms": 25.0, "env.amp_release_ms": 4800.0,
        }),
        mk("hy_cyber_scrape", "Cybernetic Edge Scrape (KV Glitch)", {
            "solid.body": 2.0, "solid.body_b": 7.0, "solid.morph": 0.32, "solid.inharm": 0.22,
            "mallet.hardness": 0.75, "mallet.strike_lvl": 0.18, "mallet.contact": 0.25,
            "plate.nl_swell": 1.15, "plate.shimmer": 0.94, "plate.plate_mix": 0.82, "plate.plate_size": 0.36,
            "plate.plate_decay": 0.70, "plate.plate_damp": 0.34, "plate.plate_lo": 0.48, "plate.spread": 0.94,
            "kv.regime": 4.0, "kv.kv_mode": 3.0, "kv.kv_warp": 0.92, "kv.gest_amt": 0.92,
            "kv.gest_rate": 1.55, "kv.cyber_fb": 1.15, "kv.kv_temp": 0.18, "kv.kv_chaos": 0.78,
            "space.space_mix": 0.22, "space.space_size": 0.50, "space.space_decay": 0.60,
            "env.amp_attack_ms": 15.0, "env.amp_release_ms": 4200.0,
        }),
        mk("hy_chime_swarm", "Quantum Chime Drift (KV Chimes + Warp)", {
            "solid.body": 3.0, "solid.body_b": 0.0, "solid.morph": 0.20,
            "mallet.hardness": 1.0, "mallet.strike_lvl": 0.08, "mallet.contact": 0.0,
            "mallet.chime": 0.40, "mallet.chime_hz": 30.0, "plate.spread": 0.95,
            "kv.regime": 5.0, "kv.kv_mode": 0.0, "kv.kv_warp": 0.68, "kv.gest_amt": 0.90,
            "kv.gest_rate": 1.0, "kv.cyber_fb": 0.70, "kv.kv_temp": 0.25, "kv.kv_chaos": 0.35,
            "space.space_mix": 0.26, "space.space_size": 0.56, "space.space_decay": 0.66,
            "env.amp_release_ms": 4600.0,
        }),
        mk("hy_glitch_marimba", "Fractured Rosewood Swarm (KV Glitch)", {
            "solid.body": 5.0, "solid.body_b": 6.0, "solid.morph": 0.28, "solid.inharm": -0.14,
            "mallet.hardness": 0.85, "mallet.strike_lvl": 0.55, "mallet.contact": 0.50,
            "plate.nl_swell": 0.90, "plate.shimmer": 0.90, "plate.plate_mix": 0.52, "plate.plate_size": 0.32,
            "plate.plate_decay": 0.72, "plate.plate_damp": 0.34, "plate.plate_lo": 0.38, "plate.spread": 0.90,
            "kv.regime": 6.0, "kv.kv_mode": 3.0, "kv.kv_warp": 0.95, "kv.gest_amt": 0.82,
            "kv.gest_rate": 1.95, "kv.cyber_fb": 1.10, "kv.kv_temp": 0.16, "kv.kv_chaos": 0.85,
            "space.space_mix": 0.20, "space.space_size": 0.48, "space.space_decay": 0.60,
            "env.amp_release_ms": 3800.0,
        }),
        mk("hy_reverse_bell_tree", "Reverse Bell Cascade (KV Rev + Warp)", {
            "solid.body": 4.0, "solid.body_b": 0.0, "solid.morph": 0.38, "solid.inharm": 0.16,
            "mallet.hardness": 0.96, "mallet.strike_lvl": 0.25, "mallet.contact": 0.25,
            "plate.nl_swell": 0.65, "plate.shimmer": 0.96, "plate.plate_mix": 0.58, "plate.plate_size": 0.46,
            "plate.plate_decay": 0.80, "plate.plate_damp": 0.28, "plate.plate_lo": 0.48, "plate.spread": 0.94,
            "kv.regime": 6.0, "kv.kv_mode": 2.0, "kv.kv_warp": 0.88, "kv.gest_amt": 0.90,
            "kv.gest_rate": 1.35, "kv.cyber_fb": 1.05, "kv.kv_temp": 0.22, "kv.kv_chaos": 0.58,
            "space.space_mix": 0.28, "space.space_size": 0.60, "space.space_decay": 0.70, "space.level": 1.30,
            "env.amp_release_ms": 5000.0,
        }),
        mk("hy_triangle_trill", "Crystalline Triangle Trill (KV + Warp)", {
            "solid.body": 6.0, "solid.doublet": 0.32,
            "mallet.hardness": 1.0, "mallet.strike_lvl": 0.25, "mallet.contact": 0.30,
            "plate.spread": 0.82,
            "kv.regime": 7.0, "kv.kv_mode": 0.0, "kv.kv_warp": 0.52, "kv.gest_amt": 0.92,
            "kv.gest_rate": 1.25, "kv.cyber_fb": 0.65, "kv.kv_temp": 0.25, "kv.kv_chaos": 0.25,
            "space.space_mix": 0.20, "space.space_size": 0.48, "space.space_decay": 0.58, "space.level": 1.35,
            "env.amp_release_ms": 4000.0,
        }),
    ]

    # Preserve any existing preset tags authored in OUT_PRESETS
    existing_tags = {}
    try:
        prev = json.load(open(OUT_PRESETS))
        for p in prev.get("presets", []):
            if "tags" in p:
                existing_tags[p["id"]] = p["tags"]
    except Exception:
        pass
    for p in presets:
        if p["id"] in existing_tags:
            p["tags"] = existing_tags[p["id"]]

    with open(OUT_PRESETS, "w") as f:
        json.dump({
            "version": 1,
            "engine_name": "Synths/Crucible/",
            "source_file": "instruments/Synths/Crucible/dsp.lisp",
            "presets": presets,
        }, f, indent=2)
    print(f"wrote {OUT_PRESETS} ({len(presets)} presets: 8 dry studio + 8 inside-out 1-hit + 8 hybrid KV)")


if __name__ == "__main__":
    main()
