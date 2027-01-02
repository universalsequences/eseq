;; ui/modals.lisp -- Global window-level modal overlay buffer (`*modals*`).
;;
;; Mounted via `(set-overlay-buffer "*modals*")` from `eseq.seq-layout`.
;; Every application-wide modal lives here once instead of being duplicated
;; inside *sequencer* and *arrangement*, so modals (unsaved-quit prompt,
;; settings, customize, file dialogs, export, sample import, resample,
;; retrospective, chop-to-pads, sample region, factory promote, sound palette)
;; render and receive input regardless of which buffers, panels, or view tabs
;; are currently visible.

(module eseq.modals)

(import eseq.export-song)
(import eseq.file-dialogs)
(import eseq.sample-import)
(import eseq.retrospective)
(import eseq.resample)
(import eseq.sample-region)
(import eseq.chop-to-pads)
(import eseq.factory-promote)
(import eseq.sound-palette)
(import eseq.library-move)

(export modals-body)

(def modals-body ()
  (v-stack :key "global-modals-root" :width 0 :height 0 :bg :transparent
    (subtree :key "global-export-song"
      (eseq.export-song/panel))
    (subtree :key "global-file-dialogs"
      (eseq.file-dialogs/panel))
    (subtree :key "global-sample-import"
      (eseq.sample-import/panel))
    (subtree :key "global-retrospective"
      (eseq.retrospective/panel))
    (subtree :key "global-resample"
      (eseq.resample/panel))
    (subtree :key "global-sample-region"
      (eseq.sample-region/panel))
    (subtree :key "global-chop-to-pads"
      (eseq.chop-to-pads/panel))
    (subtree :key "global-sample-new-pack"
      (eseq.sample-region/new-pack-panel))
    (subtree :key "global-factory-promote"
      (eseq.factory-promote/panel))
    (subtree :key "global-sound-palette"
      (eseq.sound-palette/panel))
    (subtree :key "global-library-move"
      (eseq.library-move/panel))))

(effect-buffer "*modals*"
  (modals-body))
