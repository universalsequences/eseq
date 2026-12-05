;; Spore Halftime: the time block (halftime, granular delay and its note
;; division) and the reverse block (reverse, its wet amount, the flanger
;; that stretches the reverb diffusion), plus the random amount. Tempo and
;; beat come from the transport and have no controls.

(defeffect-ui
  (h-stack :width :fill :gap 0.35 :align :stretch
    (eseq.effects.custom-ui-lego/ui-lego-column-2
      (eseq.effects.custom-ui-lego/ui-control-block-medium-s "TIME" (eseq.effects.custom-ui-lego/ui-accent-cyan) 0
        (h-stack :gap 0.32 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "halftime" "halftime" 4.8 (eseq.effects.custom-ui-lego/ui-accent-cyan) 2)
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "granular" "granular" 4.8 (eseq.effects.custom-ui-lego/ui-accent-blue) 2)
          (eseq.effects.custom-ui-lego/ui-lego-option-s 0 "delay_div" "grid" 5.6 '("8th" "triplet") (eseq.effects.custom-ui-lego/ui-accent-blue))))
      (eseq.effects.custom-ui-lego/ui-control-block-medium-s "REVERSE" (eseq.effects.custom-ui-lego/ui-accent-orange) 0
        (h-stack :gap 0.32 :align :start
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "reverse" "reverse" 4.8 (eseq.effects.custom-ui-lego/ui-accent-orange) 0)
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "reverse_wet" "wet" 4.8 (eseq.effects.custom-ui-lego/ui-accent-orange) 2)
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "flanger" "flanger" 4.8 (eseq.effects.custom-ui-lego/ui-accent-violet) 2)
          (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "random" "random" 4.8 (eseq.effects.custom-ui-lego/ui-accent-green) 2))))))
