(def pk909-accent () (eseq.effects.custom-ui-lego/ui-accent-blue))

;; Three macros and a model selector are the whole instrument, so the panel
;; spends its height on them: one full-height block, 1.5x dropdown, big knobs.
(def pk909-knob (name title)
  (eseq.effects.custom-ui-lego/ui-lego-knob-styled-s 0 name title 6.8 5.3 5.3
    (pk909-accent) 2 "linear" :widget-knob-track 13.5 12.0 :center))

(def pk909-drum-block ()
  (eseq.effects.custom-ui-lego/ui-control-panel-full-wide-s 0
    (v-stack :width :fill :height :fill :gap 0.55 :align :start
      (h-stack :gap 0.30 :align :center
        (eseq.effects.custom-ui-lego/ui-lego-option-sized-s 0 "drum" "drum" 8.6 1.17 12.0 11.0 '("kick" "snare" "hat") (pk909-accent))
        (pk909-knob "tone" "tone")
        (pk909-knob "decay" "decay")
        (pk909-knob "character" "char"))
      (h-stack :gap 0.30 :align :start
        (eseq.effects.custom-ui-lego/ui-lego-base-note 4.2 (pk909-accent))
        (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "tune" "tune" 4.6 1 "st" (pk909-accent))
        (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "level_db" "level" 4.8 1 "dB" (pk909-accent))))))

(defsynth-ui
  (h-stack :width :fill :gap 0.35 :align :stretch
    (eseq.effects.custom-ui-lego/ui-lego-column-wide-full
      (pk909-drum-block))))
