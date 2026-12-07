;; alez.neural.cascade — Cascading Multi-Target P-Lock Graph Sequencer (`cascade`).
;;
;; A graph-mode parameter-lock sequencer built on the same energy / coupling /
;; dampening / recovery substrate as `alez/neural:neural`, generalized to propagate
;; two normalized scalar carriers across edges:
;;   - `acc` (aux0): accumulating carrier with fold / wrap / clamp / reset boundary
;;   - `dec` (aux1): decaying carrier with multiplicative decay / reset
;;
;; Click `map` on any neuron row to arm non-owning p-lock mapping mode: every
;; lockable parameter across track instruments, track audio FX, and rack
;; macros/slots highlights in teal. Click as many parameters as you want (even
;; across different tracks) to map them to that neuron—without freezing or
;; owning the knobs. Edit each target's carrier (`acc`/`dec`/`mul`/`inv`),
;; `[lo, hi]` range, and curve in the inline drawer below.

(module alez.neural.cascade)

(import alez.neural.cascade-core :refer (csc-max-nodes csc-acc-modes csc-carriers csc-curves
                                         csc-num-or csc-str-or
                                         csc-clamp csc-default-targets csc-node-targets))
(import eseq.kinds :refer (tracks track-number graphs graph-of graph-param-named
                           graph-max-poly-selection-options))
(import eseq.view-kit :refer (rgb-part index-of nothing))
(import eseq.effects.param-controls :as pc)
(import eseq.glance)
(import eseq.graph-kit :refer (route-options node-route-label set-route-label!
                               weight-rows set-weight! column res-options set-param-on-nodes!))

(export csc-panel csc-init-defaults csc-toggle-target! csc-arm-owner csc-toggle-arm!)

(def csc-min-nodes 1)
(def csc-kind-id "alez/neural:cascade")
(def csc-route-off-color (list 0.20 0.21 0.23))

;; Per-parameter color palette shared between row `sending` chips and mapping
;; drawer swatches: each unique `(track, param)` across the cascade gets a
;; consistent color so the same parameter is traceable across neurons.
(def csc-param-chip-palette
  (list (rgba 0.10 0.68 0.64 0.48)
        (rgba 0.84 0.50 0.12 0.50)
        (rgba 0.56 0.34 0.88 0.50)
        (rgba 0.84 0.30 0.36 0.50)
        (rgba 0.20 0.54 0.88 0.50)
        (rgba 0.18 0.68 0.36 0.48)
        (rgba 0.80 0.28 0.64 0.50)
        (rgba 0.74 0.66 0.16 0.48)))

(def csc-param-swatch-palette
  (list (rgba 0.20 0.88 0.82 1.0)
        (rgba 0.96 0.68 0.26 1.0)
        (rgba 0.74 0.56 0.98 1.0)
        (rgba 0.96 0.46 0.50 1.0)
        (rgba 0.42 0.74 0.98 1.0)
        (rgba 0.34 0.88 0.52 1.0)
        (rgba 0.94 0.48 0.80 1.0)
        (rgba 0.90 0.84 0.34 1.0)))

(def csc-target-key (t)
  (str (round (csc-num-or (get t :track) -1)) "|" (csc-str-or (get t :param) "")))

(def csc-palette-keys (targets count)
  (reduce
    (lambda (acc ni)
      (reduce
        (lambda (keys t)
          (let ((k (csc-target-key t)))
            (if (or (= k "-1|") (>= (index-of keys k) 0))
              keys
              (append keys (list k)))))
        acc
        (csc-node-targets targets ni)))
    (list)
    (range 0 count)))

(def csc-target-color-index (palette-keys t)
  (let ((i (index-of palette-keys (csc-target-key t))))
    (mod (if (>= i 0) i 0) (len csc-param-chip-palette))))

(def csc-target-chip-color (palette-keys t)
  (nth csc-param-chip-palette (csc-target-color-index palette-keys t)))

(def csc-target-swatch-color (palette-keys t)
  (nth csc-param-swatch-palette (csc-target-color-index palette-keys t)))

(def csc-node-chip-colors (self idx palette-keys)
  (map (lambda (t) (csc-target-chip-color palette-keys t))
       (filter (lambda (t)
                 (and (>= (round (csc-num-or (get t :track) -1)) 0)
                      (not (= (csc-str-or (get t :param) "") ""))))
               (csc-node-targets self.targets idx))))

