"""Generate 24 corpus-native presets for content/instruments/Synths/Fossil.presets.

12 faithful real-corpus acoustic baselines (recreating real VSCO-2-CE & ESC-50 recordings
as playable 64-mode physical instruments) + 12 cross-wired Exciter x Body, Latent Drift,
and KV-Cache Fracture Autechre sculptures!
"""

import json
import os

OUT_PRESETS = "content/instruments/Synths/Fossil.presets"

# Corpus IDs:
#  0 Cello Arco      1 Violin Trem     2 Church Bell     3 Tam-Tam Gong
#  4 Wind Chimes     5 Marimba Wood    6 Snare Wire      7 Timpani Skin
#  8 Wood Claves     9 Concert Harp   10 Glass Shatter  11 Pouring Water
# 12 Water Drops    13 Fire Crackle   14 Hand Saw       15 Metal Clang

BASE = {
    "atlas.atlas_x": 0.0, "atlas.atlas_y": 0.0,
    "atlas.body": 2.0, "atlas.exciter": 2.0, "atlas.split": 0.0,
    "exciter.tonal": 1.0, "exciter.imp": 1.0, "exciter.fric": 1.0,
    "exciter.swarm_mode": 0.0, "exciter.swarm": 0.0, "exciter.swarm_rate": 14.0, "exciter.swarm_scat": 0.60,
    "body.inharm": 0.0, "body.damp": 0.0, "body.bright": 0.0,
    "body.pitch_lock": 1.0, "body.spread": 0.75, "body.tune": 0.0,
    "mutate.rattle": 0.12, "mutate.rattle_gap": 0.35, "mutate.jawari": 0.0,
    "mutate.air_mix": 0.30, "mutate.fb_amt": 0.0, "mutate.fb_delay": 0.22,
    "brain.kv_mode": 0.0, "brain.rate": 1.0, "brain.z_x": 0.0, "brain.z_y": 0.0,
    "brain.temp": 0.0, "brain.recall": 0.0, "brain.scatter": 0.0, "brain.cyber_fb": 0.65,
    "space.space_mix": 0.22, "space.space_size": 0.36, "space.space_decay": 0.48,
    "space.vel_sens": 0.70, "space.level": 0.95,
    "env.amp_attack_ms": 1.0, "env.amp_decay_ms": 650.0, "env.amp_sustain": 1.0, "env.amp_release_ms": 2200.0,
    "matrix.m1_src": 1.0, "matrix.m1_dst": 0.0, "matrix.m1_amt": 0.0,
    "matrix.m2_src": 2.0, "matrix.m2_dst": 3.0, "matrix.m2_amt": 0.0,
    "matrix.m3_src": 3.0, "matrix.m3_dst": 7.0, "matrix.m3_amt": 0.0,
    "matrix.m4_src": 6.0, "matrix.m4_dst": 5.0, "matrix.m4_amt": 0.0,
    "matrix.m5_src": 7.0, "matrix.m5_dst": 10.0, "matrix.m5_amt": 0.0,
}


def mk(pid, name, ov):
    p = dict(BASE)
    p.update(ov)
    return {"id": pid, "name": name, "base_note_offset": 0.0, "params": p}


