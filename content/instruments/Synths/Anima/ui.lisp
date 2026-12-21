;; Anima — Closed-Loop Cybernetic KV-Cache Physical-Control Transformer.
;; Four modular columns (electric cyan on dark obsidian):
;;   1. ANIMA MATERIAL MAP: 36 real acoustic recordings (Pianos, Flutes/Shakuhachi, Cello,
;;      Guitars, Mallets, Gamelan, Windchimes, Membranes, Plates) on a 2D GPU family-map.
;;   2. EXCITER + RESONATOR + CHAMBER: Symmetrical 3x6 cyan knob matrix (Felt Hammer, Bow,
;;      Breath, Swarm/Sw Hz, 48-mode nonlinear physics, 8-line Waveguide Chamber + Unison).
;;   3. KV BRAIN + LIVE KV ATTENTION + AMP ENV + MASTER: Playable/breakable 32-slot KV-Cache
;;      Transformer controls, real-time 4-head KV attention probe, interactive ADSR & Master.
;;   4. MOD MATRIX: LAT Pitch Lock (Timbre / Harmonic / Free) + 5 cybernetic rows routing
;;      Transformer Attention Heads & live Physical Telemetry to Latent Space, Physics & KV Cache.

(import eseq.kinds :refer (transport))

(def an-accent () (eseq.effects.custom-ui-lego/ui-accent-cyan))
(def an-text () :fg)
(def an-dim () :dim)
(def an-surf () :instrument-group-bg)
(def an-bord () :border-inactive)

(def an-family-file () "instruments/Synths/Anima/data/family.json")

(def an-body-options ()
  '(
    "Grand C3 f"
    "Grand C3 p"
    "Grand C2 f"
    "Una Corda"
    "Rhodes Mk2"
    "Wing Key"
    "Shakuhachi 1"
    "Shakuhachi 2"
    "Bamboo Flute"
    "Air Flute"
    "Alto Sax"
    "Choir Improv"
    "Solo Cello 1"
    "Mell Violin"
    "Bowed Bass"
    "Acoust Gtr"
    "Classic Gtr"
    "Sitar"
    "Marimba"
    "Marimba 4"
    "Vibraphone"
    "Atonia Vib"
    "Kalimba 2"
    "Kalimba 4"
    "Celeste"
    "Glockensp"
    "Agogos"
    "Gamelan Gong"
    "Windchimes"
    "Goblin Bell"
    "Tabla Ge"
    "Conga"
    "Lo Bongo"
    "Pop Ride"
    "Metal Ring"
    "Metal Hit"))

(def an-exc-options ()
  '(
    "Follow Body"
    "Grand C3 f"
    "Grand C3 p"
    "Grand C2 f"
    "Una Corda"
    "Rhodes Mk2"
    "Wing Key"
    "Shakuhachi 1"
    "Shakuhachi 2"
    "Bamboo Flute"
    "Air Flute"
    "Alto Sax"
    "Choir Improv"
    "Solo Cello 1"
    "Mell Violin"
    "Bowed Bass"
    "Acoust Gtr"
    "Classic Gtr"
    "Sitar"
    "Marimba"
    "Marimba 4"
    "Vibraphone"
    "Atonia Vib"
    "Kalimba 2"
    "Kalimba 4"
    "Celeste"
    "Glockensp"
    "Agogos"
    "Gamelan Gong"
    "Windchimes"
    "Goblin Bell"
    "Tabla Ge"
    "Conga"
    "Lo Bongo"
    "Pop Ride"
    "Metal Ring"
    "Metal Hit"))