;; ── document helpers ───────────────────────────────────────────────────────

(def csc-update-nth (xs idx f)
  (map (lambda (i) (if (= i idx) (f (nth xs i)) (nth xs i)))
       (range 0 (len xs))))

(def csc-padded-targets (targets)
  (let ((base (if (list? targets) targets (list))))
    (if (>= (len base) csc-max-nodes)
      base
      (append base (map (lambda (i) (list)) (range (len base) csc-max-nodes))))))

(def csc-set-node-targets! (self idx f)
  (set! self.targets
    (csc-update-nth (csc-padded-targets self.targets) idx
      (lambda (prev) (f (if (list? prev) prev (list)))))))

(def csc-target-matches? (t track param)
  (and (= (round (csc-num-or (get t :track) -1)) track)
       (= (csc-str-or (get t :param) "") param)))

(def csc-node-has-target? (self idx track param)
  (not (empty?
         (filter (lambda (t) (csc-target-matches? t track param))
                 (csc-node-targets self.targets idx)))))

(def csc-toggle-target! (self idx spec)
  (let ((track (round (csc-num-or (get spec :track) -1)))
        (param (csc-str-or (get spec :param) ""))
        (lo (csc-num-or (get spec :min) 0))
        (hi (csc-num-or (get spec :max) 1))
        (exp? (get spec :exp)))
    (if (and (>= track 0) (not (= param "")))
      (csc-set-node-targets! self idx
        (lambda (prev)
          (if (not (empty? (filter (lambda (t) (csc-target-matches? t track param)) prev)))
            (filter (lambda (t) (not (csc-target-matches? t track param))) prev)
            (append prev
              (list (dict :track track
                          :param param
                          :carrier (if (= (mod (len prev) 2) 0) "acc" "dec")
                          :lo lo
                          :hi hi
                          :curve (if exp? "exp" "lin")))))))
      nil)))

(def csc-update-target! (self node-idx target-idx patch-fn)
  (csc-set-node-targets! self node-idx
    (lambda (prev) (csc-update-nth prev target-idx patch-fn))))

(def csc-remove-target! (self node-idx target-idx)
  (csc-set-node-targets! self node-idx
    (lambda (prev)
      (reduce
        (lambda (acc i)
          (if (= i target-idx) acc (append acc (list (nth prev i)))))
        (list)
        (range 0 (len prev))))))

(def csc-arm-owner (self idx)
  (str "cascade/" self.id "/node/" idx))

(def csc-toggle-arm! (self idx)
  (let ((owner (csc-arm-owner self idx)))
    (let ((now-armed
            (pc/plock-map-toggle-arm!
              owner
              (str "node " idx)
              (lambda (track param) (csc-node-has-target? self idx track param))
              (lambda (spec) (csc-toggle-target! self idx spec)))))
      (if now-armed
        (do
          (set! self.focused-node idx)
          (set! self.show-mappings true)
          true)
        false))))

(def csc-armed-node (self count)
  (first (filter (lambda (i) (pc/plock-map-armed-for? (csc-arm-owner self i)))
                 (range 0 count))))

(def csc-total-targets (self count)
  (reduce (lambda (acc i) (+ acc (len (csc-node-targets self.targets i))))
          0 (range 0 count)))

(def csc-pick-starter-param (track-idx)
  (let ((items (track-param-targets track-idx)))
    (if (empty? items)
      nil
      (let ((pref (first (filter (lambda (it)
                                   (let ((lbl (string-downcase (get it :label))))
                                     (or (string-contains? lbl "cutoff")
                                         (string-contains? lbl "freq")
                                         (string-contains? lbl "macro")
                                         (string-contains? lbl "speed"))))
                                 items))))
        (or pref (first items))))))

(def csc-init-defaults (self)
  (let ((count (max csc-min-nodes
                 (min csc-max-nodes (round (graph-config-value self :node-count))))))
    (do
      (for-each
        (lambda (r) (graph-edge self :from r :to (mod (+ r 1) count) :weight 1))
        (range 0 count))
      (graph-node self 0 :seed-on-reset 1)
      (let ((starter (csc-pick-starter-param 0)))
        (if starter
          (let ((lbl (get starter :label))
                (lo (get starter :min))
                (hi (get starter :max))
                (exp? (get starter :exp)))
            (do
              (csc-set-node-targets! self 0
                (lambda (_)
                  (list (dict :track 0 :param lbl :carrier "acc"
                              :lo lo :hi hi :curve (if exp? "exp" "lin")))))
              (set! self.focused-node 0)
              (set! self.show-mappings true)))
          nil)))))

