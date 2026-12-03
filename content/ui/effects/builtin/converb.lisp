;; ConVerb built-in FX panel — hybrid convolution + algorithmic reverb.
;;
;; Layout (explicit cell dimensions matching reverb.lisp & eq8.lisp):
;; - Left strip (6.0 × 9.5): Send, Predelay (ms / tempo-sync toggle), Feedback
;; - Center workspace (42.4 × 9.5):
;;     * Top tab bar (Reverb | EQ)
;;     * Reverb tab: GPU IR waveform display (browser + OS Finder drop target),
;;       inline Convolution + Routing + Algorithm strip, and bottom row
;;       (IR Category/File dropdowns + < > steppers, Blend, Algo Decay/Size/Damp
;;       + Pitch/Shimmer when Shimmer is active).
;;     * EQ tab: 4-band interactive wet EQ curve + live spectrum + band controls.
;; - Right strip (6.2 × 9.5): Stereo width, Vintage, Bass Mono, Dry/Wet.

(module eseq.effects.builtin.converb)

(import eseq.effects.builtin.filter-core :refer
  (builtin-fx-param
   builtin-fx-param-subtree-key
   builtin-fx-set-effect-option))
(import eseq.effects.builtin.eq8 :refer (eq8-source))
(import eseq.effects.param-grid :refer (fx-param-grid))
(import eseq.effects.devices :as dv)
(import eseq.effects.param-controls :refer
  (fx-param-numeric-value
   fx-param-on-for?
   fx-param-text-value-for
   fx-param-value-for
   fx-set-effect-value
   fx-toggle-effect-value
   param-base-max-prop
   param-base-min-prop
   param-base-value-prop
   param-control-key-mode
   param-control-max
   param-control-min
   param-control-unit
   param-knob-mod-depth-prop
   param-knob-mod-slot-prop
   param-mod-offset
   param-mod-scale
   param-mod-wrapper
   param-option-index
   param-option-label
   param-plock-active-prop
   param-plock-color-b
   param-plock-color-g
   param-plock-color-r
   param-plock-default
   param-selected-mod-slot-prop
   param-set-control-value
   percent-scale))

(export converb-ui
        select-tab
        select-device-tab
        unique-categories
        entries-for-category
        find-ref-by-name)

;; Dimensions (cells)
(def panel-h () 9.5)
(def left-w () 6.0)
(def center-w () 47.6)
(def right-w () 6.2)

;; Theme-consistent accents: warm amber for convolution, cyan-blue for algorithmic.
(def convo-accent () :filter-table-wave)
(def algo-accent () :reverb-curve)
(def on-bg () :rack-view-on)

;; Per-panel UI state: active tab ("reverb" or "eq"), selected EQ band (0..3),
;; and selected IR browser category.
(def-kind converb-view
  :key ()
  :state ((device :any :default nil)
          (tab "reverb")
          (eq-band 0)
          (category "")))

(def active-tab-for (fx)
  (let ((d (dv/fx-device fx)))
    (if (and d (= converb-view.device d)) converb-view.tab "reverb")))

(def select-tab (fx tab)
  (set! converb-view.device (dv/fx-device fx))
  (set! converb-view.tab tab))

(def select-device-tab (dev tab)
  (set! converb-view.device dev)
  (set! converb-view.tab tab))

(def selected-band-for (fx)
  (let ((d (dv/fx-device fx)))
    (if (and d (= converb-view.device d)) converb-view.eq-band 0)))

(def select-band (fx band)
  (set! converb-view.device (dv/fx-device fx))
  (set! converb-view.eq-band band))

(def selected-category-for (fx d)
  (let ((cat (if (and d (= converb-view.device d)) converb-view.category "")))
    (if (> (len cat) 0) cat "All")))

(def select-category (fx cat)
  (set! converb-view.device (dv/fx-device fx))
  (set! converb-view.category cat))

(def command-target (fx)
  (dict :track (if (get fx :track-idx) (get fx :track-idx) (dv/current-track-index))
        :bus (if (get fx :bus-fx) (get fx :bus-idx) -1)
        :rack-slot (if (get fx :rack-fx) (get fx :rack-slot) -1)
        :slot (get fx :slot-idx)))

(def drop-ir (event)
  (let ((payload (get event :payload))
        (target (get event :target)))
    (let ((path (get payload :path)))
      (if path
        (host-command "set-converb-ir"
          (dict :track (get target :track)
                :bus (get target :bus)
                :rack-slot (get target :rack-slot)
                :slot (get target :slot)
                :path path))
        (status "Drop an audio file (WAV, AIFF, FLAC, MP3)")))))

