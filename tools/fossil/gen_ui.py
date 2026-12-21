"""Generate content/instruments/Synths/Fossil/ui.lisp and data/family.json."""

import json
import math
import os
import numpy as np

INST_DIR = "content/instruments/Synths/Fossil"
D_DIR = os.path.join(INST_DIR, "data")
OUT_UI = os.path.join(INST_DIR, "ui.lisp")
OUT_FAM = os.path.join(D_DIR, "family.json")


def main():
    manifest = json.load(open(os.path.join(D_DIR, "atlas_manifest.json")))
    landmarks = manifest["landmarks"]
    losses = np.array(json.load(open(os.path.join(D_DIR, "body_losses.json"))), dtype=np.float64).reshape(len(landmarks), 64)

    names = [lm["short_name"] for lm in landmarks]
    # Map normalized [0..1] Atlas XY cleanly into [-2..+2] family-map coordinate space
    codes = []
    members = []
    t_curve = np.linspace(0.0, 0.9, 64)
    for i, lm in enumerate(landmarks):
        cx = round((lm["xy"][0] - 0.5) * 4.0, 5)
        cy = round((lm["xy"][1] - 0.5) * 4.0, 5)
        cz = round(float(np.clip(lm["z"][2], -2.0, 2.0)), 5)
        codes.append([cx, cy, cz])
        # Authentic physical decay silhouette for the family-map bottom preview bar
        mean_sig = float(np.median(losses[i, :16]))
        curve = np.exp(-mean_sig * t_curve * 0.22)
        members.append([round(float(v), 4) for v in curve])

    fam_json = {
        "version": 1,
        "voice": "fossil",
        "axes": ["sustain · texture", "shimmer · bite", "resonance"],
        "names": names,
        "scores": codes,
        "codes": codes,
        "dims": {"x": 1, "y": 2, "size": 3},
        "lattice": {"members": members, "pairs": {}},
    }
    with open(OUT_FAM, "w") as f:
        json.dump(fam_json, f, separators=(",", ":"))

    opt_lines = "\n".join(f'    "{n}"' for n in names)
    xy_lines = "\n".join(
        f'    ("{names[i]}" {landmarks[i]["xy"][0]:.5f} {landmarks[i]["xy"][1]:.5f} {codes[i][2]:.5f})'
        for i in range(len(names))
    )

    ui = f""";; Fossil — Corpus-Native Neural-Modalys & KV-Cache Exciter Synthesizer.
;; Four modular columns (warm fossil amber on dark obsidian):
;;   1. HERO CORPUS ATLAS: 16 real acoustic recordings (VSCO-2-CE + ESC-50) extracted into
;;      64-mode physical bodies on an interactive 2-D GPU Atlas + Body <-> Exciter Split + Space.
;;   2. EXCITER + CORPUS + MUTATE: Symmetrical 3x6 amber knob bank (Tonal/Imp/Fric, 4-mode Swarm,
;;      Inharm/Damp/Bright/Pitch Lock/Spread/Split, Rattle/Gap/Jawari/Air/Z X/Z Y).
;;   3. KV EXCITER + LIVE KV ATTENTION (32-slot StreamingLLM GPU probe) + AMP ENV + OUT.
;;   4. MOD MATRIX: 5 neural-physical patch rows routing 4 KV Attention Heads + physical sensors
;;      into the Corpus Atlas, Split, Resonator Mutation, Swarm, and KV Fracture controls.

(import eseq.kinds :refer (transport))

(def fs-accent () (eseq.effects.custom-ui-lego/ui-accent-orange))
(def fs-text () :fg)
(def fs-dim () :dim)
(def fs-surf () :instrument-group-bg)
(def fs-bord () :border-inactive)

(def fs-family-file () "instruments/Synths/Fossil/data/family.json")

(def fs-corpus-options ()
  '(
{opt_lines}))

(def fs-swarm-mode-options ()
  '("Chaos" "Bounce" "Ratchet" "Flux"))

(def fs-kv-mode-options ()
  '("Live" "Freeze" "Reverse" "Glitch"))

(def fs-mtx-src-options ()
  '("Off" "Sink" "Past" "KV Chaos" "Exc Flux" "Energy" "Rattle F" "Flux" "Velocity"))

(def fs-mtx-dst-options ()
  '("Atlas X" "Atlas Y" "Split" "Inharm" "Damp" "Bright" "Rattle Gap" "Swarm" "Swarm Hz" "KV Temp" "KV Scat" "Tonal" "Friction" "Z X" "Z Y"))

;; (name, ax01, ay01, z2)
(def fs-landmarks ()
  '(
{xy_lines}))

;; ---- Layout Geometry (113.0 x 9.7225 — zero overlap, crisp alignment) ----

(def fs-map-w () 26.8)
(def fs-phys-w () 37.4)
(def fs-mid-w () 25.3)
(def fs-mtx-w () 23.5)
(def fs-gap () (eseq.effects.custom-ui-lego/ui-lego-gap))
(def fs-total-h () 9.7225)
(def fs-phys-h () (/ (- (fs-total-h) (* 2 (fs-gap))) 3.0))

(def fs-hdr-h () 3.35)
(def fs-space-h () 1.58)
(def fs-map-h () (- (fs-total-h) (fs-hdr-h) (fs-space-h) (* 2 (fs-gap))))

(def fs-kv-h () 3.30)
(def fs-attn-h () 2.16)
(def fs-adsr-h () 2.46)
(def fs-out-h () (- (fs-total-h) (fs-kv-h) (fs-attn-h) (fs-adsr-h) (* 3 (fs-gap))))

;; ---- Hero Corpus Atlas Helpers ----

(def fs-param (name) (eseq.effects.custom-ui-runtime/custom-ui-current-param name))

(def fs-val (name fallback)
  (let ((p (fs-param name)))
    (if p (eseq.effects.param-controls/param-effective-value p) fallback)))

(def fs-index (name)
  (let ((n (len (fs-landmarks))))
    (min (- n 1) (max 0 (round (fs-val name 0))))))

(def fs-cur-ax ()
  (let ((lm (nth (fs-landmarks) (fs-index "atlas.body"))))
    (min 1.0 (max 0.0 (+ (nth lm 1) (fs-val "atlas.atlas_x" 0.0))))))

(def fs-cur-ay ()
  (let ((lm (nth (fs-landmarks) (fs-index "atlas.body"))))
    (min 1.0 (max 0.0 (+ (nth lm 2) (fs-val "atlas.atlas_y" 0.0))))))

(def fs-cur-z ()
  (let ((lm (nth (fs-landmarks) (fs-index "atlas.body"))))
    (nth lm 3)))

;; ---- Column 1: Hero Corpus Atlas + Body/Exciter Cross-Wire + Space ----

(def fs-atlas-hdr ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (fs-map-w) (fs-hdr-h) (fs-surf) (fs-bord) false
    (v-stack :width :fill :height :fill :gap 0.12 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.10 :align :end
        (eseq.effects.custom-ui-lego/ui-lego-header-s 0 "FOSSIL" 5.0 (fs-accent))
        (v-stack :width 10.1 :gap 0.02 :align :start
          (label "body" :font-size 6.8 :width 10.1 :color (fs-dim) :bg :transparent)
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "atlas.body" "body" 10.1 (fs-corpus-options) (fs-text)))
        (v-stack :width 10.1 :gap 0.02 :align :start
          (label "exciter" :font-size 6.8 :width 10.1 :color (fs-dim) :bg :transparent)
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "atlas.exciter" "exciter" 10.1 (fs-corpus-options) (fs-text))))
      (h-stack :width :fill :gap 0.10 :align :end
        (v-stack :width 8.4 :gap 0.02 :align :start
          (label "swarm" :font-size 6.8 :width 8.4 :color (fs-dim) :bg :transparent)
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "exciter.swarm_mode" "swarm" 8.4 (fs-swarm-mode-options) (fs-text)))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "atlas.split" "split" 5.4 2 false (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "atlas.atlas_x" "ax" 5.4 2 false (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "atlas.atlas_y" "ay" 5.4 2 false (fs-text))))))

(def fs-atlas-map ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (pb (fs-param "atlas.body"))
        (pe (fs-param "atlas.exciter"))
        (ps (fs-param "atlas.split"))
        (px (fs-param "atlas.atlas_x"))
        (py (fs-param "atlas.atlas_y")))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (fs-map-w) (fs-map-h) (fs-surf) (fs-bord) false
      (box :width :fill :height :fill :padding 0.08
        (family-map
          :file (fs-family-file)
          :recording #'transport.recording :playing #'transport.playing
          :a (fs-index "atlas.body")
          :b (fs-index "atlas.exciter")
          :armed 0
          :x (* 4.0 (- (fs-cur-ax) 0.5))
          :y (* 4.0 (- (fs-cur-ay) 0.5))
          :size (fs-cur-z)
          :accent (fs-accent)
          :dot-color :curve-editor-fg
          :background-color :curve-editor-bg
          :grid-color :curve-editor-grid
          :b-color :curve-editor-fg
          :label-color :curve-editor-fg
          :line-color :curve-editor-fg
          :x-label "sustain · texture" :y-label "shimmer · bite"
          :width (- (fs-map-w) 0.65) :height (- (fs-map-h) 0.55)
          :on-pick (lambda (index slot)
            (do
              (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 0)
              (if (= slot 1)
                (do
                  (if pe (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope pe index) nil)
                  (if ps (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope ps
                    (if (= index (fs-index "atlas.body")) 0.0 1.0)) nil))
                (do
                  (if pb (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope pb index) nil)
                  (if px (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope px 0.0) nil)
                  (if py (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope py 0.0) nil)))))
          :on-move (lambda (x y phase)
            (let ((lm (nth (fs-landmarks) (fs-index "atlas.body"))))
              (let ((tx (min 1.0 (max 0.0 (+ 0.5 (* 0.25 x)))))
                    (ty (min 1.0 (max 0.0 (+ 0.5 (* 0.25 y))))))
                (do
                  (if px (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope px (min 1.0 (max -1.0 (- tx (nth lm 1))))) nil)
                  (if py (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope py (min 1.0 (max -1.0 (- ty (nth lm 2))))) nil))))))))))

(def fs-space-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (fs-map-w) (fs-space-h) (fs-surf) (fs-bord) false
    (box :width :fill :height :fill :v-align :center :padding 0.06
      (h-stack :gap 0.10 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 0 "FB" 2.2 (fs-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "mutate.fb_amt" "fb" 4.3 2 false (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "mutate.fb_delay" "del" 4.3 2 false (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "space.space_mix" "mix" 4.3 2 false (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "space.space_size" "size" 4.3 2 false (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "space.space_decay" "dec" 4.3 2 false (fs-text))))))

;; ---- Column 2: Symmetrical 3x6 Physical Mutation Knob Bank ----

(def fs-exciter-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 1 (fs-phys-w) (fs-phys-h) (fs-surf) (fs-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 1 "EXCITER" 7.4 (fs-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.tonal" "tonal" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.imp" "impact" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.fric" "fric" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.swarm" "swarm" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-taper-sized-s 1 "exciter.swarm_rate" "sw hz" 4.85 2.95 2.75 (fs-accent) 1 "log")
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.swarm_scat" "scat" 4.65 2.95 2.75 (fs-accent) 2))))

(def fs-corpus-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 2 (fs-phys-w) (fs-phys-h) (fs-surf) (fs-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 2 "CORPUS" 7.4 (fs-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.inharm" "inharm" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.damp" "damp" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.bright" "bright" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.pitch_lock" "p lock" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.spread" "spread" 4.85 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "space.vel_sens" "vel" 4.65 2.95 2.75 (fs-accent) 2))))

(def fs-mutate-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 3 (fs-phys-w) (fs-phys-h) (fs-surf) (fs-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 3 "MUTATE" 7.4 (fs-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "mutate.rattle" "rattle" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "mutate.rattle_gap" "gap" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "mutate.jawari" "jawari" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "mutate.air_mix" "air" 4.65 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "brain.z_x" "z x" 4.85 2.95 2.75 (fs-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "brain.z_y" "z y" 4.65 2.95 2.75 (fs-accent) 2))))

;; ---- Column 3: KV Exciter + Live KV Attention + Amp ADSR + Out ----

(def fs-kv-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 4 (fs-mid-w) (fs-kv-h) (fs-surf) (fs-bord) false
    (v-stack :width :fill :height :fill :gap 0.10 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.09 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 4 "KV EXCITER" 7.6 (fs-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 4 "brain.kv_mode" "mem" 6.4 (fs-kv-mode-options) (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.rate" "rate" 4.6 2 "x" (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.cyber_fb" "c fb" 4.7 2 false (fs-text)))
      (h-stack :width :fill :gap 0.12 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.temp" "temp" 5.7 2 false (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.recall" "recall" 5.7 2 false (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.scatter" "scat" 5.7 2 false (fs-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "body.tune" "tune" 5.7 1 "st" (fs-text))))))

(def fs-attn-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (fs-mid-w) 0.85))
        (ah (- (fs-attn-h) 1.26)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 5 (fs-mid-w) (fs-attn-h) (fs-surf) (fs-bord) false
      (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.06
        (h-stack :width :fill :gap 0.20 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 5 "KV ATTENTION" 8.2 (fs-accent))
          (label "86Hz · 32 slots · 4 sinks" :font-size 6.6 :color (fs-dim) :bg :transparent))
        (probe-view
          :source (eseq.effects.custom-ui-runtime/custom-ui-source-in-scope scope)
          :probe "kv_attn"
          :overlay-probe "kv_bias"
          :view :bars
          :split-at 4
          :split-color (fs-accent)
          :color (fs-accent)
          :overlay-color (fs-text)
          :min-max 0.35
          :placeholder-bins 32
          :split-label "Sinks"
          :tail-label "Now →"
          :show-split-percent true
          :background-color :curve-editor-bg
          :border-color (fs-bord)
          :width aw
          :height ah)))))

(def fs-adsr-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (fs-mid-w) 0.85))
        (eh (- (fs-adsr-h) 1.66)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 6 (fs-mid-w) (fs-adsr-h) (fs-surf) (fs-bord) false
      (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.08
        (h-stack :width :fill :gap 0.10 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 6 "AMP ENV" 5.2 (fs-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :attack "env.amp_attack_ms" "atk" 4.4 0 "ms" (fs-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :decay "env.amp_decay_ms" "dec" 4.4 0 "ms" (fs-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :sustain "env.amp_sustain" "sus" 3.8 2 false (fs-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :release "env.amp_release_ms" "rel" 4.8 0 "ms" (fs-accent)))
        (box :width aw :height eh :corner-radius 6 :padding 0.05 :background-color :curve-editor-bg
          (adsr-editor
            :attack (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_attack_ms" 1)
            :decay (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_decay_ms" 650)
            :sustain (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_sustain" 1.0)
            :release (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_release_ms" 2200)
            :width (- aw 0.10)
            :height (- eh 0.10)
            :background-color :curve-editor-bg
            :curve-color (fs-accent)
            :on-change (lambda (env)
              (do
                (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 6)
                (eseq.effects.custom-ui-sections/custom-ui-set-active-adsr scope 6 (get env :active))
                (eseq.effects.custom-ui-runtime/custom-ui-set-adsr-in-scope scope
                  "env.amp_attack_ms" "env.amp_decay_ms" "env.amp_sustain" "env.amp_release_ms" env)))))))))

(def fs-out-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 6 (fs-mid-w) (fs-out-h) (fs-surf) (fs-bord) false
    (box :width :fill :height :fill :v-align :center :padding 0.06
      (h-stack :gap 0.14 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 6 "OUTPUT" 5.2 (fs-accent))
        (label "16 real bodies · 64 modes" :font-size 6.8 :width 12.2 :color (fs-dim) :bg :transparent)
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "space.level" "lvl" 5.6 2 false (fs-text))))))

;; ---- Column 4: 5-Slot Neural-Physical Mod Matrix ----

(def fs-mtx-row (idx)
  (h-stack :width :fill :gap 0.12 :align :center
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 (str "matrix.m" idx "_src") "src" 8.2 (fs-mtx-src-options) (fs-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 (str "matrix.m" idx "_dst") "dst" 8.7 (fs-mtx-dst-options) (fs-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 7 (str "matrix.m" idx "_amt") "amt" 4.7 2 false (fs-text))))

(def fs-matrix-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 7 (fs-mtx-w) (fs-total-h) (fs-surf) (fs-bord) false
    (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.24 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 7 "MOD MATRIX" 7.8 (fs-accent))
        (label "corpus · kv" :font-size 7.0 :color (fs-dim) :bg :transparent))
      (v-stack :width :fill :height :fill :gap 0.10 :align :start
        (fs-mtx-row 1)
        (fs-mtx-row 2)
        (fs-mtx-row 3)
        (fs-mtx-row 4)
        (fs-mtx-row 5)))))

;; ---- Root Instrument View ----

(defsynth-ui
  (h-stack :width :fill :gap 0.08 :align :stretch
    (v-stack :width (fs-map-w) :gap (fs-gap)
      (fs-atlas-hdr)
      (fs-atlas-map)
      (fs-space-block))
    (v-stack :width (fs-phys-w) :gap (fs-gap)
      (fs-exciter-block)
      (fs-corpus-block)
      (fs-mutate-block))
    (v-stack :width (fs-mid-w) :gap (fs-gap)
      (fs-kv-block)
      (fs-attn-block)
      (fs-adsr-block)
      (fs-out-block))
    (fs-matrix-block)))
"""

    with open(OUT_UI, "w") as f:
        f.write(ui)
    print(f"wrote {OUT_UI} ({len(ui.splitlines())} lines) and {OUT_FAM} ({len(names)} real corpus landmarks)")


if __name__ == "__main__":
    main()
