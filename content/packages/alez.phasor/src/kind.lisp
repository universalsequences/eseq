;; alez.phasor.kind — Coupled Phase / Interference P-Lock Sequencer (`phasor`).
;;
;; 1-8 coupled phase oscillators (`Kuramoto`-style coupling via an N×N matrix).
;; Positive coupling pulls phases into polymetric lock; negative coupling pushes
;; them apart into shifting antiphase interference.
;;
;; Each oscillator emits `:lock true` parameter locks (sculpting both sustaining
;; synths/FX and landing hits) from one of five readouts:
;;   - `sin`    : smooth sine wave of the oscillator's phase
;;   - `tri`    : triangle wave of the oscillator's phase
;;   - `diff`   : mean phase difference against coupled neighbors
;;   - `interf` : weighted interference sum `0.5 + 0.5 * mean(w_ij * sin(2π(φ_j - φ_i)))`
;;   - `cross`  : fires only when phase wraps past 0 (value = neighbor interference)

(module alez.phasor.kind)

(import alez.phasor.core :refer (ph-max-oscs ph-modes ph-curves ph-num-or ph-str-or ph-clamp
                                 ph-default-osc ph-default-oscs ph-default-matrix
                                 ph-osc-at ph-weight-at))
(import eseq.kinds :refer (tracks track-number in-display-order generator-of generator-mark-named))
(import eseq.view-kit :refer (rgb-part index-of nothing))
(import eseq.scene-banks :refer (scene-viewed-bank bank-tracks))
(import eseq.glance)

(export ph-panel ph-init-defaults)

(def ph-kind-id "alez/phasor:phasor")
(def ph-route-off-color (list 0.20 0.21 0.23))

;; ── document edits & defaults ──────────────────────────────────────────────

(def ph-update-nth (xs idx f)
  (map (lambda (i) (if (= i idx) (f (nth xs i)) (nth xs i)))
       (range 0 (len xs))))

(def ph-set-osc! (self idx f)
  (set! self.oscs (ph-update-nth self.oscs idx f)))

(def ph-set-cell! (self r c v)
  (set! self.matrix
    (ph-update-nth self.matrix r
      (lambda (row) (ph-update-nth row c (lambda (_) v))))))