;; ── UI helpers ─────────────────────────────────────────────────────────────

(def csc-row-height 1.0)
(def csc-row-gap 0.22)
(def csc-panel-padding 0.85)
(def csc-matrix-col-gap 0.35)
(def csc-route-bar-w 0.28)
(def csc-node-w 1.6)
(def csc-map-w 6.4)
(def csc-route-w 7.6)
(def csc-bound-w 6.4)
(def csc-res-w 5.8)
(def csc-dly-w 4.0)
(def csc-num-w 4.8)
(def csc-toggle-w 3.4)
(def csc-values-w 14.2)

(def csc-matrix-data-height (count)
  (+ (* count csc-row-height)
     (* (max 0 (- count 1)) csc-row-gap)))

(def csc-matrix-spacer-height ()
  (+ -0.5 (max 0 (- (+ csc-panel-padding csc-row-height csc-row-gap) csc-matrix-col-gap))))

(def csc-num (key value lo hi stp dec on-change)
  (number-picker
    :key key
    :value value :min lo :max hi :step stp :decimals dec
    :width csc-num-w :height csc-row-height :font-size 9
    :on-change on-change))

(def csc-pick (key value options width on-change)
  (dropdown
    :key key
    :value value :options options
    :width width :height csc-row-height :font-size 8
    :on-change on-change))

(def csc-toggle (key width value on-change)
  (box
    :width width :height csc-row-height
    :padding 0 :h-align :center :v-align :center
    (toggle
      :key key
      :value value
      :color :teal
      :off-color :mixer-strip-bg
      :knob-color "#e8ecf4"
      :off-knob-color "#d8dde8"
      :on-change on-change)))

(def csc-track-label (track-idx)
  (if (< track-idx 0)
    "Off"
    (let ((ts (tracks)))
      (let ((t (if (< track-idx (len ts)) (nth ts track-idx) nil)))
        (if t (str (track-number t) " " t.name) (str "Track " (+ track-idx 1)))))))

(def csc-short-param (label)
  (if (= label "")
    "—"
    (let ((parts (string-split label ":")))
      (if (> (len parts) 2)
        (str (nth parts 1) ":" (nth parts 2))
        (if (= (len parts) 2)
          (nth parts 1)
          label)))))

(defwidget csc-route-strip
  :width 0.28 :height 1.0
  :paint-margin 0.08
  :state (active track-r track-g track-b)
  :shader
  (sdf/fill (sdf/rounded-rect width height 0.08)
    (material
      :color (if (= active 1)
        (rgba track-r track-g track-b 1.0)
        (rgba track-r track-g track-b 0.55)))))

(def csc-route-bar (n)
  (let ((t n.route)
        (ch (lambda (i) (if t (rgb-part t.color i) (nth csc-route-off-color i)))))
    (box
      :key (str "csc-route-color-" n.index)
      :width csc-route-bar-w :height csc-row-height
      :background "csc-route-strip"
      :active (if t 1 0)
      :track-r (ch 0) :track-g (ch 1) :track-b (ch 2))))

(def csc-node-param (n name lo hi stp dec)
  (let ((p (graph-param-named n name)))
    (csc-num (str "csc-" name "-" n.index) #'p.value lo hi stp dec
      (lambda (v) (set! p.value v)))))

(def csc-node-switch (n name)
  (let ((p (graph-param-named n name)))
    (csc-toggle (str "csc-" name "-" n.index) csc-toggle-w #'p.value
      (lambda (on) (set! p.value (if on 1 0))))))

(def csc-global-param (g count key name lo hi stp dec)
  (let ((p (graph-param-named (first g.nodes) name)))
    (csc-num key #'p.value lo hi stp dec
      (lambda (v) (set-param-on-nodes! g count name v)))))

(def csc-lock-values (self n palette-keys)
  (let ((chip-colors (csc-node-chip-colors self n.index palette-keys)))
    (subtree :key (str "csc-lock-values-run-" n.index)
      (h-stack :gap 0
        (let ((vals n.lock-values))
          (number-list
            :key (str "csc-lock-values-" n.index)
            :debug-name (str "csc-lock-values-" n.index)
            :count (len vals)
            :values (map first vals)
            :levels (map (lambda (v) (nth v 1)) vals)
            :compact true
            :chip-width 3.4
            :gap 0.2
            :min-alpha 0.45
            :chip-color :mixer-strip-selected-bg
            :chip-colors chip-colors
            :color :foreground
            :font-size 8
            :width csc-values-w
            :height csc-row-height))))))

