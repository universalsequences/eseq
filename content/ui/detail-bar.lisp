;; ui/detail-bar.lisp -- Ableton-style bottom detail strip pinned below all tiles.
;;
;; Mounted via `(set-bottom-bar "*detail-bar*" ...)` from `eseq.seq-layout`.
;; Contains three independent subtrees so hover updates never re-evaluate the
;; Clip or FX selectors, and bound `#'` viewport props repaint at 120fps with
;; zero Lisp re-evaluation:
;;   1. Left: Hovered-device latency / status readout (driven by "hover-info-changed").
;;   2. Middle-right: Clip View Selector (chevron + zoomed-out `clip-overview`).
;;   3. Far-right: FX / Device View Selector (chevron + track/bus badge + GPU `*fx*` `preview`).

(module eseq.detail-bar)

(import eseq.kinds :refer (selection piano-roll bus))
(import eseq.seq-core-state)
(import eseq.seq-step-tabs)
(import eseq.seq-panels)
(import eseq.views)
(import eseq.piano-roll :refer (piano-roll-view))
(import eseq.audio-clip :refer (audio-clip))
(import eseq.drum-rack-v2 :as rack)

(export detail-bar-body
        clip-view-active?
        fx-view-active?
        fx-selection-label)

;; Hovered-device status text (e.g. "Latency: 64 samples (1.3 ms)"), updated only
;; when the widget under the pointer crosses a `:hover-info` boundary.
(defstate hover-status "")

(add-hook "hover-info-changed" "eseq.detail-bar/hover"
  (lambda (info)
    (set! hover-status (or info ""))))

(def truncate-label (text max-len)
  (if (> (len text) max-len)
    (str (substring text 0 (- max-len 1)) "…")
    text))

(def on-main-view? ()
  (= eseq.views/current-view-name "main"))

(def ensure-main-view! ()
  (unless (on-main-view?)
    (eseq.views/show-view "main")))

