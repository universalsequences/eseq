;; alez.neural.cascade — Cascading P-Lock Graph Sequencer (`cascade` instance kind).
;;
;; A graph-mode parameter-lock sequencer built on the same energy / coupling /
;; dampening / recovery substrate as `alez/neural:neural`, generalized to propagate
;; two normalized scalar carriers across edges:
;;   - `acc` (aux0): accumulating carrier with fold / wrap / clamp / reset boundary
;;   - `dec` (aux1): decaying carrier with multiplicative decay / reset
;;
;; Each node maps its chosen carrier (`acc`, `dec`, `mul`, or `inv`) through a
;; response curve into a target parameter's `[lo, hi]` range on its routed track
;; and emits `(emit :lock true :dur ... :params ...)` — sculpting both sustaining
;; voices/FX (trigless) and hits fired by other sequencers (steps, `neural`, `jaki`).
;;
;; Nodes with `seed rt` listen to triggers on their routed track from ANY sequencer
;; (step grid, another `neural` graph, or `jaki`).

(module alez.neural.cascade)

(import alez.neural.cascade-core :refer (csc-max-nodes csc-acc-modes csc-carriers csc-curves
                                         csc-num-or csc-str-or
                                         csc-clamp csc-default-target csc-default-targets csc-target-at))
(import eseq.kinds :refer (tracks graphs graph-of graph-param-named
                           graph-quantize-options graph-max-poly-selection-options))
(import eseq.view-kit :refer (rgb-part index-of nothing))
(import eseq.glance)
(import eseq.graph-kit :refer (route-tracks route-menu-tracks route-label route-options
                               node-route-label set-route-label!
                               weight-rows set-weight! column res-options set-param-on-nodes!))

(export csc-panel csc-init-defaults)

(def csc-min-nodes 1)
(def csc-kind-id "alez/neural:cascade")
(def csc-route-off-color (list 0.20 0.21 0.23))

;; ── document helpers ───────────────────────────────────────────────────────

(def csc-update-nth (xs idx f)
  (map (lambda (i) (if (= i idx) (f (nth xs i)) (nth xs i)))
       (range 0 (len xs))))

(def csc-padded-targets (targets)
  (if (>= (len targets) csc-max-nodes)
    targets
    (append targets (map (lambda (i) (csc-default-target)) (range (len targets) csc-max-nodes)))))

(def csc-set-target! (self idx patch-fn)
  (set! self.targets (csc-update-nth (csc-padded-targets self.targets) idx patch-fn)))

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
      (graph-node self 0 :seed-from :route :seed-on-reset 1)
      (let ((starter (csc-pick-starter-param 0)))
        (if starter
          (let ((lbl (get starter :label))
                (lo (get starter :min))
                (hi (get starter :max))
                (exp? (get starter :exp)))
            (set! self.targets
              (map (lambda (i)
                     (dict :param lbl :carrier (if (= (mod i 2) 0) "acc" "dec")
                           :lo lo :hi hi :curve (if exp? "exp" "lin")))
                   (range 0 csc-max-nodes))))
          nil)))))

;; ── UI helpers ─────────────────────────────────────────────────────────────

(def csc-row-height 1.0)
(def csc-row-gap 0.22)
(def csc-panel-padding 0.9)
(def csc-matrix-col-gap 0.35)
(def csc-route-bar-w 0.28)
(def csc-node-w 1.4)
(def csc-route-w 7.6)
(def csc-param-w 11.5)
(def csc-src-w 5.6)
(def csc-curve-w 5.6)
(def csc-bound-w 6.4)
(def csc-res-w 6.0)
(def csc-dly-w 4.0)
(def csc-num-w 4.8)
(def csc-toggle-w 3.4)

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

