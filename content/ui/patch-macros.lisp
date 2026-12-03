;; ui/patch-macros.lisp — Macro sidebar for the patch editor.
;; Renders to *patch-macros* buffer: defmacros defined in the current patch
;; ("In Patch", nested by call structure) plus the saved defmacro library
;; ("Library"; macros imported by the patch get the :sliders icon), and file-
;; backed tensor assets from the draft, user, and factory tiers. Macro rows drag
;; as "dgen-macro"; asset rows override that with "dgen-asset". The blue
;; selected row always mirrors the macro view open in the patcher
;; (editor.open-macro); single-click an "In Patch" row to open that macro's
;; view. Library rows only open on double-click, so click-dragging one into
;; the patch does not navigate.
;;
;; The macros, assets and the selected asset are the host's `editor` kind
;; (kind-bindings spec §14.2i): `editor-macro`, `editor-asset` and
;; `asset-info` instances.
;;
;; MODULE NOTE (spec §10, S3b): this file is a RENDER ROOT — it registers the
;; *patch-macros* effect-buffer at top level. `import` EVALUATES its target, so
;; NEVER import this module from a library file; that would drag a UI root into
;; every VM that loads the importer. `patch-macros-items` and `macro-sidebar`
;; are exported for the Rust tests, which reach them by qualified name.
(module eseq.patch-macros)
(import eseq.kinds :refer (editor))
(import eseq.view-kit :refer (listed? hairline))

(export macro-sidebar
        patch-macros-items)

