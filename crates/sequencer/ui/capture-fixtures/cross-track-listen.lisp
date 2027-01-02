;; Listening lanes (docs/manual/process-lanes.md, "Listening to another
;; track"): track 0 grabs the notes Bass PLAYS on every step, with its trk lane
;; switching the source to Control for the third beat, and a listen lane wired
;; into an accumulator. Control is muted and still heard.
(capture-project
  (track :instrument "factory:Synths/Digi Drift" :name "Lead" :steps (0 2 4 6 8 10 12 14))
  (track :instrument "factory:Synths/Digi Drift" :name "Bass" :steps ((0 0) (4 5) (8 7) (12 3)))
  (track :instrument "factory:Synths/Digi Drift" :name "Control" :steps ((0 12) (8 10))))

(def cross-track-listen-attach
  (processes :track 0
    (lane-grab :grab (lane 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1 1)
               :trk (lane 0 0 0 0 0 0 0 0 3 3 3 3 0 0 0 0)
               :source 1)
    (lane-listen :source 1 :value 1
                 :connect '((wire (process-inlet :lane-acc :amount))))
    (lane-acc)))

(def capture-after-sync ()
  (do
    (eseq.sequencer/set-track-expanded (eseq.kinds/track 0) true)
    (eseq.sequencer/set-track-param-mode (eseq.kinds/track 0)
      (+ eseq.seqv-track-params/seqv-process-lane-mode-offset 18))
    (eseq.sequencer/lane-patch-show true)))
