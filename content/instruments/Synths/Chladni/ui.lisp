;; Chladni — Differentiable Neural-Physical Modal & Waveguide Instrument.
;; Four clean modular columns (amber-gold on dark obsidian):
;;   1. LATENT MATERIAL MAP: 44 real acoustic objects (Keys, Strings, Wood, Bells, Bowed,
;;      Membranes, Plates) on an interactive 2D GPU family-map + Body A/B, Blend & Exciter graft.
;;   2. EXCITER + RESONATOR + CHAMBER: Elements-inspired 4-regime micro-tactile exciter,
;;      48-mode nonlinear coupled physics core (Geom, Damp, Bloom, Tension, Coupling, Pos),
;;      and 8-line scattering waveguide chamber with Cybernetic Loop->Body feedback.
;;   3. AMP ADSR + MOD ADSR + CHAOS: Dual interactive ADSRs + Lorenz Chaos rate, Z3/Z4 depth & Tune.
;;   4. MOD MATRIX: 5 cybernetic patch rows routing Lorenz Chaos X/Y/Z, live Physical Telemetry
;;      (Energy, Flux, Tilt), Mod Env, or Velocity to Latent X/Y & every physical law.

(import eseq.kinds :refer (transport))

(def ch-accent () (eseq.effects.custom-ui-lego/ui-accent-orange))
(def ch-text () :fg)
(def ch-dim () :dim)
(def ch-surf () :instrument-group-bg)
(def ch-bord () :border-inactive)

(def ch-family-file () "instruments/Synths/Chladni/data/family.json")

(def ch-body-options ()
  '(
    "Grand C3 f"
    "Grand C3 p"
    "Grand A2"
    "Grand A5"
    "Wing Key"
    "Upright"
    "Rhodes"
    "Wurli"
    "Acoust Gtr"
    "Acoust Gtr2"
    "Classic Gtr"
    "Steel Gtr"
    "Muted Gtr"
    "Sitar"
    "Sitar 3"
    "Harpsichrd"
    "Marimba"
    "Marimba 4"
    "Marimba 5"
    "Vibraphone"
    "Atonia Vib1"
    "Atonia Vib2"
    "Clave"
    "Woodblock"
    "Kalimba 2"
    "Kalimba 4"
    "Kalimba 6"
    "Glockensp"
    "Celeste"
    "Celeste 2"
    "Agogos"
    "Goblin Bell"
    "Bowed Bass"
    "Mell Violin"
    "Mell Str G4"
    "Air Flute"
    "Tabla Ge"
    "Lo Bongo"
    "Conga"
    "Sharp Tom"
    "Pop Ride"
    "Metal Ring"
    "Metal Hit"
    "Trident"))

(def ch-exc-options ()
  '(
    "Follow Body"
    "Grand C3 f"
    "Grand C3 p"
    "Grand A2"
    "Grand A5"
    "Wing Key"
    "Upright"
    "Rhodes"
    "Wurli"
    "Acoust Gtr"
    "Acoust Gtr2"
    "Classic Gtr"
    "Steel Gtr"
    "Muted Gtr"
    "Sitar"
    "Sitar 3"
    "Harpsichrd"
    "Marimba"
    "Marimba 4"
    "Marimba 5"
    "Vibraphone"
    "Atonia Vib1"
    "Atonia Vib2"
    "Clave"
    "Woodblock"
    "Kalimba 2"
    "Kalimba 4"
    "Kalimba 6"
    "Glockensp"
    "Celeste"
    "Celeste 2"
    "Agogos"
    "Goblin Bell"
    "Bowed Bass"
    "Mell Violin"
    "Mell Str G4"
    "Air Flute"
    "Tabla Ge"
    "Lo Bongo"
    "Conga"
    "Sharp Tom"
    "Pop Ride"
    "Metal Ring"
    "Metal Hit"
    "Trident"))