(def set-ir-ref (fx ref)
  (host-command "set-converb-ir" (merge (command-target fx) :ref ref)))

(def step-ir (fx delta)
  (do
    (select-category fx "All")
    (host-command "step-converb-ir" (merge (command-target fx) :delta delta))))

;; ── Control helpers ──

(def cv-knob (fx label-text p decimals width height)
  (if p
    (param-mod-wrapper fx p (str "converb-param-" (get p :idx) "-mod")
      (subtree :key (str "converb-param-" (get p :idx) (param-control-key-mode fx p))
        (knob-number :label label-text
          :value (fx-param-value-for fx p)
          :min (param-control-min fx p) :max (param-control-max fx p)
          :decimals decimals
          :base-value (param-base-value-prop fx p)
          :mod-offset (param-mod-offset p)
          :mod-scale (param-mod-scale p)
          :unit (param-control-unit fx p)
          :base-min (param-base-min-prop fx p) :base-max (param-base-max-prop fx p)
          :mod-range-0-slot (param-knob-mod-slot-prop fx p 0) :mod-range-0-depth (param-knob-mod-depth-prop fx p 0)
          :mod-range-1-slot (param-knob-mod-slot-prop fx p 1) :mod-range-1-depth (param-knob-mod-depth-prop fx p 1)
          :mod-range-2-slot (param-knob-mod-slot-prop fx p 2) :mod-range-2-depth (param-knob-mod-depth-prop fx p 2)
          :mod-range-3-slot (param-knob-mod-slot-prop fx p 3) :mod-range-3-depth (param-knob-mod-depth-prop fx p 3)
          :selected-mod-slot (param-selected-mod-slot-prop fx p)
          :font-size 8.8 :label-font-size 8.4
          :text-color :dim :label-color :dim
          :plock-active (param-plock-active-prop fx p)
          :plock-default (param-plock-default fx p)
          :plock-color-r (param-plock-color-r)
          :plock-color-g (param-plock-color-g)
          :plock-color-b (param-plock-color-b)
          :width width :height height :knob-size 3.35
          :on-change (lambda (v) (param-set-control-value fx p v)))))
    (box :width width :height height)))

(def cv-percent-knob (fx label-text p width height)
  (if p
    (param-mod-wrapper fx p (str "converb-param-" (get p :idx) "-mod")
      (subtree :key (str "converb-param-" (get p :idx) (param-control-key-mode fx p))
        (knob-number :label label-text
          :value (fx-param-value-for fx p)
          :min (param-control-min fx p) :max (param-control-max fx p)
          :value-scale (percent-scale fx p) :decimals 0
          :base-value (param-base-value-prop fx p)
          :mod-offset (param-mod-offset p)
          :mod-scale (param-mod-scale p)
          :unit (param-control-unit fx p)
          :base-min (param-base-min-prop fx p) :base-max (param-base-max-prop fx p)
          :mod-range-0-slot (param-knob-mod-slot-prop fx p 0) :mod-range-0-depth (param-knob-mod-depth-prop fx p 0)
          :mod-range-1-slot (param-knob-mod-slot-prop fx p 1) :mod-range-1-depth (param-knob-mod-depth-prop fx p 1)
          :mod-range-2-slot (param-knob-mod-slot-prop fx p 2) :mod-range-2-depth (param-knob-mod-depth-prop fx p 2)
          :mod-range-3-slot (param-knob-mod-slot-prop fx p 3) :mod-range-3-depth (param-knob-mod-depth-prop fx p 3)
          :selected-mod-slot (param-selected-mod-slot-prop fx p)
          :font-size 8.8 :label-font-size 8.4
          :text-color :dim :label-color :dim
          :plock-active (param-plock-active-prop fx p)
          :plock-default (param-plock-default fx p)
          :plock-color-r (param-plock-color-r)
          :plock-color-g (param-plock-color-g)
          :plock-color-b (param-plock-color-b)
          :width width :height height :knob-size 3.35
          :on-change (lambda (v) (param-set-control-value fx p v)))))
    (box :width width :height height)))

(def inline-num (fx title p decimals unit width color)
  (if p
    (subtree :key (builtin-fx-param-subtree-key fx p "cv-num")
      (v-stack :gap 0.08 :align :start
        (label title :font-size 7.8 :width width :height 0.55 :color :dim :bg :transparent :v-align :center)
        (number-picker :value (fx-param-value-for fx p)
          :min (param-control-min fx p) :max (param-control-max fx p)
          :decimals decimals
          :unit unit
          :noui true :font-size 9.2
          :text-color color
          :edit-color :yellow
          :plock-active (param-plock-active-prop fx p)
          :plock-color-r (param-plock-color-r)
          :plock-color-g (param-plock-color-g)
          :plock-color-b (param-plock-color-b)
          :text-align :left
          :width width :height 0.72
          :on-change (lambda (v) (param-set-control-value fx p v)))))
    (box :width width :height 1.35)))

