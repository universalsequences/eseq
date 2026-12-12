;; Mnemosyne v2 — FiLM-Conditioned 3-Layer StreamingLLM Transformer with Live KV Cache.
;; Laid out as three clean musical columns:
;;   1. MNEMOSYNE + TONE (left): Sound A/B across 34 instruments, Morph, Tune, Express,
;;      and acoustic controls (Base Note, Air, Stretch, Body, Release, Level).
;;   2. KV MEMORY + TIME & EVOLVE (middle): Mode, Cache Freeze, Focus, Recall, Scatter,
;;      KV Rate (Hz), Note Speed (x), Evolve, and EV Rate (Hz).
;;   3. GRAIN SHAPE (right): Interactive GPU breakpoint curve editor (drag points,
;;      click to add, shift-drag to bend, double-click to remove) + 1-click shapes
;;      (Bell, Tukey, Tooth, Rise, Double) directly shaping the 4-head KV-cache grains.

(def mn-accent () (eseq.effects.custom-ui-lego/ui-accent-violet))
(def mn-text () :fg)
(def mn-dim () :dim)
(def mn-surf () :instrument-group-bg)
(def mn-bord () :border-inactive)

(def mn-inst-options ()
  '("Violin" "Viola" "Cello" "Contrabass" "Flute" "Oboe" "Clarinet" "Bassoon" "Alto Sax"
    "Trumpet" "French Horn" "Trombone" "Tuba" "Accordion"
    "Flamenco Guitar" "Nylon Guitar" "Baritone Guitar" "Guitar Harmonics"
    "Glockenspiel" "Music Box" "Water Marimba" "Wood Resonator"
    "Melodica" "Rhodes Beads" "Analog Triumph" "Coiling Zim'bra"
    "In Memorium" "Distant Memories" "Agape Warmth"
    "CMI Strings" "CMI Pizzicato" "CMI Tremolo" "CMI Clav & Keys" "CMI Bells & Synth"))

