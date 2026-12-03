;; Pre-instrument Sequencer Devices chained ahead of a Layer Rack.
;; Shows Logistic Map's custom `defsequencer-ui` (with live SDF bifurcation
;; visualizer), Gravity Bounce's tight auto-sized default knob grid, and
;; Lorenz Chaos in the Settings + I/O view, flush-left of the Rack card.
(capture-project
  (track :layer-rack
    :name "Autechre Rig"
    :samples ("../../../../content/impulses/lexicon-300-rich-plate.wav")
    :sequencers ("Sequencers/Bit Shift/" "Sequencers/Gravity Bounce/" "Sequencers/Turing Shift/")
    :rack-slot-audio-fx ("OTT"))
  (rack-slot-macro 0 0 0 gain 0.5 1.5))

(def capture-after-sync ()
  (let ((t (eseq.effects.devices/track-at 0)))
    (eseq.effects.state/rack-panel-open-seq-for-track-id (str t.tid) true)
    ;; Open the third sequencer card's Settings + I/O view so custom UI,
    ;; default UI, and Settings/IO are inspected side-by-side in one capture.
    (when (> (len t.sequencers) 2)
      (eseq.effects.sequencer-panel/toggle-sequencer-settings!
        (get (nth t.sequencers 2) :id)))))
