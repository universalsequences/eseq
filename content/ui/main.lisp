; Minimal Metal Sequencer - Step Grid UI
; C-p to toggle play/stop, Esc to clear step selection
;
; This file is the DISTRO ROOT (module spec §4/§7): it assembles the vanilla
; eseq UI out of entry modules and nothing else. Every module a module needs
; is now a declared `import` edge inside that module, so the manifest lists
; only the roots — files nothing imports because their top level *is* the
; side effect (they register effect-buffers, modes and keymaps).
;
; `load` survives for the three files whose evaluation is the point and which
; must therefore re-run every time: themes.lisp (loading a theme file IS
; applying the theme), effects.lisp (its own nested manifest) and
; effects/step-buffer.lisp (a headerless side-effect root).

(load "@/ui/themes.lisp")
(seq-theme-mac-osx-dark)
(import eseq.materials)
(import eseq.widgets)
(import eseq.seq-core-state)
;; The host kinds (track, step, transport, …): loaded here so the host can
;; publish them; views still `(import eseq.kinds :refer (...))` what they use.
(import eseq.kinds)
;; Hardware MIDI mapping table + dispatch entry point (pure data, no UI).
(import eseq.midi)

(import eseq.browser)
(import eseq.mixer)
;; The toolbar and inspector first: with the views rail their controls head
;; and foot the macro sidebar (eseq.patch-toolbar/sidebar-header and
;; eseq.patch-inspector/sidebar-panel, reached late-bound).
(import eseq.patch-toolbar)
(import eseq.patch-inspector)
(import eseq.patch-macros)
(load "@/ui/effects.lisp")
(import eseq.macros)
(import eseq.quantize)
(import eseq.piano-roll)
(import eseq.choose-model)
(import eseq.patch-learn)
(import eseq.packages)
(import eseq.patcher)
(import eseq.transport)
(import eseq.midi-midimix)
(import eseq.midi-fm1)
(import eseq.agent)
(import eseq.manual)
;; *shape-lab*: design a modal script's solids live (M-x Shape Lab).
(import eseq.modal.shape-lab)
(import eseq.theme-editor)
(import eseq.agent-pane)
;; The chrome around every kind instance's view: a project-owned
;; sequencer's bank-scoped power toggle (docs/rig-spec.md §10).
(import eseq.instance-frame)

;; Deliberately command-only for now: Patch Learn has no button in the patch
;; editor. Invoke this while the instrument patcher buffer is active.
(def open-learn-patch ()
  (host-command "open-learn-patch"
    (dict :patcher-buffer (current-buffer-name))))

;; Promote to factory (dev checkouts): copy the current track as a Sound, its
;; drum rack as a kit, or its current preset into content/ so it ships.
;; Non-factory dependencies are listed in the modal and skipped.
(def promote-sound-to-factory ()
  (host-command "factory-promote-open" (dict :kind "sound")))
(def promote-kit-to-factory ()
  (host-command "factory-promote-open" (dict :kind "kit")))
(def promote-preset-to-factory ()
  (host-command "factory-promote-open" (dict :kind "preset")))

(def seq-clear-ui-selection ()
  (do
    (eseq.effects.param-controls/plock-map-clear!)
    (seq-clear-selection)))

;; Ctrl+P used to toggle play here, which shadowed the arrangement's
;; platform-primary "place" chord on Linux (Cmd+P / Ctrl+P). Space toggles
;; play; the chord now belongs to the arrangement mode alone.
(bind-key "ESC" "seq-clear-ui-selection")

;; Code editor: compile + hot-swap the current dsp code buffer. The host
;; command no-ops unless a code edit session is active.
(def seq-eval-editor-code ()
  (host-command "evaluate-editor-source" (dict)))
(bind-key "C-c C-c" "seq-eval-editor-code")

;; Library anchors: nothing imports these, but each one imports the layer
;; below it, so they are what pulls in seq-layout and friends.
;; (seq-script-picker's read of eseq.seq-step-tabs `defstate`s is now its own
;; declared import.) step-grid-interactions / seqv-track-params /
;; seq-grid-mode used to ride in on ui/bus-grid.lisp; that file is gone with
;; the bus gate step sequencer, so they are anchored directly here.
(import eseq.sequencer-keys)
(import eseq.seq-script-picker)
(import eseq.seq-macro-mapping-hooks)
(import eseq.step-grid-interactions)
;; Cmd/Ctrl+A selects the visible surface's items; `.` toggles recording.
;; Bound here, not in the library, so importing it binds nothing.
(bind-key "C-a" "eseq.step-grid-interactions/seq-global-select-all")
(bind-key "." "eseq.step-grid-interactions/seq-global-toggle-record")
(import eseq.seqv-track-params)
(import eseq.seq-grid-mode)
;; The views rail and Cmd+T views (experiment; off by default, see
;; eseq.seq-layout/views-rail).
(import eseq.views)

(import eseq.sequencer)
(import eseq.arrangement)
(import eseq.detail-bar)
(import eseq.modals)
(load "@/ui/effects/step-buffer.lisp")

;; The browser's Packages tab lists the views' panels. Neither module imports the
;; other, so they meet here, once both are loaded. The lambdas look the views
;; functions up when called, so reloading views.lisp alone reaches the browser.
(let ((b eseq.browser/browser-view))
  (set! b.packages-panels
    (dict :count (lambda (search) (eseq.views/panel-tray-count search))
          :render (lambda (search) (eseq.views/panel-tray-rows search)))))

; Startup layout is applied by Rust after this file loads. Keep this file free of
; top-level layout side effects so hot reload and buffer re-evaluation do not
; replace the active editor layout.
