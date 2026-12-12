;; Clipper built-in FX panel (Ableton Live Clipper style).
;;
;; Top    : Full-width black scrolling +6..-18 dB display showing teal pre-clip
;;          peaks above the draggable cyan Ceiling line, golden-amber output
;;          below, peak clip dB readout, and clickable Delta (Δ) listen button.
;; Middle : Centered dark Soft / Hard curve dock with SDF transfer-curve icons.
;; Bottom : Input, Ceiling, Lift (%), and Output knobs with cyan arcs.

(module eseq.effects.builtin.clipper)

(import eseq.effects.param-controls :refer
  (fx-param-on-for?
   fx-param-text-value-for
   fx-param-value-for
   fx-set-effect-value
   fx-toggle-effect-value
   param-control-unit
   param-effective-value
   param-mod-offset
   param-mod-scale
   param-mod-wrapper
   param-plock-active-prop
   param-plock-color-b
   param-plock-color-g
   param-plock-color-r
   param-plock-default
   percent-scale))
(import eseq.effects.builtin.filter-core :refer (builtin-fx-param builtin-fx-param-subtree-key))
(import eseq.effects.param-grid :refer (fx-param-grid))

(export panel)

(def effect-source (fx)
  (if (get fx :bus-fx)
    (dict :kind :bus-effect :index (get fx :bus-idx) :slot (get fx :slot-idx))
    (dict :kind :track-effect :index (get fx :track-idx) :slot (get fx :slot-idx))))

;; Crisp SDF square button showing either a soft-clip curve (hard = 0) or a
;; hard-clip knee (hard = 1). Active state fills golden-amber with dark ink;
;; inactive state draws an amber outline + amber curve on dark surface.
(defwidget clipper-curve-icon
  :width 1.65 :height 1.05
  :state (active hard)
  :shader
  (let ((amber (rgba 0.96 0.69 0.08 1.0))
        (dark (rgba 0.06 0.07 0.09 1.0))
        (rx (* width 0.46))
        (ry (* height 0.44))
        (box-d (sdf/rounded-rect (* rx 2.0) (* ry 2.0) 0.08))
        (border-w 0.07)
        (box-fill (smoothstep 0.02 -0.02 box-d))
        (box-stroke (* (smoothstep 0.02 -0.02 box-d) (smoothstep (- border-w) (+ (- border-w) 0.03) box-d)))
        ;; Normalized coords u, v in [-1, 1] inside the inner glyph box (v up = +1).
        (u (/ x (* rx 0.72)))
        (v (/ (- y) (* ry 0.72)))
        ;; Hard curve: sharp ramp up to (-0.25, 0.55), then flat shelf to +0.85.
        ;; Soft curve: smooth rounded exponential knee approaching v = 0.55.
        (curve-v (if (> hard 0.5)
                   (min 0.55 (+ 0.55 (* 2.1 (+ u 0.25))))
                   (- 0.55 (* 1.35 (exp (* -2.5 (+ u 0.75)))))))
        (slope (if (> hard 0.5)
                 (if (< u -0.25) 2.1 0.0)
                 (* 3.375 (exp (* -2.5 (+ u 0.75))))))
        (dist-curve (/ (abs (- v curve-v)) (sqrt (+ 1.0 (* slope slope)))))
        (in-x (and (>= u -0.80) (<= u 0.80)))
        (in-y (and (>= v -0.82) (<= v 0.82)))
        (stroke (if (and in-x in-y) (smoothstep 0.24 0.11 dist-curve) 0.0))
        (bg-col (if (> active 0.5) amber dark))
        (fg-col (if (> active 0.5) dark amber))
        (with-border (if (> active 0.5) bg-col (mix bg-col amber box-stroke)))
        (final-col (mix with-border fg-col stroke)))
    (rgba final-col.r final-col.g final-col.b (* box-fill 1.0))))

