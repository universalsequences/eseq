(def pk909-accent () (eseq.effects.custom-ui-lego/ui-accent-blue))

(def pk909-drum-block ()
  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "PLAITS 909" (pk909-accent) 0
    (h-stack :gap 0.32 :align :start
      (eseq.effects.custom-ui-lego/ui-lego-option-s 0 "drum" "drum" 5.6 '("kick" "snare" "hat") (pk909-accent))
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "tone" "tone" 4.8 (pk909-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "decay" "decay" 4.8 (pk909-accent) 2)
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "character" "char" 4.8 (pk909-accent) 2))))

(def pk909-out-block ()
  (eseq.effects.custom-ui-lego/ui-readout-block-small-s "OUT" (pk909-accent) 0
    (h-stack :gap 0.30 :align :start
      (eseq.effects.custom-ui-lego/ui-lego-base-note 4.2 (pk909-accent))
      (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "tune" "tune" 4.6 1 "st" (pk909-accent))
      (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "level_db" "level" 4.8 1 "dB" (pk909-accent)))))

(defsynth-ui
  (h-stack :width :fill :gap 0.35 :align :stretch
    (eseq.effects.custom-ui-lego/ui-lego-column-2
      (pk909-drum-block)
      (pk909-out-block))))
