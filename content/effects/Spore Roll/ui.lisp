;; Spore Roll: the drive (amount picks the repeat interval) and the repeat
;; (grid slice length, gate).

(defeffect-ui
  (h-stack :width :fill :gap 0.35 :align :stretch
    (eseq.effects.custom-ui-lego/ui-lego-column-full
      (eseq.effects.custom-ui-lego/ui-control-block-medium-s "ROLL" (eseq.effects.custom-ui-lego/ui-accent-cyan) 0
        (h-stack :gap 0.32 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "amount" "amount" 4.8 (eseq.effects.custom-ui-lego/ui-accent-cyan) 2)
          (eseq.effects.custom-ui-lego/ui-lego-option-s 0 "grid" "grid" 5.6 '("1/32" "1/16" "1/8") (eseq.effects.custom-ui-lego/ui-accent-blue))
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "gate" "gate" 4.8 (eseq.effects.custom-ui-lego/ui-accent-orange) 2))))))
