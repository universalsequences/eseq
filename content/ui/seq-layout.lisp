;; Layout specs and apply-layout commands for panels, piano roll, and patcher views.
;; Extracted from ui/main.lisp (module-system spec slice S2), converted to a
;; module in S3.

(module eseq.seq-layout)
;; Compile-time edges (spec §4): the shared defstate keyspace + compat
;; aliases must exist before this unit's readers compile, and this file
;; reads eseq.seq-step-tabs at LOAD time (`lower-fx-layout-height` feeds a
;; top-level def) as well as its layout defstates.
(import eseq.seq-core-state)
(import eseq.seq-step-tabs)

(import eseq.effects.param-controls :as pc)
;; The *groove* buffer that shares the sidebar while a drum rack is selected.
;; It never imports this module back (it re-lays out late-bound).
(import eseq.rack-groove-buffer :as groove)
;; The *processes* dock that takes the right column (*step*/*track*) while a
;; node editor is open (ui/processes-buffer.lisp); late-bound back the same way.
(import eseq.processes-buffer :as procs)
;; The scale editor grows the *track* tile while it is open; it re-lays out
;; late-bound too.
(import eseq.effects.scale-editor :as scale-editor)

(export buffer-radius
        transport-height
        transport-tile-spec
        step-and-track-panel-layout-spec
        main-panel-layout-spec
        lower-panel-layout-spec
        instrument-patcher-layout-spec
        instrument-patcher-source-layout-spec
        instrument-patcher-learn-layout-spec
        apply-lower-panel-layout
        apply-fx-layout
        apply-piano-roll-layout
        apply-instrument-patcher-layout
        apply-instrument-patcher-source-layout
        apply-instrument-patcher-learn-layout
        refresh-current-layout
        refresh-patcher-layout
        patcher-mode?
        patch-view-showing?
        close-patch-view
        toggle-titlebar-corner
        toggle-transport-row
        with-views-rail-always
        with-views-rail
        views-rail-showing?
        toggle-views-rail
        main-layout-spec
        buffer-tile-spec
        tile-gap)

;; Migration aliases (module spec §10): the names an unconverted caller — or
;; Rust — still spells flat. `apply-fx-layout` is the production startup
;; expression (`STARTUP_GRID_LAYOUT_EXPR`, src/ui/editor_setup.rs) and the two
;; patcher applies are `format!`-built evals in src/ui/edit_sessions.rs;
;; `refresh-current-layout` is called from seq-panels.lisp, seq-step-tabs.lisp
;; and from the already-converted eseq.seq-macro-mapping-hooks module (whose
;; bare call resolves through this table, since seq-layout.lisp loads first);
;; the two `*-layout-spec` entries are evaled by name from Rust tests. The
;; `apply-*` names are also the M-x-visible spellings.

(def buffer-radius 16)

;; Transport bar height (cells). The knob is the customize-tier surface; the
;; function stays so a package can `override` it (e.g. a two-row transport
;; while its own view is showing).
(defcustom transport-bar-height 3.4
  :type :number :min 1.5 :max 6 :step 0.1
  :doc "Height (cells) of the transport bar.")

(def transport-height () transport-bar-height)

;; The space between buffer tiles, and (`:outer-gap` on the root split) their
;; margin to the window edges; the transport keeps its own gap. 0 butts them.
(defcustom tile-gap 1
  :type :number :min 0 :max 4 :step 0.25
  :doc "Gap between buffer tiles, and their margin to the window edge (0 = none).")

(def transport-tile-spec ()
  (list :buf "*transport*" :hide-status true :borderless true
    :min-height (transport-height) :max-height (transport-height)))

;; The window titlebar band, beside the traffic lights, holds the panel
;; toggles (*titlebar*, eseq-9ocu); the transport keeps its fixed row above
;; the layout.
(defcustom titlebar-height 1.75
  :type :number :min 1 :max 4 :step 0.05
  :doc "Height (cells) of the window titlebar band. The native titlebar is the floor.")

;; Corner band (minimal-layout experiment): the titlebar band only spans the
;; column under the traffic lights (the sidebar) and every other tile runs to
;; the window's top edge, Rex-style. Pairs with `transport-row` off: a
;; full-width transport row sits under the traffic lights itself, so with it
;; showing nothing moves.
(defcustom titlebar-corner false
  :type :bool
  :doc "Titlebar band only over the column under the window buttons; other tiles run to the top edge.")

(defcustom transport-row true
  :type :bool
  :doc "Show the *transport* row above the layout.")

;; `main` with the transport row on top.
(def with-transport (main)
  (if transport-row
    ;; The transport always keeps its gap; the edge margin follows tile-gap.
    (list :rows :gap 1 :outer-gap tile-gap
      0.05 (transport-tile-spec)
      0.95 main)
    main))

;; Views rail (experiment, ui/views.lisp): a column of view tabs at the
;; window's left edge. Every view's tree carries it, the main layout too.
(defcustom views-rail false
  :type :bool
  :doc "Show the *views* rail (view tabs and a mini transport) at the window's left edge.")

(defcustom views-rail-width 28
  :type :number :min 12 :max 40 :step 1
  :doc "Starting and narrowest width (cells) of the *views* rail; it drags out to twice this.")

;; The view tabs (*views*, ui/views.lisp): a strip across the top of the
;; content, under the titlebar's transport and beside the rail, shown once
;; there is more than Main to go to. `views-rail-rows` is its height in
;; rows, 0 while it is hidden: ui/views.lisp keeps it.
(defstate views-rail-rows 0)

;; What the chrome round a view looks like (the rail showing, the tab
;; strip's height): a view built with another is rebuilt.
(def rail-signature ()
  (str (views-rail-showing?) "/" views-rail-rows))

;; The rail column is the browser (*samples*, with its row of library
;; tabs) unless the view names a sidebar buffer of its own (ui/views.lisp,
;; a view's :sidebar). Resizable by its split: never narrower than
;; views-rail-width, up to twice that.
(def views-rail-tile-spec (&optional (sidebar nil))
  (list :buf (if sidebar sidebar "*samples*") :hide-status true :borderless true :flush true
    :min-width views-rail-width :max-width (* 2 views-rail-width)))

;; Rows between the tab strip and the tiles under it: small, the strip
;; belongs to what it switches.
(def view-tabs-gap 0.3)

;; `spec` under the view tabs, while they show.
(def with-view-tabs (spec)
  (if (and views-rail (> views-rail-rows 0))
    ;; With the rail hidden this split is the root: it keeps the margin to
    ;; the window's edges that the rail's split gives otherwise.
    (list :rows :gap view-tabs-gap :outer-gap tile-gap
      0.05 (list :buf "*views*" :hide-status true :borderless true
             :min-height views-rail-rows :max-height views-rail-rows)
      0.95 spec)
    spec))

(def with-views-rail-always (spec &optional (sidebar nil))
  ;; The rail asks for next to nothing, so it starts at its minimum width;
  ;; a dragged width is remembered.
  (list :cols :gap tile-gap :outer-gap tile-gap :remember "views-rail-resizable-split"
    0.01 (views-rail-tile-spec sidebar)
    0.99 (with-view-tabs spec)))

;; The titlebar's sidebar toggle hides the rail without turning the
;; feature off (Rex's sidebar button).
(defstate views-rail-hidden false)

(def views-rail-showing? ()
  (and views-rail (not views-rail-hidden)))

(def toggle-views-rail ()
  (set! views-rail-hidden (not views-rail-hidden)))

;; The tab strip stays when the rail is hidden: it is how views are reached.
(def with-views-rail (spec &optional (sidebar nil))
  (if (views-rail-showing?) (with-views-rail-always spec sidebar) (with-view-tabs spec)))

;; Every layout entry point goes through here so the titlebar is mounted
;; whichever layout comes up first.
;; The main view's last layout spec, for the views rail (which shows the
;; buffers a view holds as stacked icons).
(defstate main-layout-spec nil)

(def set-layout-with-transport (spec)
  (do
    (set! main-layout-spec spec)
    (set-layout (with-views-rail spec))
    ;; With the views rail the band carries the transport, so it spans the
    ;; window instead of the corner.
    (set-titlebar "*titlebar*" :height titlebar-height
      :corner (and titlebar-corner (not views-rail)))))

(def toggle-titlebar-corner ()
  (setopt titlebar-corner (not titlebar-corner)))

(def toggle-transport-row ()
  (setopt transport-row (not transport-row)))

;; The width itself lives in the seq-step-tabs hub (which cannot import us);
;; edit it there and every tile follows, including *sequencer*.
(def border-width eseq.seq-step-tabs/seq-tile-border-width)

;; The step grid's tile takes the whole row: the step params live in its
;; footer (*step-strip*, ui/effects/step-buffer.lisp) and the track settings
;; in its rows, so there is no *step* / *track* column (epic eseq-10fh; both
;; buffers still exist and can be shown in any window). While a node editor
;; is open in the main tile the *processes* dock takes a right column
;; (processes-dock-layout-spec), unless a full-width kind's tab
;; (eseq.seq-step-tabs/full-width-kinds) is showing.
(defcustom step-track-column false
  :type :bool
  :doc "Show the *step* and *track* panels in a column to the right of the sequencer, as before the step strip.")

(def step-track-column-spec ()
  (list :rows :gap tile-gap
    0.48 (list :buf "*step*" :hide-status true :border-radius (eseq.seq-core-state/radius buffer-radius) :border-width border-width :background-color :buffer-bg :min-width 28 :max-width 28)
    0.52 (list :buf "*track*" :hide-status true :border-radius (eseq.seq-core-state/radius buffer-radius) :border-width border-width :background-color :buffer-bg :max-height (track-tile-height) :min-height (track-tile-height) :min-width 28 :max-width 28)))

(def step-and-track-panel-layout-spec ()
  (if (or (procs/full-width-tab-showing?)
          (not (or (procs/showing?) step-track-column)))
    (eseq.seq-step-tabs/seq-main-step-tile-layout-spec)
    (list :cols :gap tile-gap
      0.78 (eseq.seq-step-tabs/seq-main-step-tile-layout-spec)
      0.22 (if (procs/showing?)
        (processes-dock-layout-spec)
        (step-track-column-spec)))))

;; *track* is a fixed 7 rows; the scale editor needs 13 while it is open.
(def track-tile-height ()
  (if (scale-editor/editor-open?) 13 7))

(def main-panel-layout-spec ()
  (if (eseq.seq-step-tabs/seq-arrangement-view?)
    (list :buf "*arrangement*" :hide-status true :border-radius (eseq.seq-core-state/radius buffer-radius) :border-width border-width :background-color :buffer-bg :min-width 25)
    (step-and-track-panel-layout-spec)))

(def collapsible-panel-layout-spec (buffer on-collapse min-width max-width min-height max-height)
  (list :buf buffer
    :hide-status true
    :border-radius (eseq.seq-core-state/radius buffer-radius)
    :border-width border-width
    :background-color :buffer-bg
    :min-width min-width
    :max-width max-width
    :min-height min-height
    :max-height max-height
    :collapse-threshold 0.25
    :on-collapse on-collapse))

(def samples-panel-layout-spec (min-width max-width min-height max-height)
  (collapsible-panel-layout-spec "*samples*"
    (lambda () (eseq.seq-panels/seq-hide-samples-sidebar))
    min-width max-width min-height max-height))

(def mixer-panel-layout-spec (min-width max-width min-height max-height)
  (collapsible-panel-layout-spec "*mixer*"
    (lambda () (eseq.seq-panels/seq-hide-mixer-panel))
    min-width max-width min-height max-height))

(def fx-panel-layout-spec (min-width max-width min-height max-height)
  (collapsible-panel-layout-spec "*fx*"
    (lambda () (eseq.seq-panels/seq-hide-fx-panel))
    min-width max-width min-height max-height))

;; A buffer's tile as the factory layout shows it, for layouts built from
;; buffer names (the views rail's views): the status line hidden, the
;; panel border/radius/background, and the fixed heights that keep the
;; mixer strips and the device panel from stretching. No collapse
;; callbacks: those hide the panels in the main layout.
(def panel-tile-spec (buffer min-width max-width min-height max-height)
  (list :buf buffer
    :hide-status true
    :border-radius (eseq.seq-core-state/radius buffer-radius)
    :border-width border-width
    :background-color :buffer-bg
    :min-width min-width :max-width max-width
    :min-height min-height :max-height max-height))

(def buffer-tile-spec (buffer)
  (let ((fx-h eseq.seq-step-tabs/lower-fx-layout-height))
    (if (= buffer "*mixer*")
      (let ((h (eseq.seq-core-state/mixer-panel-height))) (panel-tile-spec buffer nil nil h h))
      (if (= buffer "*fx*")
        (panel-tile-spec buffer nil nil fx-h fx-h)
        (if (= buffer "*piano-roll*")
          (panel-tile-spec buffer nil nil fx-h 50)
          (if (= buffer "*sequencer*")
            (list :buf buffer :hide-status true :border-radius (eseq.seq-core-state/radius 12)
              :border-width eseq.seq-step-tabs/seq-tile-border-width :background-color :buffer-bg :min-width 25)
            ;; The patch tab's own tiles (see `patch-view-body`).
            (if (= buffer "*patch-toolbar*")
              (patch-toolbar-tile-spec)
              (if (= buffer "*patch-mixer*")
                (panel-tile-spec buffer 10 10 fx-h fx-h)
                (if (= buffer "*patch-inspector*")
                  (patch-inspector-tile-spec fx-h)
                  (panel-tile-spec buffer nil nil nil nil))))))))))

(defcustom groove-buffer-ratio 0.3
  :type :number :min 0.15 :max 0.6 :step 0.01
  :doc "Share of the sidebar's height the *groove* buffer takes while a drum rack is selected.")

(def groove-panel-layout-spec ()
  (list :buf "*groove*"
    :hide-status true
    :border-radius (eseq.seq-core-state/radius buffer-radius)
    :border-width border-width
    :background-color :buffer-bg
    :min-height 8))

(defcustom processes-code-ratio 0.5
  :type :number :min 0.2 :max 0.8 :step 0.01
  :doc "Share of the right column's height the *processes* dock gives the selected expr card's code (the inspector keeps the rest).")

;; A dock tile keeps the *step*/*track* column's width, so the main tile
;; does not move when the dock comes and goes.
(def dock-tile-spec (buffer min-height)
  (list :buf buffer
    :hide-status true
    :border-radius (eseq.seq-core-state/radius buffer-radius)
    :border-width border-width
    :background-color :buffer-bg
    :min-width 28
    :max-width 28
    :min-height min-height))

;; The *processes* dock in place of *step* (inspector) and *track* (the
;; selected expr card's code, a real editor tile, while code is shown);
;; without code the inspector fills the column (docs/expr-process-spec.md §7).
(def processes-dock-layout-spec ()
  (let ((code (procs/code-layout-buffer)))
    (if code
      (list :rows :gap tile-gap :remember "processes-dock-code-split"
        (- 1.0 processes-code-ratio) (dock-tile-spec "*processes*" 6)
        processes-code-ratio (dock-tile-spec code 3))
      (dock-tile-spec "*processes*" 6))))

;; A selected drum rack splits the sidebar Ableton-style: the browser on top,
;; the rack's groove below (ui/rack-groove-buffer.lisp).
(def samples-sidebar-layout-spec ()
  (if (pc/param-macro-mapping-active?)
    (collapsible-panel-layout-spec "*macro-mappings*"
      (lambda () (eseq.macro-state/clear-mapping-arm))
      46 64 nil nil)
    (if (groove/showing?)
      (list :rows :gap tile-gap :remember "sidebar-groove-split"
        (- 1.0 groove-buffer-ratio) (samples-panel-layout-spec 34 42 nil nil)
        groove-buffer-ratio (groove-panel-layout-spec))
      (samples-panel-layout-spec 34 42 nil nil))))

(defcustom samples-sidebar-ratio 0.2
  :type :number :min 0.1 :max 0.5 :step 0.01
  :doc "Share of the window width given to the samples sidebar.")

(defcustom macro-mapping-sidebar-ratio 0.34
  :type :number :min 0.1 :max 0.6 :step 0.01
  :doc "Share of the window width given to the sidebar while a macro mapping is being armed.")

(def sidebar-ratio ()
  (if (pc/param-macro-mapping-active?) macro-mapping-sidebar-ratio samples-sidebar-ratio))

(def main-and-mixer-layout-spec ()
  (if eseq.seq-core-state/mixer-panel-visible
    (list :rows :gap tile-gap
      0.55 (main-panel-layout-spec)
      0.45 (let ((h (eseq.seq-core-state/mixer-panel-height)))
             (mixer-panel-layout-spec nil nil h h)))
    (main-panel-layout-spec)))

(def lower-panel-layout-spec (lower-buffer lower-ratio lower-min-height lower-max-height)
  (let ((main-layout
          ;; With the views rail on, the rail owns the browser (its eye).
          (if (and eseq.seq-core-state/samples-sidebar-visible (not views-rail))
            (list :cols :gap tile-gap
              (sidebar-ratio) (samples-sidebar-layout-spec)
              (- 1.0 (sidebar-ratio)) (main-and-mixer-layout-spec))
            (main-and-mixer-layout-spec))))
    (with-transport
      (if eseq.seq-core-state/lower-panel-visible
        (list :rows :gap tile-gap :remember (str "sequencer-lower-panel:" lower-buffer)
          0.95 main-layout
          lower-ratio (if (= lower-buffer "*fx*")
            (fx-panel-layout-spec nil nil lower-min-height lower-max-height)
            (list :buf lower-buffer :hide-status true :border-radius (eseq.seq-core-state/radius buffer-radius) :border-width border-width :background-color :buffer-bg :min-height lower-min-height :max-height lower-max-height)))
        main-layout))))

;; Every patcher bottom-bar panel shares the regular fx-panel height so the
;; instrument preview isn't padded out by a taller neighbor.
(def patcher-bottom-bar-panel-height eseq.seq-step-tabs/lower-fx-layout-height)

;; The patcher's bottom bar: the track's channel strip and *fx* (the
;; instrument panel, which takes its natural width, then the inspector filling
;; the rest; docs/patcher-workspace-spec.md §2). *samples* is not here: save,
;; run mode and the rest live in the always-visible *patch-toolbar*, so no
;; panel toggle can hide them. Its own flags, not the sequencer's (§2.1).
;; *patch-mixer* is a single compact channel strip for the current track (see
;; patch-mixer-strip in mixer.lisp).
(def patch-mixer-panel-layout-spec (min-width max-width min-height max-height)
  (collapsible-panel-layout-spec "*patch-mixer*"
    (lambda () (eseq.seq-panels/seq-hide-patcher-mixer-panel))
    min-width max-width min-height max-height))

(def patcher-fx-panel-layout-spec (min-height max-height)
  (collapsible-panel-layout-spec "*fx*"
    (lambda () (eseq.seq-panels/seq-hide-patcher-lower-panel))
    nil nil min-height max-height))

;; The inspector (ui/patch-inspector.lisp) rides with *fx*: the lower toggle
;; shows or hides both.
(def patch-inspector-tile-spec (h)
  (list :buf "*patch-inspector*" :hide-status true
    :border-radius (eseq.seq-core-state/radius buffer-radius)
    :border-width border-width
    :background-color :buffer-bg
    :min-width 30 :min-height h :max-height h))

(def patcher-lower-layout-spec (h)
  (list :cols :gap tile-gap :remember "patcher-fx-inspector-split"
    0.65 (patcher-fx-panel-layout-spec h h)
    0.35 (patch-inspector-tile-spec h)))

(def patcher-bottom-bar-layout-spec ()
  (let ((h patcher-bottom-bar-panel-height))
    (if (and eseq.seq-core-state/patcher-mixer-visible eseq.seq-core-state/patcher-lower-visible)
      (list :cols :gap tile-gap
        0.08 (patch-mixer-panel-layout-spec 10 10 h h)
        0.92 (patcher-lower-layout-spec h))
      (if eseq.seq-core-state/patcher-mixer-visible
        (patch-mixer-panel-layout-spec 15 15 h h)
        (patcher-lower-layout-spec h)))))

(def patcher-bottom-bar-visible? ()
  (or eseq.seq-core-state/patcher-mixer-visible eseq.seq-core-state/patcher-lower-visible))

;; The patch toolbar (ui/patch-toolbar.lisp): a fixed-height row over the
;; canvas side only, so the macro sidebar keeps its full height. Never hidden
;; by a panel toggle (docs/patcher-workspace-spec.md §3).
(defcustom patch-toolbar-height 2.6
  :type :number :min 1.8 :max 5 :step 0.1
  :doc "Height (cells) of the patch editor's toolbar.")

(def patch-toolbar-tile-spec ()
  ;; Like *transport*: borderless, no fill of its own (the window shows).
  (list :buf "*patch-toolbar*" :hide-status true :borderless true
    :min-height patch-toolbar-height :max-height patch-toolbar-height))

(def with-patch-toolbar (canvas-area)
  (list :rows :gap tile-gap
    0.06 (patch-toolbar-tile-spec)
    0.94 canvas-area))

;; Macro sidebar to the left of the patch editor: defmacros in the patch +
;; the saved macro library (see ui/patch-macros.lisp).
(def patch-macros-panel-layout-spec ()
  (collapsible-panel-layout-spec "*patch-macros*"
    (lambda () (eseq.seq-panels/seq-hide-patch-macros-panel))
    22 26 nil nil))

(def patcher-canvas-layout-spec (patcher-buffer)
  (list :buf patcher-buffer :hide-status true :border-radius (eseq.seq-core-state/radius buffer-radius) :border-width border-width :background-color :buffer-bg :min-height 20))

(def patch-learn-buffer-layout-spec (learn-buffer)
  (list :buf learn-buffer :hide-status true :border-radius (eseq.seq-core-state/radius buffer-radius) :border-width border-width :background-color :buffer-bg :min-width 28 :min-height 20))

(def patcher-main-layout-spec (patcher-buffer)
  (if eseq.seq-core-state/patch-macros-panel-visible
    (list :cols :gap tile-gap
      0.15 (patch-macros-panel-layout-spec)
      0.85 (with-patch-toolbar (patcher-canvas-layout-spec patcher-buffer)))
    (with-patch-toolbar (patcher-canvas-layout-spec patcher-buffer))))

(def instrument-patcher-layout-spec (patcher-buffer)
  (if (patcher-bottom-bar-visible?)
    (with-transport
      (list :rows :gap tile-gap
        0.84 (patcher-main-layout-spec patcher-buffer)
        0.16 (patcher-bottom-bar-layout-spec)))
    (with-transport (patcher-main-layout-spec patcher-buffer))))

(def instrument-patcher-source-layout-spec (patcher-buffer source-buffer)
  (let ((source-tile (list :buf source-buffer :hide-status true :border-radius (eseq.seq-core-state/radius buffer-radius) :border-width border-width :background-color :buffer-bg :min-height 20))
        (main-layout
          (if eseq.seq-core-state/patch-macros-panel-visible
            (list :cols :gap tile-gap
              0.14 (patch-macros-panel-layout-spec)
              0.86 (with-patch-toolbar
                     (list :cols :gap tile-gap
                       0.62 (patcher-canvas-layout-spec patcher-buffer)
                       0.38 source-tile)))
            (with-patch-toolbar
              (list :cols :gap tile-gap
                0.62 (patcher-canvas-layout-spec patcher-buffer)
                0.38 source-tile)))))
    (if (patcher-bottom-bar-visible?)
      (with-transport
        (list :rows :gap tile-gap
          0.84 main-layout
          0.16 (patcher-bottom-bar-layout-spec)))
      (with-transport main-layout))))

;; ── The patch tab ──
;; With the views rail, the patch editor is a view of its own ("patch")
;; instead of a layout that replaces Main's: Main keeps the sequencer, the
;; tab holds the canvas (with the source or Patch Learn beside it) and the
;; strip / device / inspector row, and the rail column shows the editor's
;; toolbar over the macros (*patch-macros*) in place of the browser while the
;; tab is up. The
;; body names bare buffers, so its tiles are the views' ordinary ones.
(def patch-view-name "patch")

(def patcher-mode? ()
  (or (= eseq.seq-step-tabs/seq-layout-mode :instrument-patcher)
      (= eseq.seq-step-tabs/seq-layout-mode :instrument-patcher-source)
      (= eseq.seq-step-tabs/seq-layout-mode :instrument-patcher-learn)))

(def patch-view-showing? ()
  (and views-rail (patcher-mode?) (eseq.views/showing-view? patch-view-name)))

(def patch-view-canvas ()
  (let ((patcher eseq.seq-step-tabs/seq-patcher-buffer)
        (source eseq.seq-step-tabs/seq-patcher-source-buffer)
        (learn eseq.seq-step-tabs/seq-patcher-learn-buffer))
    (if (not (= learn ""))
      (list :cols 0.68 patcher 0.32 learn)
      (if (not (= source ""))
        (list :cols 0.62 patcher 0.38 source)
        patcher))))

;; The inspector is the foot of the sidebar while the sidebar shows
;; (ui/patch-inspector.lisp `sidebar-panel`), leaving the device panel the
;; row; with the sidebar hidden it is a tile beside the device panel again.
(def patch-view-bottom ()
  (let ((mixer eseq.seq-core-state/patcher-mixer-visible))
    (if eseq.seq-core-state/patcher-lower-visible
      (if (views-rail-showing?)
        (if mixer (list :cols 0.08 "*patch-mixer*" 0.92 "*fx*") "*fx*")
        (if mixer
          (list :cols 0.08 "*patch-mixer*" 0.6 "*fx*" 0.32 "*patch-inspector*")
          (list :cols 0.65 "*fx*" 0.35 "*patch-inspector*")))
      (if mixer "*patch-mixer*" nil))))

(def patch-view-body ()
  ;; No toolbar row while the sidebar shows: its controls head the sidebar
  ;; (ui/patch-toolbar.lisp, `sidebar-header`). With the sidebar hidden the
  ;; toolbar row is back over the canvas, or Save and Done would be gone.
  (let ((top (if (views-rail-showing?)
               (patch-view-canvas)
               (list :rows 0.06 "*patch-toolbar*" 0.94 (patch-view-canvas))))
        (bottom (patch-view-bottom)))
    (if bottom (list :rows 0.84 top 0.16 bottom) top)))

;; The body the tab was last given: re-applying the same one (the host does
;; on many session events) only shows the tab, keeping how its tiles were
;; dragged; a different one (source opened, a panel toggled) rebuilds it.
(def patch-view-body-shown "")

(def show-patch-view ()
  (let ((body (patch-view-body))
        (shown (str (patch-view-body))))
    (if (and (= shown patch-view-body-shown) (eseq.views/view-listed? patch-view-name))
      ;; Already up as it is: nothing to do (the host re-applies often).
      (if (eseq.views/showing-view? patch-view-name)
        nil
        (eseq.views/show-view patch-view-name))
      (do
        (set! patch-view-body-shown shown)
        (eseq.views/add-view patch-view-name "Patch" body
          :sidebar "*patch-macros*"
          :transient true
          ;; The toolbar and the transport's panel toggles are its chrome.
          :headerless true
          ;; Closing the tab is the editor's Done (it may ask to save).
          :on-close (lambda ()
                      (do
                        (eseq.views/show-view patch-view-name)
                        (eseq.patch-toolbar/done!))))))))

;; The tab's body follows what it depends on (the sidebar shown or hidden)
;; without bringing the tab up: it is rebuilt where it is.
(def sync-patch-view-body ()
  (let ((body (patch-view-body))
        (shown (str (patch-view-body))))
    (when (and (not (= shown patch-view-body-shown)) (eseq.views/view-listed? patch-view-name))
      (do
        (set! patch-view-body-shown shown)
        (eseq.views/set-view-body patch-view-name body)
        (when (eseq.views/showing-view? patch-view-name)
          (eseq.views/show-view patch-view-name))))))

(def close-patch-view ()
  (do
    (set! patch-view-body-shown "")
    (eseq.views/drop-view patch-view-name)))

;; Patch Learn is a real sibling buffer in the editor's tile tree. Keeping it
;; outside the patcher render root prevents either pane from clipping, sizing,
;; or routing pointer input through the other one.
(def instrument-patcher-learn-layout-spec (patcher-buffer learn-buffer)
  (let ((patcher-and-learn
          (with-patch-toolbar
            (list :cols :gap tile-gap :remember (str "instrument-patcher-learn:" patcher-buffer)
              0.68 (patcher-canvas-layout-spec patcher-buffer)
              0.32 (patch-learn-buffer-layout-spec learn-buffer))))
        (main-layout
          (if eseq.seq-core-state/patch-macros-panel-visible
            (list :cols :gap tile-gap
              0.15 (patch-macros-panel-layout-spec)
              0.85 patcher-and-learn)
            patcher-and-learn)))
    (if (patcher-bottom-bar-visible?)
      (with-transport
        (list :rows :gap tile-gap
          0.84 main-layout
          0.16 (patcher-bottom-bar-layout-spec)))
      (with-transport main-layout))))

(def apply-lower-panel-layout (lower-buffer lower-ratio lower-min-height lower-max-height)
  (do
    (set! eseq.seq-step-tabs/seq-layout-mode :lower-panel)
    (set-layout-with-transport (lower-panel-layout-spec lower-buffer lower-ratio lower-min-height lower-max-height))
    (host-command "refresh-mixer-ui" (dict))))

(defcustom lower-panel-ratio 0.33
  :type :number :min 0.15 :max 0.7 :step 0.01
  :doc "Share of the main column's height given to the lower panel (devices or piano roll).")

(def apply-fx-layout ()
  (do
    (set! eseq.seq-step-tabs/lower-panel-buffer "*fx*")
    (apply-lower-panel-layout "*fx*" lower-panel-ratio eseq.seq-step-tabs/lower-fx-layout-height eseq.seq-step-tabs/lower-fx-layout-height)))

(def apply-piano-roll-layout ()
  (do
    (set! eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")
    (apply-lower-panel-layout "*piano-roll*" lower-panel-ratio eseq.seq-step-tabs/lower-fx-layout-height 50)))

;; The patch canvas is a host-made buffer with no mode of its own, so it
;; gets the pane's base keys: without them `/` on the Patch tab opens no
;; command palette. A key the patcher wants (its own bindings, an open text
;; edit) still reaches the patcher first.
(def claim-pane-keys (buffer)
  (set-buffer-mode-for buffer eseq.sequencer-keys/view-mode-name))

(def apply-instrument-patcher-layout (patcher-buffer)
  (do
    (set! eseq.seq-step-tabs/remembered-step-panel-buffer (eseq.seq-panels/seq-current-step-buffer))
    (set! eseq.seq-step-tabs/seq-layout-mode :instrument-patcher)
    (set! eseq.seq-step-tabs/seq-patcher-buffer patcher-buffer)
    (claim-pane-keys patcher-buffer)
    (set! eseq.seq-step-tabs/seq-patcher-source-buffer "")
    (set! eseq.seq-step-tabs/seq-patcher-learn-buffer "")
    (if views-rail
      (show-patch-view)
      (set-layout-with-transport (instrument-patcher-layout-spec patcher-buffer)))
    (host-command "refresh-mixer-ui" (dict))))

(def apply-instrument-patcher-source-layout (patcher-buffer source-buffer)
  (do
    (set! eseq.seq-step-tabs/remembered-step-panel-buffer (eseq.seq-panels/seq-current-step-buffer))
    (set! eseq.seq-step-tabs/seq-layout-mode :instrument-patcher-source)
    (set! eseq.seq-step-tabs/seq-patcher-buffer patcher-buffer)
    (claim-pane-keys patcher-buffer)
    (set! eseq.seq-step-tabs/seq-patcher-source-buffer source-buffer)
    (set! eseq.seq-step-tabs/seq-patcher-learn-buffer "")
    (if views-rail
      (show-patch-view)
      (set-layout-with-transport (instrument-patcher-source-layout-spec patcher-buffer source-buffer)))
    (host-command "refresh-mixer-ui" (dict))))

(def apply-instrument-patcher-learn-layout (patcher-buffer learn-buffer)
  (do
    (set! eseq.seq-step-tabs/remembered-step-panel-buffer (eseq.seq-panels/seq-current-step-buffer))
    (set! eseq.seq-step-tabs/seq-layout-mode :instrument-patcher-learn)
    (set! eseq.seq-step-tabs/seq-patcher-buffer patcher-buffer)
    (claim-pane-keys patcher-buffer)
    (set! eseq.seq-step-tabs/seq-patcher-source-buffer "")
    (set! eseq.seq-step-tabs/seq-patcher-learn-buffer learn-buffer)
    (if views-rail
      (show-patch-view)
      (set-layout-with-transport (instrument-patcher-learn-layout-spec patcher-buffer learn-buffer)))
    (host-command "refresh-mixer-ui" (dict))))

;; Main's sequencer layout, without touching the layout mode: what Main
;; holds while the patch editor is up in its own tab.
(def relayout-main-sequencer ()
  (let ((h eseq.seq-step-tabs/lower-fx-layout-height))
    (set-layout-with-transport
      (if (= eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")
        (lower-panel-layout-spec "*piano-roll*" lower-panel-ratio h 50)
        (lower-panel-layout-spec "*fx*" lower-panel-ratio h h)))))

;; The patch editor's panels changed (a toggle): the tab's body with the
;; rail, the whole layout without.
(def refresh-patcher-layout ()
  (if views-rail (show-patch-view) (refresh-current-layout)))

(def refresh-current-layout ()
  (if (and views-rail (patcher-mode?))
    ;; The patch tab is the views' to rebuild; this is Main's layout.
    (do
      (relayout-main-sequencer)
      (sync-patch-view-body))
    (refresh-current-layout-without-patch-view)))

(def refresh-current-layout-without-patch-view ()
  (if (and (= eseq.seq-step-tabs/seq-layout-mode :instrument-patcher-learn) (not (= eseq.seq-step-tabs/seq-patcher-buffer "")) (not (= eseq.seq-step-tabs/seq-patcher-learn-buffer "")))
    (apply-instrument-patcher-learn-layout eseq.seq-step-tabs/seq-patcher-buffer eseq.seq-step-tabs/seq-patcher-learn-buffer)
    (if (and (= eseq.seq-step-tabs/seq-layout-mode :instrument-patcher-source) (not (= eseq.seq-step-tabs/seq-patcher-buffer "")) (not (= eseq.seq-step-tabs/seq-patcher-source-buffer "")))
      (apply-instrument-patcher-source-layout eseq.seq-step-tabs/seq-patcher-buffer eseq.seq-step-tabs/seq-patcher-source-buffer)
      (if (and (= eseq.seq-step-tabs/seq-layout-mode :instrument-patcher) (not (= eseq.seq-step-tabs/seq-patcher-buffer "")))
        (apply-instrument-patcher-layout eseq.seq-step-tabs/seq-patcher-buffer)
        (if (= eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")
          (apply-piano-roll-layout)
          (apply-fx-layout))))))

;; The *mixer* tile follows the clip-area and corner-radius knobs: a package that grows the
;; strips via `setopt` gets the taller tile without also having to know the
;; layout entry points. The observer runs once at load, before the startup
;; layout exists, so that first run only records the value; later changes
;; reapply the current layout. `seen` is a plain global, not a defstate, so
;; writing it here does not re-trigger the observer.
(def mixer-clip-area-height-seen nil)

(observe
  (let ((h (str (eseq.seq-core-state/effective-clip-area-height)
                "/" eseq.seq-core-state/corner-radius-scale)))
    (do
      (if (and mixer-clip-area-height-seen
               (not (= mixer-clip-area-height-seen h))
               eseq.seq-core-state/mixer-panel-visible)
        (refresh-current-layout)
        nil)
      (set! mixer-clip-area-height-seen h))))

;; The corner-band knobs relayout when changed (customize, setopt, the
;; toggles); the first run at load only records them, like the observer above.
(def chrome-knobs-seen nil)

(observe
  (let ((k (str titlebar-corner "/" transport-row "/" views-rail "/" views-rail-hidden "/" views-rail-width "/" views-rail-rows)))
    (do
      ;; Kind instances leave the sequencer tile for views of their own.
      (when (not (= eseq.seq-step-tabs/instance-tabs-as-views views-rail))
        (set! eseq.seq-step-tabs/instance-tabs-as-views views-rail))
      (if (and chrome-knobs-seen (not (= chrome-knobs-seen k)))
        (refresh-current-layout)
        nil)
      (set! chrome-knobs-seen k))))
