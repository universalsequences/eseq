;; Limiter built-in FX panel (Ableton Live 12 Limiter style).
;;
;; Three columns matching the Live 12 Limiter layout:
;;   Left   : Input (or Ceiling when Maximize is on) + Maximize toggle,
;;            Release (logarithmic) + Auto toggle.
;;   Center : Dark recessed dual stereo meter — Ceiling/Threshold level bars
;;            with draggable cyan pointer, warped 0/3/6/12/24 dB scale, and
;;            Gain Reduction bars hanging from 0 dB — with Ceiling/Threshold
;;            and Link numeric readouts underneath.
;;   Right  : Lookahead (1.5 / 3 / 6 ms discrete dial + clickable labels),
;;            Mode (Standard / Soft Clip / True Peak), Routing (L/R | M/S).

(module eseq.effects.builtin.limiter)

(import eseq.effects.param-controls :refer
  (fx-param-on-for?
   fx-param-text-value-for
   fx-param-value-for
   fx-set-effect-value
   fx-toggle-effect-value
   param-control-max
   param-control-min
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
   param-set-control-value
   percent-scale))
(import eseq.effects.builtin.filter-core :refer (builtin-fx-param builtin-fx-param-subtree-key))
(import eseq.effects.param-grid :refer (fx-param-grid))

(export panel)

(def accent-on-color () :effect-mode-on-bg)

(def effect-source (fx)
  (if (get fx :bus-fx)
    (dict :kind :bus-effect :index (get fx :bus-idx) :slot (get fx :slot-idx))
    (dict :kind :track-effect :index (get fx :track-idx) :slot (get fx :slot-idx))))

(def lim-knob (fx label-text p decimals &optional (origin nil) (taper nil) (arc-color nil))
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
                :plock-active (param-plock-active-prop fx p)
                :plock-default (param-plock-default fx p)
                :plock-color-r (param-plock-color-r)
                :plock-color-g (param-plock-color-g)
                :plock-color-b (param-plock-color-b)
                :width 6.8 :height 2.95 :knob-size 2.0
                :track-color :dynamics-knob-track
                :on-change (lambda (v) (fx-set-effect-value fx p v)))))
    (let ((with-origin (if (= origin nil) base (append base (list :origin origin)))))
      (let ((with-taper (if (= taper nil) with-origin (append with-origin (list :taper taper)))))
        (let ((final (if (= arc-color nil) with-taper (append with-taper (list :arc-color arc-color)))))
          (param-mod-wrapper fx p (builtin-fx-param-subtree-key fx p "limiter-mod")
            (apply knob-number final)))))))

(def lim-toggle (fx p label-text w)
  (let ((on (fx-param-on-for? fx p)))
    (button label-text
      :width w :height 1.05 :padding 0 :font-size 8.5
      :background-color (if on (accent-on-color) :mixer-control-bg)
      :border-color :transparent
      :color (if on :black :fg)
      :plock-active (param-plock-active-prop fx p)
      :plock-color-r (param-plock-color-r)
      :plock-color-g (param-plock-color-g)
      :plock-color-b (param-plock-color-b)
      :on-click |x y r| (fx-toggle-effect-value fx p))))

(def lim-choice (fx p idx label-text w)
  (let ((active (= (fx-param-text-value-for fx p) (nth (get p :options) idx))))
    (button label-text
      :width w :height 1.02 :padding 0 :font-size 8.5
      :background-color (if active (accent-on-color) :mixer-control-bg)
      :border-color :transparent
      :color (if active :black :fg)
      :on-click |x y r| (fx-set-effect-value fx p idx))))

(def lookahead-step-label (fx p idx text-str)
  (let ((active (= (fx-param-text-value-for fx p) (nth (get p :options) idx))))
    (button text-str
      :width 1.95 :height 0.80 :padding 0 :font-size 8.0
      :background-color :transparent
      :border-color :transparent
      :color (if active :compressor-threshold :dim)
      :on-click |x y r| (fx-set-effect-value fx p idx))))

;; ── Left column: Input / Maximize, Release / Auto ──

(def left-column (fx input-p ceiling-p maximize-p release-p auto-rel-p)
  (let ((max-on (fx-param-on-for? fx maximize-p))
        (auto-on (fx-param-on-for? fx auto-rel-p)))
    (box :width 7.6 :height 9.35 :padding 0.28
         :background-color :fx-inner-panel-bg :corner-radius 7
      (v-stack :gap 0.16 :align :center
        (if max-on
          (lim-knob fx "Ceiling" ceiling-p 1 0 nil :compressor-threshold)
          (lim-knob fx "Input" input-p 1 0 nil :compressor-threshold))
        (lim-toggle fx maximize-p "Maximize" 6.4)
        (box :height 0.14 :width 0.1 :bg :transparent)
        (lim-knob fx "Release" release-p 0 nil "log"
          (if auto-on :dynamics-knob-track :compressor-threshold))
        (lim-toggle fx auto-rel-p "Auto" 6.4)))))

;; ── Center dark meter panel: Ceiling/Threshold + GR + Link ──