(def csc-param-picker-data (track-idx)
  (let ((items (if (and (number? track-idx) (>= track-idx 0)) (track-param-targets track-idx) (list))))
    (reduce
      (lambda (acc it)
        (let ((grp (get it :group))
              (lbl (get it :label))
              (cur-grp (get acc :group))
              (opts (get acc :options))
              (hdrs (get acc :headers)))
          (if (= grp cur-grp)
            (dict :group grp :options (append opts (list lbl)) :headers hdrs :items items)
            (dict :group grp
                  :options (append opts (list grp lbl))
                  :headers (append hdrs (list (len opts)))
                  :items items))))
      (dict :group "" :options (list "Off") :headers (list) :items items)
      items)))

(def csc-short-param (label)
  (if (= label "")
    "pick param…"
    (let ((parts (string-split label ":")))
      (if (> (len parts) 2)
        (str (nth parts 1) ":" (nth parts 2))
        (if (= (len parts) 2)
          (nth parts 1)
          label)))))

(def csc-param-picker (key track-idx current on-pick-item)
  (let ((data (csc-param-picker-data track-idx)))
    (menu-button
      :key key
      :debug-name key
      :icon (csc-short-param current)
      :options (get data :options)
      :headers (get data :headers)
      :filterable true
      :filter-placeholder "Filter params…"
      :width csc-param-w :height csc-row-height :font-size 8 :menu-min-width 24
      :corner-radius 4
      :bg-color :bg
      :text-color (if (= current "") :dim :accent)
      :menu-bg :dropdown-menu-bg
      :menu-border-color :dropdown-menu-border
      :hover-bg :dropdown-hover-bg
      :on-change (lambda (picked)
        (if (= picked "Off")
          (on-pick-item nil)
          (let ((found (first (filter (lambda (it) (= (get it :label) picked)) (get data :items)))))
            (on-pick-item (or found (dict :label picked :min 0 :max 1 :exp false)))))))))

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

(def csc-hdr (text width)
  (label text :width width :height 1.0 :font-size 8 :h-align :center :color :dim :bg :transparent))

(def csc-header ()
  (h-stack :gap 0.35 :align :center
    (label "" :width csc-route-bar-w :height 1.0 :font-size 1 :bg :transparent)
    (csc-hdr "#" csc-node-w)
    (csc-hdr "route" csc-route-w)
    (csc-hdr "parameter" csc-param-w)
    (csc-hdr "src" csc-src-w)
    (csc-hdr "lo" csc-num-w)
    (csc-hdr "hi" csc-num-w)
    (csc-hdr "curve" csc-curve-w)
    (csc-hdr "seed" csc-toggle-w)
    (csc-hdr "rst" csc-toggle-w)
    (csc-hdr "dly" csc-dly-w)
    (csc-hdr "acc Δ" csc-num-w)
    (csc-hdr "bound" csc-bound-w)
    (csc-hdr "dec ×" csc-num-w)
    (csc-hdr "d-rst" csc-toggle-w)
    (csc-hdr "damp" csc-num-w)
    (csc-hdr "recov" csc-num-w)
    (csc-hdr "res" csc-res-w)))