(def csc-hdr (text width)
  (label text :width width :height 1.0 :font-size 8 :h-align :center :color :dim :bg :transparent))

(def csc-header (compact)
  (h-stack :gap 0.35 :align :center
    (label "" :width csc-route-bar-w :height 1.0 :font-size 1 :bg :transparent)
    (csc-hdr "#" csc-node-w)
    (csc-hdr "targets" csc-map-w)
    (csc-hdr "seed rt" csc-route-w)
    (unless compact (csc-hdr "seed" csc-toggle-w))
    (unless compact (csc-hdr "rst" csc-toggle-w))
    (csc-hdr "dly" csc-dly-w)
    (csc-hdr "acc Δ" csc-num-w)
    (unless compact (csc-hdr "bound" csc-bound-w))
    (unless compact (csc-hdr "dec ×" csc-num-w))
    (unless compact (csc-hdr "d-rst" csc-toggle-w))
    (unless compact (csc-hdr "damp" csc-num-w))
    (unless compact (csc-hdr "recov" csc-num-w))
    (unless compact (csc-hdr "res" csc-res-w))
    (unless compact
      (label "sending" :width csc-values-w :height 1.0 :font-size 8 :h-align :left :color :dim :bg :transparent))))

(def csc-row (self n route-menu palette-keys compact)
  (let ((idx n.index)
        (ntargets (len (csc-node-targets self.targets idx)))
        (armed (pc/plock-map-armed-for? (csc-arm-owner self idx)))
        (focused (= self.focused-node idx)))
    (box
      :key (str "csc-row-" idx)
      :height csc-row-height :padding 0
      :selected (or (= self.selected-node idx) armed)
      :background-color :transparent
      :selected-background-color :mixer-strip-selected-bg
      :corner-radius 4
      (h-stack :gap 0.35 :align :center
        (csc-route-bar n)
        (button (str idx)
          :key (str "csc-idx-" idx)
          :width csc-node-w :height csc-row-height :font-size 9 :corner-radius 3
          :background-color (if focused (rgba 0.12 0.72 0.68 0.22) :transparent)
          :border-color :transparent
          :color (if focused :teal :dim)
          :on-click (lambda (event)
            (do
              (set! self.focused-node idx)
              (set! self.show-mappings true))))
        (button (if (> ntargets 0) (str "map · " ntargets) "map")
          :key (str "csc-map-" idx)
          :debug-name (str "csc-map-" idx)
          :width csc-map-w :height csc-row-height :font-size 8.0 :corner-radius 4
          :active (if armed 1 0)
          :background-color :bg
          :active-background-color (rgba 0.16 0.84 0.78 1.0)
          :border-width (if armed 1 0)
          :border-color (if armed (rgba 0.32 0.96 0.90 1.0) :transparent)
          :color (if (> ntargets 0) :teal :dim)
          :active-color :black
          :on-click (lambda (event) (csc-toggle-arm! self idx)))
        (csc-pick (str "csc-route-" idx) (node-route-label n) route-menu csc-route-w
          (lambda (label) (set-route-label! n label)))
        (unless compact
          (csc-toggle (str "csc-seed-" idx) csc-toggle-w #'n.seed-route
            (lambda (on) (set! n.seed-route on))))
        (unless compact
          (csc-toggle (str "csc-rst-seed-" idx) csc-toggle-w (> n.seed-on-reset 0)
            (lambda (on) (set! n.seed-on-reset (if on 1 0)))))
        (number-picker :key (str "csc-delay-" idx) :value #'n.delay :min 0 :max 16 :step 1 :decimals 0
          :width csc-dly-w :height csc-row-height :font-size 9
          :on-change (lambda (v) (set! n.delay v)))
        (csc-node-param n "acc-delta" -1 1 0.01 2)
        (unless compact
          (let ((mode-p (graph-param-named n "acc-mode"))
                (mode-idx (csc-clamp (round mode-p.value) 0 (- (len csc-acc-modes) 1))))
            (csc-pick (str "csc-acc-mode-" idx) (nth csc-acc-modes mode-idx) csc-acc-modes csc-bound-w
              (lambda (v) (set! mode-p.value (index-of csc-acc-modes v))))))
        (unless compact (csc-node-param n "dec-decay" 0 2 0.01 2))
        (unless compact (csc-node-switch n "dec-reset"))
        (unless compact (csc-node-param n "dampening" 0 1 0.01 2))
        (unless compact (csc-node-param n "recovery" 0 1 0.01 2))
        (unless compact
          (csc-pick (str "csc-res-" idx) n.resolution res-options csc-res-w
            (lambda (v) (set! n.resolution v))))
        (unless compact (csc-lock-values self n palette-keys))))))

