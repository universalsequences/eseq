"""Generate content/instruments/Synths/Tecton/ui.lisp synced to data/manifest.json."""

import json
import os

INST_DIR = "content/instruments/Synths/Tecton"
D_DIR = os.path.join(INST_DIR, "data")
OUT_UI = os.path.join(INST_DIR, "ui.lisp")


def main():
    manifest = json.load(open(os.path.join(D_DIR, "manifest.json")))
    fam = json.load(open(os.path.join(D_DIR, "family.json")))
    names_a = [b["name"] for b in manifest["bodies_a"]]
    names_b = [b["name"] for b in manifest["bodies_b"]]
    codes = fam["codes"]

    body_a_lines = "\n".join(f'    "{n}"' for n in names_a)
    body_b_lines = "\n".join(f'    "{n}"' for n in names_b)
    codes_lines = "\n".join(
        f'    ("{names_a[i]}" {codes[i][0]:.5f} {codes[i][1]:.5f} {codes[i][2]:.5f})'
        for i in range(len(names_a))
    )

    ui = f""";; Tecton — Neural-Physical 3-D Finite-Element Modalys & Closed-Loop KV-Cache Synthesizer.
;; Four modular columns (emerald green on dark obsidian):
;;   1. TECTON 3-D SOLIDS: 12 solved FE & continuum bodies on a 2D GPU family-map +
;;      Secondary Coupled Body B + 4-mode Physical Swarm selector + Feedback & Space strip.
;;   2. EXCITERS + SOLID A + COUPLE B: Symmetrical 3x6 emerald knob bank (Mallet, Bow,
;;      Swarm/Sw Hz/Scatter, Diffraction, Damping, Bend, 3-D Surface Hit/Mic Pos, Bridge,
;;      One-Sided Rattle & Gap, Jawari Stop).
;;   3. KV BRAIN + LIVE KV ATTENTION (32-slot StreamingLLM GPU probe) + AMP ENV + OUT.
;;   4. MOD MATRIX: 5 cybernetic patch rows routing 4 KV Attention Heads + Body A Energy,
;;      live Rattle Contact Force & Flux back into Modalys physics & KV Scatter.

(import eseq.kinds :refer (transport))

(def tc-accent () (eseq.effects.custom-ui-lego/ui-accent-green))
(def tc-text () :fg)
(def tc-dim () :dim)
(def tc-surf () :instrument-group-bg)
(def tc-bord () :border-inactive)

(def tc-family-file () "instruments/Synths/Tecton/data/family.json")

(def tc-body-a-options ()
  '(
{body_a_lines}))

(def tc-sec-options ()
  '(
{body_b_lines}))

(def tc-swarm-mode-options ()
  '("Chaos" "Bounce" "Ratchet" "Flux"))

(def tc-kv-mode-options ()
  '("Live" "Freeze" "Reverse" "Glitch"))

(def tc-gesture-options ()
  '("Cello Arco" "Violin Trem" "Gong Bloom" "Church Bell" "Chime Wash" "Marimba Wood"
    "Snare Buzz" "Timpani Roll" "Wood Clacks" "Harp Pluck" "Glass Water" "Crackle Saw"))

(def tc-mtx-src-options ()
  '("Off" "Sink" "Past" "KV Chaos" "Gesture" "Energy A" "Rattle F" "Flux" "Velocity"))

(def tc-mtx-dst-options ()
  '("Morph" "Diffract" "Damping" "Strike Pos" "Mic Pos" "Rattle Gap" "Bridge" "Feedback" "Swarm" "Swarm Hz" "Bow Press" "Scatter" "Z X" "Z Y"))

(def tc-codes ()
  '(
{codes_lines}))

;; ---- Layout Geometry (113.0 x 9.7225 — zero overlap, crisp alignment) ----

(def tc-map-w () 26.8)
(def tc-phys-w () 37.4)
(def tc-mid-w () 25.3)
(def tc-mtx-w () 23.5)
(def tc-gap () (eseq.effects.custom-ui-lego/ui-lego-gap))
(def tc-total-h () 9.7225)
(def tc-phys-h () (/ (- (tc-total-h) (* 2 (tc-gap))) 3.0))

(def tc-mat-hdr-h () 3.15)
(def tc-space-h () 1.58)
(def tc-map-h () (- (tc-total-h) (tc-mat-hdr-h) (tc-space-h) (* 2 (tc-gap))))

(def tc-kv-h () 3.30)
(def tc-attn-h () 2.16)
(def tc-adsr-h () 2.46)
(def tc-out-h () (- (tc-total-h) (tc-kv-h) (tc-attn-h) (tc-adsr-h) (* 3 (tc-gap))))

;; ---- Latent Map helpers ----

(def tc-param (name) (eseq.effects.custom-ui-runtime/custom-ui-current-param name))

(def tc-val (name fallback)
  (let ((p (tc-param name)))
    (if p (eseq.effects.param-controls/param-effective-value p) fallback)))

(def tc-index (name)
  (let ((n (len (tc-codes))))
    (min (- n 1) (max 0 (round (tc-val name 0))))))

(def tc-base (d)
  (let ((ca (nth (tc-codes) (tc-index "body.body_a")))
        (cb (nth (tc-codes) (tc-index "body.body_b")))
        (bl (min 1 (max 0 (tc-val "body.morph" 0)))))
    (+ (* (- 1 bl) (nth ca d)) (* bl (nth cb d)))))

;; ---- Column 1: 3-D FE Solid Picker + 2D Family Map + Feedback/Space ----

(def tc-material-hdr ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (tc-map-w) (tc-mat-hdr-h) (tc-surf) (tc-bord) false
    (v-stack :width :fill :height :fill :gap 0.14 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.12 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 0 "TECTON" 5.4 (tc-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "body.body_a" "body a" 9.6 (tc-body-a-options) (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "body.body_b" "body b" 9.6 (tc-body-a-options) (tc-text)))
      (h-stack :width :fill :gap 0.10 :align :center
        (label "B" :font-size 7.4 :width 1.2 :color (tc-dim) :bg :transparent)
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "couple.sec_body" "sec" 9.4 (tc-sec-options) (tc-text))
        (label "SW" :font-size 7.4 :width 2.0 :color (tc-dim) :bg :transparent)
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "exciter.swarm_mode" "swarm" 6.8 (tc-swarm-mode-options) (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "body.morph" "morph" 4.9 2 false (tc-text))))))

(def tc-map-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (pa (tc-param "body.body_a"))
        (pb (tc-param "body.body_b"))
        (pm (tc-param "body.morph")))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (tc-map-w) (tc-map-h) (tc-surf) (tc-bord) false
      (box :width :fill :height :fill :padding 0.08
        (family-map
          :file (tc-family-file)
          :recording #'transport.recording :playing #'transport.playing
          :a (tc-index "body.body_a")
          :b (tc-index "body.body_b")
          :armed 0
          :x (tc-base 1) :y (tc-base 2) :size (tc-base 3)
          :accent (tc-accent)
          :dot-color :curve-editor-fg
          :background-color :curve-editor-bg
          :grid-color :curve-editor-grid
          :b-color :curve-editor-fg
          :label-color :curve-editor-fg
          :line-color :curve-editor-fg
          :x-label "inharmonicity" :y-label "damping"
          :width (- (tc-map-w) 0.65) :height (- (tc-map-h) 0.55)
          :on-pick (lambda (index slot)
            (if (and pa pb)
              (do
                (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 0)
                (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope (if (= slot 1) pb pa) index)
                (if (and (= slot 0) pm)
                  (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope pm 0.0)
                  nil))
              nil))
          :on-move (lambda (x y phase)
            (if pm
              (let ((ca (nth (tc-codes) (tc-index "body.body_a")))
                    (cb (nth (tc-codes) (tc-index "body.body_b"))))
                (let ((dx (- (nth cb 1) (nth ca 1)))
                      (dy (- (nth cb 2) (nth ca 2))))
                  (let ((d2 (+ (* dx dx) (* dy dy))))
                    (if (> d2 0.001)
                      (let ((t (min 1.0 (max 0.0 (/ (+ (* (- x (nth ca 1)) dx) (* (- y (nth ca 2)) dy)) d2)))))
                        (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope pm t))
                      nil))))
              nil)))))))

(def tc-fb-space-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (tc-map-w) (tc-space-h) (tc-surf) (tc-bord) false
    (box :width :fill :height :fill :v-align :center :padding 0.06
      (h-stack :gap 0.10 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 0 "FB" 2.2 (tc-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "space.fb_amt" "fb" 4.3 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "space.fb_delay" "del" 4.3 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "space.space_mix" "mix" 4.3 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "space.space_size" "size" 4.3 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "space.space_decay" "dec" 4.3 2 false (tc-text))))))

;; ---- Column 2: Symmetrical 3x6 Modalys Physical Knob Bank ----

(def tc-exciter-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 1 (tc-phys-w) (tc-phys-h) (tc-surf) (tc-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 1 "EXCITERS" 7.4 (tc-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.mallet_lvl" "mallet" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.mallet_hard" "hard" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.bow_press" "bow" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.swarm" "swarm" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-taper-sized-s 1 "exciter.swarm_rate" "sw hz" 4.85 2.95 2.75 (tc-accent) 1 "log")
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.swarm_scat" "scat" 4.65 2.95 2.75 (tc-accent) 2))))

(def tc-solid-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 2 (tc-phys-w) (tc-phys-h) (tc-surf) (tc-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 2 "SOLID A" 7.4 (tc-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.diffract" "diff" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.damping" "damp" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.bend" "bend" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.strike_pos" "hit x" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "body.mic_pos" "mic x" 4.85 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "exciter.mallet_mass" "mass" 4.65 2.95 2.75 (tc-accent) 2))))

(def tc-couple-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 3 (tc-phys-w) (tc-phys-h) (tc-surf) (tc-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 3 "COUPLE B" 7.4 (tc-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "couple.bridge" "bridge" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "couple.rattle" "rattle" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "couple.rattle_gap" "gap" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "couple.jawari" "jawari" 4.65 2.95 2.75 (tc-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-taper-sized-s 3 "couple.sec_ratio" "ratio" 4.85 2.95 2.75 (tc-accent) 2 "log")
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "couple.sec_mix" "b mix" 4.65 2.95 2.75 (tc-accent) 2))))

;; ---- Column 3: KV Brain + Live KV Attention + Amp ADSR + Out ----

(def tc-kv-brain-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 4 (tc-mid-w) (tc-kv-h) (tc-surf) (tc-bord) false
    (v-stack :width :fill :height :fill :gap 0.10 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.07 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 4 "KV" 1.8 (tc-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 4 "brain.gesture" "gesture" 9.8 (tc-gesture-options) (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 4 "brain.kv_mode" "mem" 5.3 (tc-kv-mode-options) (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.brain" "brain" 3.6 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.brain_rate" "rate" 3.8 2 "x" (tc-text)))
      (h-stack :width :fill :gap 0.10 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.z_x" "z x" 4.65 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.z_y" "z y" 4.65 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.temp" "temp" 4.65 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.recall" "recall" 4.65 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.scatter" "scat" 4.65 2 false (tc-text))))))

(def tc-attn-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (tc-mid-w) 0.85))
        (ah (- (tc-attn-h) 1.26)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 5 (tc-mid-w) (tc-attn-h) (tc-surf) (tc-bord) false
      (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.06
        (h-stack :width :fill :gap 0.20 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 5 "KV ATTENTION" 8.2 (tc-accent))
          (label "32 slots · 4 sinks" :font-size 6.8 :color (tc-dim) :bg :transparent))
        (probe-view
          :source (eseq.effects.custom-ui-runtime/custom-ui-source-in-scope scope)
          :probe "kv_attn"
          :overlay-probe "kv_bias"
          :view :bars
          :split-at 4
          :split-color (tc-accent)
          :color (tc-accent)
          :overlay-color (tc-text)
          :min-max 0.35
          :placeholder-bins 32
          :split-label "Sinks"
          :tail-label "Now →"
          :show-split-percent true
          :background-color :curve-editor-bg
          :border-color (tc-bord)
          :width aw
          :height ah)))))

(def tc-adsr-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (tc-mid-w) 0.85))
        (eh (- (tc-adsr-h) 1.66)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 6 (tc-mid-w) (tc-adsr-h) (tc-surf) (tc-bord) false
      (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.08
        (h-stack :width :fill :gap 0.10 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 6 "AMP ENV" 5.2 (tc-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :attack "env.amp_attack_ms" "atk" 4.4 0 "ms" (tc-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :decay "env.amp_decay_ms" "dec" 4.4 0 "ms" (tc-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :sustain "env.amp_sustain" "sus" 3.8 2 false (tc-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :release "env.amp_release_ms" "rel" 4.8 0 "ms" (tc-accent)))
        (box :width aw :height eh :corner-radius 6 :padding 0.05 :background-color :curve-editor-bg
          (adsr-editor
            :attack (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_attack_ms" 1)
            :decay (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_decay_ms" 500)
            :sustain (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_sustain" 1.0)
            :release (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_release_ms" 2400)
            :width (- aw 0.10)
            :height (- eh 0.10)
            :background-color :curve-editor-bg
            :curve-color (tc-accent)
            :on-change (lambda (env)
              (do
                (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 6)
                (eseq.effects.custom-ui-sections/custom-ui-set-active-adsr scope 6 (get env :active))
                (eseq.effects.custom-ui-runtime/custom-ui-set-adsr-in-scope scope
                  "env.amp_attack_ms" "env.amp_decay_ms" "env.amp_sustain" "env.amp_release_ms" env)))))))))

(def tc-out-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 6 (tc-mid-w) (tc-out-h) (tc-surf) (tc-bord) false
    (box :width :fill :height :fill :v-align :center :padding 0.06
      (h-stack :gap 0.09 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 6 "OUT" 2.6 (tc-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "body.tune" "tune" 4.25 1 "st" (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "exciter.bow_vel" "bow v" 4.20 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "brain.cyber_fb" "c fb" 4.20 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "couple.sec_damp" "b dmp" 4.20 2 false (tc-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "space.level" "lvl" 4.15 2 false (tc-text))))))

;; ---- Column 4: 5-Slot Cybernetic Mod Matrix ----

(def tc-mtx-row (idx)
  (h-stack :width :fill :gap 0.12 :align :center
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 (str "matrix.m" idx "_src") "src" 8.2 (tc-mtx-src-options) (tc-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 (str "matrix.m" idx "_dst") "dst" 8.7 (tc-mtx-dst-options) (tc-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 7 (str "matrix.m" idx "_amt") "amt" 4.7 2 false (tc-text))))

(def tc-matrix-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 7 (tc-mtx-w) (tc-total-h) (tc-surf) (tc-bord) false
    (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.24 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 7 "MOD MATRIX" 9.0 (tc-accent))
        (label "neural · physical" :font-size 6.8 :color (tc-dim) :bg :transparent))
      (tc-mtx-row 1)
      (tc-mtx-row 2)
      (tc-mtx-row 3)
      (tc-mtx-row 4)
      (tc-mtx-row 5))))

(defsynth-ui
  (h-stack :width :fill :gap 0.08 :align :stretch
    (v-stack :width (tc-map-w) :gap (tc-gap)
      (tc-material-hdr)
      (tc-map-block)
      (tc-fb-space-block))
    (v-stack :width (tc-phys-w) :gap (tc-gap)
      (tc-exciter-block)
      (tc-solid-block)
      (tc-couple-block))
    (v-stack :width (tc-mid-w) :gap (tc-gap)
      (tc-kv-brain-block)
      (tc-attn-block)
      (tc-adsr-block)
      (tc-out-block))
    (tc-matrix-block)))
"""
    with open(OUT_UI, "w") as f:
        f.write(ui)
    print(f"wrote {OUT_UI} ({len(ui.splitlines())} lines)")


if __name__ == "__main__":
    main()
