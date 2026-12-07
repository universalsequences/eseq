;; ui/patch-macros.lisp — Sidebar for the patch editor (*patch-macros*).
;;
;; Four focused list tabs on the left icon rail plus Settings at the foot:
;;   - "patch"   (default): macros inside the root patch (local defmacros +
;;               imported library macros called from root), nested by call
;;               structure. Single-click opens that macro view; blue highlight
;;               mirrors editor.open-macro.
;;   - "params": the patch's (param ...) declarations grouped by @group.
;;               Single-click selects and centers that param box on the canvas
;;               so its attributes open in the bottom node inspector.
;;   - "library": saved defmacro packages with trailing tag pills in the tree,
;;               a tag filter bar, and a text preview card on click. Drag to
;;               insert onto the canvas; double-click or click Open to view.
;;   - "assets": file-backed tensor assets across Draft / User / Factory tiers.
;;               Single-click inspects the asset's metadata in asset-inspector;
;;               drag as "dgen-asset" to insert onto the canvas.
;;   - "settings" (with views-rail): patch run mode, surface, releases, Save as….
;;
;; MODULE NOTE (spec §10, S3b): this file is a RENDER ROOT — it registers the
;; *patch-macros* effect-buffer at top level. `import` EVALUATES its target, so
;; NEVER import this module from a library file; that would drag a UI root into
;; every VM that loads the importer.
(module eseq.patch-macros)
(import eseq.kinds :refer (editor))
(import eseq.view-kit :refer (listed? hairline))

(export macro-sidebar
        patch-tab-items
        params-tab-items
        library-tab-items
        assets-tab-items
        tab-items)

(def-kind macro-sidebar
  :key ()
  :state ((filter "")
          ;; Active tab: "patch", "params", "library", "assets", or "settings".
          (tab "patch")
          ;; Active tag filter on the Library tab ("" = all tags).
          (tag-filter "")
          ;; Show every tag chip in the Library filter bar (else top 8).
          (tags-expanded false)
          ;; Selected library macro name for the Library preview card.
          (selected-library-macro "")
          ;; Selected parameter name on the Parameters tab.
          (selected-param "")))

(def match? (text)
  (or (= macro-sidebar.filter "")
      (str-contains? text macro-sidebar.filter)))

(def any-tag-matches? (tags)
  (not (empty? (filter (lambda (t) (match? t)) tags))))

(def find-macro (name ms)
  (first (filter (lambda (m) (= m.name name)) ms)))

(def unique-in-order (xs)
  (reduce (lambda (acc x)
            (if (or (= x "") (listed? x acc)) acc (append acc (list x))))
    (list) xs))

(def take-n (n xs)
  (let ((count (if (< n (len xs)) n (len xs))))
    (map (lambda (i) (nth xs i)) (range 0 count))))

;; ── Patch tab: macros inside the root patch (nested by call graph) ──────────

(def macro-row (m kind icon detail click-opens kids)
  (let ((base (dict :label m.name
                    :name m.name
                    :kind kind
                    :icon icon
                    :click-opens click-opens
                    :drop-target false))
        (with-detail (if (= detail "") base (merge base :detail detail))))
    (if (empty? kids) with-detail (merge with-detail :children kids))))

;; Library macros inside the Patch tree can import other library macros; nest
;; those too. Rows in the Patch tab open on single click.
(def patch-lib-item (m depth)
  (macro-row m "library-macro" :package "lib" true (child-items m.calls depth)))

;; Depth-capped so a (malformed) cyclic call graph cannot recurse forever.
(def call-item (c depth)
  (let ((local (find-macro c editor.patch-macros)))
    (if local
      (patch-local-item local depth)
      (let ((lib (find-macro c editor.library-macros)))
        (when lib (patch-lib-item lib depth))))))

(def child-items (calls depth)
  (if (> depth 4)
    (list)
    (filter (lambda (x) (not (= x nil)))
      (map (lambda (c) (call-item c (+ depth 1))) calls))))

(def patch-local-item (m depth)
  (macro-row m "patch-macro" :dial "" true (child-items m.calls depth)))

;; Every name called by any local defmacro in the patch.
(def called-by-locals ()
  (reduce (lambda (all m) (append all m.calls)) (list) editor.patch-macros))

