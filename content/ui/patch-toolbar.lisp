;; ui/patch-toolbar.lisp — The patch editor's toolbar (*patch-toolbar*).
;;
;; One fixed row over the patch canvas (docs/patcher-workspace-spec.md §3):
;; the instrument's name, its release, Instrument | Free, compile status, the
;; Patch | Code surface switch, and Save / Save as… / Done. It replaces the
;; Finalize / Save / Fork stack the editor used to put in *samples*, which a
;; panel toggle could hide. Saving and leaving are separate: Save writes and
;; stays, Done goes back to the sequencer (asking first when there are unsaved
;; changes).
;;
;; The editor state is the host's `editor` kind; the toolbar's own state is the
;; `patch-toolbar` singleton below. What Save and Done have to ask (a draft's
;; name, what to do with unsaved changes) is asked in the command palette, as
;; a project's Save does (ui/file-dialogs.lisp): no modal.
;;
;; MODULE NOTE (spec §10, S3b): this file is a RENDER ROOT — it registers the
;; *patch-toolbar* effect-buffer at top level. NEVER import it from a library
;; file.
(module eseq.patch-toolbar)
(import eseq.kinds :refer (editor))
(import eseq.view-kit :refer (open-menu! menu-of hairline))

(export patch-toolbar
        show-generated-c
        show-generated-dgenlisp
        status-row
        save!
        save-as!
        sidebar-header
        settings-panel
        commit-name!
        done!)

(def-kind patch-toolbar
  :key ()
  :state (;; The session (buffer and mode, see session-key) last seen.
          (buffer "")
          ;; Save as… forks into a draft session; its name is asked once
          ;; that session is up.
          (name-after-fork false)))

;; The release badge's menu.
(def-kind release-menu
  :key ()
  :state ((open false)
          (at :point :default nil)))

(def draft? ()
  (or (= editor.mode "new-instrument") (= editor.mode "new-effect")))

(def editing-existing? ()
  (or (= editor.mode "edit-instrument") (= editor.mode "edit-effect")))

(def instrument? ()
  (or (= editor.mode "new-instrument") (= editor.mode "edit-instrument")))

;; A factory or package instrument / effect: Save forks it rather than
;; writing it (a dev run may still write factory content, on request).
(def forks-on-save? ()
  (and (editing-existing?)
       (or (= editor.save-access "read-only")
           (= editor.save-access "dev-factory"))))

(def macro-action? ()
  (or (= editor.active-macro-action "save-to-library")
      (= editor.active-macro-action "fork")))

(def busy? ()
  (or editor.canceling
      (= editor.error "Preview compiling...")))

;; A session is its buffer AND its mode. Every draft patch buffer is named
;; `*instrument-patcher:new-instrument*`, and a draft saved in place keeps that
;; buffer as it turns into an edit, so Save as… on it forks into a draft with
;; the very same buffer name: keyed on the buffer alone, the fork looked like
;; the same session and its name was never asked.
(def session-key ()
  (str editor.buffer "|" editor.mode))

;; A different session opened. Mode and buffer may land in separate updates,
;; each a session change: the name a fork is waiting to ask is asked on the
;; one that makes the session a draft.
(def sync-session! ()
  (if (= patch-toolbar.buffer (session-key))
    nil
    (do
      (set! patch-toolbar.buffer (session-key))
      (if (and (draft?) patch-toolbar.name-after-fork)
        (do
          (set! patch-toolbar.name-after-fork false)
          (open-naming! false))
        nil))))

;; ── Actions ──

(def save! ()
  :doc "Save the patch being edited, staying in the editor. A draft asks for its name first; a saved patch saves at once and a toast says what it did; a factory or package one forks, asking the new name."
  (if (macro-action?)
    (host-command "save-active-editor-macro" (dict))
    (if (draft?)
      (open-naming! false)
      (if (forks-on-save?)
        (save-as!)
        (host-command "editor-save" (dict))))))

(def save-to-factory! ()
  :doc "Dev runs only: write the factory instrument or effect being edited in place, in the checkout's content/."
  (host-command "editor-save" (dict :to-factory true)))

