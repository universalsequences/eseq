;; alez.cells.kind — 1D Excitable / Refractory Cellular Ribbon (`cells`).
;;
;; A ring of 4–16 cells with continuous `heat` and `refrac` states:
;;   - Neighbors diffuse heat around the ring (scaled by `spread` and `asym` drift).
;;   - When `heat * (1 - refrac) >= threshold`, the cell spikes (`heat -> 1`, `refrac -> 1`).
;;   - Otherwise `heat *= cool`, `refrac *= recover`.
;;   - Clicking a cell on the live ribbon pokes it live; any cell can also set a
;;     `seed` track so hits from any sequencer (steps, neural, jaki) poke that
;;     exact cell; `auto-bars` injects a periodic spark at cell 0 (0 = off).
;;
;; Each cell maps its live `heat`, `fire`, or `refrac` signal onto any track parameter
;; and emits `:lock true` (sculpting both sustains and landing hits).

(module alez.cells.kind)

(import alez.cells.core :refer (cl-max-cells cl-modes cl-curves cl-num-or cl-str-or cl-clamp
                                cl-default-cell cl-default-cells cl-cell-at))
(import eseq.kinds :refer (tracks track-number generator-of generator-mark-named))
(import eseq.view-kit :refer (index-of nothing))
(import eseq.glance)

(export cl-panel cl-init-defaults cl-poke!)

(def cl-kind-id "alez/cells:cells")

;; ── document edits & defaults ──────────────────────────────────────────────

(def cl-update-nth (xs idx f)
  (map (lambda (i) (if (= i idx) (f (nth xs i)) (nth xs i)))
       (range 0 (len xs))))

(def cl-set-cell! (self idx f)
  (set! self.cells (cl-update-nth self.cells idx f)))

(def cl-poke! (self cell-idx)
  (__instance-doc-write-many self "poke-cell" cell-idx "poke-seq" (+ self.poke-seq 1)))