;; Top-level macros inside root:
;;   1. Local defmacros not called by another local defmacro (so uncalled
;;      helpers remain reachable alongside active roots).
;;   2. Imported library macros called directly from the root patch body, or
;;      imported by the patch and not already nested under a local defmacro.
(def patch-tab-items ()
  (if (= macro-sidebar.filter "")
    (let ((called (called-by-locals))
          (local-roots
            (map (lambda (m) (patch-local-item m 0))
                 (filter (lambda (m) (not (listed? m.name called)))
                         editor.patch-macros)))
          (lib-roots
            (map (lambda (m) (patch-lib-item m 0))
                 (filter (lambda (m)
                           (or m.used-at-root
                               (and m.used (not (listed? m.name called)))))
                         editor.library-macros))))
      (append local-roots lib-roots))
    (append
      (map (lambda (m) (macro-row m "patch-macro" :dial "" true (list)))
           (filter (lambda (m) (match? m.name)) editor.patch-macros))
      (map (lambda (m) (macro-row m "library-macro" :package "lib" true (list)))
           (filter (lambda (m) (and (or m.used m.used-at-root) (match? m.name)))
                   editor.library-macros)))))

;; ── Parameters tab: patch (param ...) forms grouped by @group ───────────────

(def param-row (p)
  (let ((row (dict :label p.name
                   :name p.name
                   :macro-name p.macro-name
                   :kind "patch-param"
                   :icon (if (= p.env "") :knob :lane)
                   :draggable false
                   :drop-target false)))
    (if (= p.detail "") row (merge row :detail p.detail))))

(def param-group-row (group-name params)
  (dict :label group-name
        :name (str "group:" group-name)
        :kind "param-group"
        :draggable false
        :drop-target false
        :children (map param-row params)))

(def params-tab-items ()
  (let ((matching (filter (lambda (p) (or (match? p.name) (match? p.group)))
                          editor.params))
        (groups (unique-in-order (map (lambda (p) p.group) matching)))
        (ungrouped (filter (lambda (p) (= p.group "")) matching)))
    (if (empty? groups)
      (map param-row matching)
      (let ((group-rows
              (map (lambda (g)
                     (param-group-row g (filter (lambda (p) (= p.group g)) matching)))
                   groups)))
        (if (empty? ungrouped)
          group-rows
          (append group-rows (list (param-group-row "Ungrouped" ungrouped))))))))

;; ── Library tab: saved defmacro library with tag pills + tag filter ─────────

(def library-macro-row (m)
  (let ((base (dict :label m.name
                    :name m.name
                    :kind "library-macro"
                    :icon :dial
                    :click-opens false
                    :drop-target false))
        (with-tags (if (empty? m.tags) base (merge base :tags m.tags))))
    (if m.used (merge with-tags :status-icon :check) with-tags)))

(def library-macro-matches? (m)
  (and (or (= macro-sidebar.tag-filter "")
           (listed? macro-sidebar.tag-filter m.tags))
       (or (match? m.name)
           (match? m.summary)
           (any-tag-matches? m.tags))))

(def library-tab-items ()
  (map library-macro-row (filter library-macro-matches? editor.library-macros)))

;; Count how many library macros carry `tag`.
(def tag-count (tag)
  (len (filter (lambda (m) (listed? tag m.tags)) editor.library-macros)))

;; Insert `tag` into `sorted` ordered by descending macro count.
(def insert-tag-by-freq (sorted tag count)
  (if (empty? sorted)
    (list (list tag count))
    (let ((head (first sorted)))
      (if (> count (nth head 1))
        (append (list (list tag count)) sorted)
        (append (list head) (insert-tag-by-freq (rest sorted) tag count))))))

(def all-library-tags ()
  (let ((unique (unique-in-order
                  (reduce (lambda (all m) (append all m.tags))
                    (list) editor.library-macros)))
        (ranked (reduce (lambda (acc t) (insert-tag-by-freq acc t (tag-count t)))
                  (list) unique)))
    (map (lambda (pair) (nth pair 0)) ranked)))

;; ── Assets tab: file-backed tensor assets ───────────────────────────────────

(def strip-json-ext (name)
  (let ((n (len name)))
    (if (and (> n 5) (= (substring name (- n 5) n) ".json"))
      (substring name 0 (- n 5))
      name)))

(def asset-dir (reference)
  (let ((parts (string-split reference "/")))
    (if (> (len parts) 1) (nth parts 0) "")))