;; A draft's name, asked in the command palette: type it, Enter (or the Save
;; row) saves; Esc leaves the draft unsaved. `done` also leaves the editor.
(def open-naming! (done)
  (palette-prompt (if (instrument?) "Save Instrument" "Save Effect")
    :placeholder (if (instrument?) "Instrument name" "Effect name")
    :submit-label (if done "Save & Close" "Save")
    ;; No name: ask again.
    :on-submit (lambda (text)
                 (if (= text "") (open-naming! done) (commit-name! text done)))))

(def commit-name! (name done)
  :doc "Save the draft under `name`; `done` also leaves the editor."
  (if (= name "")
    nil
    (host-command "editor-save" (dict :name name :done done))))

(def save-as! ()
  :doc "Save the patch being edited as a new instrument or effect, asking its name."
  ;; A draft has no saved copy to fork (the host's editor-save-as is a
  ;; no-op on one), so its Save as… is its first Save: ask the name now.
  (if (draft?)
    (open-naming! false)
    (do
      (set! patch-toolbar.name-after-fork true)
      (host-command "editor-save-as" (dict)))))

;; Done with unsaved changes asks in the command palette, the modal's three
;; buttons as its rows: Save & Close on top (Enter), Discard Changes and
;; Keep Editing under it. A draft's name is typed in the same field.
(def open-unsaved-prompt! ()
  (palette-prompt "Unsaved Changes"
    :placeholder (if (draft?)
                   (if (instrument?) "Instrument name" "Effect name")
                   "Save changes before closing?")
    :submit-label "Save & Close"
    :on-submit (lambda (text) (save-and-done! text))
    :actions (list (dict :label "Discard Changes" :on-select (lambda () (discard!)))
                   (dict :label "Keep Editing" :on-select (lambda () nil)))))

(def done! ()
  :doc "Leave the patch editor, asking first when there are unsaved changes."
  (if editor.dirty
    (open-unsaved-prompt!)
    (host-command "editor-done" (dict))))

(def discard! ()
  (host-command "cancel-editor" (dict)))

;; `name` is what was typed in the unsaved-changes prompt: a draft saves
;; under it (asking, when it is empty); a saved patch has its name already.
(def save-and-done! (name)
  (if (draft?)
    (if (= name "") (open-naming! true) (commit-name! name true))
    (host-command "editor-save" (dict :done true))))

;; ── Pieces ──

(defwidget compile-spinner
  ;; Sized to sit inside `status-row`'s 1.35-row height — the
  ;; row does not clip, so an oversized spinner paints over its neighbours.
  ;; The dot row spans x = -0.72..0.72 in local space, so keep the box wider
  ;; than it is tall or the outer dots run off the edges.
  :width 3.0 :height 1.25
  :animates true
  :shader
  (let ((phase (* itime 5.4))
        (p0 (+ 0.45 (* 0.55 (sin phase))))
        (p1 (+ 0.45 (* 0.55 (sin (- phase 0.75)))))
        (p2 (+ 0.45 (* 0.55 (sin (- phase 1.5)))))
        (p3 (+ 0.45 (* 0.55 (sin (- phase 2.25)))))
        (p4 (+ 0.45 (* 0.55 (sin (- phase 3.0)))))
        (r0 (+ 0.17 (* 0.12 p0)))
        (r1 (+ 0.17 (* 0.12 p1)))
        (r2 (+ 0.17 (* 0.12 p2)))
        (r3 (+ 0.17 (* 0.12 p3)))
        (r4 (+ 0.17 (* 0.12 p4))))
    (sdf/layer
      (sdf/fill (sdf/translate -0.72 0 (sdf/circle r0))
        (material :color (rgba 0.22 0.52 1.0 (+ 0.35 (* 0.65 p0)))))
      (sdf/fill (sdf/translate -0.36 0 (sdf/circle r1))
        (material :color (rgba 0.22 0.52 1.0 (+ 0.35 (* 0.65 p1)))))
      (sdf/fill (sdf/translate 0 0 (sdf/circle r2))
        (material :color (rgba 0.22 0.52 1.0 (+ 0.35 (* 0.65 p2)))))
      (sdf/fill (sdf/translate 0.36 0 (sdf/circle r3))
        (material :color (rgba 0.22 0.52 1.0 (+ 0.35 (* 0.65 p3)))))
      (sdf/fill (sdf/translate 0.72 0 (sdf/circle r4))
        (material :color (rgba 0.22 0.52 1.0 (+ 0.35 (* 0.65 p4))))))))