;; ── Inline mapping drawer ──────────────────────────────────────────────────

(def csc-drawer-header (show-all)
  (h-stack :gap 0.45 :align :center
    (if show-all (csc-hdr "node" 3.2) (box :width 0 :height 0))
    (label "" :width 0.55 :height 0.9 :font-size 1 :bg :transparent)
    (label "target" :width 24.0 :height 0.9 :font-size 8 :color :dim :bg :transparent)
    (csc-hdr "src" 5.6)
    (csc-hdr "lo" 6.0)
    (csc-hdr "hi" 6.0)
    (csc-hdr "curve" 5.6)
    (label "" :width 1.6 :height 0.9 :font-size 1 :bg :transparent)))

(def csc-drawer-row (self node-idx target-idx t show-all palette-keys)
  (let ((track (round (csc-num-or (get t :track) -1)))
        (pname (csc-str-or (get t :param) ""))
        (carrier (csc-str-or (get t :carrier) "acc"))
        (lo (csc-num-or (get t :lo) 0))
        (hi (csc-num-or (get t :hi) 1))
        (curve (csc-str-or (get t :curve) "lin"))
        (swatch (csc-target-swatch-color palette-keys t)))
    (h-stack :key (str "csc-map-row-" node-idx "-" target-idx)
      :debug-name (str "csc-mapping-row-" node-idx "-" target-idx)
      :gap 0.45 :align :center
      (if show-all
        (label (str "#" node-idx) :width 3.2 :height 1.0 :font-size 8.5 :h-align :center :color :teal :bg :transparent)
        (box :width 0 :height 0))
      (box :key (str "csc-swatch-" node-idx "-" target-idx)
        :width 0.55 :height 0.72 :corner-radius 3
        :background-color swatch)
      (label (str (csc-track-label track) " · " (csc-short-param pname))
        :width 24.0 :height 1.0 :font-size 8.5 :color :foreground :bg :transparent)
      (csc-pick (str "csc-t-src-" node-idx "-" target-idx) carrier csc-carriers 5.6
        (lambda (v) (csc-update-target! self node-idx target-idx (lambda (prev) (merge prev :carrier v)))))
      (number-picker :key (str "csc-t-lo-" node-idx "-" target-idx)
        :value lo :min -100000 :max 100000 :step 0.01 :decimals 2
        :drag :relative :drag-step 0.05 :width 6.0 :height 1.0 :font-size 8.5
        :on-change (lambda (v) (csc-update-target! self node-idx target-idx (lambda (prev) (merge prev :lo v)))))
      (number-picker :key (str "csc-t-hi-" node-idx "-" target-idx)
        :value hi :min -100000 :max 100000 :step 0.01 :decimals 2
        :drag :relative :drag-step 0.05 :width 6.0 :height 1.0 :font-size 8.5
        :on-change (lambda (v) (csc-update-target! self node-idx target-idx (lambda (prev) (merge prev :hi v)))))
      (csc-pick (str "csc-t-curve-" node-idx "-" target-idx) curve csc-curves 5.6
        (lambda (v) (csc-update-target! self node-idx target-idx (lambda (prev) (merge prev :curve v)))))
      (button "×"
        :key (str "csc-t-del-" node-idx "-" target-idx)
        :debug-name (str "csc-mapping-unmap-" node-idx "-" target-idx)
        :width 1.6 :height 1.0 :font-size 9 :corner-radius 3
        :background-color :transparent :border-color :transparent :color :dim
        :on-click (lambda (event) (csc-remove-target! self node-idx target-idx))))))

