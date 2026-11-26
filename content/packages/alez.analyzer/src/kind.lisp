;; The Analyzer: a kind whose view is one strip of live views of a point in
;; the mix, drawn at screen resolution. Left to right:
;;
;;   waterfall   the spectrum over the last ~17 seconds (log frequency up)
;;   phase       left against right (a goniometer): mono is a line, wide a cloud
;;   scope       the waveform, held still on its upward zero crossing
;;   spectrum    the spectrum now, its loudest partial labelled with level,
;;               frequency and nearest note
;;
;; It is a `def-kind` with a `:view`, so New Tab lists it (New · alez.analyzer.kind)
;; and each one made is a module of the project: its own tab, a tile that
;; drags into any view, saved with the project. Make several to watch several
;; things; what each watches (the master output, or the current track after
;; its effects) is its own.
;;
;; The views are the `spectrogram`, `xy-scope` and `scope` widgets, which the
;; module exports as functions of an audio source so other panels can place
;; one. The host captures audio for them only while they are on screen, one
;; tap per source shared by all four.

(module alez.analyzer.kind)

(import eseq.kinds :refer (selection))

(export source panel
        waterfall-view phase-view scope-view spectrum-view)

(defcustom scope-window 2400
  :type :number :min 256 :max 4096 :step 64
  :doc "Samples an Analyzer's scope draws across its width (2400 is 50 ms at 48 kHz: two and a half cycles of a 50 Hz bass note).")

;; The panel's own palette: a dark plot with a magma ramp, whatever the theme.
(def plot-bg (rgba 0.030 0.022 0.055 1))
(def ramp-low (rgba 0.26 0.06 0.42 1))
(def ramp-mid (rgba 0.94 0.34 0.24 1))
(def ramp-high (rgba 1.0 0.92 0.56 1))
(def trace-color (rgba 0.62 1.0 0.78 1))
(def grid-color (rgba 0.62 1.0 0.78 0.09))

;; The audio source selector the views of instance `self` take.
(def source (self)
  (let ((t selection.track))
    (if (and (= self.watch "track") t)
      (dict :kind :track :index t.index)
      :master)))

(def source-label (self)
  (let ((t selection.track))
    (if (and (= self.watch "track") t) t.name "Master")))

;; Each view takes its source and fills the cell it is put in.
(def waterfall-view (src)
  (spectrogram :key "analyzer-waterfall"
    :source src :tap-point :post-fx
    :mode :waterfall :freq-scale :log :freq-min 30 :freq-max 18000
    :fft-size 4096 :time-slices 512 :min-db -84 :max-db -6 :smoothing 0.2
    :width :fill :height :fill
    :background-color plot-bg
    :min-color ramp-low :mid-color ramp-mid :max-color ramp-high))

(def phase-view (src)
  (xy-scope :key "analyzer-phase"
    :source src :tap-point :post-fx :frames 2048
    :height :fill
    :background-color plot-bg :waveform-color (rgba 0.9 0.95 1.0 0.9) :grid-color grid-color))

;; :frames is the longest a scope captures, four times the longest window:
;; an upward crossing to start on is in reach for any note worth tuning.
(def scope-view (src)
  (scope :key "analyzer-scope"
    :source src :tap-point :post-fx
    :frames 16384 :window scope-window :trigger true
    :line-width 1.5 :smooth 2
    :height :fill
    :background-color plot-bg :waveform-color trace-color :grid-color grid-color))

(def spectrum-view (src)
  (spectrogram :key "analyzer-spectrum"
    :source src :tap-point :post-fx
    :mode :eq :freq-scale :log :freq-min 20 :freq-max 20000
    :fft-size 8192 :time-slices 8 :min-db -84 :max-db 0 :smoothing 0.8
    :peak-readout true :readout-font-size 10
    :width :fill :height :fill
    :background-color plot-bg
    :line-color (rgba 1.0 0.74 0.38 1) :fill-color (rgba 0.94 0.34 0.24 0.42)))

(def watch-button (self text value)
  (button text
    :key (str "analyzer-watch-" value)
    :width 6 :height 0.9 :padding 0 :font-size 9
    :corner-radius 6
    :z-index 1
    :border-color :transparent
    :active (= self.watch value)
    :background-color (rgba 0.10 0.09 0.14 0.72)
    :active-background-color (rgba 0.92 0.94 1.0 0.22)
    :color (rgba 0.80 0.82 0.90 0.75)
    :active-color :white
    :on-click (lambda (event) (set! self.watch value))))

;; The source buttons, floating in the top-left corner of the plots. Every
;; widget in it carries :z-index 1, so it paints over the waterfall.
(def toolbar (self)
  (box :key "analyzer-toolbar-inset" :padding 0.35
    (h-stack :key "analyzer-toolbar" :gap 0.25 :v-align :center
      (watch-button self "Master" "master")
      (watch-button self "Track" "track")
      ;; The watched track's name; empty while watching the master.
      (label (if (= self.watch "track") (source-label self) "")
        :key "analyzer-source-label" :z-index 1
        :width 12 :height 0.9 :font-size 9 :color (rgba 0.92 0.94 1.0 0.85) :bg :transparent))))

;; The four views share the width 3 : 1 : 4 : 4 (the phase plot is square
;; inside its cell) and fill the tile's height.
(def plots (self)
  (let ((src (source self)))
    (h-stack :key "analyzer-plots" :gap 0.3 :width :fill :height :fill :align :stretch
      (box :key "analyzer-waterfall-cell" :flex 3 :height :fill (waterfall-view src))
      (box :key "analyzer-phase-cell" :flex 1 :height :fill (phase-view src))
      (box :key "analyzer-scope-cell" :flex 4 :height :fill (scope-view src))
      (box :key "analyzer-spectrum-cell" :flex 4 :height :fill (spectrum-view src)))))

;; The kind's :view: the whole panel of instance `self`. The root is a box
;; with :height :fill because that is what an instance view's frame
;; (eseq.instance-frame) stretches to the tile. It is an :overlay box: the
;; plots fill it, and the toolbar floats over their corner.
(def panel (self)
  (box :key "analyzer-root" :width :fill :height :fill :padding 0.4 :overlay true
    (plots self)
    (toolbar self)))

(defwidget analyzer-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  ;; Five spectrum bars rising and falling.
  (let ((fg (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.72 0.35 (sdf/rounded-rect 0.12 0.4 0.1)) fg)
      (sdf/fill (sdf/translate -0.36 0.1 (sdf/rounded-rect 0.12 0.65 0.1)) fg)
      (sdf/fill (sdf/translate 0.0 -0.1 (sdf/rounded-rect 0.12 0.85 0.1)) fg)
      (sdf/fill (sdf/translate 0.36 0.2 (sdf/rounded-rect 0.12 0.55 0.1)) fg)
      (sdf/fill (sdf/translate 0.72 0.45 (sdf/rounded-rect 0.12 0.3 0.1)) fg))))

;; `watch`: "master", or "track" for the current track. Saved with the
;; instance, so a project's analyzers come back watching what they watched.
(def-kind analyzer
  :document ((watch "master"))
  :view panel
  :icon "analyzer-tab-icon"
  :icon-fill '(0.86 0.3 0.42))