(def cv-dropdown (fx p width key-suffix)
  (if p
    (subtree :key (str "converb-dd-" (get p :idx) "-" key-suffix)
      (dropdown
        :value (param-option-label fx p)
        :value-index (param-option-index fx p)
        :options (get p :options)
        :bg-color :mixer-strip-bg
        :border-color :buffer-bg
        :badge-color :none
        :chevron-color :accent
        :key (str "converb-dd-inner-" (get p :idx) "-" key-suffix)
        :width width :height 0.92 :font-size 8.6
        :on-change (lambda (v) (builtin-fx-set-effect-option fx p v))))
    (box :width width :height 0.92)))

;; ── Catalog helpers (pure functional — avoid mutating outer let bindings inside closures) ──

(def list-has-str? (items target)
  (> (len (filter (lambda (x) (= x target)) items)) 0))

(def unique-categories (entries)
  (let ((cats (reduce
                (lambda (acc e)
                  (let ((c (get e :category)))
                    (if (and c (not (list-has-str? acc c)))
                      (append acc (list c))
                      acc)))
                '()
                entries)))
    (append (list "All") cats)))

(def entries-for-category (entries cat)
  (if (or (not cat) (= cat "") (= cat "All"))
    entries
    (let ((matched (filter (lambda (e) (= (get e :category) cat)) entries)))
      (if (> (len matched) 0) matched entries))))

(def entry-names (entries)
  (map (lambda (e) (get e :name)) entries))

(def find-ref-by-name (entries name)
  (let ((matched (filter (lambda (e) (= (get e :name) name)) entries)))
    (if (> (len matched) 0)
      (get (first matched) :ref)
      nil)))

;; ── EQ tab helpers ──

(def eq-param (params band suffix)
  (builtin-fx-param params (str "b" (+ band 1) " " suffix)))

(def eq-band-data (fx params band selected-band)
  (let ((enabled-p (eq-param params band "enabled"))
        (type-p (eq-param params band "type"))
        (freq-p (eq-param params band "freq"))
        (gain-p (eq-param params band "gain"))
        (q-p (eq-param params band "q")))
    (dict
      :id band
      :type (if type-p (fx-param-text-value-for fx type-p) "bell")
      :freq (fx-param-value-for fx freq-p)
      :freq-min (param-control-min fx freq-p)
      :freq-max (param-control-max fx freq-p)
      :gain (fx-param-value-for fx gain-p)
      :gain-min (param-control-min fx gain-p)
      :gain-max (param-control-max fx gain-p)
      :q (fx-param-value-for fx q-p)
      :q-min (param-control-min fx q-p)
      :q-max (param-control-max fx q-p)
      :enabled (fx-param-on-for? fx enabled-p)
      :selected (= selected-band band))))

(def eq-handle-action (fx params event)
  (let ((etype (get event :type))
        (band (get event :id)))
    (if (= etype :select-band)
      (select-band fx band)
      (if (= etype :toggle-band)
        (do
          (select-band fx band)
          (fx-set-effect-value fx (eq-param params band "enabled")
            (if (get event :enabled) 1 0)))
        (if (or (= etype :change-band) (= etype :commit-band))
          (do
            (select-band fx band)
            (fx-set-effect-value fx (eq-param params band "freq") (get event :freq))
            (fx-set-effect-value fx (eq-param params band "gain") (get event :gain))
            (fx-set-effect-value fx (eq-param params band "q") (get event :q)))
          nil)))))

