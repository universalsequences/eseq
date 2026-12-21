"""Generate 20 curated Modalys + Real-Audio Latent KV-Cache Brain presets for Tecton.

Gesture archetype indices (trained via Differentiable Inverse-Modalys on VSCO-2-CE + ESC-50):
  0: Cello Arco     1: Violin Trem    2: Gong Bloom     3: Church Bell
  4: Chime Wash     5: Marimba Wood   6: Snare Buzz     7: Timpani Roll
  8: Wood Clacks    9: Harp Pluck    10: Glass Water   11: Crackle Saw
"""

import json

OUT = "content/instruments/Synths/Tecton.presets"

DEFAULTS = {
    "body.body_a": 0.0,
    "body.body_b": 8.0,
    "body.morph": 0.0,
    "body.diffract": 0.0,
    "body.damping": 0.0,
    "body.bend": 0.0,
    "body.strike_pos": 0.28,
    "body.mic_pos": 0.68,
    "body.tune": 0.0,
    "exciter.mallet_lvl": 1.0,
    "exciter.mallet_hard": 0.45,
    "exciter.mallet_mass": 0.25,
    "exciter.bow_press": 0.0,
    "exciter.bow_vel": 0.55,
    "exciter.swarm_mode": 0.0,
    "exciter.swarm": 0.0,
    "exciter.swarm_rate": 14.0,
    "exciter.swarm_scat": 0.65,
    "couple.sec_body": 0.0,
    "couple.sec_ratio": 0.50,
    "couple.sec_damp": 0.0,
    "couple.bridge": 0.0,
    "couple.rattle": 0.0,
    "couple.rattle_gap": 0.35,
    "couple.jawari": 0.0,
    "couple.sec_mix": 0.35,
    "brain.gesture": 3.0,
    "brain.z_x": 0.0,
    "brain.z_y": 0.0,
    "brain.kv_mode": 0.0,
    "brain.brain": 0.35,
    "brain.temp": 0.0,
    "brain.recall": 0.0,
    "brain.scatter": 0.0,
    "brain.cyber_fb": 0.55,
    "brain.brain_rate": 1.0,
    "space.fb_amt": 0.0,
    "space.fb_delay": 0.18,
    "space.space_mix": 0.22,
    "space.space_size": 0.38,
    "space.space_decay": 0.48,
    "space.spread": 0.78,
    "space.vel_sens": 0.70,
    "space.level": 0.95,
    "env.amp_attack_ms": 1.0,
    "env.amp_decay_ms": 500.0,
    "env.amp_sustain": 1.0,
    "env.amp_release_ms": 2400.0,
    "matrix.m1_src": 1.0,   # Sink
    "matrix.m1_dst": 0.0,   # Morph
    "matrix.m1_amt": 0.0,
    "matrix.m2_src": 2.0,   # Past
    "matrix.m2_dst": 3.0,   # Strike Pos
    "matrix.m2_amt": 0.0,
    "matrix.m3_src": 6.0,   # Rattle F
    "matrix.m3_dst": 1.0,   # Diffract
    "matrix.m3_amt": 0.0,
    "matrix.m4_src": 3.0,   # KV Chaos
    "matrix.m4_dst": 8.0,   # Swarm
    "matrix.m4_amt": 0.0,
    "matrix.m5_src": 7.0,   # Flux
    "matrix.m5_dst": 11.0,  # Scatter
    "matrix.m5_amt": 0.0,
}


def make(pid, name, overrides, base_note=0.0):
    p = dict(DEFAULTS)
    for k, v in overrides.items():
        assert k in p, f"unknown param {k}"
        p[k] = float(v)
    return {
        "id": pid,
        "name": name,
        "base_note_offset": float(base_note),
        "params": p,
    }