(def csc-mapping-drawer (self count armed-idx palette-keys)
  (let ((focused (if (number? armed-idx) armed-idx self.focused-node))
        (show-all (or (< focused 0) (>= focused count)))
        (node-indices (if show-all (range 0 count) (list focused)))
        (rows
          (reduce
            (lambda (acc ni)
              (let ((ts (csc-node-targets self.targets ni)))
                (append acc
                  (map (lambda (ti) (list ni ti (nth ts ti)))
                       (range 0 (len ts))))))
            (list)
            node-indices)))
    (box :key "csc-mapping-drawer" :debug-name "cascade-mapping-drawer"
      :padding 0.65 :corner-radius 14
      :background-color :mixer-strip-bg :border-color :mixer-strip-border
      (v-stack :gap 0.28
        (h-stack :gap 0.6 :align :center
          (label (if show-all
                   (str "All node mappings · " (len rows) " mapped")
                   (str "Node " focused " · " (len rows) " mapped"))
            :width 24 :height 1.05 :font-size 8.5 :color :foreground :bg :transparent)
          (if (not show-all)
            (button (if (= armed-idx focused) "done mapping" (str "map node " focused))
              :key "csc-drawer-arm" :width 9.0 :height 1.0 :font-size 8 :corner-radius 4
              :background-color (if (= armed-idx focused) (rgba 0.16 0.84 0.78 0.30) :bg)
              :border-color (if (= armed-idx focused) :teal :transparent)
              :color (if (= armed-idx focused) :teal :foreground)
              :on-click (lambda (event) (csc-toggle-arm! self focused)))
            (box :width 0 :height 0))
          (if (not show-all)
            (button "all nodes" :key "csc-drawer-show-all" :width 7.2 :height 1.0 :font-size 8 :corner-radius 4
              :background-color :bg :border-color :transparent :color :dim
              :on-click (lambda (event) (set! self.focused-node -1)))
            (box :width 0 :height 0)))
        (if (empty? rows)
          (label (if (number? armed-idx)
                   "Click any teal parameter on a track instrument, audio FX, or rack to map it"
                   "No parameters mapped yet — click map on a neuron, then click any teal parameter")
            :width 56 :height 1.1 :font-size 8.2 :color :dim :bg :transparent)
          (v-stack :gap 0.22
            (csc-drawer-header show-all)
            (each rows |entry|
              (csc-drawer-row self (nth entry 0) (nth entry 1) (nth entry 2) show-all palette-keys))))))))

;; ── Panel root ─────────────────────────────────────────────────────────────

(def csc-config (text control)
  (h-stack :gap 0.45 :align :center
    (label text :height 1.2 :font-size 9 :color :dim :bg :transparent)
    control))

(def csc-col-matrix (key count width hi values)
  (v-stack :gap csc-matrix-col-gap
    (label "" :width 0.1 :height (csc-matrix-spacer-height) :font-size 1 :bg :transparent)
    (subtree :key key
      (matrix
        :key key
        :rows count :cols 1
        :width width :height (csc-matrix-data-height count)
        :min 0 :max hi
        :value (column (values))))))

(def csc-panel (self)
  (let ((g (graph-of self)))
    (if g (csc-graph-panel self g) (nothing))))

