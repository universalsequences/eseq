;; Pre-instrument Sequencer Devices chained ahead of a Layer Rack.
;; Shows Ratchet in parameter-knob view + compact route summary, alongside
;; Lorenz Chaos in full I/O Routes view, flush-left of the Rack card.
(capture-project
  (track :layer-rack
    :name "Autechre Rig"
    :samples ("../../../../content/impulses/lexicon-300-rich-plate.wav")
    :sequencers ("Sequencers/Ratchet" "Sequencers/Lorenz Chaos")
    :rack-slot-audio-fx ("OTT"))
  (rack-slot-macro 0 0 0 gain 0.5 1.5))

(def capture-after-sync ()
  (let ((t (eseq.effects.devices/track-at 0)))
    ;; Open the second sequencer card's Routes (IO) view so both views are
    ;; inspected side-by-side in one capture.
    (when (> (len t.sequencers) 1)
      (eseq.effects.sequencer-panel/toggle-sequencer-routes!
        (get (nth t.sequencers 1) :id)))))