(def asset-label (reference)
  (let ((parts (string-split reference "/")))
    (strip-json-ext (nth parts (- (len parts) 1)))))

(def asset-row (a)
  (dict :label (asset-label a.reference)
        :name a.reference
        :path a.reference
        :kind "patcher-asset"
        :icon :waveform
        :detail a.tier
        :tier a.tier
        :file a.reference
        :source-path a.source-path
        :drag-type "dgen-asset"
        :draggable true
        :drop-target false))

(def asset-group-row (dir assets)
  (dict :label dir
        :name (str "asset-dir:" dir)
        :kind "asset-group"
        :draggable false
        :drop-target false
        :children (map asset-row assets)))

(def assets-tab-items ()
  (let ((matching (filter (lambda (a) (or (match? a.reference) (match? a.tier)))
                          editor.assets))
        (dirs (unique-in-order (map (lambda (a) (asset-dir a.reference)) matching)))
        (root-assets (filter (lambda (a) (= (asset-dir a.reference) "")) matching)))
    (if (empty? dirs)
      (map asset-row matching)
      (let ((dir-rows
              (map (lambda (d)
                     (asset-group-row d
                       (filter (lambda (a) (= (asset-dir a.reference) d)) matching)))
                   dirs)))
        (append (map asset-row root-assets) dir-rows)))))

;; ── Active tab items & row interaction ──────────────────────────────────────

(def tab-items ()
  (if (= macro-sidebar.tab "params")
    (params-tab-items)
    (if (= macro-sidebar.tab "library")
      (library-tab-items)
      (if (= macro-sidebar.tab "assets")
        (assets-tab-items)
        (patch-tab-items)))))

(def open-macro! (name)
  (host-command "open-editor-macro-view" (dict :name name)))

(def focus-param! (item)
  (do
    (set! macro-sidebar.selected-param (get item :name))
    (host-command "focus-editor-param"
      (dict :name (get item :name)
            :macro (get item :macro-name)))))

(def activate (item)
  (let ((kind (get item :kind)))
    (if (or (= kind "patch-macro") (= kind "library-macro"))
      (open-macro! (get item :name))
      (if (= kind "patch-param")
        (focus-param! item)
        (if (= kind "patcher-asset")
          (host-command "inspect-editor-asset" (dict :reference (get item :name)))
          nil)))))

;; Single-click path per item kind:
;;   - Patch tab macros (:click-opens true): open macro view.
;;   - Library tab macros (:click-opens false): select & preview without leaving
;;     the canvas (drag inserts; double-click/Enter or Open button opens view).
;;   - Parameters: select and center that param box on the canvas.
;;   - Assets: inspect metadata in asset-inspector.
(def click (item)
  (let ((kind (get item :kind)))
    (if (= (get item :click-opens) true)
      (open-macro! (get item :name))
      (if (= kind "library-macro")
        (set! macro-sidebar.selected-library-macro (get item :name))
        (if (= kind "patch-param")
          (focus-param! item)
          (if (= kind "patcher-asset")
            (host-command "inspect-editor-asset" (dict :reference (get item :name)))
            nil))))))

;; ── Search box ──────────────────────────────────────────────────────────────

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

(def search-placeholder ()
  (if (= macro-sidebar.tab "params")
    "Search parameters..."
    (if (= macro-sidebar.tab "library")
      "Search macro library..."
      (if (= macro-sidebar.tab "assets")
        "Search assets..."
        "Search patch macros..."))))

(def search-row ()
  (box :width :fill :padding 0.15
    (text-input
      :key "search"
      :width :fill
      :value macro-sidebar.filter
      :placeholder (search-placeholder)
      :clearable true
      ;; Typing from the settings tab goes back to the default patch tab.
      :on-change (lambda (v)
                   (do
                     (set! macro-sidebar.filter v)
                     (when (= macro-sidebar.tab "settings")
                       (set! macro-sidebar.tab "patch"))))
      :height 1.5
      :font-size 11
      (macro-search-glass))))

(def empty-label ()
  (if (= macro-sidebar.tab "params")
    "No parameters yet"
    (if (= macro-sidebar.tab "library")
      "No matching library macros"
      (if (= macro-sidebar.tab "assets")
        "No assets yet"
        "No macros in patch"))))

(def empty-message ()
  (box :width :fill :padding 0.5 :align :center
    (label (empty-label)
      :font-size 9.5
      :color :gray
      :bg :transparent)))

