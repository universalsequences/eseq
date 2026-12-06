;; Utility built-in FX panel.
;;
;; Ableton's Utility laid out the same way: the phase and mute switches in
;; a column on the left, then Gain and Trim (level), then Pan and Width
;; (image). The four knobs take the mods tab's modulation lanes.

(module eseq.effects.builtin.utility)

(import eseq.effects.builtin.dynamics :as dyn)
(import eseq.effects.builtin.roar :as roar)
(import eseq.effects.builtin.filter-core :refer (builtin-fx-param))
(import eseq.effects.param-grid :refer (fx-param-grid))

(export panel)

(def section (title &rest body)
  (box :padding 0.36 :background-color :fx-inner-panel-bg :corner-radius 7
    (v-stack :gap 0.3 :align :center
      (label title :font-size 8.5 :color :dim :bg :transparent :h-align :center)
      (apply h-stack :gap 0.3 :align :start body))))

(def panel (fx)
  (let ((params (get fx :params)))
    (let ((gain-p (builtin-fx-param params "gain"))
          (trim-p (builtin-fx-param params "trim"))
          (pan-p (builtin-fx-param params "pan"))
          (width-p (builtin-fx-param params "width"))
          (inv-l-p (builtin-fx-param params "invert L"))
          (inv-r-p (builtin-fx-param params "invert R"))
          (mute-p (builtin-fx-param params "mute")))
      (if (and gain-p trim-p pan-p width-p inv-l-p inv-r-p mute-p)
        (h-stack :gap 0.35 :align :start
          (section "Phase"
            (v-stack :gap 0.3 :align :center
              (h-stack :gap 0.2
                (roar/parameter-toggle fx inv-l-p "Ø L" 2.6)
                (roar/parameter-toggle fx inv-r-p "Ø R" 2.6))
              (roar/parameter-toggle fx mute-p "Mute" 5.4)))
          (section "Level"
            (dyn/number-knob fx "gain" gain-p 1)
            (dyn/number-knob fx "trim" trim-p 1))
          (section "Image"
            (dyn/number-knob fx "pan" pan-p 2)
            (dyn/percent-knob fx "width" width-p)))
        (fx-param-grid params fx)))))
