;; alez.viz — custom visualizers, as a tab on the main sequencer tile.
;;
;;   (import alez.viz.ui)              ; in *scratch* (C-x C-e) or init.lisp
;;
;; adds a "Viz" tab next to "Seq". The visualizers themselves are the
;; shaders in `alez.viz.faces` (src/faces.lisp): each takes list data in an
;; array state and draws it per pixel. This file only decides what data each
;; one gets:
;;
;;   sound     a live audio feed, a dict the host fills while the widget is
;;             on screen (scope-feed, spectrum-feed, waterfall-feed below).
;;             The buttons along the top pick what is watched: the master
;;             output or one track.
;;   control   lists built here from the project: each track's steps
;;             (lane), and the notes the scheduler plays (events).
;;
;; To add a visualizer: write a defwidget in faces.lisp, then give it a row
;; in `root` below. M-x alez.viz.ui/show and /hide select or drop the tab.

(module alez.viz.ui)
(import eseq.view-kit :refer (index-of))
(import eseq.kinds :refer (track tracks transport))
(import alez.viz.faces :as f)

(export show hide viz-view source scope-feed spectrum-feed waterfall-feed
        scope spectrum ring waterfall events lane root)

(def tab-label "Viz")
(def buffer-name "*viz*")

;; ── what is watched ─────────────────────────────────────────────────────────

;; `watch`: -1 for the master output, else a track's index.
(def-kind viz-view
  :key ()
  :state ((watch -1)))

;; The audio source selector the feeds take (the scope and spectrogram
;; widgets' own :source): also (dict :kind :bus :index 0), :track-effect, …
(def source ()
  (if (< viz-view.watch 0)
      :master
      (dict :kind :track :index viz-view.watch)))

;; ── feeds ───────────────────────────────────────────────────────────────────
;; A feed is the value of an array state. The host captures audio for it only
;; while its widget is on screen, and shares the capture with any scope or
;; spectrogram watching the same source.

;; The last `frames` samples (-1..1), oldest first.
(def scope-feed (frames)
  (dict :feed :scope :source (source) :tap-point :post-fx :frames frames))

;; The smoothed spectrum, 0..1 for :min-db..:max-db, low to high on a log
;; frequency axis (:freq-scale :linear for a linear one; :freq-min / :freq-max).
(def spectrum-feed ()
  (dict :feed :spectrum :source (source) :tap-point :post-fx
        :fft-size 2048 :min-db -72 :max-db -6 :smoothing 0.7))

;; Spectra over time, newest first, `bins` levels each; the array's length
;; over `bins` is how many it keeps.
(def waterfall-feed (bins)
  (dict :feed :waterfall :bins bins :source (source) :tap-point :post-fx
        :fft-size 2048 :min-db -72 :max-db -6 :smoothing 0.3))

;; ── sound ───────────────────────────────────────────────────────────────────

(def scope ()
  (f/scope-face :key "viz-scope" :width 82 :height 5
    :gain 1.5 :thickness 0.03
    :wave (scope-feed 1024)))

(def spectrum ()
  (f/bars-face :key "viz-bars" :width 50 :height 6
    :bins (spectrum-feed)))

(def ring ()
  (f/ring-face :key "viz-ring" :width 14 :height 6
    :bins (spectrum-feed)
    :wave (scope-feed 256)))

(def waterfall ()
  (f/fall-face :key "viz-fall" :width 40 :height 6
    :spec (waterfall-feed f/fall-bins)))

;; ── control ─────────────────────────────────────────────────────────────────

;; The newest notes the tracks played, newest first: (node track beat
;; transpose velocity) rows, which the array takes flattened. `now` is bound,
;; so the dots drift with the beat without this view running again; a new
;; note runs it (this view only: it is its own subtree).
(def events ()
  (f/events-face :key "viz-events" :width 41 :height 6
    :now #'transport.track-events-beat
    :window 8
    :ev (reverse transport.track-events)))

;; One track's pattern. The shader reads the track's colour, length and
;; playhead itself; the three lists are rebuilt when a step changes.
(def lane (t)
  (h-stack :gap 0.5 :v-align :center
    (label t.name :key (str "viz-lane-name-" t.index)
      :width 8 :height 1 :font-size 9 :color :dim :bg :transparent)
    (f/lane-face :key (str "viz-lane-" t.index) :width 73 :height 1.6
      :track t
      :gate (map (lambda (s) (if s.active 1 0)) t.steps)
      :vel (map (lambda (s) s.velocity) t.steps)
      :pitch (map (lambda (s) s.transpose) t.steps))))

;; ── the tab ─────────────────────────────────────────────────────────────────

(def watch-button (text index)
  (button text
    :key (str "viz-watch-" index)
    :width 8 :height 0.9 :padding 0 :font-size 9
    :corner-radius 6
    :border-color :transparent
    :active (= viz-view.watch index)
    :background-color :sequencer-toggle-off-bg
    :active-background-color :mixer-strip-selected-bg
    :color :dim
    :active-color :white
    :on-click (lambda (event) (set! viz-view.watch index))))

(def toolbar ()
  (h-stack :gap 0.3 :v-align :center
    (label "watch" :key "viz-watch-label" :width 6 :height 1 :font-size 9 :color :dim :bg :transparent)
    (watch-button "Master" -1)
    (each (tracks) |t| (watch-button t.name t.index))))

;; Each visualizer is its own subtree: only the ones whose data changed run
;; again (the sound ones when the watched source changes, events on a note,
;; a lane on a step edit).
(def root ()
  (scroll :key "viz-scroll" :width :fill :flex 1
    (v-stack :gap 0.4 :padding 1
      (subtree :key "viz-toolbar" (toolbar))
      (subtree :key "viz-scope-run" (scope))
      (h-stack :gap 1
        (subtree :key "viz-bars-run" (spectrum))
        (subtree :key "viz-ring-run" (ring)))
      (h-stack :gap 1
        (subtree :key "viz-fall-run" (waterfall))
        (subtree :key "viz-events-run" (events)))
      (each (tracks) |t|
        (subtree :key (str "viz-lane-run-" t.index) (lane t))))))

(effect-buffer "*viz*"
  (v-stack :width :fill :height :fill
    (root)))

;; ── install ─────────────────────────────────────────────────────────────────

;; The tab's position after Seq (0 when it is not registered).
(def tab-index ()
  (let ((buffers (map |tab| (nth tab 1) (eseq.seq-step-tabs/seq-main-step-tabs))))
    (+ (index-of buffers buffer-name) 1)))

(def show ()
  (eseq.seq-step-tabs/seq-register-step-sequencer-tab tab-label buffer-name)
  (eseq.seq-step-tabs/seq-select-main-step-tab-by-index (tab-index)))

(def hide ()
  (eseq.seq-step-tabs/seq-unregister-step-sequencer-tab buffer-name))

;; Importing the module is the install: the tab appears immediately.
(show)
