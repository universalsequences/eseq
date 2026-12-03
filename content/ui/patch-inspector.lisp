;; ui/patch-inspector.lisp — The patch editor's inspector (*patch-inspector*).
;;
;; Shows the selected patcher boxes (docs/patcher-workspace-spec.md §6): the
;; operator's documentation with a line per inlet, and each attribute it
;; declares (plus any the box carries) as an editable field. The box text
;; itself is edited on the canvas. One box: its values. Several: the attributes of their
;; shared operator, a value shown when they agree, and a write sets every
;; box, one undo step. Edits rewrite box text through the patcher
;; (`patcher-set-node-texts`), so the inspector holds nothing the boxes do
;; not; a field commits on Enter.
;;
;; The selection is the host's `editor` kind (`selected-node-ids`,
;; `selected-node-texts`), mirrored from the patcher's render pass.
;;
;; MODULE NOTE (spec §10, S3b): this file is a RENDER ROOT — it registers the
;; *patch-inspector* effect-buffer at top level. NEVER import it from a
;; library file.
(module eseq.patch-inspector)
(import eseq.kinds :refer (editor))
(import eseq.view-kit :refer (hairline nothing))

(export patch-inspector
        set-attribute!
        anything-selected?
        sidebar-panel)

;; The field being typed in (an attribute key) and its
;; draft, until Enter commits it. A selection change drops it.
(def-kind patch-inspector
  :key ()
  :state ((field "")
          (draft "")
          (selection "")
          ;; In the sidebar: also list the attributes no selected box sets.
          (expanded-for "")))

(def selection-key ()
  (str editor.selected-node-ids))

;; Guard inspector-local draft/expand state against the active selection key
;; on read instead of mutating `def-kind` state inside render bodies (which
;; triggered a second reactive pass on every node selection).
(def selection-matches? ()
  (= patch-inspector.selection (selection-key)))

(def selected-count () (len editor.selected-node-ids))

(def all? (pred xs)
  (= (len (filter (lambda (x) (not (pred x))) xs)) 0))

;; Every selected box is a number literal.
(def constants? (parsed-nodes)
  (all? (lambda (p) (and p (get p :constant))) parsed-nodes))

(def constant-badge (text)
  (box :padding 0.25 :corner-radius 6 :background-color :mixer-control-bg
    (label text :font-size 11 :color :fg :bg :transparent)))

;; The patch's own or library defmacro named `op`, or nil.
(def macro-of (op)
  (first (filter (lambda (m) (= m.name op))
                 (append editor.patch-macros editor.library-macros))))

(def tag (text)
  (box :padding 0.2 :corner-radius 6 :background-color :mixer-control-bg
    (label text :font-size 9.5 :color :dim :bg :transparent)))

(def op-of-parsed (p)
  (if p (get p :op) ""))

;; The one operator every selected box shares, or "".
(def shared-op (parsed-nodes)
  (let ((op (op-of-parsed (nth parsed-nodes 0))))
    (if (all? (lambda (p) (= (op-of-parsed p) op)) parsed-nodes) op "")))

(def attr-value-of (p key)
  (if p
    (let ((hit (filter (lambda (kv) (= (nth kv 0) key)) (get p :attrs))))
      (if (> (len hit) 0) (nth (nth hit 0) 1) ""))
    ""))

;; The selected boxes' shared value for `key`, or nil when they differ.
(def shared-value (parsed-nodes key)
  (let ((v (attr-value-of (nth parsed-nodes 0) key)))
    (if (all? (lambda (p) (= (attr-value-of p key) v)) parsed-nodes) v nil)))