(def ch-lat-mode-options ()
  '("Timbre" "Harmonic" "Free"))

(def ch-mtx-src-options ()
  '("Off" "Chaos X" "Chaos Y" "Chaos Z" "Energy" "Flux" "Tilt" "Mod Env" "Velocity"))

(def ch-mtx-dst-options ()
  '("Latent X" "Latent Y" "Geometry" "Damping" "Bloom" "Tension" "Coupling" "Position" "Space Size" "Loop->Body" "Swarm" "Pitch"))

(def ch-codes ()
  '(
    ("Grand C3 f" -0.46984 -1.78698 2.16538 -1.45565)
    ("Grand C3 p" -0.16292 -0.84213 1.99454 -2.30506)
    ("Grand A2" -0.22919 -1.71562 0.72329 -2.04193)
    ("Grand A5" -0.67543 0.50517 -2.15394 -0.44805)
    ("Wing Key" 1.23002 0.01351 -0.56960 -1.72019)
    ("Upright" 2.26490 -0.17611 -0.53845 -0.48529)
    ("Rhodes" 0.90911 -0.81070 -0.14664 -1.19272)
    ("Wurli" 0.17184 -1.32225 -1.11040 -1.74991)
    ("Acoust Gtr" 1.68252 -0.07338 0.70421 -0.79841)
    ("Acoust Gtr2" -0.64219 0.12954 -0.59656 -0.55130)
    ("Classic Gtr" 0.55667 0.57270 0.02652 0.40375)
    ("Steel Gtr" 1.03442 -1.09769 1.26345 -0.79853)
    ("Muted Gtr" 0.64664 1.77388 1.06394 0.06037)
    ("Sitar" -0.69343 0.16094 0.72302 -0.13897)
    ("Sitar 3" 0.81555 -0.68886 0.93088 1.23912)
    ("Harpsichrd" -2.35087 0.97273 -0.84263 -1.03912)
    ("Marimba" 0.99639 0.11204 -0.58378 -0.53936)
    ("Marimba 4" 1.37339 0.54134 -1.18509 0.37617)
    ("Marimba 5" -0.82522 0.88491 0.35643 2.07199)
    ("Vibraphone" 2.16405 0.44069 -0.11983 0.19367)
    ("Atonia Vib1" 1.97655 -0.57036 0.11733 0.98967)
    ("Atonia Vib2" 1.03645 0.45770 -1.82341 1.31289)
    ("Clave" -0.59417 1.96725 -1.54133 -0.54061)
    ("Woodblock" -1.05089 0.05326 -1.67811 -1.54065)
    ("Kalimba 2" -0.42287 1.06892 1.05817 1.03184)
    ("Kalimba 4" -0.65154 1.39828 0.20992 0.27949)
    ("Kalimba 6" 1.51807 0.09633 -0.95812 1.43249)
    ("Glockensp" 0.18809 -0.23822 -0.69891 1.20369)
    ("Celeste" 1.75689 0.37683 -0.38529 1.58997)
    ("Celeste 2" -1.65165 -0.29042 0.58126 -1.57515)
    ("Agogos" -1.25836 0.03647 0.91369 1.81297)
    ("Goblin Bell" -1.37238 1.25156 -1.39859 0.70917)
    ("Bowed Bass" 0.16958 -2.35449 -0.22571 -0.10163)
    ("Mell Violin" -2.35046 -2.34803 -0.87219 1.38009)
    ("Mell Str G4" -1.77974 -2.27097 -2.12351 2.35013)
    ("Air Flute" 1.33426 -1.16904 -1.60657 0.52329)
    ("Tabla Ge" 0.84321 1.36215 -0.27138 -1.05847)
    ("Lo Bongo" -2.02525 1.57929 0.76194 -0.34236)
    ("Conga" 0.03652 1.10644 -1.21964 -1.35332)
    ("Sharp Tom" -0.45712 0.99863 0.09055 -1.47278)
    ("Pop Ride" -0.57478 -1.46709 2.35160 0.77602)
    ("Metal Ring" 0.74935 0.81911 2.35269 2.15476)
    ("Metal Hit" -2.35233 0.73613 0.46990 1.00074)
    ("Trident" -0.39370 1.86115 1.98386 0.00340)))

;; ---- Layout Geometry (112.9 x 9.7225 — zero scroll, crisp alignment) ----

(def ch-map-w () 26.8)
(def ch-phys-w () 37.4)
(def ch-env-w () 25.2)
(def ch-mtx-w () 23.5)
(def ch-gap () (eseq.effects.custom-ui-lego/ui-lego-gap))
(def ch-total-h () 9.7225)
(def ch-phys-h () (/ (- (ch-total-h) (* 2 (ch-gap))) 3.0))
(def ch-mat-hdr-h () 3.15)
(def ch-map-h () (- (ch-total-h) (ch-mat-hdr-h) (ch-gap)))
(def ch-adsr-h () 3.85)
(def ch-chaos-h () (- (ch-total-h) (* 2 (ch-adsr-h)) (* 2 (ch-gap))))

;; ---- Latent Map helpers ----

(def ch-param (name) (eseq.effects.custom-ui-runtime/custom-ui-current-param name))

(def ch-val (name fallback)
  (let ((p (ch-param name)))
    (if p (eseq.effects.param-controls/param-effective-value p) fallback)))

(def ch-index (name)
  (let ((n (len (ch-codes))))
    (min (- n 1) (max 0 (round (ch-val name 0))))))

(def ch-clip3 (v) (min 3.0 (max -3.0 v)))

(def ch-base (d)
  (let ((ca (nth (ch-codes) (ch-index "body.body_a")))
        (cb (nth (ch-codes) (ch-index "body.body_b")))
        (bl (min 1 (max 0 (ch-val "body.blend" 0)))))
    (+ (* (- 1 bl) (nth ca d)) (* bl (nth cb d)))))

(def ch-zdim (d) (ch-clip3 (+ (ch-base d) (ch-val (str "body.z" d) 0))))

(def ch-move (scope x y phase)
  (eseq.effects.custom-ui-runtime/custom-ui-set-envelope-in-scope scope
    (list (list :x "body.z1") (list :y "body.z2"))
    (dict :x (- x (ch-base 1)) :y (- y (ch-base 2)) :active (< phase 2))))

;; ---- Column 1: Material Header + Interactive 2D Latent Map ----

(def ch-material-hdr ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (ch-map-w) (ch-mat-hdr-h) (ch-surf) (ch-bord) false
    (v-stack :width :fill :height :fill :gap 0.14 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.12 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 0 "CHLADNI" 5.5 (ch-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "body.body_a" "body a" 9.4 (ch-body-options) (ch-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "body.body_b" "body b" 9.4 (ch-body-options) (ch-text)))
      (h-stack :width :fill :gap 0.12 :align :center
        (label "EXC" :font-size 7.4 :width 2.1 :color (ch-dim) :bg :transparent)
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "body.exc_src" "exc" 9.8 (ch-exc-options) (ch-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "body.blend" "blend" 4.4 2 false (ch-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "body.z3" "z3" 4.1 2 false (ch-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 0 "body.z4" "z4" 4.1 2 false (ch-text))))))

(def ch-map-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (pa (ch-param "body.body_a"))
        (pb (ch-param "body.body_b"))
        (pz1 (ch-param "body.z1"))
        (pz2 (ch-param "body.z2")))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (ch-map-w) (ch-map-h) (ch-surf) (ch-bord) false
      (box :width :fill :height :fill :padding 0.08
        (family-map
          :file (ch-family-file)
          :recording #'transport.recording :playing #'transport.playing
          :a (ch-index "body.body_a")
          :b (ch-index "body.body_b")
          :armed 0
          :x (ch-zdim 1) :y (ch-zdim 2) :size (ch-zdim 3)
          :accent (ch-accent)
          :dot-color :curve-editor-fg
          :background-color :curve-editor-bg
          :grid-color :curve-editor-grid
          :b-color :curve-editor-fg
          :label-color :curve-editor-fg
          :line-color :curve-editor-fg
          :x-label "material x" :y-label "material y"
          :width (- (ch-map-w) 0.65) :height (- (ch-map-h) 0.55)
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
          :on-move (lambda (x y phase) (ch-move scope x y phase)))))))