PRESETS = [
    # ---- 1. Pure 3-D Finite-Element & Continuum Sculptures ----
    make("init", "FE Bronze Bell", {
        "body.body_a": 0, "body.body_b": 2,
        "exciter.mallet_lvl": 1.05, "exciter.mallet_hard": 0.55, "exciter.mallet_mass": 0.28,
        "body.strike_pos": 0.24, "body.mic_pos": 0.68,
        "brain.gesture": 3, "brain.brain": 0.18, "brain.cyber_fb": 0.35,
        "space.space_mix": 0.28, "space.space_size": 0.48, "space.space_decay": 0.58,
    }),
    make("fe_singing_bowl", "FE Singing Bowl", {
        "body.body_a": 2, "body.body_b": 0,
        "exciter.mallet_lvl": 0.35, "exciter.mallet_hard": 0.25,
        "exciter.bow_press": 0.78, "exciter.bow_vel": 0.65,
        "body.damping": 0.28, "body.strike_pos": 0.32, "body.mic_pos": 0.72,
        "brain.gesture": 2, "brain.brain": 0.35, "brain.brain_rate": 0.65, "brain.cyber_fb": 0.55,
        "space.space_mix": 0.42, "space.space_size": 0.65, "space.space_decay": 0.72,
        "env.amp_attack_ms": 40, "env.amp_release_ms": 3600,
    }),
    make("spider_web_drum", "Spider-Web Drum", {
        "body.body_a": 8, "body.body_b": 9,
        "exciter.mallet_lvl": 1.35, "exciter.mallet_hard": 0.62, "exciter.mallet_mass": 0.30,
        "body.damping": 0.32, "body.bend": 0.28, "body.strike_pos": 0.14, "body.mic_pos": 0.62,
        "couple.sec_body": 0, "couple.sec_ratio": 0.32, "couple.rattle": 0.72, "couple.rattle_gap": 0.08,
        "couple.bridge": 0.18, "couple.sec_mix": 0.45,
        "brain.gesture": 6, "brain.brain": 0.22, "brain.cyber_fb": 0.45,
        "space.space_mix": 0.28, "space.space_size": 0.38, "space.space_decay": 0.54,
    }),
    make("ae_water_snare", "Autechre Water Snare", {
        "body.body_a": 9, "body.body_b": 8,
        "exciter.mallet_lvl": 1.25, "exciter.mallet_hard": 0.65, "exciter.mallet_mass": 0.16,
        "body.bend": 0.58, "body.damping": -0.22, "body.strike_pos": 0.34, "body.mic_pos": 0.72,
        "couple.sec_body": 0, "couple.sec_ratio": 0.28, "couple.rattle": 0.95, "couple.rattle_gap": 0.04,
        "couple.bridge": 0.25, "couple.sec_mix": 0.48,
        "brain.gesture": 6, "brain.brain": 0.18, "brain.cyber_fb": 0.40,
        "space.space_mix": 0.18, "space.space_size": 0.22, "space.space_decay": 0.38,
        "env.amp_release_ms": 950,
    }),
    make("sitar_jawari", "Sitar Jawari Bridge", {
        "body.body_a": 10, "body.body_b": 0,
        "exciter.mallet_lvl": 1.12, "exciter.mallet_hard": 0.72, "exciter.mallet_mass": 0.14,
        "body.strike_pos": 0.24, "body.mic_pos": 0.78,
        "couple.sec_body": 2, "couple.sec_ratio": 1.50, "couple.bridge": 0.65, "couple.jawari": 0.78,
        "couple.sec_mix": 0.45,
        "brain.gesture": 9, "brain.brain": 0.0, "brain.cyber_fb": 0.0,
        "space.space_mix": 0.28, "space.space_size": 0.44, "space.space_decay": 0.56,
    }),
    make("undercut_marimba", "Undercut Marimba", {
        "body.body_a": 11, "body.body_b": 3,
        "exciter.mallet_lvl": 1.20, "exciter.mallet_hard": 0.22, "exciter.mallet_mass": 0.38,
        "body.strike_pos": 0.42, "body.mic_pos": 0.65,
        "brain.gesture": 5, "brain.brain": 0.0, "brain.cyber_fb": 0.0,
        "space.space_mix": 0.26, "space.space_size": 0.40, "space.space_decay": 0.48,
        "env.amp_release_ms": 1200,
    }),

    # ---- 2. Bowed Helmholtz & Real-Audio Gesture Transfer Resonators ----
    make("bowed_glass", "Bowed Glass Plate", {
        "body.body_a": 4, "body.body_b": 2,
        "exciter.mallet_lvl": 0.45, "exciter.bow_press": 1.20, "exciter.bow_vel": 0.90,
        "body.damping": 0.42, "body.strike_pos": 0.42, "body.mic_pos": 0.78,
        "couple.sec_body": 2, "couple.sec_ratio": 1.00, "couple.bridge": 0.32, "couple.sec_mix": 0.35,
        "brain.gesture": 0, "brain.z_x": 0.25, "brain.kv_mode": 0, "brain.brain": 0.72,
        "brain.cyber_fb": 0.85, "brain.brain_rate": 0.75,
        "matrix.m2_src": 2, "matrix.m2_dst": 4, "matrix.m2_amt": 0.45,
        "space.space_mix": 0.45, "space.space_size": 0.70, "space.space_decay": 0.78,
        "env.amp_attack_ms": 50, "env.amp_release_ms": 3400,
    }),
    make("bowed_steel", "Bowed Steel Cello", {
        "body.body_a": 10, "body.body_b": 5,
        "exciter.mallet_lvl": 0.0, "exciter.bow_press": 0.45, "exciter.bow_vel": 0.62,
        "body.strike_pos": 0.14, "body.mic_pos": 0.85,
        "couple.sec_body": 3, "couple.sec_ratio": 0.62, "couple.bridge": 0.14, "couple.sec_mix": 0.42,
        "brain.gesture": 0, "brain.kv_mode": 0, "brain.brain": 0.42, "brain.cyber_fb": 0.55, "brain.brain_rate": 0.60,
        "space.space_mix": 0.34, "space.space_size": 0.52, "space.space_decay": 0.62,
        "env.amp_attack_ms": 55, "env.amp_release_ms": 1600,
    }),
    make("feedback_gong", "Feedback Gong Roar", {
        "body.body_a": 1, "body.body_b": 0,
        "exciter.mallet_lvl": 1.05, "exciter.mallet_hard": 0.38, "exciter.mallet_mass": 0.45,
        "body.damping": 0.25, "body.strike_pos": 0.22, "body.mic_pos": 0.72,
        "brain.gesture": 2, "brain.kv_mode": 0, "brain.brain": 0.88, "brain.temp": 0.22,
        "brain.cyber_fb": 1.15, "brain.brain_rate": 0.85,
        "matrix.m1_src": 4, "matrix.m1_dst": 7, "matrix.m1_amt": 0.35,
        "space.fb_amt": 0.82, "space.fb_delay": 0.22,
        "space.space_mix": 0.40, "space.space_size": 0.68, "space.space_decay": 0.76,
        "env.amp_release_ms": 4200,
    }),
    make("chime_tube", "Chime Tube Chorus", {
        "body.body_a": 5, "body.body_b": 7, "body.morph": 0.30,
        "exciter.mallet_lvl": 1.10, "exciter.mallet_hard": 0.65, "exciter.mallet_mass": 0.22,
        "body.damping": 0.22,
        "couple.sec_body": 2, "couple.sec_ratio": 2.00, "couple.bridge": 0.48, "couple.sec_mix": 0.40,
        "brain.gesture": 4, "brain.kv_mode": 0, "brain.brain": 0.65, "brain.recall": 0.35, "brain.cyber_fb": 0.70,
        "space.space_mix": 0.38, "space.space_size": 0.62, "space.space_decay": 0.72,
    }),

    # ---- 3. Autechre Physical Micro-Mallet Swarm + Latent KV Storms ----
    make("gravity_gong", "Gravity Marble Gong", {
        "body.body_a": 1, "body.body_b": 0, "body.morph": 0.18,
        "exciter.mallet_lvl": 1.05, "exciter.mallet_hard": 0.68, "exciter.mallet_mass": 0.22,
        "exciter.swarm_mode": 1, "exciter.swarm": 0.82, "exciter.swarm_rate": 7.0, "exciter.swarm_scat": 0.82,
        "couple.sec_body": 4, "couple.sec_ratio": 1.38, "couple.rattle": 0.58, "couple.rattle_gap": 0.12,
        "couple.bridge": 0.25, "couple.sec_mix": 0.40,
        "brain.gesture": 10, "brain.kv_mode": 0, "brain.brain": 0.95, "brain.temp": 0.25, "brain.scatter": 0.28,
        "brain.cyber_fb": 1.05, "brain.brain_rate": 1.25,
        "space.space_mix": 0.36, "space.space_size": 0.54, "space.space_decay": 0.66,
        "matrix.m2_src": 2, "matrix.m2_dst": 3, "matrix.m2_amt": 0.55,
    }),
    make("confield_web", "Confield Web Ratchet", {
        "body.body_a": 8, "body.body_b": 3, "body.morph": 0.25,
        "exciter.mallet_lvl": 1.05, "exciter.mallet_hard": 0.75, "exciter.mallet_mass": 0.15,
        "exciter.swarm_mode": 2, "exciter.swarm": 0.82, "exciter.swarm_rate": 18.0, "exciter.swarm_scat": 0.90,
        "body.bend": 0.32,
        "couple.sec_body": 1, "couple.sec_ratio": 0.42, "couple.rattle": 0.82, "couple.rattle_gap": 0.05,
        "couple.bridge": 0.30, "couple.sec_mix": 0.50,
        "brain.gesture": 8, "brain.z_x": 0.45, "brain.kv_mode": 3, "brain.brain": 1.15,
        "brain.temp": 0.58, "brain.scatter": 0.65, "brain.cyber_fb": 1.10, "brain.brain_rate": 1.85,
        "space.space_mix": 0.32, "space.space_size": 0.34, "space.space_decay": 0.58,
        "matrix.m1_src": 3, "matrix.m1_dst": 12, "matrix.m1_amt": 0.70,
        "matrix.m3_src": 6, "matrix.m3_dst": 1, "matrix.m3_amt": 0.55,
        "matrix.m5_src": 4, "matrix.m5_dst": 9, "matrix.m5_amt": 0.65,
    }),
    make("slab_hailstorm", "Slab Hailstorm Glitch", {
        "body.body_a": 6, "body.body_b": 3, "body.morph": 0.35,
        "exciter.mallet_lvl": 1.15, "exciter.mallet_hard": 0.82, "exciter.mallet_mass": 0.20,
        "exciter.swarm_mode": 0, "exciter.swarm": 0.88, "exciter.swarm_rate": 26.0, "exciter.swarm_scat": 0.95,
        "couple.sec_body": 4, "couple.sec_ratio": 0.74, "couple.rattle": 0.78, "couple.rattle_gap": 0.08,
        "couple.jawari": 0.45, "couple.sec_mix": 0.45,
        "brain.gesture": 10, "brain.z_y": 0.55, "brain.kv_mode": 3, "brain.brain": 1.25,
        "brain.temp": 0.72, "brain.scatter": 0.80, "brain.cyber_fb": 1.20, "brain.brain_rate": 2.20,
        "space.space_mix": 0.30, "space.space_size": 0.38, "space.space_decay": 0.60,
        "matrix.m1_src": 1, "matrix.m1_dst": 0, "matrix.m1_amt": 0.72,
        "matrix.m2_src": 3, "matrix.m2_dst": 3, "matrix.m2_amt": 0.75,
        "matrix.m3_src": 6, "matrix.m3_dst": 13, "matrix.m3_amt": 0.65,
    }),
    make("flux_rain", "Reverse KV Flux Rain", {
        "body.body_a": 3, "body.body_b": 4, "body.morph": 0.42,
        "exciter.mallet_lvl": 1.10, "exciter.mallet_hard": 0.60,
        "exciter.swarm_mode": 3, "exciter.swarm": 0.84, "exciter.swarm_rate": 16.0, "exciter.swarm_scat": 0.85,
        "couple.sec_body": 4, "couple.sec_ratio": 1.62, "couple.bridge": 0.52, "couple.sec_mix": 0.45,
        "brain.gesture": 10, "brain.kv_mode": 2, "brain.brain": 1.05, "brain.recall": 0.65,
        "brain.scatter": 0.38, "brain.cyber_fb": 1.15, "brain.brain_rate": 1.35,
        "space.fb_amt": 0.55, "space.fb_delay": 0.30,
        "space.space_mix": 0.40, "space.space_size": 0.58, "space.space_decay": 0.70,
        "matrix.m2_src": 7, "matrix.m2_dst": 4, "matrix.m2_amt": 0.65,
        "matrix.m5_src": 5, "matrix.m5_dst": 7, "matrix.m5_amt": 0.45,
    }),
    make("elastic_bounce", "Frozen Bounce Skin", {
        "body.body_a": 9, "body.body_b": 11, "body.morph": 0.18,
        "exciter.mallet_lvl": 1.25, "exciter.mallet_hard": 0.55, "exciter.mallet_mass": 0.28,
        "exciter.swarm_mode": 1, "exciter.swarm": 0.82, "exciter.swarm_rate": 9.5, "exciter.swarm_scat": 0.70,
        "body.bend": -0.85,
        "couple.sec_body": 3, "couple.sec_ratio": 0.48, "couple.bridge": 0.55,
        "couple.rattle": 0.72, "couple.rattle_gap": 0.02, "couple.sec_mix": 0.45,
        "brain.gesture": 7, "brain.kv_mode": 1, "brain.brain": 1.05, "brain.temp": 0.35,
        "brain.recall": -0.35, "brain.scatter": 0.55, "brain.cyber_fb": 0.95, "brain.brain_rate": 1.40,
        "space.space_mix": 0.24, "space.space_size": 0.28, "space.space_decay": 0.48,
        "matrix.m4_src": 3, "matrix.m4_dst": 5, "matrix.m4_amt": -0.65,
        "matrix.m5_src": 5, "matrix.m5_dst": 9, "matrix.m5_amt": 0.55,
    }),

    # ---- 4. Broken KV-Cache, Cross-Domain Latent Loops & Hyper-Modalys ----
    make("string_bell_melt", "Frozen String-Bell Melt", {
        "body.body_a": 10, "body.body_b": 0, "body.morph": 0.35,
        "exciter.mallet_lvl": 0.55, "exciter.bow_press": 0.52, "exciter.bow_vel": 0.68,
        "couple.sec_body": 2, "couple.sec_ratio": 1.50, "couple.bridge": 0.45, "couple.jawari": 0.35,
        "brain.gesture": 1, "brain.z_x": -0.30, "brain.kv_mode": 1, "brain.brain": 1.00,
        "brain.recall": -0.45, "brain.scatter": 0.42, "brain.cyber_fb": 0.85, "brain.brain_rate": 0.70,
        "space.fb_amt": 0.45, "space.fb_delay": 0.26,
        "space.space_mix": 0.44, "space.space_size": 0.68, "space.space_decay": 0.78,
        "matrix.m1_src": 1, "matrix.m1_dst": 0, "matrix.m1_amt": 0.85,
        "matrix.m2_src": 2, "matrix.m2_dst": 4, "matrix.m2_amt": 0.55,
        "env.amp_attack_ms": 35, "env.amp_release_ms": 3400,
    }),
    make("rattle_diffract", "Rattle KV Scatter", {
        "body.body_a": 4, "body.body_b": 5, "body.morph": 0.22,
        "exciter.mallet_lvl": 1.10, "exciter.mallet_hard": 0.72,
        "exciter.swarm_mode": 0, "exciter.swarm": 0.72, "exciter.swarm_rate": 22.0, "exciter.swarm_scat": 0.85,
        "couple.sec_body": 1, "couple.sec_ratio": 0.65, "couple.rattle": 0.95, "couple.rattle_gap": 0.02,
        "couple.bridge": 0.32, "couple.sec_mix": 0.48,
        "brain.gesture": 6, "brain.kv_mode": 0, "brain.brain": 1.15, "brain.temp": 0.45,
        "brain.scatter": 0.40, "brain.cyber_fb": 1.35, "brain.brain_rate": 1.65,
        "space.space_mix": 0.36, "space.space_size": 0.46, "space.space_decay": 0.64,
        "matrix.m2_src": 6, "matrix.m2_dst": 12, "matrix.m2_amt": 0.80,
        "matrix.m3_src": 6, "matrix.m3_dst": 1, "matrix.m3_amt": 0.82,
        "matrix.m4_src": 2, "matrix.m4_dst": 5, "matrix.m4_amt": 0.65,
        "matrix.m5_src": 7, "matrix.m5_dst": 11, "matrix.m5_amt": 0.85,
    }),
    make("bowed_spider_fb", "Reverse Spider Feedback", {
        "body.body_a": 8, "body.body_b": 1, "body.morph": 0.35,
        "body.damping": 0.42, "body.strike_pos": 0.16, "body.mic_pos": 0.68,
        "exciter.mallet_lvl": 0.45, "exciter.bow_press": 1.15, "exciter.bow_vel": 0.88,
        "couple.sec_body": 4, "couple.sec_ratio": 0.75, "couple.bridge": 0.55, "couple.rattle": 0.48,
        "couple.rattle_gap": 0.10, "couple.sec_mix": 0.45,
        "brain.gesture": 0, "brain.z_y": 0.45, "brain.kv_mode": 2, "brain.brain": 1.10,
        "brain.temp": 0.30, "brain.recall": 0.65, "brain.cyber_fb": 1.25, "brain.brain_rate": 0.90,
        "space.fb_amt": 0.88, "space.fb_delay": 0.32,
        "space.space_mix": 0.46, "space.space_size": 0.66, "space.space_decay": 0.78,
        "matrix.m2_src": 1, "matrix.m2_dst": 3, "matrix.m2_amt": 0.55,
        "matrix.m5_src": 3, "matrix.m5_dst": 7, "matrix.m5_amt": 0.45,
        "env.amp_attack_ms": 40, "env.amp_release_ms": 3800,
    }),
    make("fork_reactor", "Glitch Fork Reactor", {
        "body.body_a": 7, "body.body_b": 6, "body.morph": 0.35,
        "body.diffract": -0.45, "body.bend": 0.72,
        "exciter.mallet_lvl": 1.15, "exciter.mallet_hard": 0.68,
        "exciter.swarm_mode": 2, "exciter.swarm": 0.58, "exciter.swarm_rate": 12.0, "exciter.swarm_scat": 0.75,
        "couple.sec_body": 3, "couple.sec_ratio": 0.25, "couple.bridge": 0.75, "couple.rattle": 0.48,
        "couple.sec_mix": 0.55,
        "brain.gesture": 11, "brain.kv_mode": 3, "brain.brain": 1.20, "brain.temp": 0.72,
        "brain.scatter": 0.75, "brain.cyber_fb": 1.10, "brain.brain_rate": 2.40,
        "space.fb_amt": 0.78, "space.fb_delay": 0.62,
        "space.space_mix": 0.38, "space.space_size": 0.52, "space.space_decay": 0.70,
        "matrix.m3_src": 5, "matrix.m3_dst": 1, "matrix.m3_amt": 0.55,
        "matrix.m5_src": 6, "matrix.m5_dst": 11, "matrix.m5_amt": 0.75,
    }),
    make("tecton_hyper", "Tecton Hyper-Modalys", {
        "body.body_a": 1, "body.body_b": 8, "body.morph": 0.38,
        "body.bend": 0.48,
        "exciter.mallet_lvl": 1.10, "exciter.mallet_hard": 0.72, "exciter.mallet_mass": 0.20,
        "exciter.bow_press": 0.26, "exciter.bow_vel": 0.60,
        "exciter.swarm_mode": 2, "exciter.swarm": 0.78, "exciter.swarm_rate": 24.0, "exciter.swarm_scat": 0.92,
        "couple.sec_body": 1, "couple.sec_ratio": 0.58, "couple.bridge": 0.55,
        "couple.rattle": 0.88, "couple.rattle_gap": 0.04, "couple.jawari": 0.55, "couple.sec_mix": 0.52,
        "brain.gesture": 11, "brain.z_x": 0.35, "brain.z_y": -0.35,
        "brain.kv_mode": 3, "brain.brain": 1.35, "brain.temp": 0.78, "brain.recall": -0.25,
        "brain.scatter": 0.85, "brain.cyber_fb": 1.30, "brain.brain_rate": 2.10,
        "space.fb_amt": 0.48, "space.fb_delay": 0.28,
        "space.space_mix": 0.40, "space.space_size": 0.48, "space.space_decay": 0.72, "space.level": 0.76,
        "matrix.m1_src": 1, "matrix.m1_dst": 0, "matrix.m1_amt": 0.75,
        "matrix.m2_src": 2, "matrix.m2_dst": 12, "matrix.m2_amt": 0.70,
        "matrix.m3_src": 6, "matrix.m3_dst": 1, "matrix.m3_amt": 0.68,
        "matrix.m4_src": 3, "matrix.m4_dst": 13, "matrix.m4_amt": 0.65,
        "matrix.m5_src": 7, "matrix.m5_dst": 11, "matrix.m5_amt": 0.85,
    }),
]

bank = {
    "version": 1,
    "engine_name": "Synths/Tecton/",
    "source_file": "instruments/Synths/Tecton/dsp.lisp",
    "presets": PRESETS,
}

with open(OUT, "w") as f:
    json.dump(bank, f, indent=2)
print(f"wrote {OUT} ({len(PRESETS)} presets)")
