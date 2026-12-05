;; Spore Gate: the drive and step (amount, rate) and the gate's shape
;; (depth, duty, smoothing).

(defeffect-ui
  (h-stack :width :fill :gap 0.35 :align :stretch
    (eseq.effects.custom-ui-lego/ui-lego-column-2
      (eseq.effects.custom-ui-lego/ui-control-block-medium-s "GATE" (eseq.effects.custom-ui-lego/ui-accent-cyan) 0
        (h-stack :gap 0.32 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "amount" "amount" 4.8 (eseq.effects.custom-ui-lego/ui-accent-cyan) 2)
          (eseq.effects.custom-ui-lego/ui-lego-option-s 0 "rate" "rate" 5.6 '("auto" "1/4" "1/8T" "1/16") (eseq.effects.custom-ui-lego/ui-accent-blue))))
      (eseq.effects.custom-ui-lego/ui-control-block-medium-s "SHAPE" (eseq.effects.custom-ui-lego/ui-accent-orange) 0
        (h-stack :gap 0.32 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "depth" "depth" 4.8 (eseq.effects.custom-ui-lego/ui-accent-orange) 2)
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "duty" "duty" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 2)
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "smoothing" "smooth" 4.8 (eseq.effects.custom-ui-lego/ui-accent-violet) 1))))))
