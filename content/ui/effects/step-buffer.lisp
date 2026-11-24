;; *step* buffer root. Loaded by ui/main.lisp after sequencer helpers. The
;; body is eseq.effects.buffers/step-buffer-body, so a package can override it.

(effect-buffer "*step*"
  (eseq.effects.buffers/step-buffer-body))

(set-buffer-mode-for "*step*" "eseq.effects.buffers/seq-plock-panel-mode")

;; *step-strip*: the step params, variants and lock count as the footer of
;; *sequencer* and of every step view tabbed with it (epic eseq-10fh;
;; eseq.seq-step-tabs/seq-sync-step-strip-footers declares them). It sits
;; inside the sequencer's own tile, under the track rows, never scrolls with
;; them, and is one fixed row.
(effect-buffer "*step-strip*"
  (eseq.effects.buffers/step-strip-body))

(eseq.seq-step-tabs/seq-sync-step-strip-footers)