(def mn-mem-options ()
  '("Note Reset" "Phrase Carry"))

(def mn-freeze-options ()
  '("Live" "Frozen"))

(def mn-wide-w () 33.0)
(def mn-mid-w () 32.5)
(def mn-attn-w () 23.5)
(def mn-curve-w () 21.0)
(def mn-dense-h () (eseq.effects.custom-ui-lego/ui-lego-dense-h))
(def mn-gap () (eseq.effects.custom-ui-lego/ui-lego-gap))
(def mn-total-h () (+ (mn-dense-h) (mn-dense-h) (mn-gap)))
(def mn-top-h () (+ (mn-dense-h) 1.85))
(def mn-bot-h () (+ (mn-dense-h) (mn-dense-h) (mn-gap) (- 0 (mn-top-h)) (- 0 (mn-gap))))

;; ---- Graphical Grain Curve helpers ----

(def mn-pnum (name fallback)
  (let ((p (eseq.effects.custom-ui-runtime/custom-ui-current-param name)))
    (if p (eseq.effects.custom-ui-runtime/custom-ui-param-value p) fallback)))

(def mn-curve-points ()
  (let ((n (max 2 (min 6 (round (mn-pnum "curve.n_pts" 3))))))
    (map |i|
      (list (mn-pnum (str "curve.p" i "_x") 1.0)
            (mn-pnum (str "curve.p" i "_y") 0.0)
            (mn-pnum (str "curve.p" i "_b") 0.0))
      (range n))))

;; Atomic batched write of all 6 curve breakpoint slots (trailing unused slots
;; are padded with (last_x, last_y, 0.0) so DSP evaluation is branchless and exact).
(def mn-curve-write (scope pts commit)
  (let ((n (max 2 (min 6 (len pts))))
        (last-pt (nth pts (- (max 1 (min 6 (len pts))) 1)))
        (lx (nth last-pt 0))
        (ly (nth last-pt 1))
        (pt-at (lambda (i) (if (< i n) (nth pts i) (list lx ly 0.0))))
        (p0 (pt-at 0)) (p1 (pt-at 1)) (p2 (pt-at 2))
        (p3 (pt-at 3)) (p4 (pt-at 4)) (p5 (pt-at 5)))
    (eseq.effects.custom-ui-runtime/custom-ui-set-envelope-in-scope scope
      '( (:n "curve.n_pts")
         (:x0 "curve.p0_x") (:y0 "curve.p0_y") (:b0 "curve.p0_b")
         (:x1 "curve.p1_x") (:y1 "curve.p1_y") (:b1 "curve.p1_b")
         (:x2 "curve.p2_x") (:y2 "curve.p2_y") (:b2 "curve.p2_b")
         (:x3 "curve.p3_x") (:y3 "curve.p3_y") (:b3 "curve.p3_b")
         (:x4 "curve.p4_x") (:y4 "curve.p4_y") (:b4 "curve.p4_b")
         (:x5 "curve.p5_x") (:y5 "curve.p5_y") (:b5 "curve.p5_b") )
      (dict
        :n n
        :x0 (nth p0 0) :y0 (nth p0 1) :b0 (nth p0 2)
        :x1 (nth p1 0) :y1 (nth p1 1) :b1 (nth p1 2)
        :x2 (nth p2 0) :y2 (nth p2 1) :b2 (nth p2 2)
        :x3 (nth p3 0) :y3 (nth p3 1) :b3 (nth p3 2)
        :x4 (nth p4 0) :y4 (nth p4 1) :b4 (nth p4 2)
        :x5 (nth p5 0) :y5 (nth p5 1) :b5 (nth p5 2)
        :active (not commit)))))

(def mn-curve-apply (scope ev)
  (let ((kind (get ev :kind))
        (pts (get ev :points)))
    (if pts
      (mn-curve-write scope pts (or (= kind :commit) (= kind :remove)))
      false)))

;; ---- Panel Sections ----

(def mn-timbre-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 0 (mn-wide-w) (mn-top-h) (mn-surf) (mn-bord) false
    (v-stack :width :fill :height :fill :gap 0.28 :align :start :padding 0.14
      (eseq.effects.custom-ui-lego/ui-lego-header-s 0 "MNEMOSYNE" 7.8 (mn-accent))
      (h-stack :width :fill :gap 0.34 :align :center
        (v-stack :width 12.6 :gap 0.26 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "timbre.inst_a" "sound a" 12.2 (mn-inst-options) (mn-text))
          (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 0 "timbre.inst_b" "sound b" 12.2 (mn-inst-options) (mn-text)))
        (h-stack :gap 0.34 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 0 "timbre.morph" "morph" 5.0 4.3 3.9 (mn-accent) 2)
          (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 0 "timbre.tune" "tune" 4.7 4.3 3.9 (mn-accent) 1)
          (eseq.effects.custom-ui-lego/ui-lego-knob-sized-s 0 "timbre.express" "express" 4.7 4.3 3.9 (mn-accent) 2))))))

