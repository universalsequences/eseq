;; Scene-scoped Macro module panel capture fixture: 4 knobs with Macro 1
;; mapped to Space Echo intensity across two tracks and the inline mapping
;; drawer open for visual inspection.
(capture-project
  (track :empty :name "Track 1" :audio-fx ("Space Echo"))
  (track :empty :name "Track 2" :audio-fx ("Space Echo")))

(import alez.macros.kind)
(host-command "instance-create" (dict :kind "alez/macros:macros"))

(def capture-after-sync ()
  (do
    (host-command "macro-rename" (dict :id 1 :name "Delay FB"))
    (host-command "macro-set-value" (dict :id 1 :value 0.62))
    (host-command "macro-map-param"
      (dict :id 1 :track 0 :kind "effect" :slot-idx 0 :effect "Space Echo" :param-idx 2 :param "intensity"))
    (host-command "macro-map-param"
      (dict :id 1 :track 1 :kind "effect" :slot-idx 0 :effect "Space Echo" :param-idx 2 :param "intensity"))
    (eseq.macro-state/arm-macro-inline! 1)))
