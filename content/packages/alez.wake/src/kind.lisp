;; alez.wake.kind — Reactive Echo / Shadow P-Lock Sequencer (`wake`).
;;
;; Watches live hits on any source track (from steps, `neural`, `jaki`, or MIDI FX)
;; via `(gen-track-events src)`, extracts a musical feature:
;;   - `vel`     : source hit velocity (0..1)
;;   - `pitch`   : source transpose mapped [-24..+24] -> [0..1]
;;   - `density` : hit count in the trailing 1-bar window / 8 -> [0..1]
;;   - `env`     : decaying envelope spiked by every source hit
;;   - `fold`    : accumulates +0.29 (triangle-folded) on every source hit
;; delays by `delay` sixteenths, applies `slew` and curve shaping, and emits
;; `:lock :sustain` (sculpting sustaining voices/FX AND holding for future hits).

(module alez.wake.kind)

(import alez.wake.core :refer (wk-max-lanes wk-extracts wk-curves wk-num-or wk-str-or wk-clamp
                               wk-default-lane wk-default-lanes wk-lane-at))
(import eseq.kinds :refer (tracks track-number generator-of generator-mark-named))
(import eseq.view-kit :refer (index-of nothing))
(import eseq.glance)

(export wk-panel wk-init-defaults)

(def wk-kind-id "alez/wake:wake")

;; ── document edits & defaults ──────────────────────────────────────────────

(def wk-update-nth (xs idx f)
  (map (lambda (i) (if (= i idx) (f (nth xs i)) (nth xs i)))
       (range 0 (len xs))))

(def wk-set-lane! (self idx f)
  (set! self.lanes (wk-update-nth self.lanes idx f)))