(def mn-synth-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 1 (mn-wide-w) (mn-bot-h) (mn-surf) (mn-bord) false
    (box :width :fill :height :fill :v-align :center :padding 0.10
      (h-stack :gap 0.24 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-header-s 1 "TONE" 4.2 (mn-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-base-note-s 1 4.4 (mn-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "synth.air" "air" 4.1 2 false (mn-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "synth.stretch" "stretch" 4.4 2 false (mn-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "synth.body" "body" 4.1 2 false (mn-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "synth.release" "rel" 4.3 2 "s" (mn-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-num-s 1 "synth.level" "level" 4.1 2 false (mn-text))))))

(def mn-kv-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 2 (mn-mid-w) (mn-dense-h) (mn-surf) (mn-bord) false
    (h-stack :width :fill :height :fill :gap 0.22 :align :center :padding 0.08
      (v-stack :width 10.0 :gap 0.20 :align :start
        (eseq.effects.custom-ui-lego/ui-lego-header-s 2 "KV MEMORY" 7.0 (mn-accent))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 2 "kv_cache.memory_mode" "mode" 9.6 (mn-mem-options) (mn-text))
        (eseq.effects.custom-ui-lego/ui-lego-micro-option-s 2 "kv_cache.freeze" "cache" 9.6 (mn-freeze-options) (mn-text)))
      (h-stack :gap 0.12 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 2 "kv_cache.focus" "focus" 5.0 (mn-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 2 "kv_cache.recall" "recall" 5.0 (mn-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 2 "kv_cache.scatter" "scatter" 5.0 (mn-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 2 "kv_cache.rate" "kv rate" 5.0 (mn-accent) 1)))))

(def mn-evolve-block ()
  (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 3 (mn-mid-w) (mn-dense-h) (mn-surf) (mn-bord) false
    (h-stack :width :fill :height :fill :gap 0.22 :align :center :padding 0.08
      (v-stack :width 10.0 :gap 0.22 :align :start
        (eseq.effects.custom-ui-lego/ui-lego-header-s 3 "TIME & EVOLVE" 9.2 (mn-accent))
        (label "speed=env · ev=AR" :font-size 7.3 :color (mn-dim) :bg :transparent)
        (label "scatter: 0=FM 1=S&H" :font-size 7.2 :color (mn-dim) :bg :transparent))
      (h-stack :gap 0.34 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 3 "kv_cache.speed" "speed" 5.6 (mn-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 3 "kv_cache.evolve" "evolve" 5.6 (mn-accent) 2)
        (eseq.effects.custom-ui-lego/ui-lego-knob-full-s 3 "kv_cache.ev_rate" "ev rate" 5.6 (mn-accent) 1)))))

(def mn-attn-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (aw (- (mn-attn-w) 0.9))
        (ah (- (mn-total-h) 1.55)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 4 (mn-attn-w) (mn-total-h) (mn-surf) (mn-bord) false
      (v-stack :width :fill :height :fill :gap 0.18 :align :start :padding 0.14
        (h-stack :width :fill :gap 0.24 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 4 "KV ATTENTION" 8.8 (mn-accent))
          (label "48 slots · bias" :font-size 7.2 :color (mn-dim) :bg :transparent))
        (probe-view
          :source (eseq.effects.custom-ui-runtime/custom-ui-source-in-scope scope)
          :probe "kv_attn"
          :overlay-probe "kv_bias"
          :view :bars
          :split-at 4
          :split-color (mn-accent)
          :color (mn-accent)
          :overlay-color (mn-text)
          :min-max 0.32
          :placeholder-bins 48
          :split-label "Sinks"
          :tail-label "Now →"
          :show-split-percent true
          :background-color :curve-editor-bg
          :border-color (mn-bord)
          :width aw
          :height ah)))))

(def mn-curve-block ()
  (let ((scope (eseq.effects.custom-ui-runtime/custom-ui-current-scope))
        (cw (- (mn-curve-w) 0.9))
        (ch (- (mn-total-h) 1.55)))
    (eseq.effects.custom-ui-lego/ui-lego-panel-x-s 5 (mn-curve-w) (mn-total-h) (mn-surf) (mn-bord) false
      (v-stack :width :fill :height :fill :gap 0.18 :align :start :padding 0.14
        (h-stack :width :fill :gap 0.24 :align :center
          (eseq.effects.custom-ui-lego/ui-lego-header-s 5 "GRAIN SHAPE" 7.8 (mn-accent))
          (label "drag · shift=bend" :font-size 7.2 :color (mn-dim) :bg :transparent))
        (box :width cw :height ch :corner-radius 6 :padding 0.08 :background-color :curve-editor-bg
          (curve-editor
            :width (- cw 0.16)
            :height (- ch 0.16)
            :points (mn-curve-points)
            :max-points 6
            :source (eseq.effects.custom-ui-runtime/custom-ui-source-in-scope scope)
            :phase-probe "grain_phase"
            :background-color :curve-editor-bg
            :grid-color :curve-editor-grid
            :curve-color (mn-accent)
            :on-change (lambda (ev) (mn-curve-apply scope ev))))))))

(defsynth-ui
  (h-stack :width :fill :gap 0.08 :align :stretch
    (v-stack :width (mn-wide-w) :gap (mn-gap)
      (mn-timbre-block)
      (mn-synth-block))
    (v-stack :width (mn-mid-w) :gap (mn-gap)
      (mn-kv-block)
      (mn-evolve-block))
    (mn-attn-block)
    (mn-curve-block)))
