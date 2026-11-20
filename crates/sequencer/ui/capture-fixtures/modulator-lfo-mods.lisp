;; The Modulator instrument in LFO mode with its mods tab open and slot 1
;; tracking the keyboard. Param indices follow track_modulator::descriptor():
;; 3 is "mode" (3 = lfo), 72 is "mod1_source" (9 = key).

(capture-project
  (track :modulator :name "Mod"))
(def capture-after-sync ()
  (do
    (host-command "set-instrument-param" (dict :param-idx 3 :value 3))
    (host-command "set-instrument-param" (dict :param-idx 72 :value 9))
    (eseq.effects.effect-panels/instrument-toggle-mods-view)))