def main():
    presets = [
        # ---- Part 1: 12 Faithful Real-Corpus Acoustic Anchors ----
        mk("church_bell", "Church Bell (Corpus)", {
            "atlas.body": 2.0, "atlas.exciter": 2.0, "exciter.tonal": 0.0, "exciter.imp": 1.35, "exciter.fric": 0.20,
            "body.damp": -0.15, "body.bright": 0.15, "mutate.rattle": 0.0, "mutate.air_mix": 0.05,
            "space.space_mix": 0.30, "space.space_size": 0.54, "space.space_decay": 0.64, "env.amp_release_ms": 3800.0,
        }),
        mk("cello_arco", "Cello Arco (Corpus)", {
            "atlas.body": 0.0, "atlas.exciter": 0.0, "exciter.tonal": 1.65, "exciter.imp": 0.08, "exciter.fric": 0.45,
            "body.pitch_lock": 1.0, "body.bright": 0.22, "mutate.rattle": 0.0, "mutate.air_mix": 0.08,
            "env.amp_attack_ms": 70.0, "env.amp_release_ms": 900.0, "space.space_mix": 0.26, "space.level": 1.15,
        }),
        mk("violin_tremolo", "Violin Tremolo (Corpus)", {
            "atlas.body": 1.0, "atlas.exciter": 1.0, "exciter.tonal": 0.85, "exciter.imp": 0.45, "exciter.fric": 0.55,
            "body.damp": -0.35, "body.bright": 0.30, "body.pitch_lock": 1.0, "mutate.rattle": 0.0,
            "env.amp_attack_ms": 22.0, "space.space_mix": 0.26, "space.level": 0.90,
        }),
        mk("tam_tam_gong", "Tam-Tam Gong (Corpus)", {
            "atlas.body": 3.0, "atlas.exciter": 3.0, "exciter.tonal": 0.0, "exciter.imp": 1.65, "exciter.fric": 1.65,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.24, "exciter.swarm_rate": 7.0, "exciter.swarm_scat": 0.95,
            "body.damp": -0.62, "body.bright": 0.35, "mutate.rattle": 0.18, "mutate.air_mix": 0.25,
            "space.space_mix": 0.36, "space.space_size": 0.65, "space.space_decay": 0.78, "space.level": 1.05,
            "env.amp_release_ms": 5000.0,
        }),
        mk("wind_chimes", "Wind Chimes (Corpus)", {
            "atlas.body": 4.0, "atlas.exciter": 4.0, "exciter.tonal": 0.0, "exciter.imp": 1.75, "exciter.fric": 0.20,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.72, "exciter.swarm_rate": 14.0, "exciter.swarm_scat": 1.0,
            "body.bright": 0.68, "body.damp": -0.48, "body.spread": 0.98, "mutate.rattle": 0.0, "mutate.air_mix": 0.03,
            "space.space_mix": 0.36, "space.space_size": 0.54, "space.space_decay": 0.68, "space.level": 1.15,
            "env.amp_release_ms": 3800.0,
        }),
        mk("marimba_wood", "Marimba Wood (Corpus)", {
            "atlas.body": 5.0, "atlas.exciter": 5.0, "exciter.tonal": 0.0, "exciter.imp": 1.45, "exciter.fric": 0.0,
            "body.pitch_lock": 1.0, "mutate.rattle": 0.0, "mutate.air_mix": 0.0, "space.space_mix": 0.16,
            "env.amp_release_ms": 1100.0, "space.level": 0.90,
        }),
        mk("snare_wire", "Snare Wire (Corpus)", {
            "atlas.body": 6.0, "atlas.exciter": 6.0, "exciter.tonal": 0.0, "exciter.imp": 1.55, "exciter.fric": 1.65,
            "body.bright": 0.50, "mutate.rattle": 0.75, "mutate.rattle_gap": 0.10, "mutate.air_mix": 0.80, "space.space_mix": 0.18,
        }),
        mk("timpani_skin", "Timpani Skin (Corpus)", {
            "atlas.body": 7.0, "atlas.exciter": 7.0, "exciter.tonal": 0.0, "exciter.imp": 1.55, "exciter.fric": 0.15,
            "body.pitch_lock": 0.88, "body.bright": -0.25, "mutate.rattle": 0.0, "mutate.air_mix": 0.05, "space.space_mix": 0.24,
        }),
        mk("concert_harp", "Concert Harp (Corpus)", {
            "atlas.body": 9.0, "atlas.exciter": 9.0, "exciter.tonal": 0.0, "exciter.imp": 1.85, "exciter.fric": 0.05,
            "body.pitch_lock": 1.0, "body.damp": -0.78, "body.bright": 0.20, "mutate.rattle": 0.0, "mutate.air_mix": 0.04,
            "space.space_mix": 0.28, "space.level": 1.15, "env.amp_release_ms": 3200.0,
        }),
        mk("glass_shatter", "Glass Shatter (Corpus)", {
            "atlas.body": 10.0, "atlas.exciter": 10.0, "exciter.tonal": 0.0, "exciter.imp": 1.65, "exciter.fric": 1.55,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.45, "exciter.swarm_rate": 42.0, "exciter.swarm_scat": 0.98,
            "body.bright": 0.65, "body.spread": 0.98, "mutate.rattle": 0.45, "mutate.rattle_gap": 0.14,
            "mutate.air_mix": 0.55, "space.space_mix": 0.24,
        }),
        mk("pouring_water", "Pouring Water (Corpus)", {
            "atlas.body": 11.0, "atlas.exciter": 11.0, "exciter.tonal": 0.0, "exciter.imp": 1.35, "exciter.fric": 1.85,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.35, "exciter.swarm_rate": 28.0, "exciter.swarm_scat": 0.95,
            "body.pitch_lock": 0.85, "body.bright": 0.35, "body.spread": 0.95, "mutate.rattle": 0.20, "mutate.air_mix": 0.70,
            "env.amp_attack_ms": 25.0, "space.space_mix": 0.30,
        }),
        mk("fire_crackle", "Fire Crackle (Corpus)", {
            "atlas.body": 13.0, "atlas.exciter": 13.0, "exciter.tonal": 0.0, "exciter.imp": 1.85, "exciter.fric": 1.45,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.55, "exciter.swarm_rate": 38.0, "exciter.swarm_scat": 0.98,
            "body.bright": 0.55, "body.spread": 0.95, "mutate.rattle": 0.45, "mutate.rattle_gap": 0.16, "mutate.air_mix": 0.60,
            "space.space_mix": 0.20, "space.level": 1.15,
        }),

        # ---- Part 2: 12 Cross-Wired Exciter x Body & KV-Cache Fracture Mutations ----
        mk("water_in_bell", "Water x Church Bell", {
            "atlas.body": 2.0, "atlas.exciter": 11.0, "atlas.split": 1.0,
            "exciter.tonal": 0.0, "exciter.imp": 1.45, "exciter.fric": 1.75,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.35, "exciter.swarm_rate": 24.0, "exciter.swarm_scat": 0.92,
            "body.damp": -0.25, "body.bright": 0.35, "body.spread": 0.95, "mutate.air_mix": 0.40,
            "space.space_mix": 0.38, "space.space_size": 0.58, "space.space_decay": 0.72,
            "matrix.m1_src": 4.0, "matrix.m1_dst": 5.0, "matrix.m1_amt": 0.45,
        }),
        mk("glass_in_cello", "Glass x Cello Body", {
            "atlas.body": 0.0, "atlas.exciter": 10.0, "atlas.split": 1.0,
            "exciter.tonal": 0.0, "exciter.imp": 1.60, "exciter.fric": 1.50,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.35, "exciter.swarm_rate": 32.0, "exciter.swarm_scat": 0.95,
            "body.damp": -0.20, "body.bright": 0.45,
            "mutate.rattle": 0.35, "mutate.rattle_gap": 0.16, "space.space_mix": 0.34,
            "matrix.m1_src": 3.0, "matrix.m1_dst": 3.0, "matrix.m1_amt": 0.35,
            "matrix.m2_src": 6.0, "matrix.m2_dst": 1.0, "matrix.m2_amt": 0.30,
        }),
        mk("cello_bows_gong", "Cello Bows Tam-Tam", {
            "atlas.body": 3.0, "atlas.exciter": 0.0, "atlas.split": 1.0,
            "exciter.tonal": 0.72, "exciter.imp": 0.15, "exciter.fric": 0.65,
            "body.damp": -0.25, "body.inharm": 0.18, "body.bright": 0.25, "mutate.jawari": 0.25, "mutate.fb_amt": 0.20,
            "env.amp_attack_ms": 65.0, "space.space_mix": 0.42, "space.space_size": 0.65, "space.space_decay": 0.76, "space.level": 0.78,
        }),
        mk("crackle_marimba", "Fire Crackle Marimba", {
            "atlas.body": 5.0, "atlas.exciter": 13.0, "atlas.split": 1.0,
            "exciter.tonal": 0.0, "exciter.imp": 1.75, "exciter.fric": 1.25, "exciter.swarm_mode": 0.0, "exciter.swarm": 0.48, "exciter.swarm_rate": 24.0,
            "body.bright": 0.35, "body.pitch_lock": 1.0, "mutate.rattle": 0.28, "space.space_mix": 0.24, "space.level": 1.15,
        }),
        mk("frozen_glass_kv", "Frozen Glass KV Loop", {
            "atlas.body": 10.0, "atlas.exciter": 10.0, "exciter.tonal": 0.0, "exciter.imp": 1.65, "exciter.fric": 1.65,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.48, "exciter.swarm_rate": 22.0,
            "body.damp": -0.40, "body.inharm": 0.22, "body.bright": 0.55,
            "brain.kv_mode": 1.0, "brain.rate": 1.45, "brain.recall": 0.55, "brain.cyber_fb": 1.05,
            "mutate.rattle": 0.32, "space.space_mix": 0.40, "space.space_size": 0.60, "space.space_decay": 0.74, "space.level": 1.10,
            "matrix.m1_src": 2.0, "matrix.m1_dst": 13.0, "matrix.m1_amt": 0.55,
            "matrix.m2_src": 1.0, "matrix.m2_dst": 5.0, "matrix.m2_amt": 0.40,
        }),
        mk("reverse_cello_saw", "Reverse Cello x Saw", {
            "atlas.body": 0.0, "atlas.exciter": 14.0, "atlas.split": 0.85,
            "exciter.tonal": 1.05, "exciter.fric": 1.15, "body.damp": -0.20, "body.bright": 0.35, "body.pitch_lock": 0.90,
            "brain.kv_mode": 2.0, "brain.rate": 1.25, "brain.recall": 0.45, "brain.cyber_fb": 0.95,
            "mutate.jawari": 0.35, "space.space_mix": 0.36, "space.space_decay": 0.68, "space.level": 0.85,
        }),
        mk("glitched_water_drops", "Glitched Water Swarm", {
            "atlas.body": 12.0, "atlas.exciter": 12.0, "exciter.tonal": 0.0, "exciter.imp": 1.55, "exciter.fric": 0.85, "exciter.swarm_mode": 1.0,
            "exciter.swarm": 0.48, "exciter.swarm_rate": 12.0, "exciter.swarm_scat": 0.92,
            "body.pitch_lock": 0.85, "body.bright": 0.40, "body.inharm": -0.18, "brain.kv_mode": 3.0, "brain.rate": 1.85,
            "brain.temp": 0.65, "brain.scatter": 0.72, "brain.cyber_fb": 1.15,
            "space.space_mix": 0.34, "space.space_size": 0.48, "space.space_decay": 0.64,
            "matrix.m1_src": 3.0, "matrix.m1_dst": 0.0, "matrix.m1_amt": 0.55,
            "matrix.m2_src": 4.0, "matrix.m2_dst": 1.0, "matrix.m2_amt": 0.50,
        }),
        mk("autechre_snare_metal", "Autechre Snare Ratchet", {
            "atlas.body": 15.0, "atlas.exciter": 6.0, "atlas.split": 0.90,
            "exciter.tonal": 0.0, "exciter.imp": 1.50, "exciter.fric": 1.35, "exciter.swarm_mode": 2.0, "exciter.swarm": 0.55,
            "exciter.swarm_rate": 18.0, "exciter.swarm_scat": 0.95, "body.bright": 0.55,
            "mutate.rattle": 0.78, "mutate.rattle_gap": 0.06, "mutate.jawari": 0.42,
            "brain.kv_mode": 3.0, "brain.rate": 2.10, "brain.temp": 0.72, "brain.scatter": 0.80, "brain.cyber_fb": 1.25,
            "space.space_mix": 0.28, "space.level": 0.85,
            "matrix.m1_src": 6.0, "matrix.m1_dst": 3.0, "matrix.m1_amt": 0.55,
            "matrix.m2_src": 3.0, "matrix.m2_dst": 8.0, "matrix.m2_amt": 0.65,
            "matrix.m3_src": 7.0, "matrix.m3_dst": 10.0, "matrix.m3_amt": 0.70,
        }),
        mk("latent_atlas_drift", "Latent Atlas Orbit", {
            "atlas.body": 4.0, "atlas.exciter": 4.0, "atlas.atlas_x": 0.15, "atlas.atlas_y": -0.15,
            "exciter.tonal": 0.55, "exciter.imp": 1.65, "exciter.fric": 1.35,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.52, "exciter.swarm_rate": 14.0,
            "body.damp": -0.45, "body.bright": 0.45, "body.pitch_lock": 1.0, "brain.kv_mode": 0.0, "brain.rate": 0.65,
            "brain.z_x": 0.45, "brain.z_y": -0.40, "brain.cyber_fb": 1.10,
            "space.space_mix": 0.46, "space.space_size": 0.70, "space.space_decay": 0.82, "space.level": 1.15,
            "matrix.m1_src": 1.0, "matrix.m1_dst": 0.0, "matrix.m1_amt": 0.70,
            "matrix.m2_src": 2.0, "matrix.m2_dst": 1.0, "matrix.m2_amt": 0.70,
            "matrix.m3_src": 4.0, "matrix.m3_dst": 13.0, "matrix.m3_amt": 0.65,
            "matrix.m4_src": 5.0, "matrix.m4_dst": 14.0, "matrix.m4_amt": 0.65,
        }),
        mk("saw_jawari_harp", "Hand Saw Jawari Harp", {
            "atlas.body": 9.0, "atlas.exciter": 14.0, "atlas.split": 1.0,
            "exciter.tonal": 1.05, "exciter.fric": 1.25, "body.damp": -0.25, "body.bright": 0.25, "body.inharm": -0.12,
            "mutate.jawari": 0.72, "mutate.rattle": 0.30, "mutate.fb_amt": 0.35, "mutate.fb_delay": 0.18,
            "space.space_mix": 0.34, "space.space_size": 0.50, "space.space_decay": 0.66, "space.level": 0.85,
        }),
        mk("flux_claves_swarm", "Flux Claves Reactor", {
            "atlas.body": 8.0, "atlas.exciter": 8.0, "exciter.tonal": 0.0, "exciter.imp": 1.50, "exciter.swarm_mode": 3.0,
            "exciter.swarm": 0.50, "exciter.swarm_rate": 16.0, "exciter.swarm_scat": 0.90,
            "body.inharm": 0.20, "body.bright": 0.15, "mutate.rattle": 0.45, "mutate.rattle_gap": 0.12, "mutate.fb_amt": 0.32,
            "brain.kv_mode": 3.0, "brain.temp": 0.55, "brain.scatter": 0.65, "brain.cyber_fb": 1.15,
            "space.space_mix": 0.30, "space.level": 0.72,
        }),
        mk("fossil_cathedral", "Fossil Inside-Out", {
            "atlas.body": 2.0, "atlas.exciter": 10.0, "atlas.split": 0.75,
            "exciter.tonal": 0.0, "exciter.imp": 1.45, "exciter.fric": 1.35,
            "exciter.swarm_mode": 3.0, "exciter.swarm": 0.40, "exciter.swarm_rate": 14.0,
            "body.inharm": 0.28, "body.damp": -0.30, "body.bright": 0.45, "body.spread": 0.96,
            "mutate.rattle": 0.42, "mutate.rattle_gap": 0.14, "mutate.jawari": 0.32, "mutate.fb_amt": 0.24,
            "brain.kv_mode": 3.0, "brain.rate": 1.55, "brain.temp": 0.68, "brain.recall": -0.25, "brain.scatter": 0.75,
            "brain.cyber_fb": 1.20, "space.space_mix": 0.45, "space.space_size": 0.68, "space.space_decay": 0.78,
            "space.level": 0.74, "env.amp_release_ms": 4200.0,
            "matrix.m1_src": 1.0, "matrix.m1_dst": 0.0, "matrix.m1_amt": 0.65,
            "matrix.m2_src": 2.0, "matrix.m2_dst": 1.0, "matrix.m2_amt": 0.65,
            "matrix.m3_src": 3.0, "matrix.m3_dst": 3.0, "matrix.m3_amt": 0.50,
            "matrix.m4_src": 6.0, "matrix.m4_dst": 13.0, "matrix.m4_amt": 0.65,
            "matrix.m5_src": 7.0, "matrix.m5_dst": 10.0, "matrix.m5_amt": 0.75,
        }),
    ]

    with open(OUT_PRESETS, "w") as f:
        json.dump({
            "version": 1,
            "engine_name": "Synths/Fossil/",
            "source_file": "instruments/Synths/Fossil/dsp.lisp",
            "presets": presets,
        }, f, indent=2)
    print(f"wrote {OUT_PRESETS} ({len(presets)} presets)")


if __name__ == "__main__":
    main()
