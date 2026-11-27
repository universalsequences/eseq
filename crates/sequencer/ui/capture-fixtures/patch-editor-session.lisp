;; The patch editor open on a saved instrument, in its own tab with the
;; macros as the sidebar (the views rail on). `enter-edit-instrument` opens
;; the editor as a session presents it: the real patch on the canvas, the
;; toolbar (name, Instrument | Free, Patch | Code, Save) over the macro sidebar.
;;
;;   cargo run -q -p sequencer --bin metal_seq -- capture \
;;     --script crates/sequencer/ui/capture-fixtures/patch-editor-session.lisp \
;;     --buffer '*patch-macros*' --all-panels --track 0 \
;;     --width 2600 --height 1500 --window-chrome 2.2,6 --out /tmp/patch-editor.png
(capture-project (track :instrument "factory/digidrift" :name "Drift"))
(def capture-after-sync ()
  (do
    (setopt eseq.seq-layout/views-rail true)
    (host-command "enter-edit-instrument" (dict :name "factory/digidrift"))))
