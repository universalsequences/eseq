(def rb303-accent () (eseq.effects.custom-ui-lego/ui-accent-blue))

(def rb303-filter-block ()
  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "FILTER" (rb303-accent) 0
    (h-stack :gap 0.32 :align :start
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "cutoff" "cutoff" 4.8 (rb303-accent) 0)
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "resonance" "reso" 4.8 (rb303-accent) 0)
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "env_mod" "env mod" 4.8 (rb303-accent) 0))))

(def rb303-out-block ()
  (eseq.effects.custom-ui-lego/ui-readout-block-small-s "OUT" (rb303-accent) 0
    (h-stack :gap 0.30 :align :start
      (eseq.effects.custom-ui-lego/ui-lego-base-note 4.2 (rb303-accent))
      (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "tune" "tune" 4.2 0 "st" (rb303-accent))
      (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "level" "level" 4.2 2 false (rb303-accent))
      (eseq.effects.custom-ui-lego/ui-lego-num-s 0 "accent_thresh" "acc vel" 4.6 2 false (rb303-accent)))))

(def rb303-voice-block ()
  (eseq.effects.custom-ui-lego/ui-control-block-medium-s "VOICE" (rb303-accent) 0
    (h-stack :gap 0.32 :align :start
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "decay" "decay" 4.8 (rb303-accent) 0)
      (eseq.effects.custom-ui-lego/ui-lego-knob-s 0 "accent" "accent" 4.8 (rb303-accent) 0)
      (eseq.effects.custom-ui-lego/ui-lego-option-s 0 "waveform" "wave" 5.6 '("saw" "square") (rb303-accent))
      (eseq.effects.custom-ui-lego/ui-lego-option-s 0 "model" "sound" 6.0 '("2.0" "vintage") (rb303-accent)))))

(defsynth-ui
  (h-stack :width :fill :gap 0.35 :align :stretch
    (eseq.effects.custom-ui-lego/ui-lego-column-2
      (rb303-filter-block)
      (rb303-out-block))
    (eseq.effects.custom-ui-lego/ui-lego-column-full
      (rb303-voice-block))))
