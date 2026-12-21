"""Generate Gate-1 dry studio presets + Gate-2 KV-Cache continuous gesture & cybernetic presets
for content/instruments/Synths/Bronze.presets (20 curated presets total).
"""

import json

OUT_PRESETS = "content/instruments/Synths/Bronze.presets"

BASE = {
    "solid.body": 0.0, "solid.body_b": 1.0, "solid.morph": 0.0,
    "solid.inharm": 0.0, "solid.damp": 0.0, "solid.bright": 0.0, "solid.doublet": 0.0, "solid.tune": 0.0,
    "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
    "mallet.chime": 0.0, "mallet.chime_hz": 36.0,
    "plate.nl_swell": 0.0, "plate.shimmer": 0.65,
    "plate.plate_mix": 0.0, "plate.plate_size": 0.35, "plate.plate_decay": 0.78,
    "plate.plate_damp": 0.35, "plate.plate_lo": 0.25, "plate.spread": 0.60,
    "kv.gesture": 0.0, "kv.gest_amt": 0.0, "kv.gest_x": 0.0, "kv.gest_y": 0.0,
    "kv.gest_rate": 1.0, "kv.cyber_fb": 0.65, "kv.kv_mode": 0.0, "kv.kv_temp": 0.30, "kv.kv_chaos": 0.0,
    "space.space_mix": 0.14, "space.space_size": 0.45, "space.space_decay": 0.55,
    "space.vel_sens": 0.65, "space.level": 1.0,
    "env.amp_attack_ms": 1.0, "env.amp_decay_ms": 800.0, "env.amp_sustain": 1.0, "env.amp_release_ms": 3800.0,
}


def mk(pid, name, ov):
    p = dict(BASE)
    p.update(ov)
    return {"id": pid, "name": name, "base_note_offset": 0.0, "params": p}