;; The search box's text.
(def-kind macro-sidebar
  :key ()
  :state ((filter "")
          ;; Which tab shows: "macros", "assets", or with the views rail
          ;; "settings" (the patch's run mode, surface, releases, Save as…).
          (tab "macros")))

(def match? (name)
  (or (= macro-sidebar.filter "")
      (str-contains? name macro-sidebar.filter)))

(def find-macro (name ms)
  (first (filter (lambda (m) (= m.name name)) ms)))

(def lib-icon (m)
  (if m.used :sliders :dial))

;; :click-opens marks rows that jump to their macro view on a single click.
;; Only rows under "In Patch" set it — "Library" rows are primarily drag
;; sources, and opening a view mid-drag-start feels like a misfire.
(def macro-row (m kind icon click-opens kids)
  (let ((row (dict :label m.name
                   :name m.name
                   :kind kind
                   :icon icon
                   :click-opens click-opens
                   :drop-target false)))
    (if (empty? kids) row (merge row :children kids))))

;; Library macros can import other library macros; nest those too. Only
;; reachable from the "In Patch" call tree, so these rows open on click.
(def lib-item (m depth)
  (macro-row m "library-macro" (lib-icon m) true (child-items m.calls depth)))

;; ── Nested "In Patch" items: children = macros this macro's body calls. ──
;; Depth-capped so a (malformed) cyclic call graph cannot recurse forever.

(def call-item (c depth)
  (let ((local (find-macro c editor.patch-macros)))
    (if local
      (local-item local depth)
      (let ((lib (find-macro c editor.library-macros)))
        (when lib (lib-item lib depth))))))

(def child-items (calls depth)
  (if (> depth 4)
    (list)
    (filter (lambda (x) (not (= x nil)))
      (map (lambda (c) (call-item c (+ depth 1))) calls))))

(def local-item (m depth)
  (macro-row m "patch-macro" :dial true (child-items m.calls depth)))

;; Every name a local macro calls (built once per render).
(def called-names ()
  (reduce (lambda (all m) (append all m.calls)) (list) editor.patch-macros))

(def header-row (label)
  (dict :label label :kind "header" :draggable false :drop-target false))

;; A section: its header over its rows, or nothing without rows.
(def section (title rows)
  (if (empty? rows)
    (list)
    (append (list (header-row title)) rows)))

;; Macros not called by another local macro are roots; called ones appear
;; nested under each caller.
(def nested-patch-section ()
  (let ((called (called-names)))
    (section "In Patch"
      (map (lambda (m) (local-item m 0))
           (filter (lambda (m) (not (listed? m.name called))) editor.patch-macros)))))

;; Search active: flatten the patch's macros to the matching rows.
(def flat-patch-section ()
  (section "In Patch"
    (map (lambda (m) (macro-row m "patch-macro" :dial true (list)))
         (filter (lambda (m) (match? m.name)) editor.patch-macros))))

(def lib-section ()
  (section "Library"
    (map (lambda (m) (macro-row m "library-macro" (lib-icon m) false (list)))
         (filter (lambda (m) (match? m.name)) editor.library-macros))))

(def asset-row (a)
  (dict :label a.reference
        :name a.reference
        :kind "patcher-asset"
        :detail a.tier
        :tier a.tier
        :file a.reference
        :source-path a.source-path
        :drag-type "dgen-asset"
        :draggable true
        :drop-target false))

(def asset-section ()
  (section "Assets"
    (map asset-row (filter (lambda (a) (match? a.reference)) editor.assets))))

(def patch-macros-items ()
  (append
    (if (= macro-sidebar.filter "") (nested-patch-section) (flat-patch-section))
    (lib-section)
    (asset-section)))

;; What the showing tab lists: the patch's and the library's macros, or the
;; tensor assets (under their own tab they need no "Assets" header).
(def tab-items ()
  (if (= macro-sidebar.tab "assets")
    (map asset-row (filter (lambda (a) (match? a.reference)) editor.assets))
    (append
      (if (= macro-sidebar.filter "") (nested-patch-section) (flat-patch-section))
      (lib-section))))

(def activate (item)
  (if (or (= (get item :kind) "patch-macro")
          (= (get item :kind) "library-macro"))
    (host-command "open-editor-macro-view" (dict :name (get item :name)))
    nil))

;; Single-click path: only "In Patch" rows navigate. Library rows stay inert
;; so a click-and-drag out of the sidebar never yanks the view away.
(def click (item)
  (if (= (get item :click-opens) true)
    (activate item)
    nil))

;; Widget :key props auto-qualify against this module (hazard a), so the
;; hand-rolled "patch-macros-" prefix is redundant and dropped; no Rust
;; assertion looks these keys up.
;; The browser's magnifier (ui/browser.lisp `mag-glass`); that file is a
;; render root, so the sidebar keeps its own copy.
(defwidget macro-search-glass
  :width 2 :height 2
  :paint-margin 0.4
  :shader
  (let (
      (__cx -0.05) (__cy 0.08) (__r 0.5)
      (__lens (- (sqrt (+ (* (- x __cx) (- x __cx))
                          (* (- y __cy) (- y __cy)))) __r))
      (__ring (- (abs __lens) 0.07))
      (__px (- x 0.35)) (__py (- y 0.385))
      (__cos 0.866) (__sin 0.5)
      (__rx (+ (* __cos __px) (* __sin __py)))
      (__ry (- (* __cos __py) (* __sin __px)))
      (__hx (- __rx (clamp __rx 0.0 0.4)))
      (__handle (- (sqrt (+ (* __hx __hx) (* __ry __ry))) 0.08))
      (__shape (min __ring __handle)))
    (sdf/layer
      (sdf/fill __shape
        (material
          :color :search-icon)))))

(def search-row ()
  (box :width :fill :padding 0.15
    (text-input
      :key "search"
      :width :fill
      :value macro-sidebar.filter
      :placeholder (if (= macro-sidebar.tab "assets") "Search assets..." "Search macros...")
      :clearable true
      ;; Typing from the settings tab goes to the macros it filters.
      :on-change (lambda (v)
                   (do
                     (set! macro-sidebar.filter v)
                     (when (= macro-sidebar.tab "settings") (set! macro-sidebar.tab "macros"))))
      :height 1.5
      :font-size 11
      (macro-search-glass))))

(def empty-message ()
  (box :width :fill :padding 0.5 :align :center
    (label (if (= macro-sidebar.tab "assets") "No assets yet" "No macros yet")
      :font-size 9.5
      :color :gray
      :bg :transparent)))

;; ── Asset inspector ─────────────────────────────────────────────────────
;; When exactly one file-backed tensor node is selected in the patcher, the
;; host shows its reference + asset metadata as editor.selected-asset (nil
;; otherwise); a compact panel below the tree shows the high-level shape so
;; the index math (set * waves-per-set + wave) is patchable at a glance. An
;; undeclared label reads empty (a count 0).

(def join-names (names)
  (reduce |acc n| (if (= acc "") n (str acc ", " n)) "" names))

(def dims-text (shape)
  (reduce |acc d| (if (= acc "") (str d) (str acc " x " d)) "" shape))

(def inspector-row (text color size)
  (label text :font-size size :color color :bg :transparent :width :fill))

(def asset-inspector (a)
  (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0.45
    (v-stack :width :fill :gap 0.18
      (inspector-row a.reference :white 9.5)
      (unless (empty? a.shape)
        (inspector-row
          (if (= a.tensor-kind "")
            (dims-text a.shape)
            (str a.tensor-kind "  " (dims-text a.shape)))
          :gray 9))
      (unless (= a.waves-per-set 0)
        (inspector-row
          (str a.set-count " sets x " a.waves-per-set " waves/set")
          :gray 9))
      (unless (empty? a.sets)
        (inspector-row (join-names a.sets) :dim 8.5))
      ;; Per-wave names matter most when there is no set structure to
      ;; summarize (single-set assets like basic-shapes).
      (when (and (not (empty? a.wave-names)) (empty? a.sets))
        (inspector-row (join-names a.wave-names) :dim 8.5))
      (unless (= a.source "")
        (inspector-row a.source :dim 8)))))

;; ── Tabs ──
;; A column of icon tabs down the left edge, as the browser sidebar has
;; (ui/browser.lisp `rail-tab-column`; that file is a render root, so these
;; are the sidebar's own copies of its look).
(def tab-button (name icon)
  (button ""
    :key (str "tab-" name)
    :variant :ghost
    :icon icon
    :active (= macro-sidebar.tab name)
    :width :fill
    :height 1.4
    :font-size 13
    :background-color '(rgba 1 1 1 0.0)
    :active-background-color :buffer-tab-selected-bg
    :border-color '(rgba 1 1 1 0.0)
    :highlight-color '(rgba 1 1 1 0.0)
    :shadow-color '(rgba 0 0 0 0.0)
    :corner-radius 8
    :on-click |x y r| (set! macro-sidebar.tab name)
    :color :fg-muted
    :active-color :fg))

(def settings-tab? ()
  (and eseq.seq-layout/views-rail (= macro-sidebar.tab "settings")))

;; The lists on top; the patch's settings at the foot of the column, apart
;; from them (with the views rail, where this sidebar carries the toolbar).
(def tab-column ()
  (box :key "icon-tabs" :width 3.8 :height :fill :padding 0
    (v-stack :key "icon-tabs-column" :width 3.0 :height :fill :gap 0.42
      (box :height 0.2)
      (box :width 3 (tab-button "macros" :dial))
      (box :width 3 (tab-button "assets" :waveform))
      (box :width 0 :height 0 :flex 1)
      (when eseq.seq-layout/views-rail
        (box :width 3 (tab-button "settings" :sliders)))
      (box :height 0.3))))

;; The showing tab's rows.
(def tab-list (items)
  (if (empty? items)
    (empty-message)
    (scroll :key "scroll" :width :fill :flex 1
      (tree
        :key "tree"
        :width :fill
        :background-color :buffer-bg
        :items items
        :expand-all true
        :focusable true
        :drag-type "dgen-macro"
        :selected-label (if (= editor.open-macro "") nil editor.open-macro)
        :selection-follows-external true
        :activate-parents true
        ;; Single click opens the macro view for "In Patch" rows: leaf
        ;; rows dispatch `select`, parent rows dispatch `toggle` (they
        ;; also expand or collapse). `activate` stays wired for
        ;; double-click / Enter, which works on Library rows too.
        :on-select (lambda (item) (click item))
        :on-toggle (lambda (item) (click item))
        :on-activate (lambda (item) (activate item))
        :on-modified-activate (lambda (item) (activate item))))))

;; The sidebar, top to bottom: the editor's one-line header (with the views
;; rail, where this buffer is the patch tab's sidebar and no toolbar row sits
;; over the canvas; ui/patch-toolbar.lisp `sidebar-header`, which ends in its
;; own hairline), the search field, a hairline, then the column of tabs
;; beside the showing tab's list, or the patch's settings. The layout under the toolbar is the browser
;; sidebar's.
;; The buffer root must stay keyless: a keyed root is annotated as an
;; explicit subtree root and EmitTree then routes the update as a subtree
;; replacement, which is dropped when the buffer has no tree yet.
;; Widget-only buffer: take the shared sequencer keymap (was an implicit host default).
(set-buffer-mode-for "*patch-macros*" "eseq.sequencer-keys/sequencer-keys")
(effect-buffer "*patch-macros*"
  (let ((selected-asset editor.selected-asset))
    (v-stack :width :fill :height :fill :gap 0 :flex 1
      ;; A subtree of its own: the header follows the compile state, which
      ;; flips on every edit, and must not rebuild the lists with it.
      (when eseq.seq-layout/views-rail
        (subtree :key "sidebar-header"
          (eseq.patch-toolbar/sidebar-header)))
      (box :height 0.25 :width 0)
      (h-stack :width :fill :gap 0 :align :center
        (box :width 0.45 :height 0)
        (box :width 0 :flex 1 :padding 0 (search-row))
        (box :width 0.25 :height 0))
      (box :height 0.25 :width 0)
      (hairline)
      ;; What is left under the search field (a :fill height here would be
      ;; the whole column, overflowing the buffer by it).
      (h-stack :width :fill :height 0 :gap 0.3 :flex 1 :align :stretch
        (box :width 0.55 :height 0)
        (tab-column)
        (box :width 0 :flex 1 :height :fill :padding 0
          (v-stack :width :fill :height :fill :gap 0.3
            (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
              (if (settings-tab?)
                (eseq.patch-toolbar/settings-panel)
                (tab-list (tab-items))))
            (when selected-asset
              (asset-inspector selected-asset)))))
      ;; The selected box or cable, at the foot (ui/patch-inspector.lisp):
      ;; nothing selected, nothing here, and the lists run to the bottom.
      ;; A subtree: a selection must not rebuild the lists.
      (when eseq.seq-layout/views-rail
        (subtree :key "node-inspector"
          (eseq.patch-inspector/sidebar-panel))))))
