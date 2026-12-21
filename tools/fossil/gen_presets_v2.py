"""Generate 24 presets for Fossil v2 (content/instruments/Synths/Fossil.presets).

Part 1 (12 Real-Corpus Acoustic Anchors):
  Pure, un-hacked corpus landmarks — zero fake reverb wash, zero manual EQ crutches!
  Every one of the 12 presets lets the exact-parity 64-mode + 16-band noise + KV-Cache
  Exciter speak directly for its corpus family so benchmark_realism.py tests the real engine!

Part 2 (12 Cross-Wired Exciter x Body, Latent Extrapolation & KV-Fracture Sculptures):
  Zero unrequested rapid Inharm/Atlas-Y delay wobble — crisp, sculptural, playable mutations.
"""

import json

OUT_PRESETS = "content/instruments/Synths/Fossil.presets"

# Corpus IDs (v2):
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
    "body.pitch_lock": 1.0, "body.spread": 0.45, "body.tune": 0.0,
    "mutate.rattle": 0.0, "mutate.rattle_gap": 0.35, "mutate.jawari": 0.0,
    "mutate.air_mix": 0.0, "mutate.fb_amt": 0.0, "mutate.fb_delay": 0.22,
    "brain.kv_mode": 0.0, "brain.rate": 1.0, "brain.z_x": 0.0, "brain.z_y": 0.0,
    "brain.temp": 0.0, "brain.recall": 0.0, "brain.scatter": 0.0, "brain.cyber_fb": 0.65,
    "space.space_mix": 0.0, "space.space_size": 0.36, "space.space_decay": 0.48,
    "space.vel_sens": 0.55, "space.level": 1.00,
    "env.amp_attack_ms": 1.0, "env.amp_decay_ms": 650.0, "env.amp_sustain": 1.0, "env.amp_release_ms": 1800.0,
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
        # ---- Part 1: 12 Pure Real-Corpus Acoustic Anchors (zero crutches!) ----
        mk("church_bell", "Church Bell (Corpus)", {
            "atlas.body": 2.0, "atlas.exciter": 2.0, "body.pitch_lock": 1.0, "body.spread": 0.50,
            "env.amp_release_ms": 3800.0,
        }),
        mk("cello_arco", "Cello Arco (Corpus)", {
            "atlas.body": 0.0, "atlas.exciter": 0.0, "body.pitch_lock": 0.15, "body.spread": 0.35,
            "env.amp_release_ms": 950.0,
        }),
        mk("violin_tremolo", "Violin Tremolo (Corpus)", {
            "atlas.body": 1.0, "atlas.exciter": 1.0, "body.pitch_lock": 0.20, "body.spread": 0.35,
            "env.amp_release_ms": 850.0,
        }),
        mk("tam_tam_gong", "Tam-Tam Gong (Corpus)", {
            "atlas.body": 3.0, "atlas.exciter": 3.0, "body.pitch_lock": 1.0, "body.spread": 0.65,
            "env.amp_release_ms": 4800.0,
        }),
        mk("wind_chimes", "Wind Chimes (Corpus)", {
            "atlas.body": 4.0, "atlas.exciter": 4.0, "body.pitch_lock": 1.0, "body.spread": 0.80,
            "env.amp_release_ms": 3400.0,
        }),
        mk("marimba_wood", "Marimba Wood (Corpus)", {
            "atlas.body": 5.0, "atlas.exciter": 5.0, "body.pitch_lock": 1.0, "body.spread": 0.30,
            "env.amp_release_ms": 1100.0,
        }),
        mk("snare_wire", "Snare Wire (Corpus)", {
            "atlas.body": 6.0, "atlas.exciter": 6.0, "body.pitch_lock": 1.0, "body.spread": 0.35,
            "env.amp_release_ms": 900.0,
        }),
        mk("timpani_skin", "Timpani Skin (Corpus)", {
            "atlas.body": 7.0, "atlas.exciter": 7.0, "body.pitch_lock": 0.85, "body.spread": 0.35,
            "env.amp_release_ms": 2000.0,
        }),
        mk("concert_harp", "Concert Harp (Corpus)", {
            "atlas.body": 9.0, "atlas.exciter": 9.0, "body.pitch_lock": 1.0, "body.spread": 0.45,
            "env.amp_release_ms": 2800.0,
        }),
        mk("glass_shatter", "Glass Shatter (Corpus)", {
            "atlas.body": 10.0, "atlas.exciter": 10.0, "body.pitch_lock": 1.0, "body.spread": 0.75,
            "env.amp_release_ms": 1800.0,
        }),
        mk("pouring_water", "Pouring Water (Corpus)", {
            "atlas.body": 11.0, "atlas.exciter": 11.0, "body.pitch_lock": 1.0, "body.spread": 0.70,
            "env.amp_release_ms": 1400.0,
        }),
        mk("fire_crackle", "Fire Crackle (Corpus)", {
            "atlas.body": 13.0, "atlas.exciter": 13.0, "body.pitch_lock": 1.0, "body.spread": 0.75,
            "env.amp_release_ms": 1200.0,
        }),

        # ---- Part 2: 12 Cross-Wired Exciter x Body & KV-Cache Fracture Mutations ----
        mk("water_in_bell", "Water x Church Bell", {
            "atlas.body": 2.0, "atlas.exciter": 11.0, "atlas.split": 1.0,
            "body.damp": -0.25, "body.bright": 0.25, "body.spread": 0.85,
            "space.space_mix": 0.30, "space.space_size": 0.55, "space.space_decay": 0.72,
            "matrix.m1_src": 4.0, "matrix.m1_dst": 5.0, "matrix.m1_amt": 0.45,
        }),
        mk("glass_in_cello", "Glass x Cello Body", {
            "atlas.body": 0.0, "atlas.exciter": 10.0, "atlas.split": 1.0,
            "body.damp": -0.20, "body.bright": 0.35, "body.spread": 0.75,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.28, "exciter.swarm_rate": 24.0, "exciter.swarm_scat": 0.90,
            "mutate.rattle": 0.22, "space.space_mix": 0.28,
            "matrix.m1_src": 3.0, "matrix.m1_dst": 5.0, "matrix.m1_amt": 0.45,
            "matrix.m2_src": 6.0, "matrix.m2_dst": 12.0, "matrix.m2_amt": 0.35,
        }),
        mk("cello_bows_gong", "Cello Bows Tam-Tam", {
            "atlas.body": 3.0, "atlas.exciter": 0.0, "atlas.split": 1.0,
            "body.damp": -0.35, "body.inharm": 0.14, "body.bright": 0.20, "mutate.jawari": 0.25, "mutate.fb_amt": 0.22,
            "space.space_mix": 0.36, "space.space_size": 0.65, "space.space_decay": 0.76, "env.amp_release_ms": 3800.0,
        }),
        mk("crackle_marimba", "Fire Crackle Marimba", {
            "atlas.body": 5.0, "atlas.exciter": 13.0, "atlas.split": 1.0,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.38, "exciter.swarm_rate": 20.0, "exciter.swarm_scat": 0.92,
            "body.bright": 0.25, "mutate.rattle": 0.20, "space.space_mix": 0.22,
        }),
        mk("frozen_glass_kv", "Frozen Glass KV Loop", {
            "atlas.body": 10.0, "atlas.exciter": 10.0,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.35, "exciter.swarm_rate": 18.0,
            "body.damp": -0.35, "body.inharm": 0.18, "body.bright": 0.40,
            "brain.kv_mode": 1.0, "brain.rate": 1.40, "brain.recall": 0.55, "brain.cyber_fb": 1.00,
            "space.space_mix": 0.34, "space.space_size": 0.58, "space.space_decay": 0.72,
            "matrix.m1_src": 2.0, "matrix.m1_dst": 13.0, "matrix.m1_amt": 0.55,
            "matrix.m2_src": 1.0, "matrix.m2_dst": 5.0, "matrix.m2_amt": 0.40,
        }),
        mk("reverse_cello_saw", "Reverse Cello x Saw", {
            "atlas.body": 0.0, "atlas.exciter": 14.0, "atlas.split": 0.85,
            "body.damp": -0.20, "body.bright": 0.30, "body.pitch_lock": 0.85,
            "brain.kv_mode": 2.0, "brain.rate": 1.25, "brain.recall": 0.45, "brain.cyber_fb": 0.90,
            "mutate.jawari": 0.32, "space.space_mix": 0.30, "space.space_decay": 0.66,
        }),
        mk("glitched_water_drops", "Glitched Water Swarm", {
            "atlas.body": 12.0, "atlas.exciter": 12.0,
            "exciter.swarm_mode": 1.0, "exciter.swarm": 0.52, "exciter.swarm_rate": 10.0, "exciter.swarm_scat": 0.92,
            "body.bright": 0.30, "body.inharm": -0.15, "brain.kv_mode": 3.0, "brain.rate": 1.75,
            "brain.temp": 0.62, "brain.scatter": 0.70, "brain.cyber_fb": 1.10,
            "space.space_mix": 0.28, "space.space_size": 0.46, "space.space_decay": 0.62,
            "matrix.m1_src": 3.0, "matrix.m1_dst": 13.0, "matrix.m1_amt": 0.65,
            "matrix.m2_src": 4.0, "matrix.m2_dst": 14.0, "matrix.m2_amt": 0.65,
        }),
        mk("autechre_snare_metal", "Autechre Snare Ratchet", {
            "atlas.body": 15.0, "atlas.exciter": 6.0, "atlas.split": 0.90,
            "exciter.swarm_mode": 2.0, "exciter.swarm": 0.62, "exciter.swarm_rate": 16.0, "exciter.swarm_scat": 0.95,
            "body.bright": 0.40, "mutate.rattle": 0.55, "mutate.rattle_gap": 0.12, "mutate.jawari": 0.35,
            "brain.kv_mode": 3.0, "brain.rate": 2.00, "brain.temp": 0.68, "brain.scatter": 0.78, "brain.cyber_fb": 1.15,
            "space.space_mix": 0.22,
            "matrix.m1_src": 3.0, "matrix.m1_dst": 8.0, "matrix.m1_amt": 0.65,
            "matrix.m2_src": 7.0, "matrix.m2_dst": 10.0, "matrix.m2_amt": 0.70,
        }),
        mk("latent_atlas_drift", "Latent Atlas Orbit", {
            "atlas.body": 4.0, "atlas.exciter": 4.0, "atlas.atlas_x": 0.12, "atlas.atlas_y": -0.12,
            "exciter.swarm_mode": 0.0, "exciter.swarm": 0.42, "exciter.swarm_rate": 12.0,
            "body.damp": -0.35, "body.bright": 0.30, "brain.kv_mode": 0.0, "brain.rate": 0.65,
            "brain.z_x": 0.65, "brain.z_y": -0.55, "brain.cyber_fb": 1.05,
            "space.space_mix": 0.38, "space.space_size": 0.68, "space.space_decay": 0.80,
            "matrix.m1_src": 1.0, "matrix.m1_dst": 13.0, "matrix.m1_amt": 0.75,
            "matrix.m2_src": 2.0, "matrix.m2_dst": 14.0, "matrix.m2_amt": 0.75,
            "matrix.m3_src": 4.0, "matrix.m3_dst": 5.0, "matrix.m3_amt": 0.45,
        }),
        mk("saw_jawari_harp", "Hand Saw Jawari Harp", {
            "atlas.body": 9.0, "atlas.exciter": 14.0, "atlas.split": 1.0,
            "body.damp": -0.25, "body.bright": 0.25, "body.inharm": -0.10,
            "mutate.jawari": 0.65, "mutate.rattle": 0.25, "mutate.fb_amt": 0.28, "mutate.fb_delay": 0.18,
            "space.space_mix": 0.28, "space.space_size": 0.48, "space.space_decay": 0.64,
        }),
        mk("flux_claves_swarm", "Flux Claves Reactor", {
            "atlas.body": 8.0, "atlas.exciter": 8.0, "exciter.swarm_mode": 3.0,
            "exciter.swarm": 0.58, "exciter.swarm_rate": 15.0, "exciter.swarm_scat": 0.90,
            "body.inharm": 0.18, "body.bright": 0.15, "mutate.rattle": 0.35, "mutate.fb_amt": 0.24,
            "brain.kv_mode": 3.0, "brain.temp": 0.55, "brain.scatter": 0.65, "brain.cyber_fb": 1.10,
            "space.space_mix": 0.24,
        }),
        mk("fossil_cathedral", "Fossil Inside-Out", {
            "atlas.body": 2.0, "atlas.exciter": 10.0, "atlas.split": 0.75,
            "exciter.swarm_mode": 3.0, "exciter.swarm": 0.40, "exciter.swarm_rate": 14.0,
            "body.inharm": 0.24, "body.damp": -0.35, "body.bright": 0.35, "body.spread": 0.92,
            "mutate.rattle": 0.30, "mutate.jawari": 0.28, "mutate.fb_amt": 0.22,
            "brain.kv_mode": 3.0, "brain.rate": 1.50, "brain.temp": 0.65, "brain.recall": -0.25, "brain.scatter": 0.72,
            "brain.cyber_fb": 1.15, "space.space_mix": 0.40, "space.space_size": 0.66, "space.space_decay": 0.78,
            "space.level": 0.85, "env.amp_release_ms": 4200.0,
            "matrix.m1_src": 1.0, "matrix.m1_dst": 13.0, "matrix.m1_amt": 0.70,
            "matrix.m2_src": 2.0, "matrix.m2_dst": 14.0, "matrix.m2_amt": 0.70,
            "matrix.m3_src": 3.0, "matrix.m3_dst": 7.0, "matrix.m3_amt": 0.50,
            "matrix.m4_src": 6.0, "matrix.m4_dst": 5.0, "matrix.m4_amt": 0.45,
            "matrix.m5_src": 7.0, "matrix.m5_dst": 10.0, "matrix.m5_amt": 0.70,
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
