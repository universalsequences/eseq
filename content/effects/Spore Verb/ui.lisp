;; Spore Verb: the space block (size, flanger) and the tail block
;; (feedback, damping, mix).

(defeffect-ui
  (h-stack :width :fill :gap 0.35 :align :stretch
    (eseq.effects.custom-ui-lego/ui-lego-column-2
      (eseq.effects.custom-ui-lego/ui-control-block-medium-s "SPACE" (eseq.effects.custom-ui-lego/ui-accent-cyan) 0
        (h-stack :gap 0.32 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "size" "size" 4.8 (eseq.effects.custom-ui-lego/ui-accent-cyan) 2)
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "flanger" "flanger" 4.8 (eseq.effects.custom-ui-lego/ui-accent-violet) 2)))
      (eseq.effects.custom-ui-lego/ui-control-block-medium-s "TAIL" (eseq.effects.custom-ui-lego/ui-accent-orange) 0
        (h-stack :gap 0.32 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "feedback" "feedback" 4.8 (eseq.effects.custom-ui-lego/ui-accent-orange) 2)
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "damping" "damping" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 2)
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "mix" "mix" 4.8 (eseq.effects.custom-ui-lego/ui-accent-blue) 2))))))