;; ---- Column 2: Exciter + 48-Mode Resonator + 8-Line Scattering Chamber ----

(def ch-exciter-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 1 (ch-phys-w) (ch-phys-h) (ch-surf) (ch-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 1 "EXCITER" 7.4 (ch-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.strike" "strike" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.hardness" "hard" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.bow" "bow" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.blow" "blow" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 1 "exciter.swarm" "swarm" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-taper-sized-s 1 "exciter.swarm_rate" "sw hz" 4.95 2.95 2.75 (ch-accent) 1 "log"))))

(def ch-resonator-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 2 (ch-phys-w) (ch-phys-h) (ch-surf) (ch-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 2 "RESONATOR" 7.4 (ch-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.geometry" "geom" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.damping" "damp" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.bloom" "bloom" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.tension" "tens" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.coupling" "coup" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 2 "physics.position" "pos" 4.95 2.95 2.75 (ch-accent) 2))))

(def ch-chamber-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 3 (ch-phys-w) (ch-phys-h) (ch-surf) (ch-bord) false
    (h-stack :width :fill :height :fill :gap 0.10 :align :center :padding 0.08
      (eseq.effects.custom-ui-lego/ui-lego-header-s 3 "CHAMBER" 7.4 (ch-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.space_mix" "mix" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.space_size" "size" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.space_decay" "decay" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.loop_body" "loop" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.space_damp" "damp" 4.75 2.95 2.75 (ch-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 3 "space.spread" "spread" 4.95 2.95 2.75 (ch-accent) 2))))

;; ---- Column 3: Amp ADSR + Mod ADSR + Chaos & Output Bar ----

(def ch-amp-adsr-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (ch-env-w) 0.9))
        (eh (- (ch-adsr-h) 1.98)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 4 (ch-env-w) (ch-adsr-h) (ch-surf) (ch-bord) false
      (v-stack :width :fill :height :fill :gap 0.10 :align :start :padding 0.10
        (h-stack :width :fill :gap 0.10 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 4 "AMP ENV" 5.2 (ch-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 4 :attack "env.amp_attack_ms" "atk" 4.4 0 "ms" (ch-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 4 :decay "env.amp_decay_ms" "dec" 4.4 0 "ms" (ch-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 4 :sustain "env.amp_sustain" "sus" 3.8 2 false (ch-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 4 :release "env.amp_release_ms" "rel" 4.8 0 "ms" (ch-accent)))
        (box :width aw :height eh :corner-radius 6 :padding 0.06 :background-color :curve-editor-bg
          (adsr-editor
            :attack (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_attack_ms" 1)
            :decay (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_decay_ms" 500)
            :sustain (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_sustain" 1.0)
            :release (eseq.effects.custom-ui-controls/ui-param-bound-value "env.amp_release_ms" 1600)
            :width (- aw 0.12)
            :height (- eh 0.12)
            :background-color :curve-editor-bg
            :curve-color (ch-accent)
            :on-change (lambda (env)
              (do
                (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 4)
                (eseq.effects.custom-ui-sections/custom-ui-set-active-adsr scope 4 (get env :active))
                (eseq.effects.custom-ui-runtime/custom-ui-set-adsr-in-scope scope
                  "env.amp_attack_ms" "env.amp_decay_ms" "env.amp_sustain" "env.amp_release_ms" env)))))))))

(def ch-mod-adsr-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (ch-env-w) 0.9))
        (eh (- (ch-adsr-h) 1.98)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 5 (ch-env-w) (ch-adsr-h) (ch-surf) (ch-bord) false
      (v-stack :width :fill :height :fill :gap 0.10 :align :start :padding 0.10
        (h-stack :width :fill :gap 0.10 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 5 "MOD ENV" 5.2 (ch-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 5 :attack "env.mod_attack_ms" "atk" 4.4 0 "ms" (ch-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 5 :decay "env.mod_decay_ms" "dec" 4.4 0 "ms" (ch-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 5 :sustain "env.mod_sustain" "sus" 3.8 2 false (ch-accent))
          (eseq.effects.custom-ui-lego/ui-lego-micro-num-stage-s 5 :release "env.mod_release_ms" "rel" 4.8 0 "ms" (ch-accent)))
        (box :width aw :height eh :corner-radius 6 :padding 0.06 :background-color :curve-editor-bg
          (adsr-editor
            :attack (eseq.effects.custom-ui-controls/ui-param-bound-value "env.mod_attack_ms" 12)
            :decay (eseq.effects.custom-ui-controls/ui-param-bound-value "env.mod_decay_ms" 450)
            :sustain (eseq.effects.custom-ui-controls/ui-param-bound-value "env.mod_sustain" 0.25)
            :release (eseq.effects.custom-ui-controls/ui-param-bound-value "env.mod_release_ms" 600)
            :width (- aw 0.12)
            :height (- eh 0.12)
            :background-color :curve-editor-bg
            :curve-color (ch-accent)
            :on-change (lambda (env)
              (do
                (eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope scope 5)
                (eseq.effects.custom-ui-sections/custom-ui-set-active-adsr scope 5 (get env :active))
                (eseq.effects.custom-ui-runtime/custom-ui-set-adsr-in-scope scope
                  "env.mod_attack_ms" "env.mod_decay_ms" "env.mod_sustain" "env.mod_release_ms" env)))))))))

(def ch-chaos-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 6 (ch-env-w) (ch-chaos-h) (ch-surf) (ch-bord) false
    (box :width :fill :height :fill :v-align :center :padding 0.08
      (h-stack :gap 0.14 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 6 "CHAOS" 4.3 (ch-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "env.chaos_rate" "lorenz" 5.1 2 "Hz" (ch-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "body.tune" "tune" 4.6 1 "st" (ch-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "space.vel_sens" "vel" 4.0 2 false (ch-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 6 "space.level" "level" 4.2 2 false (ch-text))))))

;; ---- Column 4: 5-Slot Cybernetic Mod Matrix ----

(def ch-mtx-row (idx)
  (h-stack :width :fill :gap 0.12 :align :center
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 (str "matrix.m" idx "_src") "src" 7.8 (ch-mtx-src-options) (ch-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 (str "matrix.m" idx "_dst") "dst" 9.0 (ch-mtx-dst-options) (ch-text))
    (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 7 (str "matrix.m" idx "_amt") "amt" 4.8 2 false (ch-text))))

(def ch-matrix-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 7 (ch-mtx-w) (ch-total-h) (ch-surf) (ch-bord) false
    (v-stack :width :fill :height :fill :gap 0.06 :align :start :padding 0.08
      (h-stack :width :fill :gap 0.16 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 7 "MOD MATRIX" 8.6 (ch-accent))
        (label "LAT" :font-size 7.2 :width 2.4 :color (ch-dim) :bg :transparent)
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 7 "body.lat_mode" "latent" 8.8 (ch-lat-mode-options) (ch-text)))
      (ch-mtx-row 1)
      (ch-mtx-row 2)
      (ch-mtx-row 3)
      (ch-mtx-row 4)
      (ch-mtx-row 5))))

(defsynth-ui
  (h-stack :width :fill :gap 0.08 :align :stretch
    (v-stack :width (ch-map-w) :gap (ch-gap)
      (ch-material-hdr)
      (ch-map-block))
    (v-stack :width (ch-phys-w) :gap (ch-gap)
      (ch-exciter-block)
      (ch-resonator-block)
      (ch-chamber-block))
    (v-stack :width (ch-env-w) :gap (ch-gap)
      (ch-amp-adsr-block)
      (ch-mod-adsr-block)
      (ch-chaos-block))
    (ch-matrix-block)))