(def clip-view-active? ()
  (and (on-main-view?)
       eseq.seq-core-state/lower-panel-visible
       (= eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")))

(def fx-view-active? ()
  (and (on-main-view?)
       eseq.seq-core-state/lower-panel-visible
       (= eseq.seq-step-tabs/lower-panel-buffer "*fx*")))

(def open-clip-view! ()
  (ensure-main-view!)
  (when (>= eseq.seq-core-state/selected-bus 0)
    (set! eseq.seq-core-state/selected-bus -1))
  (eseq.seq-panels/seq-open-piano-roll-bottom))

(def open-fx-view! ()
  (ensure-main-view!)
  (eseq.seq-panels/seq-show-fx-lower-panel))

(def open-clip-view-if-needed! ()
  (unless (clip-view-active?)
    (open-clip-view!)))

(def open-fx-view-if-needed! ()
  (unless (fx-view-active?)
    (open-fx-view!)))

(def toggle-clip-selector! ()
  (if (clip-view-active?)
    (eseq.seq-panels/seq-hide-fx-panel)
    (open-clip-view!)))

(def toggle-fx-selector! ()
  (if (fx-view-active?)
    (eseq.seq-panels/seq-hide-fx-panel)
    (open-fx-view!)))

;; Selection label shown beside the FX thumbnail (e.g. "1-Kick", "4-Tension",
;; drum rack name, or bus name).
(def fx-selection-label ()
  (if (>= eseq.seq-core-state/selected-bus 0)
    (let ((g (rack/selected-bus-rack)))
      (if g
        (truncate-label (or g.name "Drum Rack") 14)
        (let ((b (bus eseq.seq-core-state/selected-bus)))
          (truncate-label
            (if (and b (> (len b.name) 0))
              b.name
              (str "Bus " (+ eseq.seq-core-state/selected-bus 1)))
            14))))
    (let ((t selection.track))
      (if t
        (truncate-label (str (+ t.index 1) "-" t.name) 14)
        "No Track"))))

;; Left-rounded disclosure tab background (rounded on the left side, crisp flat
;; edge on the right). Both this and `detail-bar-body-bg` derive radius from
;; `height` so left and right ends match pixel-for-pixel at any width.
(defwidget detail-bar-toggle-bg
  :width 1 :height 1
  :shader
  (let ((r (* 0.42 (min width height)))
        (d-left (sdf/translate r 0.0 (sdf/rounded-rect (+ width r) height r)))
        (d (max d-left (- x width))))
    (sdf/fill d (material :color input-color))))

;; Right-rounded selector body background (crisp flat edge on the left against
;; the disclosure button seam, rounded on the right).
(defwidget detail-bar-body-bg
  :width 1 :height 1
  :shader
  (let ((r (* 0.42 (min width height)))
        (d-right (sdf/translate (- r) 0.0 (sdf/rounded-rect (+ width r) height r)))
        (d (max d-right (- (- width) x))))
    (sdf/fill d (material :color input-color))))

;; Ableton-style disclosure tab on the left edge of each Detail View Selector:
;; orange with dark ▲ when active, muted gray with ▶ when inactive, rounded on
;; the left side only.
(def selector-chevron (key debug-name active on-click)
  (box :key key
       :debug-name debug-name
       :width 2.6
       :height :fill
       :background "detail-bar-toggle-bg"
       :color (if active :rack-view-on :rack-view-off)
       :h-align :center
       :v-align :center
       :on-click (lambda (ev) (on-click))
    (label (if active "▲" "▶")
      :font-size 8
      :color (if active :rack-view-on-fg :rack-view-off-fg)
      :bg :transparent
      :h-align :center
      :v-align :center)))

;; Thin hairline seam separating the disclosure button from the selector body.
(def selector-divider ()
  (box :width 0.12 :height :fill :background-color :bg))

(def detail-bar-pill-height 1.2)

;; Left status/latency pill.
(def hover-info-pill ()
  (box :key "detail-bar-hover-pill"
       :debug-name "detail-bar-hover-pill"
       :flex 1
       :min-width 14
       :height detail-bar-pill-height
       :corner-radius 5
       :background-color :buffer-bg
       :border-width 0.5
       :border-color :border-inactive
       :padding 0
       :h-align :start
       :v-align :center
    (h-stack :gap 0 :width :fill :height :fill :align :center
      (box :width 0.9 :height 0.1)
      (label hover-status
        :key "detail-bar-hover-label"
        :debug-name "detail-bar-hover-label"
        :font-size 9
        :color :fg
        :bg :transparent
        :v-align :center)
      (box :width 0.8 :height 0.1))))

;; Disabled clip-overview body (no track, bus selected, or empty clip).
(def disabled-clip-overview ()
  (clip-overview
    :key "detail-bar-clip-overview-disabled"
    :debug-name "detail-bar-clip-overview"
    :width :fill
    :height :fill
    :disabled true
    :bg :transparent
    :on-mouse-down (lambda (ev) (open-clip-view-if-needed!))))

;; Whether the Clip overview currently has an editable clip to display.
(def clip-overview-enabled? ()
  (let ((bus-selected (>= eseq.seq-core-state/selected-bus 0))
        (t (or piano-roll.track selection.track)))
    (if (or bus-selected (= t nil))
      false
      (if (eseq.audio-clip/audio-track? t)
        (not (= (eseq.audio-clip/bound-region t) nil))
        (not (and piano-roll-view.arrangement (not piano-roll.clip)))))))

;; Clip overview body: audio waveform or MIDI note bars, bound via #' refs so
;; scrolling/zooming the editor repaints the viewport frame at 120fps with zero
;; Lisp re-evaluation.
(def clip-overview-body (active)
  (let ((bus-selected (>= eseq.seq-core-state/selected-bus 0))
        (t (or piano-roll.track selection.track)))
    (if (or bus-selected (= t nil))
      (disabled-clip-overview)
      (if (eseq.audio-clip/audio-track? t)
        (let ((r (eseq.audio-clip/bound-region t)))
          (if (= r nil)
            (disabled-clip-overview)
            (clip-overview
              :key "detail-bar-clip-overview-audio"
              :debug-name "detail-bar-clip-overview"
              :width :fill
              :height :fill
              :show-viewport active
              :sample-key r.sample
              :total-duration (max 0.001 r.duration)
              :view-start #'audio-clip.view-start
              :view-duration #'audio-clip.view-duration
              :min-duration 0.05
              :max-duration (max 0.05 r.duration)
              :region-start (eseq.audio-clip/window-start r)
              :region-end (eseq.audio-clip/window-end r)
              :bg :transparent
              :waveform-color (rgba 0.06 0.06 0.08 0.94)
              :viewport-color (rgba 0.05 0.05 0.06 0.98)
              :on-mouse-down (lambda (ev)
                (let ((was-active (clip-view-active?)))
                  (open-clip-view-if-needed!)
                  (when was-active
                    (eseq.audio-clip/set-view-range! r.duration (get ev :start) (get ev :duration)))))
              :on-change (lambda (ev)
                (eseq.audio-clip/set-view-range! r.duration (get ev :start) (get ev :duration))))))
        (if (and piano-roll-view.arrangement (not piano-roll.clip))
          (disabled-clip-overview)
          (let ((total (max 1 (eseq.piano-roll/num-steps)))
                (items (map (lambda (n)
                              (dict :start n.start :duration n.length :pitch n.pitch))
                            (or piano-roll.notes '()))))
            (clip-overview
              :key "detail-bar-clip-overview-midi"
              :debug-name "detail-bar-clip-overview"
              :width :fill
              :height :fill
              :show-viewport active
              :items items
              :total-duration total
              :view-start #'piano-roll-view.start
              :view-duration #'piano-roll-view.duration
              :min-duration 4
              :max-duration (max total 256)
              :bg :transparent
              :note-color (rgba 0.06 0.06 0.08 0.94)
              :viewport-color (rgba 0.05 0.05 0.06 0.98)
              :on-mouse-down (lambda (ev)
                (let ((was-active (clip-view-active?)))
                  (open-clip-view-if-needed!)
                  (when was-active
                    (eseq.piano-roll/set-view-range! (get ev :start) (get ev :duration)))))
              :on-change (lambda (ev)
                (eseq.piano-roll/set-view-range! (get ev :start) (get ev :duration))))))))))

;; Middle-right Clip View Selector pill.
(def clip-view-selector ()
  (let ((active (clip-view-active?))
        (enabled (clip-overview-enabled?)))
    (box :key "detail-bar-clip-selector-box"
         :debug-name "detail-bar-clip-selector"
         :width 29
         :height detail-bar-pill-height
         :background-color :transparent
         :padding 0
      (h-stack :gap 0 :width :fill :height :fill :align :stretch
        (selector-chevron
          "detail-bar-clip-chevron"
          "detail-bar-clip-chevron"
          active
          toggle-clip-selector!)
        (selector-divider)
        (box :flex 1
             :height :fill
             :padding 0
             :background "detail-bar-body-bg"
             :color (if enabled (rgba 0.34 0.35 0.38 1.0) :fx-panel-header-bg)
          (clip-overview-body active))))))

;; Far-right FX / Device View Selector pill (fixed width so changing tracks
;; or editing device chains never shifts the bottom bar layout).
(def fx-view-selector ()
  (let ((active (fx-view-active?))
        (label-text (fx-selection-label)))
    (box :key "detail-bar-fx-selector-box"
         :debug-name "detail-bar-fx-selector"
         :width 43
         :height detail-bar-pill-height
         :background-color :transparent
         :padding 0
      (h-stack :gap 0 :width :fill :height :fill :align :stretch
        (selector-chevron
          "detail-bar-fx-chevron"
          "detail-bar-fx-chevron"
          active
          toggle-fx-selector!)
        (selector-divider)
        (box :flex 1
             :height :fill
             :padding 0
             :background "detail-bar-body-bg"
             :color :fx-panel-header-bg
          (h-stack :gap 0 :width :fill :height :fill :align :stretch
            (box :key "detail-bar-fx-badge"
                 :debug-name "detail-bar-fx-badge"
                 :width 12
                 :height :fill
                 :padding 0
                 :background-color :transparent
                 :h-align :start
                 :v-align :center
                 :on-click (lambda (ev) (open-fx-view-if-needed!))
              (h-stack :gap 0 :width :fill :height :fill :align :center
                (box :width 0.7 :height 0.1)
                (label label-text
                  :key "detail-bar-fx-badge-label"
                  :font-size 9
                  :color :fg
                  :bg :transparent
                  :v-align :center)
                (box :width 0.5 :height 0.1)))
            (preview "*fx*"
              :key "detail-bar-fx-preview"
              :debug-name "detail-bar-fx-preview"
              :extent :content
              :layout-height eseq.seq-step-tabs/lower-fx-layout-height
              :fit :contain
              :width 28.2
              :height detail-bar-pill-height
              :show-viewport active
              :interactive-scroll active
              :viewport-color (rgba 0.96 0.62 0.24 0.92)
              :viewport-border-width 1.5
              :corner-radius 4
              :bg :transparent
              :on-mouse-down (lambda (ev) (open-fx-view-if-needed!)))))))))

(def detail-bar-body ()
  (box :key "detail-bar-root"
       :debug-name "detail-bar-root"
       :width :fill
       :height :fill
       :background-color :bg
       :padding 0
       :v-align :start
    (v-stack :gap 0 :width :fill :height :fill
      (h-stack :gap 0.7 :width :fill :height detail-bar-pill-height :align :center
        (box :width 0.55 :height 0.1)
        (subtree :key "detail-bar-hover-subtree"
          (hover-info-pill))
        (subtree :key "detail-bar-clip-subtree"
          (clip-view-selector))
        (subtree :key "detail-bar-fx-subtree"
          (fx-view-selector))
        (box :width 0.55 :height 0.1))
      (box :width 0.1 :height 0.5))))

(effect-buffer "*detail-bar*"
  (detail-bar-body))
