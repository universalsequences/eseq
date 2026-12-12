;; Loudness Meter and Band Analyzer built-in FX panels: utility inserts that
;; pass audio through and show what the mix measures there, with the same
;; measurements the agent's mix tools report (loudness in LUFS, third-octave
;; levels, low-end width). Each is its display (the `mix-meter` widget, fed
;; live from the effect node) and the one or two controls beside it.

(module eseq.effects.builtin.mix-meters)

(import eseq.effects.param-controls :refer
  (fx-param-value-for
   fx-set-effect-value
   param-mod-wrapper
   param-plock-color-b
   param-plock-color-g
   param-plock-color-r
   param-plock-default))
(import eseq.effects.builtin.filter-core :refer (builtin-fx-param builtin-fx-param-subtree-key))
(import eseq.effects.param-grid :refer (fx-param-grid))

(export loudness-meter-ui band-analyzer-ui)

(def effect-source (fx)
  (if (get fx :bus-fx)
    (dict :kind :bus-effect :index (get fx :bus-idx) :slot (get fx :slot-idx))
    (dict :kind :track-effect :index (get fx :track-idx) :slot (get fx :slot-idx))))

(def meter-knob (fx label-text p decimals)
  (param-mod-wrapper fx p (builtin-fx-param-subtree-key fx p "mix-meters-mod")
    (knob-number :label label-text
      :value (eseq.effects.param-controls/fx-param-value-for fx p)
      :min (get p :min) :max (get p :max) :decimals decimals
      :unit (eseq.effects.param-controls/param-control-unit fx p)
      :font-size 9.5 :label-font-size 9.5
      :text-color :dim :label-color :dim
      :plock-active (eseq.effects.param-controls/param-plock-active-prop fx p)
      :plock-default (eseq.effects.param-controls/param-plock-default fx p)
      :plock-color-r (eseq.effects.param-controls/param-plock-color-r)
      :plock-color-g (eseq.effects.param-controls/param-plock-color-g)
      :plock-color-b (eseq.effects.param-controls/param-plock-color-b)
      :width 6.8 :height 3.2 :knob-size 2.0
      :track-color :dynamics-knob-track
      :on-change (lambda (v) (eseq.effects.param-controls/fx-set-effect-value fx p v)))))

;; Integrated loudness is everything since the meter started: Reset starts
;; it again (the effect restarts whenever the value changes).
(def reset-button (fx p)
  (button "Reset" :key (str "loudness-meter-reset-" (get fx :track-idx) "-" (get fx :slot-idx))
    :variant :ghost :height 1.4 :font-size 10
    :on-click |x y r|
      (eseq.effects.param-controls/fx-set-effect-value fx p
        (if (> (eseq.effects.param-controls/fx-param-value-for fx p) 0.5) 0 1))))

(def loudness-meter-ui (fx)
  (let ((params (get fx :params)))
    (let ((reset-p (builtin-fx-param params "reset"))
          (target-p (builtin-fx-param params "target")))
      (if (and reset-p target-p)
        (h-stack :gap 0.8 :align :center
          (mix-meter :mode :loudness :source (effect-source fx) :width 30 :height 6.4)
          (v-stack :gap 0.5 :align :center
            (meter-knob fx "target" target-p 1)
            (reset-button fx reset-p)))
        (eseq.effects.param-grid/fx-param-grid params fx)))))

(def band-analyzer-ui (fx)
  (let ((params (get fx :params)))
    (let ((time-p (builtin-fx-param params "time")))
      (if time-p
        (h-stack :gap 0.8 :align :center
          (mix-meter :mode :bands :source (effect-source fx) :width 46 :height 7.6)
          (meter-knob fx "time" time-p 1))
        (eseq.effects.param-grid/fx-param-grid params fx)))))
