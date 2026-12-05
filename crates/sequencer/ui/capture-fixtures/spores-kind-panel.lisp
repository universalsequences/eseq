;; The Spores tab (alez/spores, docs/spores-spec.md §8.1): the orb over three
;; stem cards. Capture with --buffer "*spores · spores 1*".
(capture-project)
(import alez.spores.kind)
(host-command "instance-create" (dict :kind "alez/spores:spores"))
(def capture-after-sync ()
  (let ((s (instance-ref 1)))
    (do (set! s.orb-x -0.12) (set! s.orb-y 0.1))))