;; ── Library tag filter bar ──────────────────────────────────────────────────

(def toggle-tag-filter! (tag)
  (set! macro-sidebar.tag-filter
    (if (= macro-sidebar.tag-filter tag) "" tag)))

(def library-tag-chip (tag)
  (let ((selected (= macro-sidebar.tag-filter tag)))
    (button tag
      :key (str "tag-chip-" tag)
      :variant :ghost
      :background-color (if selected :mixer-strip-selected-bg :mixer-control-bg)
      :color (if selected :fg :dim)
      :border-width 0.5
      :border-color (if selected :dim :border-inactive)
      :height 0.92
      :padding 0.42
      :font-size 8.5
      :corner-radius 5
      :on-click |x y r| (toggle-tag-filter! tag))))

(def library-tag-filter-bar ()
  (let ((all-tags (all-library-tags)))
    (when (not (empty? all-tags))
      (let ((limit 8)
            (expanded macro-sidebar.tags-expanded)
            (active macro-sidebar.tag-filter)
            (base (if (or expanded (<= (len all-tags) limit))
                    all-tags
                    (take-n limit all-tags)))
            (shown (if (and (not (= active "")) (not (listed? active base)))
                     (append base (list active))
                     base))
            (hidden (- (len all-tags) (len shown))))
        (box :width :fill :padding 0.25
          (wrap :width :fill :gap 0.2 :row-gap 0.16 :align :center
            (each (range 0 (len shown)) |i|
              (library-tag-chip (nth shown i)))
            (when (> hidden 0)
              (button (str "+" hidden)
                :key "tag-chip-more"
                :variant :ghost
                :background-color :transparent
                :color :dim
                :height 1.05
                :padding 0.4
                :font-size 9.0
                :corner-radius 6
                :on-click |x y r| (set! macro-sidebar.tags-expanded true)))
            (when (and expanded (> (len all-tags) limit))
              (button "less"
                :key "tag-chip-less"
                :variant :ghost
                :background-color :transparent
                :color :dim
                :height 1.05
                :padding 0.4
                :font-size 9.0
                :corner-radius 6
                :on-click |x y r| (set! macro-sidebar.tags-expanded false)))))))))

;; ── Text preview cards (Library macro & Asset inspector) ────────────────────

(def join-names (names)
  (reduce |acc n| (if (= acc "") n (str acc ", " n)) "" names))

(def dims-text (shape)
  (reduce |acc d| (if (= acc "") (str d) (str acc " x " d)) "" shape))

(def inspector-row (text color size)
  (label text :font-size size :color color :bg :transparent :width :fill :wrap true))

(def preview-pill (text)
  (box :padding 0.16 :padding-h 0.42 :corner-radius 5
    :background-color :mixer-control-bg
    :border-width 0.5 :border-color :border-inactive
    (label text :font-size 8.5 :color :fg :bg :transparent)))

(def library-macro-preview (m)
  (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0.45
    (v-stack :width :fill :gap 0.22
      (h-stack :width :fill :gap 0.3 :align :center
        (label m.name :font-size 9.5 :color :white :bg :transparent :width 0 :flex 1 :truncate true)
        (button "Open"
          :key "library-preview-open"
          :variant :secondary
          :height 1.1
          :font-size 9
          :color :fg
          :on-click |x y r| (open-macro! m.name))
        (button "×"
          :key "library-preview-close"
          :variant :ghost
          :height 1.1
          :width 1.4
          :font-size 10
          :color :dim
          :on-click |x y r| (set! macro-sidebar.selected-library-macro "")))
      (when (not (empty? m.tags))
        (wrap :width :fill :gap 0.2 :row-gap 0.14 :align :center
          (each (range 0 (len m.tags)) |i|
            (preview-pill (nth m.tags i)))))
      (unless (= m.summary "")
        (inspector-row m.summary :gray 9))
      (unless (empty? m.params)
        (inspector-row (str "in: " (join-names m.params)) :dim 8.5))
      (unless (empty? m.outputs)
        (inspector-row (str "out: " (join-names m.outputs)) :dim 8.5)))))