(def clip-knob (fx label-text p decimals &optional (origin nil) (scale nil))
  (let ((base (list
                :label label-text
                :value (fx-param-value-for fx p)
                :min (get p :min)
                :max (get p :max)
                :decimals decimals
                :mod-offset (param-mod-offset p)
                :mod-scale (param-mod-scale p)
                :unit (param-control-unit fx p)
                :value-align :center
                :font-size 9.0
                :label-font-size 9.0
                :text-color :fg
                :label-color :dim
                :arc-color :compressor-threshold
                :track-color :dynamics-knob-track
                :plock-active (param-plock-active-prop fx p)
                :plock-default (param-plock-default fx p)
                :plock-color-r (param-plock-color-r)
                :plock-color-g (param-plock-color-g)
                :plock-color-b (param-plock-color-b)
                :width 6.6 :height 3.15 :knob-size 2.05
                :on-change (lambda (v) (fx-set-effect-value fx p v)))))
    (let ((with-origin (if (= origin nil) base (append base (list :origin origin)))))
      (let ((final (if (= scale nil) with-origin (append with-origin (list :value-scale scale)))))
        (param-mod-wrapper fx p (builtin-fx-param-subtree-key fx p "clipper-mod")
          (apply knob-number final))))))

(def mode-dock (fx mode-p)
  (let ((hard-on (= (fx-param-text-value-for fx mode-p) "Hard")))
    (let ((soft-on (not hard-on)))
      (box :padding 0.16 :background-color :black :corner-radius 5
        (h-stack :gap 0.30 :align :center
          (button "Soft"
            :width 3.2 :height 1.05 :padding 0 :font-size 8.8
            :background-color :transparent :border-color :transparent
            :color (if soft-on :fg :dim)
            :on-click |x y r| (fx-set-effect-value fx mode-p 0))
          (box :width 1.65 :height 1.05 :padding 0
            :on-click |x y r| (fx-set-effect-value fx mode-p 0)
            (clipper-curve-icon :active (if soft-on 1 0) :hard 0))
          (box :width 1.65 :height 1.05 :padding 0
            :on-click |x y r| (fx-set-effect-value fx mode-p 1)
            (clipper-curve-icon :active (if hard-on 1 0) :hard 1))
          (button "Hard"
            :width 3.2 :height 1.05 :padding 0 :font-size 8.8
            :background-color :transparent :border-color :transparent
            :color (if hard-on :fg :dim)
            :on-click |x y r| (fx-set-effect-value fx mode-p 1)))))))

(def panel (fx)
  (let ((params (get fx :params)))
    (let ((p (lambda (n) (builtin-fx-param params n))))
      (let ((input-p (p "input"))
            (ceiling-p (p "ceiling"))
            (lift-p (p "lift"))
            (output-p (p "output"))
            (mode-p (p "mode"))
            (delta-p (p "delta")))
        (if (and input-p ceiling-p lift-p output-p mode-p delta-p)
          (v-stack :gap 0.12 :align :center :padding 0.08
            ;; Top black scrolling waveform + Ceiling + Delta display
            (box :width 27.6 :height 4.82 :padding 0.08
                 :background-color :black :corner-radius 6
              (clipper-display
                :width 27.4 :height 4.66
                :source (effect-source fx)
                :ceiling (param-effective-value ceiling-p)
                :delta (param-effective-value delta-p)
                :on-change (lambda (v) (fx-set-effect-value fx ceiling-p v))
                :on-delta (lambda () (fx-toggle-effect-value fx delta-p))))
            ;; Centered Soft / Hard transfer-curve mode dock
            (mode-dock fx mode-p)
            ;; Bottom 4-knob row: Input, Ceiling, Lift, Output
            (h-stack :gap 0.30 :align :center
              (clip-knob fx "Input" input-p 1 0 nil)
              (clip-knob fx "Ceiling" ceiling-p 1 nil nil)
              (clip-knob fx "Lift" lift-p 0 nil (percent-scale fx lift-p))
              (clip-knob fx "Output" output-p 1 0 nil)))
          (fx-param-grid params fx))))))