(def eq-tab-body (fx params)
  (let ((eq-on-p (builtin-fx-param params "eq enabled"))
        (eq-on? (and eq-on-p (fx-param-on-for? fx eq-on-p)))
        (sel (selected-band-for fx))
        (bands (map |b| (eq-band-data fx params b sel) (range 4)))
        (sel-type-p (eq-param params sel "type"))
        (sel-freq-p (eq-param params sel "freq"))
        (sel-gain-p (eq-param params sel "gain"))
        (sel-q-p (eq-param params sel "q")))
    (v-stack :gap 0.25 :align :start
      (box :width (center-w) :height 5.55 :padding 0.15
        :background-color :mixer-control-bg :corner-radius 8
        (eq8-editor
          :width (- (center-w) 0.3) :height 5.25
          :bands bands
          :selected-band sel
          :source (eq8-source fx)
          :tap-point :post-fx
          :mode :eq
          :fft-size 8192
          :time-slices 128
          :min-db -96
          :max-db 0
          :smoothing 0.65
          :background-color :mixer-control-bg
          :curve-color :eq8-curve
          :selected-color :eq8-selected
          :spectrum-color :eq8-spectrum
          :spectrum-peak-color :eq8-spectrum-peak
          :on-action (lambda (ev) (eq-handle-action fx params ev))))
      (box :width (center-w) :height 2.55 :padding 0.25
        :background-color :fx-inner-panel-bg :corner-radius 8
        (h-stack :gap 0.6 :align :center
          (button (if eq-on? "EQ ON" "EQ OFF")
            :width 4.4 :height 1.15 :padding 0 :font-size 8.4
            :background-color (if eq-on? (on-bg) :mixer-control-bg)
            :color (if eq-on? :black :dim)
            :border-color :transparent :corner-radius 4
            :on-click |x y r| (if eq-on-p (fx-toggle-effect-value fx eq-on-p) nil))
          (h-stack :gap 0.25 :align :center
            (map |b|
              (let ((en-p (eq-param params b "enabled"))
                    (on? (fx-param-on-for? fx en-p))
                    (is-sel (= sel b)))
                (button (str "B" (+ b 1))
                  :width 2.4 :height 1.15 :padding 0 :font-size 8.4
                  :background-color (if is-sel (on-bg) (if on? :mixer-strip-bg :mixer-control-bg))
                  :color (if is-sel :black (if on? :fg :dim))
                  :border-color :transparent :corner-radius 4
                  :on-click |x y r| (select-band fx b)))
              (range 4)))
          (v-stack :gap 0.08 :align :start
            (label "Type" :font-size 7.8 :width 9.4 :height 0.55 :color :dim :bg :transparent)
            (cv-dropdown fx sel-type-p 9.4 (str "eq-type-" sel)))
          (inline-num fx "Freq" sel-freq-p 0 "Hz" 5.0 :fg)
          (inline-num fx "Gain" sel-gain-p 1 "dB" 4.5 :fg)
          (inline-num fx "Q" sel-q-p 2 "" 3.6 :fg))))))

;; ── Reverb tab body ──