(def meter-column (fx ceiling-p threshold-p maximize-p link-p)
  (let ((max-on (fx-param-on-for? fx maximize-p)))
    (let ((meter-p (if max-on threshold-p ceiling-p))
          (meter-title (if max-on "Threshold" "Ceiling")))
      (box :width 16.0 :height 9.35 :padding 0.28
           :background-color :black :corner-radius 7
        (v-stack :gap 0.12 :align :center :width :fill
          ;; Header row: Ceiling (or Threshold) & GR
          (h-stack :gap 0.2 :align :center :width :fill
            (label meter-title :font-size 8.8 :width 6.0 :h-align :center
              :color :compressor-text :bg :transparent)
            (box :flex 1 :height 0.1 :bg :transparent)
            (label "GR" :font-size 8.8 :width 5.2 :h-align :center
              :color :compressor-text :bg :transparent))
          ;; Live stereo meter with draggable Ceiling/Threshold pointer
          (limiter-meter
            :width 15.2 :height 6.55
            :source (effect-source fx)
            :ceiling (param-effective-value meter-p)
            :on-change (lambda (v) (fx-set-effect-value fx meter-p v)))
          ;; Footer row: Ceiling/Threshold numeric readout & Link %
          (h-stack :gap 0.2 :align :center :width :fill
            (h-stack :gap 0.04 :align :baseline
              (number-picker
                :value (fx-param-value-for fx meter-p)
                :min (param-control-min fx meter-p)
                :max (param-control-max fx meter-p)
                :decimals 1
                :noui true :font-size 9.0 :text-color :compressor-threshold
                :plock-active (param-plock-active-prop fx meter-p)
                :plock-color-r (param-plock-color-r)
                :plock-color-g (param-plock-color-g)
                :plock-color-b (param-plock-color-b)
                :on-change (lambda (v) (param-set-control-value fx meter-p v))
                :width 3.0 :height 1.0)
              (label "dB" :font-size 8.5 :color :compressor-threshold :bg :transparent))
            (box :flex 1 :height 0.1 :bg :transparent)
            (h-stack :gap 0.08 :align :baseline
              (label "Link" :font-size 8.5 :color :compressor-text :bg :transparent)
              (number-picker
                :value (fx-param-value-for fx link-p)
                :min (param-control-min fx link-p)
                :max (param-control-max fx link-p)
                :value-scale (percent-scale fx link-p)
                :decimals 0
                :noui true :font-size 9.0 :text-color :compressor-threshold
                :plock-active (param-plock-active-prop fx link-p)
                :plock-color-r (param-plock-color-r)
                :plock-color-g (param-plock-color-g)
                :plock-color-b (param-plock-color-b)
                :on-change (lambda (v) (param-set-control-value fx link-p v))
                :width 2.3 :height 1.0)
              (label "%" :font-size 8.5 :color :compressor-threshold :bg :transparent))))))))

;; ── Right column: Lookahead, Mode, Routing ──

(def right-column (fx look-p mode-p routing-p)
  (box :width 7.6 :height 9.35 :padding 0.28
       :background-color :fx-inner-panel-bg :corner-radius 7
    (v-stack :gap 0.12 :align :center
      (label "Lookahead" :font-size 8.8 :color :dim :bg :transparent :h-align :center)
      (v-stack :gap 0.0 :align :center
        (lookahead-step-label fx look-p 1 "3")
        (h-stack :gap 0.04 :align :end
          (lookahead-step-label fx look-p 0 "1.5")
          (param-mod-wrapper fx look-p (builtin-fx-param-subtree-key fx look-p "limiter-mod")
            (knob-number
              :label ""
              :show-value false
              :value (fx-param-value-for fx look-p)
              :min 0 :max 2 :step 1 :drag-cells 3
              :width 2.5 :height 1.42 :knob-size 1.55
              :track-color :dynamics-knob-track
              :arc-color :compressor-threshold
              :plock-active (param-plock-active-prop fx look-p)
              :plock-default (param-plock-default fx look-p)
              :plock-color-r (param-plock-color-r)
              :plock-color-g (param-plock-color-g)
              :plock-color-b (param-plock-color-b)
              :on-change (lambda (v) (fx-set-effect-value fx look-p (round v)))))
          (lookahead-step-label fx look-p 2 "6")))
      (label "Mode" :font-size 8.8 :color :dim :bg :transparent :h-align :center)
      (v-stack :gap 0.10 :align :center
        (lim-choice fx mode-p 0 "Standard" 6.4)
        (lim-choice fx mode-p 1 "Soft Clip" 6.4)
        (lim-choice fx mode-p 2 "True Peak" 6.4))
      (label "Routing" :font-size 8.8 :color :dim :bg :transparent :h-align :center)
      (h-stack :gap 0.18 :align :center
        (lim-choice fx routing-p 0 "L/R" 3.1)
        (lim-choice fx routing-p 1 "M/S" 3.1)))))

(def panel (fx)
  (let ((params (get fx :params)))
    (let ((p (lambda (n) (builtin-fx-param params n))))
      (let ((input-p (p "input"))
            (ceiling-p (p "ceiling"))
            (release-p (p "release"))
            (look-p (p "lookahead"))
            (maximize-p (p "maximize"))
            (threshold-p (p "threshold"))
            (auto-rel-p (p "auto release"))
            (link-p (p "link"))
            (mode-p (p "mode"))
            (routing-p (p "routing")))
        (if (and input-p ceiling-p release-p look-p maximize-p
                 threshold-p auto-rel-p link-p mode-p routing-p)
          (h-stack :gap 0.28 :align :start :padding 0.08
            (left-column fx input-p ceiling-p maximize-p release-p auto-rel-p)
            (meter-column fx ceiling-p threshold-p maximize-p link-p)
            (right-column fx look-p mode-p routing-p))
          (fx-param-grid params fx))))))