;; The attribute keys to show: the operator's declared ones, then any other
;; the first box carries.
(def attribute-keys (op parsed-nodes)
  (let ((declared (patcher-operator-attributes op))
        (p (nth parsed-nodes 0))
        (carried (if p (map (lambda (kv) (nth kv 0)) (get p :attrs)) '())))
    (reduce (lambda (keys k) (if (all? (lambda (x) (not (= x k))) keys) (append keys (list k)) keys))
      declared carried)))

;; ── Writes ──

(def set-attribute! (key value)
  :doc "Set attribute `key` (such as @min) of every selected box to `value`; empty removes it."
  (do
    (set! patch-inspector.selection (selection-key))
    (set! patch-inspector.field "")
    (patcher-set-node-texts
      (map (lambda (i)
             (list (nth editor.selected-node-ids i)
                   (patcher-node-set-attr (nth editor.selected-node-texts i) key value)))
           (range 0 (selected-count))))))

;; ── Pieces ──

(def field-value (field current)
  (if (and (selection-matches?) (= patch-inspector.field field)) patch-inspector.draft current))

(def field-input (field current placeholder commit)
  (text-input
    :key (str "patch-inspector-" field)
    :width :fill
    :value (field-value field current)
    :placeholder placeholder
    :on-change (lambda (v)
                 (do (set! patch-inspector.selection (selection-key))
                     (set! patch-inspector.field field)
                     (set! patch-inspector.draft v)))
    :on-submit (lambda () (commit (field-value field current)))
    :height 1.4
    :font-size 11))

(def row (label-text input)
  (h-stack :width :fill :gap 0.6 :align :center
    ;; Wide enough for the manifest's longest name (@mod-resolved-symbol);
    ;; in the sidebar, as wide as leaves the value room.
    (box :width (if (eseq.seq-layout/views-rail-showing?) 9 16)
      (label label-text :font-size 10.5 :color :dim :bg :transparent))
    ;; Width from the row, not the value: a long box text would otherwise
    ;; widen every row past the tile.
    (box :flex 1 :width 1 input)))

(def attribute-row (parsed-nodes key)
  (let ((v (shared-value parsed-nodes key)))
    (row key
      (field-input key (if (= v nil) "" v) (if (= v nil) "mixed" "")
        (lambda (value) (set-attribute! key value))))))

(def section (title)
  (label title :font-size 10 :color :dim :bg :transparent))

;; An inlet or outlet: its index, name and kind, then what it does.
(def port-row (i port inlet)
  (v-stack :width :fill :gap 0.1
    (h-stack :width :fill :gap 0.5 :align :center
      (label (str (+ i 1)) :font-size 10.5 :color :dim :bg :transparent)
      (label (if (= (get port :name) "") "—" (get port :name))
        :font-size 11 :color :fg :bg :transparent)
      (if (= (get port :kind) "")
        (box :width 0 :height 0)
        (label (get port :kind) :font-size 9.5 :color :dim :bg :transparent))
      (if (or (not inlet) (get port :required))
        (box :width 0 :height 0)
        (label "optional" :font-size 9.5 :color :dim :bg :transparent)))
    (if (= (get port :summary) "")
      (box :width 0 :height 0)
      (label (get port :summary) :font-size 10 :color :dim :bg :transparent :wrap true :width :fill))))

(def ports-section (title ports inlet)
  (if (= (len ports) 0)
    (box :width 0 :height 0)
    (v-stack :width :fill :gap 0.35
      (section title)
      (each (range 0 (len ports)) |i| (port-row i (nth ports i) inlet)))))

;; The operator's manifest docs; a macro or unknown operator has none.
(def docs-section (op)
  (let ((docs (if (= op "") nil (patcher-operator-doc op))))
    (if docs
      (v-stack :width :fill :gap 0.6
        (if (= (get docs :summary) "")
          (box :width 0 :height 0)
          (label (get docs :summary) :font-size 10.5 :color :fg :bg :transparent :wrap true :width :fill))
        ;; A tensor shape (int[]) is typed in the box, not cabled.
        (ports-section "Arguments" (filter (lambda (p) (= (get p :kind) "int[]")) (get docs :inputs)) true)
        (ports-section "Inlets" (filter (lambda (p) (not (= (get p :kind) "int[]"))) (get docs :inputs)) true)
        (ports-section "Outlets" (get docs :outputs) false))
      (box :width 0 :height 0))))

(def hint (text)
  (box :width :fill :height :fill :padding 1 :h-align :center :v-align :center
    (label text :font-size 11 :color :dim :bg :transparent)))

;; A macro box: its name tagged macro, its summary and inlets (its params),
;; and Expand, which opens its view (the toolbar's back arrow returns).
(def macro-body (op m)
  (v-stack :width :fill :gap 0.6
    (h-stack :width :fill :gap 0.5 :align :center
      (label op :font-size 12 :color :fg :bg :transparent)
      (tag (if m.library "library macro" "macro"))
      (box :height 0 :flex 1)
      (button "Expand" :variant :secondary :height 1.4 :font-size 10.5
        :on-click |x y r| (host-command "open-editor-macro-view" (dict :name op))
        :color :fg))
    (if (= m.summary "")
      (box :width 0 :height 0)
      (label m.summary :font-size 10.5 :color :fg :bg :transparent :wrap true :width :fill))
    (ports-section "Inlets"
      (map (lambda (p) (dict :name p :kind "" :required true :summary "")) m.params) true)
    (ports-section "Outlets"
      (map (lambda (p) (dict :name p :kind "" :required true :summary "")) m.outputs) false)))

;; A number box: "constant" with its value (one box) or a count (several).
(def constant-body (parsed-nodes)
  (h-stack :width :fill :gap 0.5 :align :center
    (label "constant" :font-size 12 :color :fg :bg :transparent)
    (if (= (selected-count) 1)
      (constant-badge (get (nth parsed-nodes 0) :op))
      (label (str (selected-count) " boxes") :font-size 10 :color :dim :bg :transparent))))

;; A compiled shape, `kind|dims|lanes` from the host: the kind as text, the
;; dims as a badge (`[8 1]`, or `scalar`), the lane count dimmed.
(def shape-view (encoded)
  (let ((parts (string-split encoded "|"))
        (part (lambda (i) (if (> (len parts) i) (nth parts i) ""))))
    (h-stack :gap 0.5 :align :center
      (label (part 0) :font-size 11.5 :color :fg :bg :transparent)
      (if (= (part 1) "")
        (box :width 0 :height 0)
        ;; Tensor dims take the tensor-cable colour, so the badge reads as
        ;; the cable it describes; `scalar` stays neutral.
        (let ((tensor (= (substring (part 1) 0 1) "[")))
          (box :padding 0.25 :corner-radius 12
            :background-color (if tensor :patcher-tensor-cable :mixer-control-bg)
            (label (part 1) :v-align :center :font-size 11 :color (if tensor :buffer-bg :fg) :bg :transparent))))
      (if (= (part 2) "")
        (box :width 0 :height 0)
        (label (part 2) :font-size 10.5 :color :dim :bg :transparent)))))

;; A selected cable: what flows through it (compiled kind, shape, lanes)
;; and where it runs (docs/patcher-tensor-cables-spec.md §6).
(def cable-selected? ()
  (> (len editor.selected-cable) 0))

(def cable-body ()
  (v-stack :width :fill :gap 0.6
    (label "Cable" :font-size 12 :color :fg :bg :transparent)
    (shape-view (nth editor.selected-cable 0))
    (v-stack :width :fill :gap 0.2
      (row "from" (label (nth editor.selected-cable 1) :font-size 11 :color :dim :bg :transparent))
      (row "to" (label (nth editor.selected-cable 2) :font-size 11 :color :dim :bg :transparent)))))

;; A node's compiled output: `Output  signal-tensor [8] · 8 lanes`.
(def output-row ()
  (if (= (selected-count) 1)
    (row "output"
      (shape-view (if (> (len editor.selected-node-shapes) 0) (nth editor.selected-node-shapes 0) "shape unknown||")))
    (box :width 0 :height 0)))

(def inspector-body ()
  (if (= (selected-count) 0)
    (if (cable-selected?) (cable-body) (hint "No nodes selected"))
    (let ((parsed-nodes (map patcher-node-parse editor.selected-node-texts)))
      (if (constants? parsed-nodes)
        (constant-body parsed-nodes)
        (let ((op (shared-op parsed-nodes))
              (macro (if (= (selected-count) 1) (macro-of (shared-op parsed-nodes)) nil)))
          (if macro
            (macro-body op macro)
            (let ((keys (if (= op "") '() (attribute-keys op parsed-nodes))))
              (v-stack :width :fill :gap 0.35
                (h-stack :width :fill :gap 0.5 :align :center
                  (label (if (= op "") "mixed selection" op) :font-size 12 :color :fg :bg :transparent)
                  (if (> (selected-count) 1)
                    (label (str (selected-count) " boxes") :font-size 10 :color :dim :bg :transparent)
                    (box :width 0 :height 0)))
                (output-row)
                (docs-section op)
                (if (= (len keys) 0)
                  (box :width 0 :height 0)
                  (attributes-section parsed-nodes keys))))))))))

;; An attribute some selected box carries.
(def attribute-set? (parsed-nodes key)
  (not (all? (lambda (p) (= (attr-value-of p key) "")) parsed-nodes)))

;; Every attribute the operator declares is a field in the inspector's own
;; tile. In the sidebar that is a long run of empty fields under a short
;; panel, so only the ones in use show until the rest are asked for.
(def attributes-section (parsed-nodes keys)
  (let ((all-attrs (= patch-inspector.expanded-for (selection-key)))
        (brief (and (eseq.seq-layout/views-rail-showing?) (not all-attrs)))
        (shown (if brief (filter (lambda (k) (attribute-set? parsed-nodes k)) keys) keys))
        (more (- (len keys) (len shown))))
    (v-stack :width :fill :gap 0.35
      (section "Attributes")
      (each shown |key| (attribute-row parsed-nodes key))
      (when (> more 0)
        (button (str "+ " more " more")
          :key "patch-inspector-more-attributes"
          :variant :ghost
          :height 1.2
          :font-size 10
          :color :dim
          :on-click |x y r| (set! patch-inspector.expanded-for (selection-key)))))))

;; ── In the sidebar ──
;; With the views rail the inspector has no tile of its own (it took the
;; device panel's width): it is the foot of the patch tab's sidebar
;; (ui/patch-macros.lisp), there while a box or a cable is selected and gone
;; otherwise, when the lists run to the bottom.
(def anything-selected? ()
  (or (> (selected-count) 0) (cable-selected?)))

;; As tall as what it shows, no scroller of its own: the buffer scrolls.
(def sidebar-panel ()
  (if (anything-selected?)
    (v-stack :width :fill :gap 0
      (hairline)
      ;; A padded :fill box, not a flex column between spacers: the
      ;; wrapping doc lines are measured at the width they are given, and
      ;; a flex child has none yet, so each would count a row per letter.
      (box :width :fill :padding 0.7 (inspector-body)))
    (nothing)))

(set-buffer-mode-for "*patch-inspector*" "eseq.sequencer-keys/sequencer-keys")
(effect-buffer "*patch-inspector*"
  (box :width :fill :height :fill :padding 0.6 :background-color :buffer-bg
    ;; The empty hint centers in the tile; a scroll has no height to center in.
    (if (and (= (selected-count) 0) (not (cable-selected?)))
      (hint "No nodes selected")
    (scroll :key "patch-inspector-scroll" :width :fill :flex 1
      ;; Clear of the tile's rounded edge, and of the scrollbar on the right.
      (h-stack :width :fill :gap 0 :padding-top 0.6 :padding-bottom 0.6
        (box :width 0.8 :height 1)
        (box :flex 1 :width 1 (inspector-body))
        (box :width 1.6 :height 1))))))