def main():
    presets = [
        # ---- 1..8: Gate 1 Dry Studio Physical Solids (gest_amt = 0.0 -> 100% pure physical strikes!) ----
        mk("bronze_bell", "Bronze Bell", {
            "solid.body": 0.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
            "plate.nl_swell": 0.0, "plate.spread": 0.45,
            "space.space_mix": 0.08, "space.space_size": 0.45, "space.space_decay": 0.50,
            "env.amp_release_ms": 4800.0,
        }),
        mk("tam_tam_gong", "Tam-Tam Gong", {
            "solid.body": 1.0, "mallet.hardness": 0.18, "mallet.strike_lvl": 0.60, "mallet.contact": 0.0,
            "plate.nl_swell": 1.00, "plate.shimmer": 0.92,
            "plate.plate_mix": 1.0, "plate.plate_size": 0.68, "plate.plate_decay": 0.70,
            "plate.plate_damp": 0.70, "plate.plate_lo": 0.14, "plate.spread": 0.82,
            "space.space_mix": 0.14, "space.space_size": 0.55, "space.space_decay": 0.62,
            "env.amp_release_ms": 6000.0,
        }),
        mk("crash_cymbal", "Crash Cymbal", {
            "solid.body": 2.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 0.75, "mallet.contact": 0.0,
            "plate.nl_swell": 0.85, "plate.shimmer": 0.96,
            "plate.plate_mix": 1.0, "plate.plate_size": 0.38, "plate.plate_decay": 0.70,
            "plate.plate_damp": 0.44, "plate.plate_lo": 0.58, "plate.spread": 0.88,
            "space.space_mix": 0.08, "space.space_size": 0.44, "space.space_decay": 0.50,
            "env.amp_release_ms": 4200.0,
        }),
        mk("wind_chimes", "Wind Chimes", {
            "solid.body": 3.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 0.10, "mallet.contact": 0.0,
            "mallet.chime": 1.0, "mallet.chime_hz": 46.0,
            "plate.nl_swell": 0.0, "plate.spread": 0.90,
            "space.space_mix": 0.18, "space.space_size": 0.45, "space.space_decay": 0.52,
            "env.amp_release_ms": 3800.0,
        }),
        mk("glockenspiel", "Glockenspiel", {
            "solid.body": 4.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
            "plate.nl_swell": 0.0, "plate.spread": 0.30,
            "space.space_mix": 0.12, "space.space_size": 0.40, "space.space_decay": 0.48,
            "env.amp_release_ms": 2800.0,
        }),
        mk("marimba_bar", "Marimba Bar", {
            "solid.body": 5.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
            "plate.nl_swell": 0.0, "plate.spread": 0.20,
            "space.space_mix": 0.08, "space.space_size": 0.36, "space.space_decay": 0.42,
            "env.amp_release_ms": 3500.0,
        }),
        mk("triangle_ring", "Steel Triangle", {
            "solid.body": 6.0, "solid.doublet": 0.28, "mallet.hardness": 1.0, "mallet.strike_lvl": 1.0, "mallet.contact": 1.0,
            "plate.nl_swell": 0.0, "plate.spread": 0.55,
            "space.space_mix": 0.14, "space.space_size": 0.44, "space.space_decay": 0.52,
            "env.amp_release_ms": 3600.0,
        }),
        mk("anvil_clang", "Anvil & Brake", {
            "solid.body": 7.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 0.72, "mallet.contact": 0.75,
            "plate.nl_swell": 0.0, "plate.spread": 0.40,
            "space.space_mix": 0.08, "space.space_size": 0.38, "space.space_decay": 0.44,
            "env.amp_release_ms": 1600.0,
        }),

        # ---- 9..16: Gate 2 Real Continuous Metallic Gestures (KV-Cache Exciter Live!) ----
        mk("kv_gong_roll", "Tam-Tam Roll (KV)", {
            "solid.body": 1.0, "mallet.hardness": 0.18, "mallet.strike_lvl": 0.15, "mallet.contact": 0.0,
            "plate.nl_swell": 0.92, "plate.shimmer": 0.90,
            "plate.plate_mix": 1.0, "plate.plate_size": 0.70, "plate.plate_decay": 0.74,
            "plate.plate_damp": 0.68, "plate.plate_lo": 0.12, "plate.spread": 0.85,
            "kv.gesture": 0.0, "kv.gest_amt": 0.95, "kv.gest_rate": 1.0, "kv.cyber_fb": 0.75,
            "space.space_mix": 0.18, "space.space_size": 0.58, "space.space_decay": 0.65,
            "env.amp_attack_ms": 35.0, "env.amp_release_ms": 5500.0,
        }),
        mk("kv_gong_scrape", "Gong Coin Scrape (KV)", {
            "solid.body": 1.0, "mallet.hardness": 0.35, "mallet.strike_lvl": 0.08, "mallet.contact": 0.0,
            "plate.nl_swell": 0.75, "plate.shimmer": 0.88,
            "plate.plate_mix": 0.85, "plate.plate_size": 0.65, "plate.plate_decay": 0.72,
            "plate.plate_damp": 0.58, "plate.plate_lo": 0.22, "plate.spread": 0.82,
            "kv.gesture": 1.0, "kv.gest_amt": 1.0, "kv.gest_rate": 1.0, "kv.cyber_fb": 0.80,
            "space.space_mix": 0.20, "space.space_size": 0.55, "space.space_decay": 0.64,
            "env.amp_attack_ms": 40.0, "env.amp_release_ms": 4800.0,
        }),
        mk("kv_bowed_cymbal", "Bowed Cymbal (KV)", {
            "solid.body": 2.0, "solid.body_b": 0.0, "solid.morph": 0.25, "solid.damp": -0.25,
            "mallet.hardness": 0.25, "mallet.strike_lvl": 0.04, "mallet.contact": 0.0,
            "plate.nl_swell": 0.60, "plate.shimmer": 0.92,
            "plate.plate_mix": 0.72, "plate.plate_size": 0.48, "plate.plate_decay": 0.78,
            "plate.plate_damp": 0.38, "plate.plate_lo": 0.45, "plate.spread": 0.88,
            "kv.gesture": 2.0, "kv.gest_amt": 1.0, "kv.gest_rate": 0.90, "kv.cyber_fb": 0.85,
            "space.space_mix": 0.24, "space.space_size": 0.62, "space.space_decay": 0.72, "space.level": 1.45,
            "env.amp_attack_ms": 90.0, "env.amp_release_ms": 5500.0,
        }),
        mk("kv_cymbal_roll", "Cymbal Swell Roll (KV)", {
            "solid.body": 2.0, "mallet.hardness": 0.45, "mallet.strike_lvl": 0.12, "mallet.contact": 0.0,
            "plate.nl_swell": 0.85, "plate.shimmer": 0.96,
            "plate.plate_mix": 1.0, "plate.plate_size": 0.40, "plate.plate_decay": 0.72,
            "plate.plate_damp": 0.40, "plate.plate_lo": 0.54, "plate.spread": 0.90,
            "kv.gesture": 3.0, "kv.gest_amt": 0.95, "kv.gest_rate": 1.15, "kv.cyber_fb": 0.75,
            "space.space_mix": 0.16, "space.space_size": 0.50, "space.space_decay": 0.58, "space.level": 1.35,
            "env.amp_attack_ms": 25.0, "env.amp_release_ms": 4800.0,
        }),
        mk("kv_cymbal_scrape", "Cymbal Edge Scrape (KV)", {
            "solid.body": 2.0, "mallet.hardness": 0.70, "mallet.strike_lvl": 0.06, "mallet.contact": 0.0,
            "plate.nl_swell": 0.80, "plate.shimmer": 0.94,
            "plate.plate_mix": 0.88, "plate.plate_size": 0.36, "plate.plate_decay": 0.66,
            "plate.plate_damp": 0.34, "plate.plate_lo": 0.58, "plate.spread": 0.86,
            "kv.gesture": 4.0, "kv.gest_amt": 1.0, "kv.gest_rate": 1.0, "kv.cyber_fb": 0.85,
            "space.space_mix": 0.18, "space.space_size": 0.48, "space.space_decay": 0.58,
            "env.amp_attack_ms": 20.0, "env.amp_release_ms": 4000.0,
        }),
        mk("kv_wind_chimes", "Wind Chime Breeze (KV)", {
            "solid.body": 3.0, "mallet.hardness": 1.0, "mallet.strike_lvl": 0.05, "mallet.contact": 0.0,
            "mallet.chime": 0.45, "mallet.chime_hz": 32.0,
            "plate.nl_swell": 0.0, "plate.spread": 0.92,
            "kv.gesture": 5.0, "kv.gest_amt": 0.90, "kv.gest_rate": 1.0, "kv.cyber_fb": 0.55,
            "space.space_mix": 0.22, "space.space_size": 0.50, "space.space_decay": 0.60,
            "env.amp_release_ms": 4200.0,
        }),
        mk("kv_bell_tree", "Bell Tree Glissando (KV)", {
            "solid.body": 4.0, "solid.body_b": 0.0, "solid.morph": 0.38, "solid.inharm": 0.14, "solid.tune": 12.0,
            "mallet.hardness": 0.98, "mallet.strike_lvl": 0.18, "mallet.contact": 0.25,
            "plate.nl_swell": 0.0, "plate.spread": 0.90,
            "kv.gesture": 6.0, "kv.gest_amt": 0.98, "kv.gest_rate": 1.25, "kv.cyber_fb": 0.55,
            "space.space_mix": 0.22, "space.space_size": 0.52, "space.space_decay": 0.62, "space.level": 1.45,
            "env.amp_release_ms": 4500.0,
        }),
        mk("kv_triangle_roll", "Triangle Trill (KV)", {
            "solid.body": 6.0, "solid.doublet": 0.30,
            "mallet.hardness": 1.0, "mallet.strike_lvl": 0.22, "mallet.contact": 0.30,
            "plate.nl_swell": 0.0, "plate.spread": 0.72,
            "kv.gesture": 7.0, "kv.gest_amt": 0.92, "kv.gest_rate": 1.25, "kv.cyber_fb": 0.50,
            "space.space_mix": 0.18, "space.space_size": 0.46, "space.space_decay": 0.56, "space.level": 1.45,
            "env.amp_release_ms": 3800.0,
        }),

        # ---- 17..20: Autechre / Broken-KV Cybernetic Nonlinear Bronze Worlds ----
        mk("ae_frozen_plate", "Frozen Bronze Halo (KV Freeze)", {
            "solid.body": 0.0, "solid.body_b": 1.0, "solid.morph": 0.48, "solid.inharm": 0.18,
            "mallet.hardness": 0.30, "mallet.strike_lvl": 0.25, "mallet.contact": 0.0,
            "plate.nl_swell": 1.10, "plate.shimmer": 0.95,
            "plate.plate_mix": 0.92, "plate.plate_size": 0.78, "plate.plate_decay": 0.88,
            "plate.plate_damp": 0.45, "plate.plate_lo": 0.22, "plate.spread": 0.95,
            "kv.gesture": 2.0, "kv.gest_amt": 1.0, "kv.gest_rate": 0.75, "kv.cyber_fb": 1.15,
            "kv.kv_mode": 1.0, "kv.kv_temp": 0.55, "kv.kv_chaos": 0.35,
            "space.space_mix": 0.32, "space.space_size": 0.72, "space.space_decay": 0.80,
            "env.amp_attack_ms": 60.0, "env.amp_release_ms": 6500.0,
        }),
        mk("ae_reverse_gong", "Reverse Tam-Tam Rift (KV Rev)", {
            "solid.body": 1.0, "solid.body_b": 7.0, "solid.morph": 0.28, "solid.inharm": -0.22,
            "mallet.hardness": 0.55, "mallet.strike_lvl": 0.20, "mallet.contact": 0.0,
            "plate.nl_swell": 1.25, "plate.shimmer": 0.94,
            "plate.plate_mix": 0.95, "plate.plate_size": 0.56, "plate.plate_decay": 0.80,
            "plate.plate_damp": 0.52, "plate.plate_lo": 0.28, "plate.spread": 0.92,
            "kv.gesture": 0.0, "kv.gest_amt": 1.0, "kv.gest_rate": 1.45, "kv.cyber_fb": 1.20,
            "kv.kv_mode": 2.0, "kv.kv_temp": 0.40, "kv.kv_chaos": 0.50,
            "space.space_mix": 0.24, "space.space_size": 0.64, "space.space_decay": 0.72,
            "env.amp_attack_ms": 15.0, "env.amp_release_ms": 5000.0,
        }),
        mk("ae_glitch_anvil", "Cybernetic Anvil Swarm (KV Glitch)", {
            "solid.body": 7.0, "solid.body_b": 2.0, "solid.morph": 0.38, "solid.inharm": 0.32,
            "mallet.hardness": 0.95, "mallet.strike_lvl": 0.45, "mallet.contact": 0.50,
            "plate.nl_swell": 1.35, "plate.shimmer": 0.96,
            "plate.plate_mix": 0.75, "plate.plate_size": 0.26, "plate.plate_decay": 0.62,
            "plate.plate_damp": 0.28, "plate.plate_lo": 0.55, "plate.spread": 0.94,
            "kv.gesture": 6.0, "kv.gest_amt": 1.0, "kv.gest_rate": 2.20, "kv.cyber_fb": 1.35,
            "kv.kv_mode": 3.0, "kv.kv_temp": 0.22, "kv.kv_chaos": 0.88,
            "space.space_mix": 0.18, "space.space_size": 0.42, "space.space_decay": 0.55,
            "env.amp_release_ms": 3200.0,
        }),
        mk("ae_liquid_marimba", "Liquid Rosewood Plate (KV Glitch)", {
            "solid.body": 5.0, "solid.body_b": 6.0, "solid.morph": 0.34, "solid.inharm": -0.15,
            "mallet.hardness": 0.78, "mallet.strike_lvl": 0.40, "mallet.contact": 0.40,
            "plate.nl_swell": 1.05, "plate.shimmer": 0.90,
            "plate.plate_mix": 0.65, "plate.plate_size": 0.42, "plate.plate_decay": 0.76,
            "plate.plate_damp": 0.36, "plate.plate_lo": 0.38, "plate.spread": 0.88,
            "kv.gesture": 4.0, "kv.gest_amt": 0.95, "kv.gest_rate": 1.65, "kv.cyber_fb": 1.10,
            "kv.kv_mode": 3.0, "kv.kv_temp": 0.35, "kv.kv_chaos": 0.65,
            "space.space_mix": 0.22, "space.space_size": 0.54, "space.space_decay": 0.66,
            "env.amp_release_ms": 4200.0,
        }),
    ]

    with open(OUT_PRESETS, "w") as f:
        json.dump({
            "version": 1,
            "engine_name": "Synths/Bronze/",
            "source_file": "instruments/Synths/Bronze/dsp.lisp",
            "presets": presets,
        }, f, indent=2)
    print(f"wrote {OUT_PRESETS} ({len(presets)} presets: 8 dry studio + 8 KV gestures + 4 broken-KV cybernetic)")


if __name__ == "__main__":
    main()
