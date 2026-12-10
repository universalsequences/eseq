;; Panel hide/toggle commands, piano-roll open/close, main-view switching, and their keybindings.
;; Extracted from ui/main.lisp (module-system spec slice S2), converted in S3b.
;;
;; This is a command hub: nearly every def here is reached by its FLAT spelling
;; from outside — production Rust (`src/ui/input.rs`, `src/ui/edit_sessions.rs`)
;; invokes them by name, M-x users type them, and several callers are
;; modules that cannot import this one (see below). It therefore converts with
;; NO renames and a full set of *identity* compat aliases (the seq-core-state /
;; custom-ui-lego precedent): an unconverted caller matches the alias key flat,
;; and a converted module's bare reference qualifies against itself, misses, and
;; lands on the same alias by base name. Every aliased name is a function, so
;; hazard (m) cannot bite (function slots are written once, by their `def`).
;;
;; No imports of the views it serves (only eseq.seq-core-state and the
;; kinds), deliberately, for two independent reasons:
;;
;;  (1) HAZARD (n). `metal_seq_fx_lisp_lays_out_inline_custom_instrument_mod_selector`
;;      (src/ui/state_values/tests.rs) `read_to_string`s THIS FILE and evals only
;;      the slice running from the seq-show-fx-lower-panel def down to the Tab
;;      bind-key line, into a VM that never loads ui/*.lisp. (Its slicer is a
;;      plain `str::find` on those two literals, so do NOT spell either of them
;;      verbatim in this comment — the first match wins and the slice becomes
;;      garbage. That is why they are described rather than quoted here.)
;;      Any `alias/name` spelling inside that slice
;;      is a hard compile error, and a dotted `eseq.foo/name` spelling would
;;      `warn_once` — and that test panics on a leftover status message. So the
;;      slice's bodies stay byte-identical, and for consistency the whole file
;;      keeps its bare cross-file references.
;;  (2) Import cycle. ui/seq-layout.lisp (eseq.seq-layout) loads BEFORE this file
;;      and calls seq-hide-samples-sidebar / seq-hide-mixer-panel /
;;      seq-hide-fx-panel / seq-hide-patch-macros-panel / seq-current-step-buffer;
;;      ui/effects/param-controls.lisp (imported by seq-layout) calls
;;      seq-show-fx-lower-panel. Importing seq-layout here and teaching it to
;;      import this module back would be a cycle. The identity aliases below are
;;      what those already-converted modules resolve through.
;;
;; The cross-file names this file reads are all safe bare:
;;  - samples-sidebar-visible / mixer-panel-visible / lower-panel-visible /
;;    patch-macros-panel-visible / selected-bus are `defstate`s owned by
;;    eseq.seq-core-state; step-panel-buffer, remembered-step-panel-buffer,
;;    lower-panel-buffer, piano-roll-placement, seq-main-view and seq-layout-mode
;;    are `defstate`s in ui/seq-step-tabs.lisp (eseq.seq-step-tabs). `defstate`
;;    resolves through `state_bindings` on the flat key, so both reads and the
;;    `set!`s below are hazard (j)/(m) immune. There is not one outbound write to
;;    a plain mutable `def` in this file.
;;  - seq-apply-fx-layout / seq-apply-piano-roll-layout / seq-refresh-current-layout
;;    are eseq.seq-layout compat-alias keys; seqv-toggle-current-track-expanded is
;;    an eseq.sequencer key (UI root — never import); instrument-toggle-mods-view
;;    is an eseq.effects.effect-panels key; seq-toggle-sound-palette is an
;;    eseq.sound-palette key. All reachable bare via the base-name alias rung.
(module eseq.seq-panels)
;; Compile-time edge (spec §4): the shared defstate keyspace + compat
;; aliases must exist before this unit's readers compile.
(import eseq.seq-core-state)
;; The editor's mode (eseq.kinds: no import edge back).
(import eseq.kinds :refer (editor))

(export seq-hide-samples-sidebar
        seq-hide-sequencer-panel
        seq-show-sequencer-panel
        seq-hide-mixer-panel
        seq-show-mixer-panel
        seq-hide-fx-panel
        clip-editor-lower-visible?
        seq-hide-patcher-mixer-panel
        seq-hide-patcher-lower-panel
        seq-patcher-layout?
        seq-sidebar-toggle-on?
        seq-sequencer-toggle-on?
        seq-mixer-toggle-on?
        seq-lower-toggle-on?
        seq-hide-patch-macros-panel
        seq-toggle-patch-macros-panel
        seq-toggle-samples-sidebar
        seq-toggle-sequencer-panel
        seq-toggle-mixer-panel
        seq-toggle-fx-panel
        seq-restore-instrument-patcher-layout
        seq-current-step-buffer
        seq-close-piano-roll
        seq-open-piano-roll-bottom-for-track
        seq-open-arrangement-piano-roll-bottom-for-track
        seq-open-piano-roll-bottom
        seq-open-piano-roll-main
        seq-open-piano-roll-preferred
        seq-show-sequencer-main
        seq-open-arrangement
        seq-toggle-arrangement
        seq-toggle-current-track-expanded-main
        seq-toggle-piano-roll-main
        seq-toggle-piano-roll-placement
        seq-toggle-fx-piano-roll
        seq-toggle-main-or-piano-roll
        seq-show-fx-lower-panel
        seq-toggle-current-track-mods-view)

;; Identity aliases. Grouped by what forces each:
;;   [rust]     production Rust invokes/evals the flat name
;;   [key]      also a `bind-key` handler string — NOT itself a reason to alias:
;;              `Runtime::bind_key` calls `qualify_registration_name` exactly
;;              like `mode_bind_key` (runtime.rs:864), so a handler defined in
;;              THIS module qualifies to a slot this module owns and dispatch is
;;              an exact hit. Recorded only to say which chord reaches the name.
;;   [module]   an already-converted module calls it bare and cannot import us
;;   [vanilla]  a headerless lisp caller (ui/capture-fixtures/*.lisp)
;;   [m-x]      user-facing command; the flat spelling is the documented one
;; (seq-toggle-patch-macros-panel needs no alias: its only external reach was
;; the C-x m `bind-key`, which qualifies against this module — see [key] above.)

(def seq-hide-samples-sidebar ()
  (if eseq.seq-core-state/samples-sidebar-visible
    (do
      (set! eseq.seq-core-state/samples-sidebar-visible false)
      (eseq.seq-layout/refresh-current-layout))
    nil))

;; A flexible clip editor (`*piano-roll*`, which also hosts the audio clip
;; waveform editor) can occupy the whole workspace with both `*sequencer*`
;; and `*mixer*` hidden. Fixed-height `*fx*` (or no lower panel) requires at
;; least one upper panel above it.
(def clip-editor-lower-visible? ()
  (and eseq.seq-core-state/lower-panel-visible
       (= eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")))

(def seq-hide-sequencer-panel ()
  (if (and eseq.seq-core-state/sequencer-panel-visible
           (not (eseq.seq-step-tabs/seq-arrangement-view?)))
    (do
      (sync-step-panel-buffer-from-current-window)
      (set! eseq.seq-core-state/sequencer-panel-visible false)
      ;; Ensure at least one upper panel remains unless a flexible clip editor
      ;; is visible below and can take the full height.
      (when (and (not eseq.seq-core-state/mixer-panel-visible)
                 (not (clip-editor-lower-visible?)))
        (set! eseq.seq-core-state/mixer-panel-visible true))
      (eseq.seq-layout/refresh-current-layout))
    nil))

(def seq-show-sequencer-panel ()
  (if (not eseq.seq-core-state/sequencer-panel-visible)
    (do
      (set! eseq.seq-core-state/sequencer-panel-visible true)
      (eseq.seq-layout/refresh-current-layout))
    nil))

(def seq-hide-mixer-panel ()
  (if eseq.seq-core-state/mixer-panel-visible
    (do
      (sync-step-panel-buffer-from-current-window)
      (set! eseq.seq-core-state/mixer-panel-visible false)
      ;; Never hide both main panels at once in session view unless a flexible
      ;; clip editor is visible below and can take the full height.
      (when (and (not (eseq.seq-step-tabs/seq-arrangement-view?))
                 (not eseq.seq-core-state/sequencer-panel-visible)
                 (not (clip-editor-lower-visible?)))
        (set! eseq.seq-core-state/sequencer-panel-visible true))
      (eseq.seq-layout/refresh-current-layout))
    nil))

(def seq-show-mixer-panel ()
  (if (not eseq.seq-core-state/mixer-panel-visible)
    (do
      (set! eseq.seq-core-state/mixer-panel-visible true)
      (eseq.seq-layout/refresh-current-layout))
    nil))

(def seq-hide-fx-panel ()
  (if eseq.seq-core-state/lower-panel-visible
    (do
      (set! eseq.seq-core-state/lower-panel-visible false)
      (when (and (not (eseq.seq-step-tabs/seq-arrangement-view?))
                 (not eseq.seq-core-state/sequencer-panel-visible)
                 (not eseq.seq-core-state/mixer-panel-visible))
        (set! eseq.seq-core-state/sequencer-panel-visible true))
      (eseq.seq-layout/refresh-current-layout))
    nil))

(def seq-hide-patch-macros-panel ()
  (if eseq.seq-core-state/patch-macros-panel-visible
    (do
      (set! eseq.seq-core-state/patch-macros-panel-visible false)
      (eseq.seq-layout/refresh-current-layout))
    nil))

;; Bound to C-x m below: dragging the macro sidebar past the collapse threshold
;; calls `seq-hide-patch-macros-panel`, so without a discoverable toggle the
;; only way back is M-x.
(def seq-toggle-patch-macros-panel ()
  (do
    (set! eseq.seq-core-state/patch-macros-panel-visible (not eseq.seq-core-state/patch-macros-panel-visible))
    (eseq.seq-layout/refresh-current-layout)))

(bind-key "C-x m" "seq-toggle-patch-macros-panel")

;; Whether the patch editor is what the window shows: its layout, or with
;; the views rail its tab (on any other tab the toggles are the sequencer's).
(def seq-patcher-layout? ()
  (and (eseq.seq-layout/patcher-mode?)
       (or (not eseq.seq-layout/views-rail) (eseq.seq-layout/patch-view-showing?))))

(def seq-hide-patcher-mixer-panel ()
  (if eseq.seq-core-state/patcher-mixer-visible
    (do
      (set! eseq.seq-core-state/patcher-mixer-visible false)
      (eseq.seq-layout/refresh-patcher-layout))
    nil))

(def seq-hide-patcher-lower-panel ()
  (if eseq.seq-core-state/patcher-lower-visible
    (do
      (set! eseq.seq-core-state/patcher-lower-visible false)
      (eseq.seq-layout/refresh-patcher-layout))
    nil))

;; The transport's three panel toggles keep their positions but, while a
;; patcher layout is up, drive the patcher's own panels: the sidebar icon the
;; macro sidebar, the other two the bottom bar's mixer strip and instrument
;; panel (docs/patcher-workspace-spec.md §2.1). The `-on?` readers are what
;; the icons highlight from.
(def seq-sidebar-toggle-on? ()
  (if (seq-patcher-layout?)
    eseq.seq-core-state/patch-macros-panel-visible
    eseq.seq-core-state/samples-sidebar-visible))

(def seq-sequencer-toggle-on? ()
  (if (seq-patcher-layout?)
    true
    (or (eseq.seq-step-tabs/seq-arrangement-view?)
        eseq.seq-core-state/sequencer-panel-visible)))

(def seq-mixer-toggle-on? ()
  (if (seq-patcher-layout?)
    eseq.seq-core-state/patcher-mixer-visible
    eseq.seq-core-state/mixer-panel-visible))

(def seq-lower-toggle-on? ()
  (if (seq-patcher-layout?)
    eseq.seq-core-state/patcher-lower-visible
    eseq.seq-core-state/lower-panel-visible))

(def seq-toggle-samples-sidebar ()
  (if (seq-patcher-layout?)
    (seq-toggle-patch-macros-panel)
    (do
      (set! eseq.seq-core-state/samples-sidebar-visible (not eseq.seq-core-state/samples-sidebar-visible))
      (eseq.seq-layout/refresh-current-layout))))

(def seq-toggle-sequencer-panel ()
  (if (seq-patcher-layout?)
    nil
    (if (eseq.seq-step-tabs/seq-arrangement-view?)
      (seq-show-sequencer-main)
      (if eseq.seq-core-state/sequencer-panel-visible
        (seq-hide-sequencer-panel)
        (seq-show-sequencer-panel)))))

(def seq-toggle-mixer-panel ()
  (if (seq-patcher-layout?)
    (do
      (set! eseq.seq-core-state/patcher-mixer-visible (not eseq.seq-core-state/patcher-mixer-visible))
      (eseq.seq-layout/refresh-patcher-layout))
    (do
      (sync-step-panel-buffer-from-current-window)
      (let ((next (not eseq.seq-core-state/mixer-panel-visible)))
        (set! eseq.seq-core-state/mixer-panel-visible next)
        (when (and (not next)
                   (not (eseq.seq-step-tabs/seq-arrangement-view?))
                   (not eseq.seq-core-state/sequencer-panel-visible)
                   (not (clip-editor-lower-visible?)))
          (set! eseq.seq-core-state/sequencer-panel-visible true)))
      (eseq.seq-layout/refresh-current-layout))))

(def seq-toggle-fx-panel ()
  (if (seq-patcher-layout?)
    (do
      (set! eseq.seq-core-state/patcher-lower-visible (not eseq.seq-core-state/patcher-lower-visible))
      (eseq.seq-layout/refresh-patcher-layout))
    (do
      (let ((next (not eseq.seq-core-state/lower-panel-visible)))
        (set! eseq.seq-core-state/lower-panel-visible next)
        (when (and (not next)
                   (not (eseq.seq-step-tabs/seq-arrangement-view?))
                   (not eseq.seq-core-state/sequencer-panel-visible)
                   (not eseq.seq-core-state/mixer-panel-visible))
          (set! eseq.seq-core-state/sequencer-panel-visible true)))
      (eseq.seq-layout/refresh-current-layout))))

(def seq-restore-instrument-patcher-layout ()
  (do
    ;; With the views rail the editor was a tab: it goes, and Main shows.
    (when eseq.seq-layout/views-rail (eseq.seq-layout/close-patch-view))
    (set! eseq.seq-step-tabs/step-panel-buffer eseq.seq-step-tabs/remembered-step-panel-buffer)
    (if (= eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")
      (eseq.seq-layout/apply-piano-roll-layout)
      (eseq.seq-layout/apply-fx-layout))))

(def seq-current-step-buffer ()
  (eseq.seq-step-tabs/seq-sanitized-step-buffer
    (if (= eseq.seq-step-tabs/step-panel-buffer "*piano-roll*")
      eseq.seq-step-tabs/remembered-step-panel-buffer
      eseq.seq-step-tabs/step-panel-buffer)))

(def sync-step-panel-buffer-from-current-window ()
  (let ((buffer (current-buffer-name)))
    (if (eseq.seq-step-tabs/seq-main-step-tab-buffer? buffer)
      (do
        (set! eseq.seq-step-tabs/step-panel-buffer buffer)
        (set! eseq.seq-step-tabs/remembered-step-panel-buffer buffer))
      nil)))

(def piano-roll-open? ()
  (or (= eseq.seq-step-tabs/step-panel-buffer "*piano-roll*")
    (= eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")))

(def seq-close-piano-roll ()
  (if (= eseq.seq-step-tabs/step-panel-buffer "*piano-roll*")
    (do
      (set! eseq.seq-step-tabs/step-panel-buffer (seq-current-step-buffer))
      (set-window-buffer eseq.seq-step-tabs/step-panel-buffer)
      (eseq.seq-layout/apply-fx-layout))
    (do
      (if (= (current-buffer-name) "*piano-roll*")
        (set-window-buffer "*fx*")
        (set-window-buffer-for "*piano-roll*" "*fx*"))
      (eseq.seq-layout/apply-fx-layout))))

(def open-piano-roll-bottom-for-track-core (track)
  (do
    (when (>= eseq.seq-core-state/selected-bus 0)
      (set! eseq.seq-core-state/selected-bus -1))
    (set! eseq.seq-core-state/lower-panel-visible true)
    (if (= eseq.seq-step-tabs/step-panel-buffer "*piano-roll*")
      (set! eseq.seq-step-tabs/step-panel-buffer (seq-current-step-buffer))
      nil)
    (if (= (current-buffer-name) "*fx*")
      (set-window-buffer "*piano-roll*")
      (set-window-buffer-for "*fx*" "*piano-roll*"))
    (eseq.piano-roll/piano-roll-request-fit-for-track track)
    (eseq.seq-layout/apply-piano-roll-layout)))

(def seq-open-piano-roll-bottom-for-track (track)
  (do
    (eseq.piano-roll/set-arrangement-mode! false)
    (open-piano-roll-bottom-for-track-core track)))

(def seq-open-arrangement-piano-roll-bottom-for-track (track)
  (do
    (eseq.piano-roll/set-arrangement-mode! true)
    (open-piano-roll-bottom-for-track-core track)))

(def seq-open-piano-roll-bottom ()
  (seq-open-piano-roll-bottom-for-track (eseq.seq-core-state/current-track-index)))

(def seq-open-piano-roll-main ()
  (seq-open-piano-roll-bottom))

(def seq-open-piano-roll-preferred ()
  (seq-open-piano-roll-bottom))

(def switch-main-view (view)
  (let ((old-buffer (eseq.seq-step-tabs/seq-visible-main-panel-buffer)))
    (do
      (set! eseq.seq-step-tabs/seq-main-view view)
      (if (= eseq.seq-step-tabs/seq-layout-mode :lower-panel)
        ;; Reapplying the layout when nothing changed clobbers incremental
        ;; relayout dirty tracking (e.g. expand/collapse row diffs), so only
        ;; refresh when the visible main panel actually switched buffers.
        (if (not (= old-buffer (eseq.seq-step-tabs/seq-visible-main-panel-buffer)))
          (do
            (set-window-buffer-for old-buffer (eseq.seq-step-tabs/seq-visible-main-panel-buffer))
            (eseq.seq-layout/refresh-current-layout))
          nil)
        ;; An explicit view switch leaves the instrument patcher workspace and
        ;; returns to the normal sequencer workspace.
        (eseq.seq-layout/apply-fx-layout)))))

(def seq-show-sequencer-main ()
  (do
    (eseq.piano-roll/set-arrangement-mode! false)
    (set! eseq.seq-step-tabs/remembered-step-panel-buffer "*sequencer*")
    (set! eseq.seq-step-tabs/step-panel-buffer "*sequencer*")
    (let ((was-hidden (not eseq.seq-core-state/sequencer-panel-visible)))
      (set! eseq.seq-core-state/sequencer-panel-visible true)
      ;; Leaving the arrangement restores whatever mixer state the session view
      ;; had before the arrangement hid it (see seq-open-arrangement).
      (if (eseq.seq-step-tabs/seq-arrangement-view?)
        (set! eseq.seq-core-state/mixer-panel-visible eseq.seq-core-state/mixer-visible-before-arrangement)
        nil)
      (switch-main-view :session)
      (when was-hidden
        (eseq.seq-layout/refresh-current-layout)))))

;; Arrangement is an app view, not a sequencer tile tab. It owns a wider main
;; layout without the step and track context panes. Entering it hides the
;; mixer strip by default: the arrangement carries its own track headers and
;; a new-track drop zone, so the mixer is mostly cost there. The transport's
;; mixer button (seq-toggle-mixer-panel) brings it back for this visit.
(def seq-open-arrangement ()
  (do
    (if (not (eseq.seq-step-tabs/seq-arrangement-view?))
      (do
        (sync-step-panel-buffer-from-current-window)
        (set! eseq.seq-core-state/mixer-visible-before-arrangement eseq.seq-core-state/mixer-panel-visible)
        (set! eseq.seq-core-state/mixer-panel-visible false))
      nil)
    (switch-main-view :arrangement)))

(def seq-toggle-arrangement ()
  (if (eseq.seq-step-tabs/seq-arrangement-view?)
    (seq-show-sequencer-main)
    (seq-open-arrangement)))

(def seq-toggle-current-track-expanded-main ()
  (do
    (seq-show-sequencer-main)
    (eseq.sequencer/toggle-current-track-expanded)))

(def seq-toggle-piano-roll-main ()
  (seq-toggle-main-or-piano-roll))

(def seq-toggle-piano-roll-placement ()
  (do
    (set! eseq.seq-step-tabs/piano-roll-placement :bottom)
    (if (= eseq.seq-step-tabs/step-panel-buffer "*piano-roll*")
      (seq-open-piano-roll-bottom)
      nil)))

(def seq-toggle-fx-piano-roll ()
  (do
    (set! eseq.seq-core-state/lower-panel-visible true)
    (if (= (current-buffer-name) "*fx*")
    (do
      (set-window-buffer "*piano-roll*")
      (set! eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")
      (eseq.piano-roll/piano-roll-request-fit)
      (eseq.seq-layout/apply-piano-roll-layout))
    (if (= (current-buffer-name) "*piano-roll*")
      (do
        (set-window-buffer "*fx*")
        (set! eseq.seq-step-tabs/lower-panel-buffer "*fx*")
        (eseq.seq-layout/apply-fx-layout))
      (if (= eseq.seq-step-tabs/lower-panel-buffer "*fx*")
        (do
          (set-window-buffer-for "*fx*" "*piano-roll*")
          (set! eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")
          (eseq.piano-roll/piano-roll-request-fit)
          (eseq.seq-layout/apply-piano-roll-layout))
        (do
          (set-window-buffer-for "*piano-roll*" "*fx*")
          (set! eseq.seq-step-tabs/lower-panel-buffer "*fx*")
          (eseq.seq-layout/apply-fx-layout)))))))

(def seq-toggle-main-or-piano-roll ()
  (if (let ((mode editor.mode))
        (or (= mode "new-instrument") (= mode "edit-instrument")
            (= mode "new-effect") (= mode "edit-effect")))
    (host-command "toggle-instrument-patcher-source" (dict))
    (if (piano-roll-open?)
      (seq-close-piano-roll)
      (seq-open-piano-roll-bottom))))

(def seq-show-fx-lower-panel ()
  (do
    ;; This is an explicit mode transition even when the FX buffer is already
    ;; visible; do not leave a stale arrangement-editor mode behind.
    (eseq.piano-roll/set-arrangement-mode! false)
    (if (or (not eseq.seq-core-state/lower-panel-visible) (= eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*"))
      (do
        (set! eseq.seq-core-state/lower-panel-visible true)
        (if (= eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")
          (if (= (current-buffer-name) "*piano-roll*")
            (set-window-buffer "*fx*")
            (set-window-buffer-for "*piano-roll*" "*fx*"))
          nil)
        (eseq.seq-layout/apply-fx-layout))
      nil)))

(def seq-toggle-current-track-mods-view ()
  (do
    (set! eseq.seq-core-state/selected-bus -1)
    (eseq.effects.effect-panels/instrument-toggle-mods-view)
    (seq-show-fx-lower-panel)))

(bind-key "Tab" "seq-toggle-arrangement")
;; Sound palette overlay (takes spec 17.6): toggles on the bound clip, or
;; the current track's binding outside the timeline.
;; Qualified since S4 retired the compat aliases: the handler string is
;; late-bound, and `seq-toggle-sound-palette` no longer resolves flat.
(bind-key "C-c p" "eseq.sound-palette/toggle-open")
(bind-key "BackTab" "seq-toggle-main-or-piano-roll")