(def csc-row (self n route-menu)
  (let ((idx n.index)
        (t n.route)
        (track-idx (if t t.index -1))
        (target (csc-target-at self.targets idx))
        (pname (csc-str-or (get target :param) ""))
        (carrier (csc-str-or (get target :carrier) "acc"))
        (lo (csc-num-or (get target :lo) 0))
        (hi (csc-num-or (get target :hi) 1))
        (curve (csc-str-or (get target :curve) "lin"))
        (mode-p (graph-param-named n "acc-mode"))
        (mode-idx (csc-clamp (round mode-p.value) 0 (- (len csc-acc-modes) 1))))
    (box
      :key (str "csc-row-" idx)
      :height csc-row-height :padding 0
      :selected (= self.selected-node idx)
      :background-color :transparent
      :selected-background-color :mixer-strip-selected-bg
      :corner-radius 4
      (h-stack :gap 0.35 :align :center
        (csc-route-bar n)
        (label (str idx) :width csc-node-w :height csc-row-height :font-size 9 :h-align :center :color :dim :bg :transparent)
        (csc-pick (str "csc-route-" idx) (node-route-label n) route-menu csc-route-w
          (lambda (label) (set-route-label! n label)))
        (csc-param-picker (str "csc-param-" idx) track-idx pname
          (lambda (item)
            (if item
              (csc-set-target! self idx
                (lambda (prev)
                  (merge prev
                    :param (get item :label)
                    :lo (get item :min)
                    :hi (get item :max)
                    :curve (if (get item :exp) "exp" "lin"))))
              (csc-set-target! self idx (lambda (prev) (merge prev :param ""))))))
        (csc-pick (str "csc-src-" idx) carrier csc-carriers csc-src-w
          (lambda (v) (csc-set-target! self idx (lambda (prev) (merge prev :carrier v)))))
        (number-picker :key (str "csc-lo-" idx) :value lo :min -100000 :max 100000 :step 0.01 :decimals 2
          :drag :relative :drag-step 0.05 :width csc-num-w :height csc-row-height :font-size 8.5
          :on-change (lambda (v) (csc-set-target! self idx (lambda (prev) (merge prev :lo v)))))
        (number-picker :key (str "csc-hi-" idx) :value hi :min -100000 :max 100000 :step 0.01 :decimals 2
          :drag :relative :drag-step 0.05 :width csc-num-w :height csc-row-height :font-size 8.5
          :on-change (lambda (v) (csc-set-target! self idx (lambda (prev) (merge prev :hi v)))))
        (csc-pick (str "csc-curve-" idx) curve csc-curves csc-curve-w
          (lambda (v) (csc-set-target! self idx (lambda (prev) (merge prev :curve v)))))
        (csc-toggle (str "csc-seed-" idx) csc-toggle-w #'n.seed-route
          (lambda (on) (set! n.seed-route on)))
        (csc-toggle (str "csc-rst-seed-" idx) csc-toggle-w (> n.seed-on-reset 0)
          (lambda (on) (set! n.seed-on-reset (if on 1 0))))
        (number-picker :key (str "csc-delay-" idx) :value #'n.delay :min 0 :max 16 :step 1 :decimals 0
          :width csc-dly-w :height csc-row-height :font-size 9
          :on-change (lambda (v) (set! n.delay v)))
        (csc-node-param n "acc-delta" -1 1 0.01 2)
        (csc-pick (str "csc-acc-mode-" idx) (nth csc-acc-modes mode-idx) csc-acc-modes csc-bound-w
          (lambda (v) (set! mode-p.value (index-of csc-acc-modes v))))
        (csc-node-param n "dec-decay" 0 2 0.01 2)
        (csc-node-switch n "dec-reset")
        (csc-node-param n "dampening" 0 1 0.01 2)
        (csc-node-param n "recovery" 0 1 0.01 2)
        (csc-pick (str "csc-res-" idx) n.resolution res-options csc-res-w
          (lambda (v) (set! n.resolution v)))))))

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
        (menu (route-options g)))
    (box :key (str "csc-panel-" self.id) :debug-name "cascade-panel" :padding 0.85 :gap 0.55
      (v-stack :gap 0.5
        (box :background-color :mixer-strip-bg :border-color :mixer-strip-border :padding 0.55 :corner-radius 14
          (h-stack :gap 1.2 :align :center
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
              (csc-global-param g count "csc-dur-factor" "dur-factor" 0.25 8 0.25 2))))

        (h-stack :gap 0.45
          (box :padding csc-panel-padding :border-color :mixer-strip-border
               :background-color :mixer-strip-bg :corner-radius 14
            (v-stack :gap csc-row-gap
              (csc-header)
              (each g.nodes |n| (csc-row self n menu))))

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
                :value g.dampening))))))))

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
  :state ((selected-node -1))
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