(def status-row (text color)
  ;; :center, not :baseline — the spinner is a bare SDF with no text baseline
  ;; to align against.
  (h-stack :height 1.35 :gap 0.5 :align :center
    (compile-spinner :width 2.8 :height 1.15)
    (label text
      :font-size 9
      :color color
      :bg :transparent)))


(def separator ()
  (box :width 0.08 :height 1.4 :background-color :mixer-strip-border))

;; Centered on the row's buttons (a bare label sits on the text baseline).
(def toolbar-label (text &key (color :fg) (size 11))
  (label text :font-size size :color color :bg :transparent
    :height 1.4 :v-align :center))

(def segment (text on on-click)
  (button text
    :background-color (if on :mixer-strip-bg :transparent)
    :border-color :dim
    :border-width 1
    :corner-radius 24
    :height 1.3
    :font-size 10.5
    :on-click on-click
    :color (if on :fg :dim)))

;; Inside a macro view: back to the patch root (the breadcrumb's first
;; segment).
(def back-button ()
  (let ((open editor.open-macro))
    (if (= open "")
      (box :width 0 :height 0)
      (button "‹"
        :background-color :transparent
        :border-width 0
        :height 1.4
        :font-size 14
        :on-click |x y r| (patcher-breadcrumb-pop! 0)
        :color :fg))))

(def name-field ()
  (toolbar-label (header-name) :color (if (draft?) :dim :fg) :size 12.5))

;; v3 while a saved release is open; nothing for drafts and unversioned
;; instruments. It opens the release menu: every release with the tracks of
;; the open project playing it, and Restore for an older one (a new release
;; holding its files; offered while the patch is saved).
(def release-label (i)
  (let ((n (nth editor.releases i))
        (tracks (nth editor.release-tracks i)))
    (str "v" n
      (if (= n editor.release) "  (open)" "")
      (if (> tracks 0) (str "  ·  " tracks (if (= tracks 1) " track" " tracks")) ""))))

(def release-menu-items ()
  (map (lambda (i)
         (let ((n (nth editor.releases i)))
           (if (= n editor.release)
             (menu-item (release-label i) :key (str "release-" n) :disabled true)
             (menu-item (str "Restore " (release-label i))
               :key (str "release-" n)
               :disabled editor.dirty
               :on-select (lambda (e)
                            (do (set! release-menu.open false)
                                (host-command "editor-restore-release" (dict :release n))))))))
       (range 0 (len editor.releases))))

(def release-badge ()
  (if (> editor.release 0)
    (box :padding 0.2 :corner-radius 6 :background-color :mixer-control-bg
      :on-click (lambda (event) (open-menu! release-menu event))
      (toolbar-label (str "v" editor.release " ▾") :size 10 :color :dim))
    (box :width 0 :height 0)))

(def run-mode-toggle ()
  (if (instrument?)
    (h-stack :gap 0 :align :center
      (segment "Instrument" (= editor.run-mode "instrument")
        |x y r| (set! editor.run-mode "instrument"))
      (segment "Free" (= editor.run-mode "free_patch")
        |x y r| (set! editor.run-mode "free_patch")))
    (box :width 0 :height 0)))

(def status ()
  (if editor.canceling
    (status-row "Canceling…" :dim)
    (if (= editor.error "Preview compiling...")
      (status-row "Compiling…" :dim)
      (if (not (= editor.error ""))
        (label editor.error :font-size 10 :color :red :bg :transparent :max-width 40)
        (if editor.dirty
          (toolbar-label "• edited" :color :dim :size 10)
          (box :width 0 :height 0))))))

;; Patch | Code, for an existing instrument or effect (a draft has no source
;; file to eject to yet). Eval stays a code-surface key (C-c C-c) and button.
(def surface-toggle ()
  (if (editing-existing?)
    (h-stack :gap 0 :align :center
      (segment "Patch" (= editor.surface "patch")
        |x y r| (if (= editor.surface "patch") nil (host-command "promote-editor-to-patch" (dict))))
      (segment "Code" (= editor.surface "code")
        |x y r| (if (= editor.surface "code") nil (host-command "eject-editor-to-code" (dict)))))
    (box :width 0 :height 0)))