(def ph-pick-starter-param (track-idx)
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

(def ph-init-defaults (self)
  (let ((starter (ph-pick-starter-param 0)))
    (if starter
      (let ((lbl (get starter :label))
            (lo (get starter :min))
            (hi (get starter :max))
            (exp? (get starter :exp)))
        (set! self.oscs
          (map (lambda (i)
                 (merge (ph-default-osc i)
                   :param lbl :lo lo :hi hi :curve (if exp? "exp" "lin")))
               (range 0 ph-max-oscs))))
      nil)))

;; ── UI helpers ─────────────────────────────────────────────────────────────

(def ph-row-h 1.1)
(def ph-row-gap 0.25)

(def ph-owner-tracks (self)
  (let ((g (generator-of self)))
    (if (and g g.owner) g.owner.tracks (tracks))))

(def ph-route-label (self idx)
  (if (< idx 0)
    "Off"
    (let ((ts (ph-owner-tracks self))
          (t (nth ts idx)))
      (if t (str (track-number t) " " t.name) (str "Track " (+ idx 1))))))

(def ph-route-options (self)
  (let ((ts (ph-owner-tracks self)))
    (append (map (lambda (t) (str (track-number t) " " t.name)) ts) (list "Off"))))

(def ph-route-index (self label)
  (if (= label "Off")
    -1
    (let ((ts (ph-owner-tracks self)))
      (index-of (map (lambda (t) (str (track-number t) " " t.name)) ts) label))))

(def ph-resolved-track-index (self route)
  (if (< route 0)
    -1
    (let ((ts (ph-owner-tracks self))
          (t (nth ts route)))
      (if t t.index -1))))

(def ph-param-picker-data (track-idx)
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

(def ph-short-param (label)
  (if (= label "")
    "pick param…"
    (let ((parts (string-split label ":")))
      (if (> (len parts) 2)
        (str (nth parts 1) ":" (nth parts 2))
        (if (= (len parts) 2) (nth parts 1) label)))))

(def ph-param-picker (key track-idx current on-pick)
  (let ((data (ph-param-picker-data track-idx)))
    (menu-button
      :key key :debug-name key
      :icon (ph-short-param current)
      :options (get data :options)
      :headers (get data :headers)
      :filterable true :filter-placeholder "Filter params…"
      :width 12.5 :height ph-row-h :font-size 8 :menu-min-width 24
      :corner-radius 4 :bg-color :bg
      :text-color (if (= current "") :dim :blue)
      :menu-bg :dropdown-menu-bg :menu-border-color :dropdown-menu-border :hover-bg :dropdown-hover-bg
      :on-change (lambda (picked)
        (if (= picked "Off")
          (on-pick nil)
          (let ((found (first (filter (lambda (it) (= (get it :label) picked)) (get data :items)))))
            (on-pick (or found (dict :label picked :min 0 :max 1 :exp false)))))))))

(def ph-live-value (self i)
  (let ((g (generator-of self)))
    (let ((m (if g (generator-mark-named g (str "v" i)) nil)))
      (if m m.value 0))))

(def ph-hdr (text width)
  (label text :width width :height 1.0 :font-size 8 :h-align :center :color :dim :bg :transparent))

(def ph-header ()
  (h-stack :gap 0.35 :align :center
    (ph-hdr "#" 1.4)
    (ph-hdr "route" 9.0)
    (ph-hdr "parameter" 12.5)
    (ph-hdr "mode" 7.0)
    (ph-hdr "rate" 4.8)
    (ph-hdr "phase" 4.8)
    (ph-hdr "every" 4.0)
    (ph-hdr "lo" 4.8)
    (ph-hdr "hi" 4.8)
    (ph-hdr "curve" 5.6)))

(def ph-osc-row (self i route-menu)
  (let ((osc (ph-osc-at self.oscs i))
        (route (round (ph-num-or (get osc :route) -1)))
        (track-idx (ph-resolved-track-index self route))
        (pname (ph-str-or (get osc :param) ""))
        (rate (ph-num-or (get osc :rate) 0.5))
        (offset (ph-num-or (get osc :offset) 0))
        (mode (ph-str-or (get osc :mode) "interf"))
        (every (ph-num-or (get osc :every) 1))
        (lo (ph-num-or (get osc :lo) 0))
        (hi (ph-num-or (get osc :hi) 1))
        (curve (ph-str-or (get osc :curve) "lin")))
    (box :key (str "ph-row-" i) :height ph-row-h :padding 0
      :selected (= self.selected-osc i)
      :background-color :transparent :selected-background-color :mixer-strip-selected-bg :corner-radius 4
      (h-stack :gap 0.35 :align :center
        (label (str i) :width 1.4 :height ph-row-h :font-size 9 :h-align :center :color :dim :bg :transparent)
        (dropdown :key (str "ph-route-" i) :value (ph-route-label self route) :options route-menu
          :width 9.0 :height ph-row-h :font-size 8
          :on-change (lambda (lbl) (ph-set-osc! self i (lambda (o) (merge o :route (ph-route-index self lbl))))))
        (ph-param-picker (str "ph-param-" i) track-idx pname
          (lambda (item)
            (if item
              (ph-set-osc! self i
                (lambda (o) (merge o :param (get item :label) :lo (get item :min) :hi (get item :max)
                                   :curve (if (get item :exp) "exp" "lin"))))
              (ph-set-osc! self i (lambda (o) (merge o :param ""))))))
        (dropdown :key (str "ph-mode-" i) :value mode :options ph-modes
          :width 7.0 :height ph-row-h :font-size 8
          :on-change (lambda (v) (ph-set-osc! self i (lambda (o) (merge o :mode v)))))
        (number-picker :key (str "ph-rate-" i) :value rate :min 0.05 :max 8 :step 0.05 :decimals 2
          :width 4.8 :height ph-row-h :font-size 9
          :on-change (lambda (v) (ph-set-osc! self i (lambda (o) (merge o :rate v)))))
        (number-picker :key (str "ph-offset-" i) :value offset :min 0 :max 1 :step 0.01 :decimals 2
          :width 4.8 :height ph-row-h :font-size 9
          :on-change (lambda (v) (ph-set-osc! self i (lambda (o) (merge o :offset v)))))
        (number-picker :key (str "ph-every-" i) :value every :min 1 :max 16 :step 1 :decimals 0
          :width 4.0 :height ph-row-h :font-size 9
          :on-change (lambda (v) (ph-set-osc! self i (lambda (o) (merge o :every v)))))
        (number-picker :key (str "ph-lo-" i) :value lo :min -100000 :max 100000 :step 0.01 :decimals 2
          :drag :relative :drag-step 0.05 :width 4.8 :height ph-row-h :font-size 8.5
          :on-change (lambda (v) (ph-set-osc! self i (lambda (o) (merge o :lo v)))))
        (number-picker :key (str "ph-hi-" i) :value hi :min -100000 :max 100000 :step 0.01 :decimals 2
          :drag :relative :drag-step 0.05 :width 4.8 :height ph-row-h :font-size 8.5
          :on-change (lambda (v) (ph-set-osc! self i (lambda (o) (merge o :hi v)))))
        (dropdown :key (str "ph-curve-" i) :value curve :options ph-curves
          :width 5.6 :height ph-row-h :font-size 8
          :on-change (lambda (v) (ph-set-osc! self i (lambda (o) (merge o :curve v)))))))))

(def ph-mat-height (count)
  (+ (* count ph-row-h) (* (max 0 (- count 1)) ph-row-gap)))

(def ph-submatrix (mat count)
  (map (lambda (r)
         (map (lambda (c) (ph-weight-at mat r c)) (range 0 count)))
       (range 0 count)))

(def ph-config (text control)
  (h-stack :gap 0.45 :align :center
    (label text :height 1.2 :font-size 9 :color :dim :bg :transparent)
    control))

(def ph-panel (self)
  (let ((count (ph-clamp (round self.count) 1 ph-max-oscs))
        (menu (ph-route-options self))
        (mh (ph-mat-height count)))
    (box :key (str "ph-panel-" self.id) :debug-name "phasor-panel" :padding 0.85 :gap 0.55
      (v-stack :gap 0.55
        (box :background-color :mixer-strip-bg :border-color :mixer-strip-border :padding 0.55 :corner-radius 14
          (h-stack :gap 1.2 :align :center
            (ph-config "oscs"
              (number-picker :key "ph-count" :value self.count :min 1 :max ph-max-oscs :step 1 :decimals 0
                :width 4.5 :height ph-row-h :font-size 9 :on-change (lambda (v) (set! self.count v))))
            (ph-config "coupling"
              (number-picker :key "ph-coupling" :value self.coupling :min -2 :max 2 :step 0.05 :decimals 2
                :width 5.2 :height ph-row-h :font-size 9 :on-change (lambda (v) (set! self.coupling v))))
            (ph-config "reset bars"
              (number-picker :key "ph-reset-bars" :value self.reset-bars :min 0 :max 64 :step 1 :decimals 0
                :width 4.8 :height ph-row-h :font-size 9 :on-change (lambda (v) (set! self.reset-bars v))))
            (ph-config "hold 16ths"
              (number-picker :key "ph-hold-steps" :value self.hold-steps :min 1 :max 16 :step 1 :decimals 0
                :width 4.8 :height ph-row-h :font-size 9 :on-change (lambda (v) (set! self.hold-steps v))))))

        (h-stack :gap 0.55
          (box :padding 0.9 :border-color :mixer-strip-border :background-color :mixer-strip-bg :corner-radius 14
            (v-stack :gap ph-row-gap
              (ph-header)
              (each (range 0 count) |i| (ph-osc-row self i menu))))

          (v-stack :gap 0.35
            (label "live" :width 2.0 :height 1.95 :font-size 8 :h-align :center :color :dim :bg :transparent)
            (subtree :key "ph-live-col"
              (matrix :key "ph-live-col" :debug-name "phasor-live-meter"
                :rows count :cols 1 :width 2.0 :height mh
                :min 0 :max 1 :color (rgba 0.24 0.58 0.98 1)
                :value (map (lambda (i) (list (ph-live-value self i))) (range 0 count)))))

          (v-stack :gap 0.35
            (label "coupling matrix (from → to)" :width (max 16 (* count 3.1)) :height 1.95 :font-size 8 :color :dim :bg :transparent)
            (subtree :key "ph-coupling-matrix"
              (matrix :key "ph-coupling-matrix" :debug-name "phasor-coupling-matrix"
                :rows count :cols count
                :width (max 16 (* count 3.1)) :height mh
                :min 0 :max 1
                :background :mixer-strip-bg
                :color (rgba 0.24 0.54 0.96 1)
                :empty-fill-color (rgba 0.04 0.04 0.06 1)
                :stroke-color (rgba 0.45 0.72 1.0 1)
                :stroke-width 1.4 :stroke-active-only true
                :value (ph-submatrix self.matrix count)
                :on-cell-press (lambda (r c) (set! self.selected-osc c))
                :on-cell-release (lambda (r c) (set! self.selected-osc -1))
                :on-cell-change (lambda (r c v) (ph-set-cell! self r c v))))))))))

;; ── Tab icon + kind registration ───────────────────────────────────────────

(defwidget ph-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((ink (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/stroke-px (sdf/translate -0.22 0.0 (sdf/circle 0.52)) 2.0 ink)
      (sdf/stroke-px (sdf/translate 0.22 0.0 (sdf/circle 0.52)) 2.0 ink)
      (sdf/fill (sdf/translate 0.0 0.0 (sdf/circle 0.18)) ink))))

(def-kind phasor
  :generator (:resolution :16
              :before-steps true
              :requires (alez.phasor.core)
              :tick (alez.phasor.core/ph-tick self))
  :document ((count 4)
             (coupling 0.35)
             (reset-bars 0)
             (hold-steps 1)
             (oscs (ph-default-oscs))
             (matrix (ph-default-matrix)))
  :routes '((oscs * route))
  :state ((selected-osc -1))
  :view ph-panel
  :icon "ph-tab-icon"
  :icon-fill '(0.24 0.54 0.96)
  :on-create ph-init-defaults)

(def ph-glance (self hint)
  (let ((count (ph-clamp (round self.count) 1 ph-max-oscs))
        (k (str (get hint :key) "-ph-" self.id))
        (h (max 1.3 (get hint :height))))
    (box :key (str k "-glance") :debug-name "phasor-glance"
      :width :fill :height h :padding 0.15 :corner-radius 6 :background-color :bg
      (subtree :key (str k "-bars")
        (matrix :key (str k "-m") :rows 1 :cols count :width :fill :height (max 1.0 (- h 0.3))
          :min 0 :max 1 :color (rgba 0.24 0.58 0.98 1)
          :value (list (map (lambda (i) (ph-live-value self i)) (range 0 count))))))))

(eseq.glance/def-glance ph-kind-id (lambda (self hint) (ph-glance self hint)))