(def cl-pick-starter-param (track-idx)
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

(def cl-init-defaults (self)
  (let ((starter (cl-pick-starter-param 0)))
    (if starter
      (let ((lbl (get starter :label))
            (lo (get starter :min))
            (hi (get starter :max))
            (exp? (get starter :exp)))
        (set! self.cells
          (map (lambda (i)
                 (merge (cl-default-cell i)
                   :param lbl :lo lo :hi hi :curve (if exp? "exp" "lin")
                   :mode (if (= (mod i 2) 0) "heat" "fire")))
               (range 0 cl-max-cells))))
      nil)))

;; ── UI helpers ─────────────────────────────────────────────────────────────

(def cl-row-h 1.0)

(def cl-owner-tracks (self)
  (let ((g (generator-of self)))
    (if (and g g.owner) g.owner.tracks (tracks))))

(def cl-route-label (self idx)
  (if (< idx 0)
    "Off"
    (let ((t (nth (cl-owner-tracks self) idx)))
      (if t (str (track-number t) " " t.name) (str "Track " (+ idx 1))))))

(def cl-route-options (self)
  (append (map (lambda (t) (str (track-number t) " " t.name)) (cl-owner-tracks self)) (list "Off")))

(def cl-route-index (self label)
  (if (= label "Off")
    -1
    (index-of (map (lambda (t) (str (track-number t) " " t.name)) (cl-owner-tracks self)) label)))

(def cl-resolved-track-index (self route)
  (if (< route 0)
    -1
    (let ((t (nth (cl-owner-tracks self) route)))
      (if t t.index -1))))

(def cl-param-picker-data (track-idx)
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

(def cl-short-param (label)
  (if (= label "")
    "pick param…"
    (let ((parts (string-split label ":")))
      (if (> (len parts) 2)
        (str (nth parts 1) ":" (nth parts 2))
        (if (= (len parts) 2) (nth parts 1) label)))))

(def cl-param-picker (key track-idx current on-pick)
  (let ((data (cl-param-picker-data track-idx)))
    (menu-button
      :key key :debug-name key
      :icon (cl-short-param current)
      :options (get data :options) :headers (get data :headers)
      :filterable true :filter-placeholder "Filter params…"
      :width 12.5 :height cl-row-h :font-size 8 :menu-min-width 24
      :corner-radius 4 :bg-color :bg
      :text-color (if (= current "") :dim :orange)
      :menu-bg :dropdown-menu-bg :menu-border-color :dropdown-menu-border :hover-bg :dropdown-hover-bg
      :on-change (lambda (picked)
        (if (= picked "Off")
          (on-pick nil)
          (let ((found (first (filter (lambda (it) (= (get it :label) picked)) (get data :items)))))
            (on-pick (or found (dict :label picked :min 0 :max 1 :exp false)))))))))

(def cl-live-heat (self i)
  (let ((g (generator-of self)))
    (let ((m (if g (generator-mark-named g (str "h" i)) nil)))
      (if m m.value 0))))

(def cl-config (text control)
  (h-stack :gap 0.4 :align :center
    (label text :height 1.2 :font-size 9 :color :dim :bg :transparent)
    control))

(def cl-hdr (text width)
  (label text :width width :height 1.0 :font-size 8 :h-align :center :color :dim :bg :transparent))

(def cl-header ()
  (h-stack :gap 0.35 :align :center
    (cl-hdr "cell" 2.4)
    (cl-hdr "route" 9.0)
    (cl-hdr "parameter" 12.5)
    (cl-hdr "out" 7.0)
    (cl-hdr "lo" 5.0)
    (cl-hdr "hi" 5.0)
    (cl-hdr "curve" 5.6)
    (cl-hdr "poke seed" 9.0)
    (cl-hdr "poke" 3.4)))

(def cl-cell-row (self i route-menu)
  (let ((cell (cl-cell-at self.cells i))
        (route (round (cl-num-or (get cell :route) -1)))
        (seed (round (cl-num-or (get cell :seed) -1)))
        (track-idx (cl-resolved-track-index self route))
        (pname (cl-str-or (get cell :param) ""))
        (mode (cl-str-or (get cell :mode) "heat"))
        (lo (cl-num-or (get cell :lo) 0))
        (hi (cl-num-or (get cell :hi) 1))
        (curve (cl-str-or (get cell :curve) "lin")))
    (h-stack :key (str "cl-row-" i) :gap 0.35 :align :center
      (label (str i) :width 2.4 :height cl-row-h :font-size 9 :h-align :center :color :dim :bg :transparent)
      (dropdown :key (str "cl-route-" i) :value (cl-route-label self route) :options route-menu
        :width 9.0 :height cl-row-h :font-size 8
        :on-change (lambda (lbl) (cl-set-cell! self i (lambda (c) (merge c :route (cl-route-index self lbl))))))
      (cl-param-picker (str "cl-param-" i) track-idx pname
        (lambda (item)
          (if item
            (cl-set-cell! self i
              (lambda (c) (merge c :param (get item :label) :lo (get item :min) :hi (get item :max)
                                 :curve (if (get item :exp) "exp" "lin"))))
            (cl-set-cell! self i (lambda (c) (merge c :param ""))))))
      (dropdown :key (str "cl-mode-" i) :value mode :options cl-modes
        :width 7.0 :height cl-row-h :font-size 8
        :on-change (lambda (v) (cl-set-cell! self i (lambda (c) (merge c :mode v)))))
      (number-picker :key (str "cl-lo-" i) :value lo :min -100000 :max 100000 :step 0.01 :decimals 2
        :drag :relative :drag-step 0.05 :width 5.0 :height cl-row-h :font-size 8.5
        :on-change (lambda (v) (cl-set-cell! self i (lambda (c) (merge c :lo v)))))
      (number-picker :key (str "cl-hi-" i) :value hi :min -100000 :max 100000 :step 0.01 :decimals 2
        :drag :relative :drag-step 0.05 :width 5.0 :height cl-row-h :font-size 8.5
        :on-change (lambda (v) (cl-set-cell! self i (lambda (c) (merge c :hi v)))))
      (dropdown :key (str "cl-curve-" i) :value curve :options cl-curves
        :width 5.6 :height cl-row-h :font-size 8
        :on-change (lambda (v) (cl-set-cell! self i (lambda (c) (merge c :curve v)))))
      (dropdown :key (str "cl-seed-" i) :debug-name (str "cl-seed-" i)
        :value (cl-route-label self seed) :options route-menu
        :width 9.0 :height cl-row-h :font-size 8
        :on-change (lambda (lbl) (cl-set-cell! self i (lambda (c) (merge c :seed (cl-route-index self lbl))))))
      (button "poke" :key (str "cl-poke-" i) :width 3.4 :height cl-row-h :font-size 7.5 :corner-radius 4
        :background-color (rgba 0.95 0.56 0.16 0.22) :border-color :orange :color :orange
        :on-click (lambda (event) (cl-poke! self i))))))

(def cl-panel (self)
  (let ((count (cl-clamp (round self.count) 4 cl-max-cells))
        (menu (cl-route-options self)))
    (box :key (str "cl-panel-" self.id) :debug-name "cells-panel" :padding 0.85 :gap 0.55
      (v-stack :gap 0.55
        ;; Global wave physics bar
        (box :background-color :mixer-strip-bg :border-color :mixer-strip-border :padding 0.55 :corner-radius 14
          (h-stack :gap 1.0 :align :center
            (cl-config "cells"
              (number-picker :key "cl-count" :value self.count :min 4 :max cl-max-cells :step 1 :decimals 0
                :width 4.2 :height cl-row-h :font-size 9 :on-change (lambda (v) (set! self.count v))))
            (cl-config "spread"
              (number-picker :key "cl-spread" :value self.spread :min 0 :max 1.5 :step 0.02 :decimals 2
                :width 4.8 :height cl-row-h :font-size 9 :on-change (lambda (v) (set! self.spread v))))
            (cl-config "drift"
              (number-picker :key "cl-asym" :value self.asym :min -1 :max 1 :step 0.05 :decimals 2
                :width 4.8 :height cl-row-h :font-size 9 :on-change (lambda (v) (set! self.asym v))))
            (cl-config "thresh"
              (number-picker :key "cl-thresh" :value self.threshold :min 0.05 :max 2 :step 0.02 :decimals 2
                :width 4.8 :height cl-row-h :font-size 9 :on-change (lambda (v) (set! self.threshold v))))
            (cl-config "cool"
              (number-picker :key "cl-cool" :value self.cool :min 0.05 :max 0.99 :step 0.01 :decimals 2
                :width 4.8 :height cl-row-h :font-size 9 :on-change (lambda (v) (set! self.cool v))))
            (cl-config "recover"
              (number-picker :key "cl-recover" :value self.recover :min 0.05 :max 0.99 :step 0.01 :decimals 2
                :width 4.8 :height cl-row-h :font-size 9 :on-change (lambda (v) (set! self.recover v))))
            (cl-config "auto bars"
              (number-picker :key "cl-auto-bars" :value self.auto-bars :min 0 :max 32 :step 1 :decimals 0
                :width 4.2 :height cl-row-h :font-size 9 :on-change (lambda (v) (set! self.auto-bars v))))))

        ;; Interactive live excitable ribbon (click any cell to spark a wave!)
        (box :background-color :mixer-strip-bg :border-color :mixer-strip-border :padding 0.55 :corner-radius 14
          (v-stack :gap 0.3
            (h-stack :gap 0.8 :align :center
              (label "excitable ring (click a cell to spark a wave)" :width 34 :height 1.0 :font-size 8.5 :color :dim :bg :transparent)
              (button "spark 0" :key "cl-spark-0" :width 5.4 :height 1.0 :font-size 8 :corner-radius 4
                :background-color (rgba 0.95 0.56 0.16 0.25) :border-color :orange :color :orange
                :on-click (lambda (event) (cl-poke! self 0))))
            (subtree :key "cl-ribbon"
              (matrix :key "cl-ribbon" :debug-name "cells-excitable-ribbon"
                :rows 1 :cols count
                :width (max 32 (* count 3.4)) :height 2.2
                :min 0 :max 1
                :background :bg
                :color (rgba 0.96 0.54 0.16 1)
                :empty-fill-color (rgba 0.05 0.04 0.04 1)
                :stroke-color (rgba 1.0 0.72 0.38 1)
                :stroke-width 1.4 :stroke-active-only true
                :value (list (map (lambda (i) (cl-live-heat self i)) (range 0 count)))
                :on-cell-press (lambda (r c) (cl-poke! self c))))))

        ;; Per-cell routing table
        (box :padding 0.65 :border-color :mixer-strip-border :background-color :mixer-strip-bg :corner-radius 14
          (v-stack :gap 0.18
            (cl-header)
            (each (range 0 count) |i| (cl-cell-row self i menu))))))))

;; ── Tab icon + kind registration ───────────────────────────────────────────

(defwidget cl-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((ink (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.62 0.0 (sdf/rounded-rect 0.18 0.45 0.08)) ink)
      (sdf/fill (sdf/translate -0.20 0.0 (sdf/rounded-rect 0.18 0.78 0.08)) ink)
      (sdf/fill (sdf/translate 0.22 0.0 (sdf/rounded-rect 0.18 0.55 0.08)) ink)
      (sdf/fill (sdf/translate 0.64 0.0 (sdf/rounded-rect 0.18 0.30 0.08)) ink))))

(def-kind cells
  :generator (:resolution :16
              :before-steps true
              :requires (alez.cells.core)
              :tick (alez.cells.core/cl-tick self))
  :document ((count 8)
             (spread 0.58)
             (asym 0.25)
             (threshold 0.42)
             (cool 0.78)
             (recover 0.72)
             (every 1)
             (auto-bars 2)
             (hold-steps 1)
             (poke-cell -1)
             (poke-seq 0)
             (cells (cl-default-cells)))
  :routes '((cells * route) (cells * seed))
  :state ()
  :view cl-panel
  :icon "cl-tab-icon"
  :icon-fill '(0.95 0.56 0.16)
  :on-create cl-init-defaults)

(def cl-glance (self hint)
  (let ((count (cl-clamp (round self.count) 4 cl-max-cells))
        (k (str (get hint :key) "-cl-" self.id))
        (h (max 1.3 (get hint :height))))
    (box :key (str k "-glance") :debug-name "cells-glance"
      :width :fill :height h :padding 0.15 :corner-radius 6 :background-color :bg
      (subtree :key (str k "-strip")
        (matrix :key (str k "-m") :rows 1 :cols count :width :fill :height (max 1.0 (- h 0.3))
          :min 0 :max 1 :color (rgba 0.96 0.54 0.16 1)
          :value (list (map (lambda (i) (cl-live-heat self i)) (range 0 count))))))))

(eseq.glance/def-glance cl-kind-id (lambda (self hint) (cl-glance self hint)))