(def an-kv-mode-options ()
  '("Live" "Freeze" "Reverse" "Glitch"))

(def an-lat-mode-options ()
  '("Timbre" "Harmonic" "Free"))

(def an-mtx-src-options ()
  '("Off" "Sink" "Past" "KV Chaos" "Gesture" "Energy" "Flux" "Tilt" "Velocity"))

(def an-mtx-dst-options ()
  '("Latent X" "Latent Y" "Geometry" "Damping" "Bloom" "Tension" "Coupling" "Position" "Space Size" "Loop->Body" "Swarm" "Scatter"))

(def an-codes ()
  '(
    ("Grand C3 f" 0.10544 -1.57551 0.92471 0.64608)
    ("Grand C3 p" -0.13349 -1.38390 1.00967 0.40039)
    ("Grand C2 f" -0.30367 -1.22776 3.01633 0.35162)
    ("Una Corda" -0.92147 -0.25356 0.84044 2.23831)
    ("Rhodes Mk2" -0.78182 1.12286 1.90424 1.27193)
    ("Wing Key" -1.09153 0.33744 0.08935 0.73259)
    ("Shakuhachi 1" -0.55127 -0.01157 -2.43599 -0.36306)
    ("Shakuhachi 2" -0.31561 1.23422 -1.59808 0.58924)
    ("Bamboo Flute" -0.32068 1.21348 -1.58848 0.63581)
    ("Air Flute" -0.80772 0.15793 -1.69730 1.87150)
    ("Alto Sax" 0.71498 -1.31225 -2.15943 2.05682)
    ("Choir Improv" 0.49754 -0.76453 -2.90374 -0.73451)
    ("Solo Cello 1" -1.63029 -0.59413 -0.85490 -0.93091)
    ("Mell Violin" -0.71685 -1.18426 -1.70442 -1.78780)
    ("Bowed Bass" -1.01441 -1.43602 -1.42830 0.42798)
    ("Acoust Gtr" -0.80315 -0.59006 0.69919 -0.06213)
    ("Classic Gtr" -1.24348 0.49807 0.95525 -0.97379)
    ("Sitar" -0.54763 -0.79784 1.36381 -1.46072)
    ("Marimba" -0.59153 0.51290 -0.33584 -0.28212)
    ("Marimba 4" -0.45202 0.85153 0.82357 -0.22549)
    ("Vibraphone" -0.34707 0.38007 -0.46679 0.08437)
    ("Atonia Vib" -0.00544 -0.10884 -0.58463 1.10432)
    ("Kalimba 2" 0.60344 -0.10490 1.68070 -0.46344)
    ("Kalimba 4" 0.81404 1.02665 -0.81450 1.04877)
    ("Celeste" 0.12173 0.78152 -0.47711 -1.12495)
    ("Glockensp" 0.25526 -0.52168 -0.64328 -2.15230)
    ("Agogos" 1.33306 -0.47948 -1.14209 -0.90263)
    ("Gamelan Gong" 0.73476 0.54078 1.39858 3.20727)
    ("Windchimes" 2.05000 -1.36146 0.57994 1.35585)
    ("Goblin Bell" -0.05594 0.38149 1.37468 -2.95272)
    ("Tabla Ge" 0.17010 1.61769 1.46016 -1.02497)
    ("Conga" 0.35758 1.83102 0.72153 0.27602)
    ("Lo Bongo" 1.14181 1.48308 0.95568 0.62192)
    ("Pop Ride" 0.74477 -2.05000 0.61530 -1.51117)
    ("Metal Ring" 1.51692 1.14567 0.64200 -1.58882)
    ("Metal Hit" 1.79043 0.37222 0.06574 -0.44218)))

;; ---- Layout Geometry (113.0 x 9.7225 — zero overlap, crisp alignment) ----

(def an-map-w () 26.8)
(def an-phys-w () 37.4)
(def an-brain-w () 25.3)
(def an-mtx-w () 23.5)
(def an-gap () (eseq.effects.custom-ui-lego/ui-lego-gap))
(def an-total-h () 9.7225)
(def an-phys-h () (/ (- (an-total-h) (* 2 (an-gap))) 3.0))
(def an-mat-hdr-h () 3.15)
(def an-map-h () (- (an-total-h) (an-mat-hdr-h) (an-gap)))

(def an-kv-h () 3.48)
(def an-attn-h () 1.88)
(def an-adsr-h () 2.54)
(def an-master-h () (- (an-total-h) (an-kv-h) (an-attn-h) (an-adsr-h) (* 3 (an-gap))))

;; ---- Latent Map helpers ----

(def an-param (name) (eseq.effects.custom-ui-runtime/custom-ui-current-param name))

(def an-val (name fallback)
  (let ((p (an-param name)))
    (if p (eseq.effects.param-controls/param-effective-value p) fallback)))

(def an-index (name)
  (let ((n (len (an-codes))))
    (min (- n 1) (max 0 (round (an-val name 0))))))

(def an-clip3 (v) (min 3.0 (max -3.0 v)))

(def an-base (d)
  (let ((ca (nth (an-codes) (an-index "body.body_a")))
        (cb (nth (an-codes) (an-index "body.body_b")))
        (bl (min 1 (max 0 (an-val "body.blend" 0)))))
    (+ (* (- 1 bl) (nth ca d)) (* bl (nth cb d)))))

(def an-zdim (d) (an-clip3 (+ (an-base d) (an-val (str "body.z" d) 0))))

(def an-move (scope x y phase)
  (eseq.effects.custom-ui-runtime/custom-ui-set-envelope-in-scope scope
    (list (list :x "body.z1") (list :y "body.z2"))
    (dict :x (- x (an-base 1)) :y (- y (an-base 2)) :active (< phase 2))))

;; ---- Column 1: Material Header + Interactive 2D Latent Map ----

(def an-material-hdr ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (an-map-w) (an-mat-hdr-h) (an-surf) (an-bord) false
    (v-stack :width :fill :height :fill :gap 0.14 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.12 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 0 "ANIMA" 5.0 (an-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "body.body_a" "body a" 9.8 (an-body-options) (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "body.body_b" "body b" 9.8 (an-body-options) (an-text)))
      (h-stack :width :fill :gap 0.12 :align :center
        (label "EXC" :font-size 7.4 :width 2.1 :color (an-dim) :bg :transparent)
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "body.exc_src" "exc" 9.8 (an-exc-options) (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "body.blend" "blend" 4.4 2 false (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "body.z3" "z3" 4.1 2 false (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "body.z4" "z4" 4.1 2 false (an-text))))))

(def an-map-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (pa (an-param "body.body_a"))
        (pb (an-param "body.body_b"))
        (pz1 (an-param "body.z1"))
        (pz2 (an-param "body.z2")))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (an-map-w) (an-map-h) (an-surf) (an-bord) false
      (box :width :fill :height :fill :padding 0.08
        (family-map
          :file (an-family-file)
          :recording #'transport.recording :playing #'transport.playing
          :a (an-index "body.body_a")
          :b (an-index "body.body_b")
          :armed 0
          :x (an-zdim 1) :y (an-zdim 2) :size (an-zdim 3)
          :accent (an-accent)
          :dot-color :curve-editor-fg
          :background-color :curve-editor-bg
          :grid-color :curve-editor-grid
          :b-color :curve-editor-fg
          :label-color :curve-editor-fg
          :line-color :curve-editor-fg
          :x-label "material x" :y-label "material y"
          :width (- (an-map-w) 0.65) :height (- (an-map-h) 0.55)
          :on-pick (lambda (index slot)
            (if (and pa pb)
              (do
                (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 0)
                (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope (if (= slot 1) pb pa) index)
                (if (and (= slot 0) pz1 pz2)
                  (do
                    (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope pz1 0.0)
                    (eseq.effects.custom-ui-runtime/custom-ui-set-param-in-scope scope pz2 0.0))
                  nil))
              nil))
          :on-move (lambda (x y phase) (an-move scope x y phase)))))))

;; ---- Column 2: Symmetrical 3x6 Physical Engine Knob Bank ----

(def an-exciter-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 1 (an-phys-w) (an-phys-h) (an-surf) (an-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 1 "EXCITER" 7.4 (an-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.strike" "strike" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.hardness" "hard" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.bow" "bow" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.blow" "blow" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.swarm" "swarm" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-taper-sized-s 1 "exciter.swarm_rate" "sw hz" 4.85 2.95 2.75 (an-accent) 1 "log"))))

(def an-resonator-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 2 (an-phys-w) (an-phys-h) (an-surf) (an-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 2 "RESONATOR" 7.4 (an-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.geometry" "geom" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.damping" "damp" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.bloom" "bloom" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.tension" "tens" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.coupling" "coup" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.position" "pos" 4.85 2.95 2.75 (an-accent) 2))))

(def an-chamber-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 3 (an-phys-w) (an-phys-h) (an-surf) (an-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 3 "CHAMBER" 7.4 (an-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.space_mix" "mix" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.space_size" "size" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.space_decay" "decay" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.loop_body" "loop" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.unison" "unison" 4.65 2.95 2.75 (an-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.spread" "spread" 4.85 2.95 2.75 (an-accent) 2))))

;; ---- Column 3: KV Brain + Live KV Attention + Amp ADSR + Master ----

(def an-kv-brain-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 4 (an-brain-w) (an-kv-h) (an-surf) (an-bord) false
    (v-stack :width :fill :height :fill :gap 0.10 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.14 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 4 "KV BRAIN" 5.8 (an-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 4 "brain.kv_mode" "mem" 7.2 (an-kv-mode-options) (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.brain" "brain" 5.0 2 false (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.brain_rate" "rate" 5.0 2 "x" (an-text)))
      (h-stack :width :fill :gap 0.14 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.temp" "temp" 5.7 2 false (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.recall" "recall" 5.7 2 false (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.scatter" "scatter" 5.7 2 false (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 4 "brain.cyber_fb" "cyber fb" 5.8 2 false (an-text))))))

(def an-attn-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (an-brain-w) 0.85))
        (ah (- (an-attn-h) 1.05)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 5 (an-brain-w) (an-attn-h) (an-surf) (an-bord) false
      (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.06
        (h-stack :width :fill :gap 0.20 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 5 "KV ATTENTION" 8.2 (an-accent))
          (label "32 slots · 4 sinks" :font-size 6.8 :color (an-dim) :bg :transparent))
        (probe-view
          :source (eseq.effects.custom-ui-runtime/custom-ui-source-in-scope scope)
          :probe "kv_attn"
          :overlay-probe "kv_bias"
          :view :bars
          :split-at 4
          :split-color (an-accent)
          :color (an-accent)
          :overlay-color (an-text)
          :min-max 0.35
          :placeholder-bins 32
          :split-label "Sinks"
          :tail-label "Now →"
          :show-split-percent true
          :background-color :curve-editor-bg
          :border-color (an-bord)
          :width aw
          :height ah)))))

(def an-adsr-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (an-brain-w) 0.85))
        (eh (- (an-adsr-h) 1.72)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 6 (an-brain-w) (an-adsr-h) (an-surf) (an-bord) false
      (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.08
        (h-stack :width :fill :gap 0.10 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 6 "AMP ENV" 5.2 (an-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :attack "env.amp_attack_ms" "atk" 4.4 0 "ms" (an-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :decay "env.amp_decay_ms" "dec" 4.4 0 "ms" (an-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :sustain "env.amp_sustain" "sus" 3.8 2 false (an-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 6 :release "env.amp_release_ms" "rel" 4.8 0 "ms" (an-accent)))
        (box :width aw :height eh :corner-radius 6 :padding 0.05 :background-color :curve-editor-bg
          (adsr-editor
            :attack (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_attack_ms" 1)
            :decay (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_decay_ms" 600)
            :sustain (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_sustain" 1.0)
            :release (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_release_ms" 1800)
            :width (- aw 0.10)
            :height (- eh 0.10)
            :background-color :curve-editor-bg
            :curve-color (an-accent)
            :on-change (lambda (env)
              (do
                (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 6)
                (eseq.effects.custom-ui-sections/custom-ui-set-active-adsr scope 6 (get env :active))
                (eseq.effects.custom-ui-runtime/custom-ui-set-adsr-in-scope scope
                  "env.amp_attack_ms" "env.amp_decay_ms" "env.amp_sustain" "env.amp_release_ms" env)))))))))

(def an-master-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 6 (an-brain-w) (an-master-h) (an-surf) (an-bord) false
    (box :width :fill :height :fill :v-align :center :padding 0.08
      (h-stack :gap 0.18 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 6 "OUT" 3.2 (an-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "body.tune" "tune" 6.2 1 "st" (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "space.vel_sens" "vel" 6.0 2 false (an-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "space.level" "level" 6.2 2 false (an-text))))))

;; ---- Column 4: 5-Slot Cybernetic Mod Matrix + LAT Pitch Lock ----

(def an-mtx-row (idx)
  (h-stack :width :fill :gap 0.12 :align :center
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 (str "matrix.m" idx "_src") "src" 8.2 (an-mtx-src-options) (an-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 (str "matrix.m" idx "_dst") "dst" 8.7 (an-mtx-dst-options) (an-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 7 (str "matrix.m" idx "_amt") "amt" 4.7 2 false (an-text))))

(def an-matrix-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 7 (an-mtx-w) (an-total-h) (an-surf) (an-bord) false
    (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.16 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 7 "MOD MATRIX" 8.6 (an-accent))
        (label "LAT" :font-size 7.2 :width 2.4 :color (an-dim) :bg :transparent)
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 "body.lat_mode" "latent" 8.8 (an-lat-mode-options) (an-text)))
      (an-mtx-row 1)
      (an-mtx-row 2)
      (an-mtx-row 3)
      (an-mtx-row 4)
      (an-mtx-row 5))))

(defsynth-ui
  (h-stack :width :fill :gap 0.08 :align :stretch
    (v-stack :width (an-map-w) :gap (an-gap)
      (an-material-hdr)
      (an-map-block))
    (v-stack :width (an-phys-w) :gap (an-gap)
      (an-exciter-block)
      (an-resonator-block)
      (an-chamber-block))
    (v-stack :width (an-brain-w) :gap (an-gap)
      (an-kv-brain-block)
      (an-attn-block)
      (an-adsr-block)
      (an-master-block))
    (an-matrix-block)))