(def reverb-tab-body (fx params d)
  (let ((routing-p (builtin-fx-param params "routing"))
        (blend-p (builtin-fx-param params "blend"))
        (ir-atk-p (builtin-fx-param params "ir attack"))
        (ir-dec-p (builtin-fx-param params "ir decay"))
        (ir-size-p (builtin-fx-param params "ir size"))
        (algo-p (builtin-fx-param params "algorithm"))
        (freeze-p (builtin-fx-param params "freeze"))
        (freeze-in-p (builtin-fx-param params "freeze in"))
        (algo-del-p (builtin-fx-param params "algo delay"))
        (algo-mod-p (builtin-fx-param params "algo mod"))
        (algo-diff-p (builtin-fx-param params "algo diffusion"))
        (algo-dec-p (builtin-fx-param params "algo decay"))
        (algo-size-p (builtin-fx-param params "algo size"))
        (algo-damp-p (builtin-fx-param params "algo damping"))
        (pitch-p (builtin-fx-param params "pitch"))
        (shimmer-p (builtin-fx-param params "shimmer"))
        (algo-idx (if algo-p (round (fx-param-numeric-value algo-p)) 0))
        (is-shimmer (= algo-idx 3))
        (frozen? (and freeze-p (fx-param-on-for? fx freeze-p)))
        (freeze-in? (and freeze-in-p (fx-param-on-for? fx freeze-in-p)))
        (ir-name (if (and d d.ir-name (> (len d.ir-name) 0)) d.ir-name "Drop an IR sample"))
        (ir-dur (if (and d d.ir-duration (> (len d.ir-duration) 0)) d.ir-duration "100% / 0.00 s"))
        (wf-key (if (and d d.ir-waveform-key (> (len d.ir-waveform-key) 0)) d.ir-waveform-key nil))
        (catalog (if (and d d.ir-options) d.ir-options '()))
        (cats (unique-categories catalog))
        (cur-cat (selected-category-for fx d))
        (cat-entries (entries-for-category catalog cur-cat))
        (cat-names (entry-names cat-entries)))
    (v-stack :gap 0.2 :align :start
      ;; 1. IR Waveform display (browser + OS Finder drag-and-drop target)
      (box :debug-name "converb-ir-display"
        :width (center-w) :height 3.55 :padding 0.2
        :background-color :curve-editor-bg :corner-radius 8
        :drop-types (list "sample")
        :drop-meta (merge (command-target fx) :kind "converb-ir")
        :drop-hover-border-color (convo-accent)
        :on-drop (lambda (ev) (drop-ir ev))
        (v-stack :gap 0.05 :align :start
          (h-stack :gap 0.4 :align :center
            (label ir-name :font-size 8.4 :color (convo-accent) :bg :transparent :width 34.5 :height 0.65)
            (label ir-dur :font-size 8.2 :color :dim :bg :transparent :text-align :right :width 11.5 :height 0.65))
          (if wf-key
            (waveform
              :buffer wf-key
              :header-height 0
              :sidebar-width 0
              :width (- (center-w) 0.4)
              :height 2.45
              :bg :transparent
              :grid-major-color :transparent
              :grid-minor-color :transparent
              :waveform-color (convo-accent))
            (box :width (- (center-w) 0.4) :height 2.45 :v-align :center :h-align :center
              (label "Drop WAV / AIFF / FLAC impulse response here"
                :font-size 8.4 :color :dim :bg :transparent)))))

      ;; 2. Inline shaping + Routing + Algorithm bar
      (box :debug-name "converb-inline-strip"
        :width (center-w) :height 1.78 :padding 0.2
        :background-color :fx-inner-panel-bg :corner-radius 8
        (h-stack :gap 0.55 :align :center
          (inline-num fx "Attack" ir-atk-p 1 "ms" 3.8 (convo-accent))
          (inline-num fx "Decay" ir-dec-p 2 "s" 3.8 (convo-accent))
          (inline-num fx "Size" ir-size-p 0 "%" 3.5 (convo-accent))
          (v-stack :gap 0.08 :align :start
            (label "Routing" :font-size 7.8 :width 8.0 :height 0.55 :color :dim :bg :transparent)
            (cv-dropdown fx routing-p 8.0 "routing"))
          (v-stack :gap 0.08 :align :start
            (label "Algorithm" :font-size 7.8 :width 6.6 :height 0.55 :color :dim :bg :transparent)
            (cv-dropdown fx algo-p 6.6 "algo"))
          (v-stack :gap 0.08 :align :start
            (label "Freeze" :font-size 7.8 :width 4.0 :height 0.55 :color :dim :bg :transparent)
            (h-stack :gap 0.16 :align :center
              (button (if freeze-in? "->" "X")
                :width 1.8 :height 0.90 :padding 0 :font-size 8.0
                :background-color (if freeze-in? (algo-accent) :mixer-strip-bg)
                :color (if freeze-in? :black :dim)
                :border-color :transparent :corner-radius 3
                :on-click |x y r| (if freeze-in-p (fx-toggle-effect-value fx freeze-in-p) nil))
              (button "*"
                :width 2.0 :height 0.90 :padding 0 :font-size 9.2
                :background-color (if frozen? (algo-accent) :mixer-strip-bg)
                :color (if frozen? :black :dim)
                :border-color :transparent :corner-radius 3
                :on-click |x y r| (if freeze-p (fx-toggle-effect-value fx freeze-p) nil))))
          (inline-num fx "Delay" algo-del-p 1 "ms" 4.0 (algo-accent))
          (inline-num fx "Mod" algo-mod-p 0 "%" 3.4 (algo-accent))
          (inline-num fx "Diff" algo-diff-p 0 "%" 3.4 (algo-accent))))

      ;; 3. Bottom row: IR Browser + Blend + Algo knobs
      (box :debug-name "converb-bottom-row"
        :width (center-w) :height 2.82 :padding 0.2
        :background-color :fx-inner-panel-bg :corner-radius 8
        (h-stack :gap 0.45 :align :center
          ;; IR Browser (Category + IR dropdowns + < > steppers)
          (v-stack :gap 0.16 :align :start
            (h-stack :gap 0.2 :align :center
              (label "CONVOLUTION IR" :font-size 7.6 :color :dim :bg :transparent :width 12.2 :height 0.68)
              (button "<"
                :width 1.5 :height 0.68 :padding 0 :font-size 8.2
                :background-color :mixer-strip-bg :color :fg
                :border-color :transparent :corner-radius 3
                :on-click |x y r| (step-ir fx -1))
              (button ">"
                :width 1.5 :height 0.68 :padding 0 :font-size 8.2
                :background-color :mixer-strip-bg :color :fg
                :border-color :transparent :corner-radius 3
                :on-click |x y r| (step-ir fx 1)))
            (subtree :key (str "converb-cat-dd-" (get fx :slot-idx))
              (dropdown
                :value cur-cat
                :options cats
                :bg-color :mixer-strip-bg
                :border-color :buffer-bg
                :badge-color :none
                :chevron-color (convo-accent)
                :key (str "converb-cat-inner-" (get fx :slot-idx))
                :width 15.6 :height 0.80 :font-size 8.4
                :on-change (lambda (cat)
                  (do
                    (select-category fx cat)
                    (if (not (= cat "All"))
                      (let ((items (entries-for-category catalog cat)))
                        (if (> (len items) 0)
                          (set-ir-ref fx (get (first items) :ref))
                          nil))
                      nil))))))
            (subtree :key (str "converb-ir-dd-" (get fx :slot-idx) "-" cur-cat)
              (dropdown
                :value ir-name
                :options (if (> (len cat-names) 0) cat-names (list ir-name))
                :bg-color :mixer-strip-bg
                :border-color :buffer-bg
                :badge-color :none
                :chevron-color (convo-accent)
                :key (str "converb-ir-inner-" (get fx :slot-idx) "-" cur-cat)
                :width 15.6 :height 0.80 :font-size 8.4
                :on-change (lambda (name)
                  (let ((ref (or (find-ref-by-name cat-entries name)
                                 (find-ref-by-name catalog name))))
                    (if ref (set-ir-ref fx ref) nil))))))
          ;; Blend (Convo <-> Algo)
          (cv-percent-knob fx "Blend" blend-p 4.6 2.45)
          ;; Algo core knobs
          (cv-knob fx "Decay" algo-dec-p 2 4.6 2.45)
          (cv-percent-knob fx "Size" algo-size-p 4.6 2.45)
          (cv-percent-knob fx "Damp" algo-damp-p 4.6 2.45)
          ;; Shimmer Pitch + Shimmer when Shimmer algorithm is selected
          (if is-shimmer
            (h-stack :gap 0.35 :align :center
              (cv-knob fx "Pitch" pitch-p 1 4.6 2.45)
              (cv-percent-knob fx "Shimmer" shimmer-p 4.6 2.45))
            (box :width 0 :height 0))))))

;; ── Warp tab body (real-time spectral IR scan / rate / stretch / reverse) ──

(def apply-warp-preset (fx params on? scan rate win tilt shift disp)
  (let ((on-p (builtin-fx-param params "warp"))
        (scan-p (builtin-fx-param params "warp scan"))
        (rate-p (builtin-fx-param params "warp rate"))
        (win-p (builtin-fx-param params "warp window"))
        (tilt-p (builtin-fx-param params "warp tilt"))
        (shift-p (builtin-fx-param params "warp shift"))
        (disp-p (builtin-fx-param params "warp disperse")))
    (do
      (if on-p (fx-set-effect-value fx on-p (if on? 1 0)) nil)
      (if scan-p (fx-set-effect-value fx scan-p scan) nil)
      (if rate-p (fx-set-effect-value fx rate-p rate) nil)
      (if win-p (fx-set-effect-value fx win-p win) nil)
      (if tilt-p (fx-set-effect-value fx tilt-p tilt) nil)
      (if shift-p (fx-set-effect-value fx shift-p shift) nil)
      (if disp-p (fx-set-effect-value fx disp-p disp) nil))))

(def warp-preset-btn (title w on-press)
  (button title
    :width w :height 1.0 :padding 0 :font-size 8.2
    :background-color :mixer-strip-bg :color :fg
    :border-color :transparent :corner-radius 4
    :on-click |x y r| (on-press)))

(def warp-tab-body (fx params d)
  (let ((warp-on-p (builtin-fx-param params "warp"))
        (scan-p (builtin-fx-param params "warp scan"))
        (rate-p (builtin-fx-param params "warp rate"))
        (win-p (builtin-fx-param params "warp window"))
        (tilt-p (builtin-fx-param params "warp tilt"))
        (shift-p (builtin-fx-param params "warp shift"))
        (disp-p (builtin-fx-param params "warp disperse"))
        (warp-on? (and warp-on-p (fx-param-on-for? fx warp-on-p)))
        (ir-name (if (and d d.ir-name (> (len d.ir-name) 0)) d.ir-name "Drop an IR sample"))
        (ir-dur (if (and d d.ir-duration (> (len d.ir-duration) 0)) d.ir-duration "100% / 0.00 s"))
        (wf-key (if (and d d.ir-waveform-key (> (len d.ir-waveform-key) 0)) d.ir-waveform-key nil)))
    (v-stack :gap 0.2 :align :start
      ;; 1. IR Waveform display (same drop target as Reverb tab)
      (box :debug-name "converb-warp-display"
        :width (center-w) :height 3.55 :padding 0.2
        :background-color :curve-editor-bg :corner-radius 8
        :drop-types (list "sample")
        :drop-meta (merge (command-target fx) :kind "converb-ir")
        :drop-hover-border-color (convo-accent)
        :on-drop (lambda (ev) (drop-ir ev))
        (v-stack :gap 0.05 :align :start
          (h-stack :gap 0.4 :align :center
            (label ir-name :font-size 8.4 :color (convo-accent) :bg :transparent :width 34.5 :height 0.65)
            (label (if warp-on? (str "WARP · " ir-dur) ir-dur)
              :font-size 8.2 :color (if warp-on? (convo-accent) :dim) :bg :transparent :text-align :right :width 11.5 :height 0.65))
          (if wf-key
            (waveform
              :buffer wf-key
              :header-height 0
              :sidebar-width 0
              :width (- (center-w) 0.4)
              :height 2.45
              :bg :transparent
              :grid-major-color :transparent
              :grid-minor-color :transparent
              :waveform-color (convo-accent))
            (box :width (- (center-w) 0.4) :height 2.45 :v-align :center :h-align :center
              (label "Drop WAV / AIFF / FLAC impulse response here"
                :font-size 8.4 :color :dim :bg :transparent)))))

      ;; 2. Warp enable toggle + 1-click Autechre starting presets
      (box :debug-name "converb-warp-bar"
        :width (center-w) :height 1.55 :padding 0.22
        :background-color :fx-inner-panel-bg :corner-radius 8
        (h-stack :gap 0.45 :align :center
          (button (if warp-on? "WARP ON" "WARP OFF")
            :width 6.4 :height 1.05 :padding 0 :font-size 8.4
            :background-color (if warp-on? (on-bg) :mixer-control-bg)
            :color (if warp-on? :black :dim)
            :border-color :transparent :corner-radius 4
            :on-click |x y r| (if warp-on-p (fx-toggle-effect-value fx warp-on-p) nil))
          (warp-preset-btn "Reverse" 5.4
            (lambda () (apply-warp-preset fx params true 0.0 -1.0 1.0 0.0 0.0 0.0)))
          (warp-preset-btn "Freeze" 5.0
            (lambda () (apply-warp-preset fx params true 0.25 0.0 1.0 0.0 0.0 0.0)))
          (warp-preset-btn "4x Stretch" 6.4
            (lambda () (apply-warp-preset fx params true 0.0 0.25 1.0 0.0 0.0 0.0)))
          (warp-preset-btn "Prism" 4.8
            (lambda () (apply-warp-preset fx params true 0.0 0.5 1.0 0.45 5.0 0.75)))
          (warp-preset-btn "Reset" 4.6
            (lambda () (apply-warp-preset fx params warp-on? 0.0 1.0 1.0 0.0 0.0 0.0)))))

      ;; 3. Six live host-modulatable spectral IR warp knobs
      (box :debug-name "converb-warp-knobs"
        :width (center-w) :height 3.05 :padding 0.22
        :background-color :fx-inner-panel-bg :corner-radius 8
        (h-stack :gap 0.65 :align :center
          (cv-percent-knob fx "Scan" scan-p 7.2 2.55)
          (cv-knob fx "Rate" rate-p 2 7.2 2.55)
          (cv-percent-knob fx "Window" win-p 7.2 2.55)
          (cv-percent-knob fx "Tilt" tilt-p 7.2 2.55)
          (cv-knob fx "Shift" shift-p 1 7.2 2.55)
          (cv-percent-knob fx "Disperse" disp-p 7.2 2.55))))))

;; ── Main panel ──

(def converb-ui (fx)
  (let ((params (get fx :params))
        (d (dv/fx-device fx)))
    (if (not params)
      (fx-param-grid (get fx :params) fx)
      (let ((send-p (builtin-fx-param params "send"))
            (pre-ms-p (builtin-fx-param params "predelay"))
            (pre-sync-p (builtin-fx-param params "predelay sync"))
            (pre-div-p (builtin-fx-param params "predelay div"))
            (fb-p (builtin-fx-param params "feedback"))
            (eq-on-p (builtin-fx-param params "eq enabled"))
            (warp-on-p (builtin-fx-param params "warp"))
            (stereo-p (builtin-fx-param params "stereo"))
            (vintage-p (builtin-fx-param params "vintage"))
            (bass-mono-p (builtin-fx-param params "bass mono"))
            (mix-p (builtin-fx-param params "mix"))
            (synced? (and pre-sync-p (fx-param-on-for? fx pre-sync-p)))
            (tab (active-tab-for fx))
            (eq-on? (and eq-on-p (fx-param-on-for? fx eq-on-p)))
            (warp-on? (and warp-on-p (fx-param-on-for? fx warp-on-p))))
        (h-stack :gap 0.35 :align :start
          ;; Left Input strip
          (box :debug-name "converb-input-section"
            :width (left-w) :height (panel-h) :padding 0.25
            :background-color :fx-inner-panel-bg :corner-radius 10
            (v-stack :gap 0.2 :align :center
              (cv-knob fx "Send" send-p 1 5.2 2.55)
              (if synced?
                (v-stack :gap 0.14 :align :center
                  (label "Predelay" :font-size 8.2 :width 5.2 :height 0.65 :color :dim :bg :transparent :text-align :center)
                  (cv-dropdown fx pre-div-p 5.0 "pre-div")
                  (box :width 5.0 :height 0.72))
                (cv-knob fx "Predelay" pre-ms-p 1 5.2 2.55))
              (h-stack :gap 0.18 :align :center
                (button "ms"
                  :width 2.3 :height 0.78 :padding 0 :font-size 7.8
                  :background-color (if synced? :mixer-control-bg (on-bg))
                  :color (if synced? :dim :black)
                  :border-color :transparent :corner-radius 3
                  :on-click |x y r| (if pre-sync-p (fx-set-effect-value fx pre-sync-p 0) nil))
                (button "sync"
                  :width 2.5 :height 0.78 :padding 0 :font-size 7.8
                  :background-color (if synced? (on-bg) :mixer-control-bg)
                  :color (if synced? :black :dim)
                  :border-color :transparent :corner-radius 3
                  :on-click |x y r| (if pre-sync-p (fx-set-effect-value fx pre-sync-p 1) nil)))
              (cv-percent-knob fx "Feedback" fb-p 5.2 2.55)))

          ;; Center column: Reverb | Warp | EQ tab switcher + active workspace
          (v-stack :gap 0.18 :align :start
            (h-stack :gap 0.3 :align :center
              (box :width 12.8 :height 0.85)
              (button "Reverb"
                :width 6.8 :height 0.85 :padding 0 :font-size 8.8
                :background-color (if (= tab "reverb") :mixer-strip-selected-bg :mixer-control-bg)
                :color (if (= tab "reverb") :fg :dim)
                :border-color :transparent :corner-radius 5
                :on-click |x y r| (select-tab fx "reverb"))
              (button (if warp-on? "* Warp" "Warp")
                :width 6.8 :height 0.85 :padding 0 :font-size 8.8
                :background-color (if (= tab "warp") :mixer-strip-selected-bg :mixer-control-bg)
                :color (if (= tab "warp") (convo-accent) (if warp-on? (convo-accent) :dim))
                :border-color :transparent :corner-radius 5
                :on-click |x y r| (select-tab fx "warp"))
              (button (if eq-on? "* EQ" "EQ")
                :width 6.8 :height 0.85 :padding 0 :font-size 8.8
                :background-color (if (= tab "eq") :mixer-strip-selected-bg :mixer-control-bg)
                :color (if (= tab "eq") (convo-accent) (if eq-on? :fg :dim))
                :border-color :transparent :corner-radius 5
                :on-click |x y r| (select-tab fx "eq")))
            (if (= tab "eq")
              (eq-tab-body fx params)
              (if (= tab "warp")
                (warp-tab-body fx params d)
                (reverb-tab-body fx params d))))

          ;; Right Output strip
          (box :debug-name "converb-output-section"
            :width (right-w) :height (panel-h) :padding 0.25
            :background-color :fx-inner-panel-bg :corner-radius 10
            (v-stack :gap 0.28 :align :center
              (cv-percent-knob fx "Stereo" stereo-p 5.4 2.55)
              (v-stack :gap 0.08 :align :center
                (label "Vintage" :font-size 8.0 :width 5.4 :height 0.55 :color :dim :bg :transparent :text-align :center)
                (cv-dropdown fx vintage-p 5.4 "vintage"))
              (button (if (and bass-mono-p (fx-param-on-for? fx bass-mono-p)) "Bass Mono" "Bass Stereo")
                :width 5.4 :height 1.0 :padding 0 :font-size 7.8
                :background-color (if (and bass-mono-p (fx-param-on-for? fx bass-mono-p)) (on-bg) :mixer-strip-bg)
                :color (if (and bass-mono-p (fx-param-on-for? fx bass-mono-p)) :black :dim)
                :border-color :transparent :corner-radius 4
                :on-click |x y r| (if bass-mono-p (fx-toggle-effect-value fx bass-mono-p) nil))
              (cv-percent-knob fx "Dry/Wet" mix-p 5.4 2.65))))))))