(def asset-inspector (a)
  (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0.45
    (v-stack :width :fill :gap 0.18
      (h-stack :width :fill :gap 0.3 :align :center
        (label a.reference :font-size 9.5 :color :white :bg :transparent :width 0 :flex 1 :truncate true)
        (button "×"
          :key "asset-inspector-close"
          :variant :ghost
          :height 1.1
          :width 1.4
          :font-size 10
          :color :dim
          :on-click |x y r| (host-command "inspect-editor-asset" (dict :reference ""))))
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

;; ── Tabs ────────────────────────────────────────────────────────────────────
;; A column of icon tabs down the left edge, matching the browser sidebar.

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

;; Lists on top (Patch macros, Parameters, Macro Library, Assets); patch
;; settings at the foot of the column (with the views rail).
(def tab-column ()
  (box :key "icon-tabs" :width 3.8 :height :fill :padding 0
    (v-stack :key "icon-tabs-column" :width 3.0 :height :fill :gap 0.42
      (box :height 0.2)
      (box :width 3 (tab-button "patch" :list))
      (box :width 3 (tab-button "params" :knob))
      (box :width 3 (tab-button "library" :package))
      (box :width 3 (tab-button "assets" :waveform))
      (box :width 0 :height 0 :flex 1)
      (when eseq.seq-layout/views-rail
        (box :width 3 (tab-button "settings" :sliders)))
      (box :height 0.3))))

(def selected-label-for-tab ()
  (if (= macro-sidebar.tab "params")
    (if (= macro-sidebar.selected-param "") nil macro-sidebar.selected-param)
    (if (= macro-sidebar.tab "library")
      (if (= macro-sidebar.selected-library-macro "") nil macro-sidebar.selected-library-macro)
      (if (= macro-sidebar.tab "assets")
        nil
        (if (= editor.open-macro "") nil editor.open-macro)))))

(def selected-path-for-tab ()
  (if (= macro-sidebar.tab "assets")
    (if editor.selected-asset editor.selected-asset.reference nil)
    nil))

;; The showing tab's rows.
(def tab-list (items)
  (let ((tab macro-sidebar.tab))
    (if (empty? items)
      (empty-message)
      (scroll :key (str "scroll-" tab) :width :fill :flex 1
        (tree
          :key (str "tree-" tab)
          :width :fill
          :background-color :buffer-bg
          :row-height 1.25
          :font-size 12
          :row-bg-alt '(rgba 0 0 0 0)
          :file-color :widget-label-fg
          :items items
          :expand-all true
          :focusable true
          :drag-type "dgen-macro"
          :selected-label (selected-label-for-tab)
          :selected-path (selected-path-for-tab)
          :selection-follows-external true
          :activate-parents (= tab "patch")
          ;; Single click behavior varies by tab (see `click`). In the Patch
          ;; tab, parent macro rows dispatch `toggle` so clicking them still
          ;; opens the macro view; in the Parameters tab, group folders toggle
          ;; collapse without firing focus.
          :on-select (lambda (item) (click item))
          :on-toggle (lambda (item) (click item))
          :on-activate (lambda (item) (activate item))
          :on-modified-activate (lambda (item) (activate item)))))))

;; The buffer root must stay keyless: a keyed root is annotated as an
;; explicit subtree root and EmitTree then routes the update as a subtree
;; replacement, which is dropped when the buffer has no tree yet.
;; Widget-only buffer: take the shared sequencer keymap (was an implicit host default).
(set-buffer-mode-for "*patch-macros*" "eseq.sequencer-keys/sequencer-keys")
(effect-buffer "*patch-macros*"
  (let ((selected-asset editor.selected-asset)
        (selected-lib (if (= macro-sidebar.tab "library")
                        (find-macro macro-sidebar.selected-library-macro editor.library-macros)
                        nil)))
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
            (when (= macro-sidebar.tab "library")
              (library-tag-filter-bar))
            (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
              (if (settings-tab?)
                (eseq.patch-toolbar/settings-panel)
                (tab-list (tab-items))))
            (when selected-lib
              (library-macro-preview selected-lib))
            (when (and selected-asset (not (settings-tab?)) (not (= macro-sidebar.tab "library")))
              (asset-inspector selected-asset)))))
      ;; The selected box or cable, at the foot (ui/patch-inspector.lisp):
      ;; nothing selected, nothing here, and the lists run to the bottom.
      ;; A subtree: a selection must not rebuild the lists.
      (when eseq.seq-layout/views-rail
        (subtree :key "node-inspector"
          (eseq.patch-inspector/sidebar-panel))))))
