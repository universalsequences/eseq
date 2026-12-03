(capture-project
  (track :sampler :name "Sampler"
    :audio-fx ("ConVerb")))

(def capture-after-sync ()
  (let ((t (eseq.effects.devices/track-at 0)))
    (if (and t t.devices)
      (each t.devices |dev|
        (if (= dev.name "ConVerb")
          (eseq.effects.builtin.converb/select-device-tab dev "warp")
          nil))
      nil)))