(def eval-button ()
  (if (= editor.surface "code")
    (button "Eval"
      :variant :secondary
      :height 1.4
      :font-size 10.5
      ;; :session: compile the code session, never a focused script buffer
      :on-click |x y r| (host-command "evaluate-editor-source" (dict :session true))
      :color :fg)
    (box :width 0 :height 0)))

(def action-button (text variant on-click)
  (button text
    :variant variant
    :height 1.5
    :font-size 11.5
    :on-click on-click
    :color (if (= variant :primary) :browser-primary-fg :fg)))

(def actions ()
  (if (busy?)
    (box :width 0 :height 0)
    (h-stack :gap 0.5 :align :center
      (action-button (if (macro-action?)
                       (if (= editor.active-macro-action "fork") "Fork Macro" "Save Macro to Library")
                       (if (forks-on-save?) "Fork…" "Save"))
        :primary |x y r| (save!))
      (if (and (editing-existing?) (not (macro-action?)))
        (if (forks-on-save?)
          (if (= editor.save-access "dev-factory")
            (action-button "Save to Factory" :secondary |x y r| (save-to-factory!))
            (box :width 0 :height 0))
          (action-button "Save as…" :secondary |x y r| (save-as!)))
        (box :width 0 :height 0))
      (action-button "Done" :secondary |x y r| (done!)))))

;; `root / dsp.lisp / <macro>`, each segment clickable to go back to it. The
;; canvas no longer draws its own (patcher-set-breadcrumb-overlay! below).
;; patcher-breadcrumb is not reactive: reading editor.open-macro re-renders
;; this when a macro view opens or closes.
(def breadcrumb ()
  (let ((open editor.open-macro)
        (segs (patcher-breadcrumb)))
    (h-stack :gap 0.1 :align :center
      (each (range 0 (len segs)) |i|
        (h-stack :gap 0.1 :align :center
          (if (> i 0) (toolbar-label "/" :color :dim :size 10.5) (box :width 0 :height 0))
          (button (nth segs i)
            :background-color :transparent
            :border-width 0
            :height 1.4
            :font-size 10.5
            :color (if (= i (- (len segs) 1)) :fg :dim)
            :on-click |x y r| (patcher-breadcrumb-pop! i)))))))

;; ── The sidebar's header and settings ──
;; With the views rail the patch tab has no toolbar row over the canvas: the
;; macro sidebar (ui/patch-macros.lisp) carries the toolbar instead, in two
;; places. `sidebar-header` is one line that shows whichever tab is up: the
;; patch's name, a dot while there are unsaved edits (the spinner while it
;; compiles), Save and Done; inside a macro view, a back button and the
;; breadcrumb instead. What is decided once and then left alone (the
;; run mode, the editing surface, the releases, Save as…) is the sidebar's
;; settings tab, `settings-panel`, at the foot of its column of tabs.

(def in-macro? () (not (= editor.open-macro "")))

;; Fixed row height shared by root (name + Save/Done) and macro (back button +
;; breadcrumb) header modes so entering or leaving a macro never shifts the
;; search bar or tree vertically.
(def sidebar-header-row-height 1.4)