(def csc-graph-panel (self g)
  (let ((count (len g.nodes))
        (menu (route-options g))
        (armed-idx (csc-armed-node self count))
        (total-mapped (csc-total-targets self count))
        (palette-keys (csc-palette-keys self.targets count))
        (drawer-open (or self.show-mappings (number? armed-idx)))
        (compact self.compact))
    (box :key (str "csc-panel-" self.id) :debug-name "cascade-panel" :padding 0.85 :gap 0.55
      (v-stack :gap 0.5
        ;; Global config + arm banner
        (box :background-color :mixer-strip-bg :border-color :mixer-strip-border :padding 0.55 :corner-radius 14
          (h-stack :gap 1.1 :align :center
            (csc-config "nodes"
              (csc-num "csc-node-count" #'g.node-count 1 16 1 0 (lambda (v) (set! g.node-count v))))
            (csc-config "reset bars"
              (csc-num "csc-reset-bars" #'g.reset-bars 0 64 1 0 (lambda (v) (set! g.reset-bars v))))
            (csc-config "max poly"
              (csc-num "csc-max-poly" #'g.max-poly 0 16 1 0 (lambda (v) (set! g.max-poly v))))
            (csc-config "poly mode"
              (csc-pick "csc-poly-mode" g.max-poly-selection graph-max-poly-selection-options 11.0
                (lambda (v) (set! g.max-poly-selection v))))
            (csc-config "threshold"
              (csc-global-param g g.max-nodes "csc-threshold" "threshold" 0 4 0.01 2))
            (csc-config "hold x"
              (csc-global-param g count "csc-dur-factor" "dur-factor" 0.25 8 0.25 2))
            (button "compact"
              :key "csc-toggle-compact" :debug-name "cascade-toggle-compact"
              :width 6.4 :height 1.0 :font-size 8.2 :corner-radius 4
              :active (if compact 1 0)
              :background-color :bg
              :active-background-color (rgba 0.12 0.72 0.68 0.24)
              :color :dim :active-color :foreground
              :on-click (lambda (event) (set! self.compact (not self.compact))))
            (if (number? armed-idx)
              (h-stack :gap 0.4 :align :center
                (box :padding 0.22 :corner-radius 4
                     :background-color (rgba 0.12 0.72 0.68 0.22)
                  (label (str "mapping node " armed-idx " — click teal params")
                    :debug-name "cascade-arm-banner"
                    :width 26 :font-size 8.2 :color :teal :bg :transparent))
                (button "done" :key "csc-arm-done" :debug-name "cascade-arm-done"
                  :width 4.4 :height 1.0 :font-size 8.2 :corner-radius 4
                  :background-color (rgba 0.16 0.84 0.78 0.30) :border-color :teal :color :foreground
                  :on-click (lambda (event) (pc/plock-map-clear!))))
              (button (if self.show-mappings
                        "hide map"
                        (if (> total-mapped 0) (str "mappings · " total-mapped) "mappings"))
                :key "csc-toggle-drawer" :debug-name "cascade-toggle-drawer"
                :width 8.8 :height 1.0 :font-size 8.2 :corner-radius 4
                :active (if self.show-mappings 1 0)
                :background-color :bg
                :active-background-color (rgba 0.12 0.72 0.68 0.24)
                :color (if (> total-mapped 0) :teal :dim) :active-color :foreground
                :on-click (lambda (event) (set! self.show-mappings (not self.show-mappings)))))))

        ;; Neuron table + triggers/energy + weight & dampening matrices
        (h-stack :gap 0.45
          (box :key "csc-table" :debug-name "cascade-table"
               :padding csc-panel-padding :border-color :mixer-strip-border
               :background-color :mixer-strip-bg :corner-radius 14
            (v-stack :gap csc-row-gap
              (csc-header compact)
              (each g.nodes |n| (csc-row self n menu palette-keys compact))))

          (csc-col-matrix "csc-triggers" count 1.0 1 (lambda () g.triggers))
          (csc-col-matrix "csc-energy" count 1.8 4 (lambda () g.energy))

          (v-stack :gap csc-matrix-col-gap
            (label "" :width 0.1 :height (csc-matrix-spacer-height) :font-size 1 :bg :transparent)
            (subtree :key "csc-weights"
              (matrix
                :key "csc-weights"
                :debug-name "cascade-weight-matrix"
                :rows count :cols count
                :width (max 22 (* count 2.9))
                :height (csc-matrix-data-height count)
                :min 0 :max 1
                :background :mixer-strip-bg
                :color (rgba 0.12 0.72 0.68 1)
                :empty-fill-color (rgba 0.04 0.05 0.06 1)
                :stroke-color (rgba 0.32 0.85 0.78 1)
                :stroke-width 1.4
                :stroke-active-only true
                :value (weight-rows g)
                :on-cell-press (lambda (r c) (set! self.selected-node c))
                :on-cell-release (lambda (r c) (set! self.selected-node -1))
                :on-cell-change (lambda (r c v) (set-weight! g r c v)))))

          (v-stack :gap csc-matrix-col-gap
            (label "" :width 0.1 :height (csc-matrix-spacer-height) :font-size 1 :bg :transparent)
            (subtree :key "csc-dampening"
              (matrix
                :key "csc-dampening"
                :rows count :cols count
                :width (* 2.18 (csc-matrix-data-height count))
                :height (csc-matrix-data-height count)
                :control :grid
                :background :mixer-strip-bg
                :empty-fill-color (rgba 0.04 0.05 0.06 1)
                :color (rgba 0.12 0.72 0.68 0.85)
                :min 0 :max 1
                :value g.dampening))))

        ;; Inline multi-target mapping drawer
        (if drawer-open
          (csc-mapping-drawer self count armed-idx palette-keys)
          (box :width 0 :height 0))))))

;; ── Tab icon + kind registration ───────────────────────────────────────────

(defwidget csc-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((ink (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/stroke-px (sdf/line -0.6 -0.45 0.0 -0.1) 2.0 ink)
      (sdf/stroke-px (sdf/line 0.0 -0.1 0.6 0.45) 2.0 ink)
      (sdf/stroke-px (sdf/line -0.6 0.45 0.0 -0.1) 1.6 ink)
      (sdf/fill (sdf/translate -0.6 -0.45 (sdf/circle 0.28)) ink)
      (sdf/fill (sdf/translate 0.0 -0.1 (sdf/circle 0.30)) ink)
      (sdf/fill (sdf/translate 0.6 0.45 (sdf/circle 0.28)) ink)
      (sdf/fill (sdf/translate -0.6 0.45 (sdf/circle 0.22)) ink))))

(def-kind cascade
  :sequencer (:shape (line :default 8 :min 1 :max 16)
    :energy-decay 0.992
    :reset-every (bars 4)
    :seed-on-reset 0
    :max-poly 4
    :max-poly-selection :propagation
    :duration (steps 1)
    :before-steps true
    :requires (alez.neural.cascade-core)

    (def-node nrn
      :resolution :16
      :delay 1
      :quantize :16
      :route 0
      :seed-from ()
      :reduce :sum
      :event :newest
      :params ((threshold :float 0 4 :default 0.55)
        (acc-delta :float -1 1 :default 0.23)
        (acc-mode :int 0 3 :default 0)
        (dec-decay :float 0 2 :default 0.84)
        (dec-reset :int 0 1 :default 0)
        (dur-factor :float 0 8 :default 1.0)
        (dampening :float 0 1 :default 0.14)
        (recovery :float 0 1 :default 0.94))
      :state ((energy :leak (per-step :energy-decay)))
      :update (alez.neural.cascade-core/csc-update doc))

    (edges
      :from nrn
      :to nrn
      :topology (all-to-all)
      :gather (- (edge :weight) (edge :dampening))
      :params ((weight :float -1 1 :default 0.0)
        (dampening :float 0 1 :default 0))))
  :document ((targets (csc-default-targets)))
  :routes '((targets * * track))
  :state ((selected-node -1) (focused-node 0) (show-mappings false) (compact false))
  :view csc-panel
  :icon "csc-tab-icon"
  :icon-fill '(0.12 0.72 0.68)
  :keymap eseq.sequencer-keys/sequencer-keys
  :on-create csc-init-defaults)

(def csc-glance (self hint)
  (let ((gr (graph-of self)))
    (if gr
      (let ((n (max 1 (len gr.nodes)))
            (k (str (get hint :key) "-csc-" self.id))
            (rgb (get hint :color))
            (heat (max 1.0 (- (get hint :height) 1.2))))
        (v-stack :key (str k "-glance") :debug-name "cascade-glance" :gap 0.2 :width :fill
          (subtree :key (str k "-events")
            (box :width :fill :height heat :padding 0.15 :corner-radius 6 :background-color :bg
              (event-view
                :key (str k "-ev")
                :events gr.events
                :current-beat #'gr.beat
                :renderer :heatmap
                :x :beat-phase :x-min 0 :x-max 16
                :y :node :y-min 0 :y-max (max 1 (- n 1))
                :phase-beats 16 :window-beats 16
                :brightness :velocity
                :color-by :velocity :color-min 0 :color-max 1
                :color-low (if rgb (rgba (rgb-part rgb 0) (rgb-part rgb 1) (rgb-part rgb 2) 0.35)
                             (rgba 0.10 0.68 0.64 0.35))
                :color-high (if rgb (rgba (rgb-part rgb 0) (rgb-part rgb 1) (rgb-part rgb 2) 1.0)
                              :teal)
                :x-bins 64 :y-bins (max 2 n)
                :background :transparent
                :width :fill :height :fill)))
          (subtree :key (str k "-triggers")
            (matrix :key (str k "-tr") :rows 1 :cols n :width :fill :height 1.0
              :min 0 :max 1 :value (list gr.triggers)))))
      nil)))

(eseq.glance/def-glance csc-kind-id (lambda (self hint) (csc-glance self hint)))