(def wk-pick-starter-param (track-idx)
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

(def wk-init-defaults (self)
  (let ((starter (wk-pick-starter-param 0)))
    (if starter
      (let ((lbl (get starter :label))
            (lo (get starter :min))
            (hi (get starter :max))
            (exp? (get starter :exp)))
        (set! self.lanes
          (map (lambda (i)
                 (merge (wk-default-lane i)
                   :param lbl :lo lo :hi hi :curve (if exp? "exp" "lin")))
               (range 0 wk-max-lanes))))
      nil)))

;; ── UI helpers ─────────────────────────────────────────────────────────────

(def wk-row-h 1.1)

(def wk-owner-tracks (self)
  (let ((g (generator-of self)))
    (if (and g g.owner) g.owner.tracks (tracks))))

(def wk-route-label (self idx)
  (if (< idx 0)
    "Off"
    (let ((t (nth (wk-owner-tracks self) idx)))
      (if t (str (track-number t) " " t.name) (str "Track " (+ idx 1))))))

(def wk-route-options (self)
  (append (map (lambda (t) (str (track-number t) " " t.name)) (wk-owner-tracks self)) (list "Off")))

(def wk-route-index (self label)
  (if (= label "Off")
    -1
    (index-of (map (lambda (t) (str (track-number t) " " t.name)) (wk-owner-tracks self)) label)))

(def wk-resolved-track-index (self route)
  (if (< route 0)
    -1
    (let ((t (nth (wk-owner-tracks self) route)))
      (if t t.index -1))))

(def wk-param-picker-data (track-idx)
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

(def wk-short-param (label)
  (if (= label "")
    "pick param…"
    (let ((parts (string-split label ":")))
      (if (> (len parts) 2)
        (str (nth parts 1) ":" (nth parts 2))
        (if (= (len parts) 2) (nth parts 1) label)))))

(def wk-param-picker (key track-idx current on-pick)
  (let ((data (wk-param-picker-data track-idx)))
    (menu-button
      :key key :debug-name key
      :icon (wk-short-param current)
      :options (get data :options) :headers (get data :headers)
      :filterable true :filter-placeholder "Filter params…"
      :width 12.5 :height wk-row-h :font-size 8 :menu-min-width 24
      :corner-radius 4 :bg-color :bg
      :text-color (if (= current "") :dim :green)
      :menu-bg :dropdown-menu-bg :menu-border-color :dropdown-menu-border :hover-bg :dropdown-hover-bg
      :on-change (lambda (picked)
        (if (= picked "Off")
          (on-pick nil)
          (let ((found (first (filter (lambda (it) (= (get it :label) picked)) (get data :items)))))
            (on-pick (or found (dict :label picked :min 0 :max 1 :exp false)))))))))

(def wk-live-value (self i)
  (let ((g (generator-of self)))
    (let ((m (if g (generator-mark-named g (str "m" i)) nil)))
      (if m m.value 0))))

(def wk-hdr (text width)
  (label text :width width :height 1.0 :font-size 8 :h-align :center :color :dim :bg :transparent))

(def wk-header ()
  (h-stack :gap 0.35 :align :center
    (wk-hdr "#" 1.4)
    (wk-hdr "watch track" 9.0)
    (wk-hdr "read" 7.6)
    (wk-hdr "dly" 3.8)
    (wk-hdr "slew" 4.5)
    (wk-hdr "decay" 4.5)
    (wk-hdr "hold" 3.8)
    (wk-hdr "target track" 9.0)
    (wk-hdr "parameter" 12.5)
    (wk-hdr "lo" 4.8)
    (wk-hdr "hi" 4.8)
    (wk-hdr "curve" 5.6)))

(def wk-lane-row (self i route-menu)
  (let ((lane (wk-lane-at self.lanes i))
        (src (round (wk-num-or (get lane :src) -1)))
        (dst (round (wk-num-or (get lane :dst) -1)))
        (dst-track (wk-resolved-track-index self dst))
        (pname (wk-str-or (get lane :param) ""))
        (extract (wk-str-or (get lane :extract) "env"))
        (dly (wk-num-or (get lane :delay) 2))
        (slew (wk-num-or (get lane :slew) 0.25))
        (decay (wk-num-or (get lane :decay) 0.80))
        (hold (wk-num-or (get lane :hold) 2))
        (lo (wk-num-or (get lane :lo) 0))
        (hi (wk-num-or (get lane :hi) 1))
        (curve (wk-str-or (get lane :curve) "lin")))
    (h-stack :key (str "wk-row-" i) :gap 0.35 :align :center
      (label (str i) :width 1.4 :height wk-row-h :font-size 9 :h-align :center :color :dim :bg :transparent)
      (dropdown :key (str "wk-src-" i) :value (wk-route-label self src) :options route-menu
        :width 9.0 :height wk-row-h :font-size 8
        :on-change (lambda (lbl) (wk-set-lane! self i (lambda (l) (merge l :src (wk-route-index self lbl))))))
      (dropdown :key (str "wk-extract-" i) :value extract :options wk-extracts
        :width 7.6 :height wk-row-h :font-size 8
        :on-change (lambda (v) (wk-set-lane! self i (lambda (l) (merge l :extract v)))))
      (number-picker :key (str "wk-delay-" i) :value dly :min 0 :max 16 :step 1 :decimals 0
        :width 3.8 :height wk-row-h :font-size 9
        :on-change (lambda (v) (wk-set-lane! self i (lambda (l) (merge l :delay v)))))
      (number-picker :key (str "wk-slew-" i) :value slew :min 0 :max 0.96 :step 0.02 :decimals 2
        :width 4.5 :height wk-row-h :font-size 9
        :on-change (lambda (v) (wk-set-lane! self i (lambda (l) (merge l :slew v)))))
      (number-picker :key (str "wk-decay-" i) :value decay :min 0.1 :max 0.99 :step 0.02 :decimals 2
        :width 4.5 :height wk-row-h :font-size 9
        :on-change (lambda (v) (wk-set-lane! self i (lambda (l) (merge l :decay v)))))
      (number-picker :key (str "wk-hold-" i) :value hold :min 1 :max 16 :step 1 :decimals 0
        :width 3.8 :height wk-row-h :font-size 9
        :on-change (lambda (v) (wk-set-lane! self i (lambda (l) (merge l :hold v)))))
      (dropdown :key (str "wk-dst-" i) :value (wk-route-label self dst) :options route-menu
        :width 9.0 :height wk-row-h :font-size 8
        :on-change (lambda (lbl) (wk-set-lane! self i (lambda (l) (merge l :dst (wk-route-index self lbl))))))
      (wk-param-picker (str "wk-param-" i) dst-track pname
        (lambda (item)
          (if item
            (wk-set-lane! self i
              (lambda (l) (merge l :param (get item :label) :lo (get item :min) :hi (get item :max)
                                 :curve (if (get item :exp) "exp" "lin"))))
            (wk-set-lane! self i (lambda (l) (merge l :param ""))))))
      (number-picker :key (str "wk-lo-" i) :value lo :min -100000 :max 100000 :step 0.01 :decimals 2
        :drag :relative :drag-step 0.05 :width 4.8 :height wk-row-h :font-size 8.5
        :on-change (lambda (v) (wk-set-lane! self i (lambda (l) (merge l :lo v)))))
      (number-picker :key (str "wk-hi-" i) :value hi :min -100000 :max 100000 :step 0.01 :decimals 2
        :drag :relative :drag-step 0.05 :width 4.8 :height wk-row-h :font-size 8.5
        :on-change (lambda (v) (wk-set-lane! self i (lambda (l) (merge l :hi v)))))
      (dropdown :key (str "wk-curve-" i) :value curve :options wk-curves
        :width 5.6 :height wk-row-h :font-size 8
        :on-change (lambda (v) (wk-set-lane! self i (lambda (l) (merge l :curve v))))))))

(def wk-panel (self)
  (let ((count (wk-clamp (round self.count) 1 wk-max-lanes))
        (menu (wk-route-options self))
        (mh (+ (* count wk-row-h) (* (max 0 (- count 1)) 0.25))))
    (box :key (str "wk-panel-" self.id) :debug-name "wake-panel" :padding 0.85 :gap 0.55
      (v-stack :gap 0.55
        (box :background-color :mixer-strip-bg :border-color :mixer-strip-border :padding 0.55 :corner-radius 14
          (h-stack :gap 1.2 :align :center
            (h-stack :gap 0.45 :align :center
              (label "lanes" :height 1.2 :font-size 9 :color :dim :bg :transparent)
              (number-picker :key "wk-count" :value self.count :min 1 :max wk-max-lanes :step 1 :decimals 0
                :width 4.5 :height wk-row-h :font-size 9 :on-change (lambda (v) (set! self.count v))))
            (label "watches live hits from steps, neural, and jaki — echoes delayed p-locks onto sustains & hits"
              :width 56 :height 1.2 :font-size 8.5 :color :dim :bg :transparent)))

        (h-stack :gap 0.55
          (box :padding 0.9 :border-color :mixer-strip-border :background-color :mixer-strip-bg :corner-radius 14
            (v-stack :gap 0.25
              (wk-header)
              (each (range 0 count) |i| (wk-lane-row self i menu))))

          (v-stack :gap 0.35
            (label "out" :width 2.4 :height 1.95 :font-size 8 :h-align :center :color :dim :bg :transparent)
            (subtree :key "wk-live-col"
              (matrix :key "wk-live-col" :debug-name "wake-live-meter"
                :rows count :cols 1 :width 2.4 :height mh
                :min 0 :max 1 :color (rgba 0.22 0.80 0.44 1)
                :value (map (lambda (i) (list (wk-live-value self i))) (range 0 count))))))))))

;; ── Tab icon + kind registration ───────────────────────────────────────────

(defwidget wk-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((ink (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.52 0.0 (sdf/circle 0.22)) ink)
      (sdf/stroke-px (sdf/translate -0.18 0.0 (sdf/circle 0.44)) 1.8 ink)
      (sdf/stroke-px (sdf/translate 0.14 0.0 (sdf/circle 0.66)) 1.6 ink))))

(def-kind wake
  :generator (:resolution :16
              :requires (alez.wake.core)
              :tick (alez.wake.core/wk-tick self))
  :document ((count 4)
             (lanes (wk-default-lanes)))
  :routes '((lanes * src) (lanes * dst))
  :state ()
  :view wk-panel
  :icon "wk-tab-icon"
  :icon-fill '(0.22 0.80 0.44)
  :on-create wk-init-defaults)

(def wk-glance (self hint)
  (let ((count (wk-clamp (round self.count) 1 wk-max-lanes))
        (k (str (get hint :key) "-wk-" self.id))
        (h (max 1.3 (get hint :height))))
    (box :key (str k "-glance") :debug-name "wake-glance"
      :width :fill :height h :padding 0.15 :corner-radius 6 :background-color :bg
      (subtree :key (str k "-bars")
        (matrix :key (str k "-m") :rows 1 :cols count :width :fill :height (max 1.0 (- h 0.3))
          :min 0 :max 1 :color (rgba 0.22 0.80 0.44 1)
          :value (list (map (lambda (i) (wk-live-value self i)) (range 0 count))))))))

(eseq.glance/def-glance wk-kind-id (lambda (self hint) (wk-glance self hint)))