;; Back out of a macro view to the patch (the breadcrumb's first segment).
(def header-back-button ()
  (button "‹"
    :background-color :mixer-control-bg
    :border-width 0
    :corner-radius 8
    :width 2.4
    :height 1.25
    :font-size 16
    :on-click |x y r| (patcher-breadcrumb-pop! 0)
    :color :fg))

;; Where the open macro view is: the patch's file (click: back to it), then
;; the macro, cut short when the rail is narrow. The toolbar's "root"
;; segment is left out: the back button is that.
(def header-breadcrumb ()
  (let ((segs (patcher-breadcrumb)))
    (h-stack :width 0 :flex 1 :height sidebar-header-row-height :gap 0.2 :align :center
      (when (> (len segs) 2)
        (button (nth segs 1)
          :background-color :transparent
          :border-width 0
          :height 1.25
          :font-size 10
          :color :dim
          :on-click |x y r| (patcher-breadcrumb-pop! 1)))
      (when (> (len segs) 2)
        (toolbar-label "/" :color :dim :size 10))
      (label editor.open-macro
        :width 0 :flex 1 :truncate true
        :font-size 11.5 :color :fg :bg :transparent
        :height sidebar-header-row-height :v-align :center))))

(def header-name ()
  (if (draft?)
    (if (instrument?) "untitled instrument" "untitled effect")
    (if (= editor.title "") editor.buffer editor.title)))

;; Compiling / canceling, else a dot while there are unsaved edits.
(def header-state ()
  (if editor.canceling
    (compile-spinner :width 2.8 :height 1.15)
    (if (= editor.error "Preview compiling...")
      (compile-spinner :width 2.8 :height 1.15)
      (if editor.dirty
        (box :width 0.7 :height 0.35 :corner-radius :pill :background-color '(rgba 0.96 0.65 0.14 1.0))
        (box :width 0 :height 0)))))

(def header-error? ()
  (and (not editor.canceling)
       (not (= editor.error ""))
       (not (= editor.error "Preview compiling..."))))

(def header-button (text variant on-click)
  (button text
    :variant variant
    :height 1.15
    :font-size 9.5
    :on-click on-click
    :color (if (= variant :primary) :browser-primary-fg :fg)))

(def sidebar-header ()
  (do
    (sync-session!)
    (v-stack :width :fill :gap 0
      (box :width :fill :height 0.45)
      ;; A stack ignores :padding-left, so the sides are spacer columns.
      (h-stack :width :fill :gap 0
        (box :width 1.1 :height 0)
        (v-stack :width 0 :flex 1 :gap 0.45
          (h-stack :width :fill :height sidebar-header-row-height :gap 0.6 :align :center
            ;; Inside a macro view the patch's name and its Save / Done
            ;; give way to a back button and the breadcrumb: a macro's own
            ;; actions (save to the library, fork) are the patcher's context
            ;; menu's (ui/patcher.lisp).
            (when (in-macro?) (header-back-button))
            (when (in-macro?) (header-breadcrumb))
            ;; The state leads the name (an editor tab's unsaved dot), so
            ;; a long name cannot push it out of sight.
            (when (not (in-macro?)) (header-state))
            ;; The name takes what the buttons leave, cut short with an
            ;; ellipsis when it is longer.
            (when (not (in-macro?))
              (label (header-name)
                :width 0 :flex 1 :truncate true
                :font-size 11.5 :color (if (draft?) :dim :fg) :bg :transparent
                :height sidebar-header-row-height :v-align :center))
            (when (and (not (in-macro?)) (not (busy?)))
              (header-button "Save" :primary |x y r| (save!)))
            (when (and (not (in-macro?)) (not (busy?)))
              (header-button "Done" :secondary |x y r| (done!))))
          ;; One line, cut short: the failing node carries the whole message
          ;; on the canvas. (A wrapping label here is measured at no width
          ;; and takes the sidebar's whole height.)
          (when (header-error?)
            (h-stack :width :fill :gap 0 :align :center
              (label editor.error
                :width 0 :flex 1 :truncate true
                :font-size 9.5 :color :red :bg :transparent))))
        (box :width 1.1 :height 0))
      (box :width :fill :height 0.45)
      (hairline))))

;; The mark on a setting's chosen option.
(defwidget option-check
  :width 1.7 :height 1.2
  :shader
  (let ((fg (rgba 0.04 0.52 1.0 1)))
    (sdf/layer
      (sdf/fill (- (sdf/line -0.5 0.02 -0.14 0.38) 0.15) fg)
      (sdf/fill (- (sdf/line -0.14 0.38 0.52 -0.4) 0.15) fg))))

;; One option of a setting: its name, and the mark while it is the one
;; chosen. The whole row is the target.
(def option-row (text on on-click)
  (box :width :fill :height 1.7 :corner-radius 6
    :hover-background-color :mixer-strip-bg
    :on-click on-click
    (h-stack :width :fill :height :fill :gap 0.5 :align :center
      (box :width 0.7 :height 0)
      (label text :width 0 :flex 1 :truncate true
        :font-size 11 :color (if on :fg :dim) :bg :transparent)
      (if on (option-check) (box :width 1.7 :height 1.2))
      (box :width 0.6 :height 0))))

;; A setting: its title over its options, one per row in an inset list.
(def settings-section (title &rest body)
  (v-stack :width :fill :gap 0.3
    (h-stack :width :fill :gap 0
      (box :width 0.7 :height 0)
      (toolbar-label title :color :dim :size 9.5))
    (box :width :fill :corner-radius 8 :background-color :mixer-control-bg :padding 0.15
      (apply v-stack (append (list :width :fill :gap 0.1) body)))))

(def settings-release-row (i)
  (let ((n (nth editor.releases i))
        (tracks (nth editor.release-tracks i)))
    (h-stack :width :fill :height 1.7 :gap 0.5 :align :center
      (box :width 0.7 :height 0)
      (toolbar-label (str "v" n (if (= n editor.release) " (open)" "")) :size 11)
      (when (> tracks 0)
        (toolbar-label (str tracks (if (= tracks 1) " track" " tracks")) :color :dim :size 10))
      (box :flex 1 :height 1)
      (when (not (= n editor.release))
        (button "Restore"
          :variant :secondary :height 1.3 :font-size 10
          :disabled editor.dirty
          :on-click |x y r| (host-command "editor-restore-release" (dict :release n))))
      (box :width 0.4 :height 0))))

;; The sidebar's settings tab: each setting a titled list of its options,
;; the chosen one marked.
(def settings-panel ()
  (box :width :fill :padding 0.5
    (v-stack :width :fill :gap 1.0
      (when (instrument?)
        (settings-section "Run mode"
          (option-row "Instrument" (= editor.run-mode "instrument")
            |x y r| (set! editor.run-mode "instrument"))
          (option-row "Free" (= editor.run-mode "free_patch")
            |x y r| (set! editor.run-mode "free_patch"))))
      (when (editing-existing?)
        (settings-section "Editing surface"
          (option-row "Patch" (= editor.surface "patch")
            |x y r| (if (= editor.surface "patch") nil (host-command "promote-editor-to-patch" (dict))))
          (option-row "Code" (= editor.surface "code")
            |x y r| (if (= editor.surface "code") nil (host-command "eject-editor-to-code" (dict))))))
      (when (and (editing-existing?) (= editor.surface "code")) (eval-button))
      (when (> (len editor.releases) 0)
        (apply settings-section
          (cons "Releases"
            (map settings-release-row (range 0 (len editor.releases))))))
      (when (and (editing-existing?) (not (macro-action?)))
        (button "Save as…"
          :variant :secondary :width :fill :height 1.3 :font-size 10
          :on-click |x y r| (save-as!))))))

(patcher-set-breadcrumb-overlay! false)

(set-buffer-mode-for "*patch-toolbar*" "eseq.sequencer-keys/sequencer-keys")
(effect-buffer "*patch-toolbar*"
  (do
    (sync-session!)
    ;; An h-stack root, not a box (a box lays out one child): the menu
    ;; rides beside the bar with zero footprint.
    (h-stack :width :fill :height :fill :gap 0
      (box :width :fill :height :fill :padding 0.3
        (h-stack :width :fill :height :fill :gap 0.7 :align :center
          (back-button)
          (name-field)
          (release-badge)
          (separator)
          (run-mode-toggle)
          (separator)
          (breadcrumb)
          (status)
          (box :flex 1 :height 1)
          (surface-toggle)
          (eval-button)
          (separator)
          (actions)))
      (subtree :key "patch-toolbar-release-menu"
        (apply menu-of release-menu (release-menu-items))))))

;; ── Generated code ──
;; What the open patch compiles to, each in a read-only pane beside the
;; canvas (beside the agent pane when that is up); run again to close it.
;; The DGenLisp follows the patch as it is edited, the C each good compile.
(def show-generated-dgenlisp ()
  :doc "Show the DGenLisp the open patch generates, read-only, in a side pane."
  :command "Show Generated DGenLisp"
  :group "View"
  (host-command "show-editor-generated-code" (dict :name "dgenlisp")))

(def show-generated-c ()
  :doc "Show the C the compiler generated for the open patch's DSP, read-only, in a side pane."
  :command "Show Generated C"
  :group "View"
  (host-command "show-editor-generated-code" (dict :name "c")))
