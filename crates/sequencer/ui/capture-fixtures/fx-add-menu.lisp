;; FX strip quick-add popover fixture: opens the anchored FX insert menu from
;; the track's tall "+" strip so visual capture verifies both the strip and the
;; open popover.
(capture-project
  (track :sampler :name "Sampler"))

(def capture-after-sync ()
  (eseq.effects.add-fx-menu/open-for!
    (dict :chain "track" :track 0 :bus -1 :rack-slot -1)
    (dict :col 70 :row 0.5 :x 0 :y 0)))
