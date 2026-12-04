;; Pre-instrument modular Sequencer Device panels (docs/sequencer-devices-spec.md).
;;
;; Renders a track's ordered chain of pre-instrument Sequencer Devices flush to
;; the left of the Instrument Rack (or single instrument panel), sharing the
;; Rack's surface tokens, header chrome, click-to-select + Backspace deletion,
;; and free-form custom `ui.lisp` (`defsequencer-ui`) extensibility.
(module eseq.effects.sequencer-panel)

(import eseq.kinds :refer (project tracks))
(import eseq.view-kit :refer (listed?))
(import eseq.effects.state :as st)
(import eseq.effects.panel-frame :as pf)
(import eseq.effects.param-controls :as pc)
(import eseq.effects.effect-panels :as ep)
(import eseq.effects.process-panel :as pp)

(export sequencer-devices-strip
        sequencer-settings-open?
        toggle-sequencer-settings!
        sequencer-routes-open?
        toggle-sequencer-routes!
        seq-ui-param
        seq-ui-param-value
        seq-ui-set-param
        seq-ui-clear-plock
        seq-ui-param-control
        seq-ui-notes-feed)

;; Which sequencer slots currently show their Settings + I/O panel instead of
;; their main UI, keyed by stable slot id (`(get seq :id)`).
(def-kind sequencer-settings-view
  :key ()
  :state ((open-ids (list-of :number) :default '())))

(def sequencer-settings-open? (slot-id)
  (listed? slot-id sequencer-settings-view.open-ids))

(def toggle-sequencer-settings! (slot-id)
  (set! sequencer-settings-view.open-ids
    (if (sequencer-settings-open? slot-id)
      (filter (lambda (id) (not (= id slot-id))) sequencer-settings-view.open-ids)
      (cons slot-id sequencer-settings-view.open-ids))))

;; Backwards-compatible aliases used by existing capture fixtures/tests.
(def sequencer-routes-open? (slot-id) (sequencer-settings-open? slot-id))
(def toggle-sequencer-routes! (slot-id) (toggle-sequencer-settings! slot-id))

(def sequencer-mode-options
  '("Transform" "Layer" "Mod Only" "Bypass"))

(def sequencer-quantize-options
  '("Semitone" "Raw"))

(def sequencer-reset-options
  '("Play" "Loop" "Bar" "Free"))

(def sequencer-route-target-options
  '("Off" "Trigger" "Gate" "Velocity" "Duration"
    "Note (+step)" "Chord Tone" "Note (abs)"
    "Mod 1" "Mod 2" "Mod 3" "Mod 4"
    "Macro 1" "Macro 2" "Macro 3" "Macro 4"
    "Macro 5" "Macro 6" "Macro 7" "Macro 8"))

(def track-by-index (track-idx)
  (first (filter (lambda (t) (= t.index track-idx)) (tracks))))

(def select-sequencer-device (track-idx slot-idx)
  (do
    (pp/clear-selection)
    (seq-set-delete-target :sequencer-device
      (dict :track track-idx :slot slot-idx))))

(def seq-handle-drop (track-idx event)
  (let ((payload (get event :payload)))
    (let ((name (get payload :name)))
      (when (and name (> (len name) 0))
        (host-command "add-sequencer-device"
          (dict :track track-idx :name name))))))

(def seq-add-menu (key track-idx icon label-text width height)
  (let ((opts project.sequencer-options))
    (menu-button
      :key key
      :debug-name key
      :icon icon
      :value label-text
      :options (if (> (len opts) 0) opts '())
      :filterable true
      :filter-placeholder "Filter sequencers…"
      :bg-color :mixer-strip-bg
      :text-color :fg
      :menu-bg :dropdown-menu-bg
      :menu-border-color :dropdown-menu-border
      :hover-bg :dropdown-hover-bg
      :menu-min-width 20
      :width width
      :height height
      :font-size 9
      :on-change (lambda (name)
        (when (and name (> (len name) 0))
          (host-command "add-sequencer-device"
            (dict :track track-idx :name name)))))))

(def seq-param-decimals (p)
  (let ((span (- (get p :max) (get p :min))))
    (if (>= span 20) 1 2)))

(def seq-set-param-value (track-idx slot-idx param-idx value)
  (host-command (if (seq-has-selection?)
                  "set-sequencer-device-plock"
                  "set-sequencer-device-param")
    (dict :track track-idx :slot slot-idx :param-idx param-idx :value value)))

(def seq-clear-param-plock (track-idx slot-idx param-idx)
  (host-command "clear-sequencer-device-plock"
    (dict :track track-idx :slot slot-idx :param-idx param-idx)))

(def seq-param-knob (track-idx slot-idx p &optional (box-w 5.3) (box-h 4.1) (knob-sz 2.0))
  (let ((param-idx (get p :idx))
        (locked (get p :locked))
        (has-locks (get p :has-locks)))
    (box :key (str "seq-param-box-" track-idx "-" slot-idx "-" param-idx)
         :debug-name (str "seq-param-control-" slot-idx "-" param-idx)
         :width box-w :height box-h :padding 0.05
         :h-align :center :v-align :center
         :plock-any (if has-locks 1 0)
         :on-right-click (lambda (event)
           (when (or locked (seq-has-selection?))
             (seq-clear-param-plock track-idx slot-idx param-idx)))
      (knob-number
        :key (str "seq-param-knob-" track-idx "-" slot-idx "-" param-idx)
        :debug-name (str "seq-param-knob-" slot-idx "-" param-idx)
        :label (substring (get p :name) 0 12)
        :value (get p :value)
        :min (get p :min)
        :max (get p :max)
        :decimals (seq-param-decimals p)
        :width (- box-w 0.15) :height (- box-h 0.2) :knob-size knob-sz
        :font-size 8.6 :label-font-size 8.5
        :text-color :fg
        :label-color :dim
        :track-color :dim
        :value-align :center
        :plock-active (if locked 1 0)
        :plock-default (get p :base)
        :plock-color-r (pc/param-plock-color-r)
        :plock-color-g (pc/param-plock-color-g)
        :plock-color-b (pc/param-plock-color-b)
        :on-change (lambda (v)
          (seq-set-param-value track-idx slot-idx param-idx v))))))

;; ── Custom `ui.lisp` (`defsequencer-ui`) helpers ─────────────────────────
;; Used by per-device `ui.lisp` files so sequencer UIs are free to look like
;; anything (custom shaders, visualizers, sections, knobs, sliders).

(def seq-ui-param (name)
  (let ((seq eseq.vanilla/sequencer-ui-current-seq))
    (if seq
      (find-by-key (get seq :params) :name name)
      nil)))

(def seq-ui-param-value (name &optional (fallback 0.0))
  (let ((p (seq-ui-param name)))
    (if p (get p :value) fallback)))

(def seq-ui-set-param (name value)
  (let ((seq eseq.vanilla/sequencer-ui-current-seq)
        (track-idx eseq.vanilla/sequencer-ui-current-track)
        (p (seq-ui-param name)))
    (when (and seq p)
      (seq-set-param-value track-idx (get seq :slot) (get p :idx) value))))

(def seq-ui-clear-plock (name)
  (let ((seq eseq.vanilla/sequencer-ui-current-seq)
        (track-idx eseq.vanilla/sequencer-ui-current-track)
        (p (seq-ui-param name)))
    (when (and seq p)
      (seq-clear-param-plock track-idx (get seq :slot) (get p :idx)))))

(def seq-ui-param-control (name &optional (box-w 5.3) (box-h 4.1) (knob-sz 2.0))
  (let ((seq eseq.vanilla/sequencer-ui-current-seq)
        (track-idx eseq.vanilla/sequencer-ui-current-track)
        (p (seq-ui-param name)))
    (if (and seq p)
      (seq-param-knob track-idx (get seq :slot) p box-w box-h knob-sz)
      (label (str "missing: " name) :font-size 9 :color :red :bg :transparent))))

;; Returns a live `:sequencer-notes` array feed dict for the current sequencer
;; device, ready to pass straight into any `defwidget` `:state ((notes :floats N))`
;; prop. Each note is packed newest-first as 4 floats:
;; `[age_norm, dur_norm, midi_note, velocity]`.
(def seq-ui-notes-feed (&optional (window 4.0))
  (let ((seq eseq.vanilla/sequencer-ui-current-seq))
    (dict :feed :sequencer-notes
          :slot-id (if seq (get seq :id) 0)
          :window window)))

;; ── Default parameter grid (when no custom `ui.lisp` exists) ─────────────

(def seq-default-params-body (track-idx slot-idx params)
  (let ((n (len params))
        (cols (max 2 (ceil (/ n 2)))))
    (if (= n 0)
      (box :width 12.0 :height 9.9 :h-align :center :v-align :center
        (label "No parameters" :font-size 9.5 :color :dim :bg :transparent))
      (box :height 9.9 :padding 0.30 :h-align :center :v-align :center
        (v-stack :debug-name (str "seq-params-grid-" slot-idx)
                 :gap 0.35 :align :start
          (h-stack :gap 0.30 :align :center
            (each (range (min cols n)) |col|
              (seq-param-knob track-idx slot-idx (nth params col))))
          (if (> n cols)
            (h-stack :gap 0.30 :align :center
              (each (range (- n cols)) |offset|
                (seq-param-knob track-idx slot-idx (nth params (+ cols offset)))))
            (box :width 0 :height 0)))))))

;; ── Settings & I/O panel (toggled via header settings icon) ──────────────

(def seq-mode-bar (track-idx slot-idx current-mode)
  (v-stack :width :fill :gap 0.14 :align :start
    (label "MODE" :font-size 7.6 :color :dim :bg :transparent)
    (h-stack :debug-name (str "sequencer-device-mode-" slot-idx)
             :width :fill :gap 0.16 :align :center
      (each sequencer-mode-options |mode idx|
        (let ((active (= current-mode mode)))
          (button mode
            :key (str "seq-mode-btn-" track-idx "-" slot-idx "-" idx)
            :debug-name (str "seq-mode-btn-" slot-idx "-" idx)
            :flex 1
            :height 0.92 :padding 0 :font-size 8.0
            :corner-radius 4
            :background-color (if active :buffer-tab-selected-bg :instrument-group-bg)
            :border-color :transparent
            :color (if active :fg :dim)
            :on-click |x y r|
              (host-command "set-sequencer-device-mode"
                (dict :track track-idx :slot slot-idx :mode mode))))))))

(def seq-quantize-and-reset-bar (track-idx slot-idx current-quant current-reset)
  (h-stack :width :fill :gap 0.35 :align :start
    (v-stack :width 9.6 :gap 0.12 :align :start
      (label "PITCH" :font-size 7.4 :color :dim :bg :transparent)
      (h-stack :debug-name (str "sequencer-device-quantize-" slot-idx)
               :width :fill :gap 0.14 :align :center
        (each sequencer-quantize-options |opt idx|
          (let ((active (= current-quant opt)))
            (button opt
              :key (str "seq-quant-btn-" track-idx "-" slot-idx "-" idx)
              :debug-name (str "seq-quant-btn-" slot-idx "-" idx)
              :flex (if (= idx 0) 1.45 0.85)
              :height 0.84 :padding 0 :font-size 7.6
              :corner-radius 4
              :background-color (if active :buffer-tab-selected-bg :instrument-group-bg)
              :border-color :transparent
              :color (if active :fg :dim)
              :on-click |x y r|
                (host-command "set-sequencer-device-quantize"
                  (dict :track track-idx :slot slot-idx :quantize opt)))))))
    (v-stack :flex 1 :gap 0.12 :align :start
      (label "RESET" :font-size 7.4 :color :dim :bg :transparent)
      (h-stack :debug-name (str "sequencer-device-reset-" slot-idx)
               :width :fill :gap 0.14 :align :center
        (each sequencer-reset-options |opt idx|
          (let ((active (= current-reset opt)))
            (button opt
              :key (str "seq-reset-btn-" track-idx "-" slot-idx "-" idx)
              :debug-name (str "seq-reset-btn-" slot-idx "-" idx)
              :flex 1
              :height 0.84 :padding 0 :font-size 7.6
              :corner-radius 4
              :background-color (if active :buffer-tab-selected-bg :instrument-group-bg)
              :border-color :transparent
              :color (if active :fg :dim)
              :on-click |x y r|
                (host-command "set-sequencer-device-reset"
                  (dict :track track-idx :slot slot-idx :reset opt)))))))))

(def seq-route-row (track-idx slot-idx r)
  (let ((mod-slot (get r :mod-slot))
        (role (get r :role)))
    (box :key (str "seq-route-row-" track-idx "-" slot-idx "-" mod-slot)
         :debug-name (str "seq-route-row-" slot-idx "-" mod-slot)
         :width :fill :height 1.12 :padding 0
         :corner-radius 4
         :background-color :instrument-group-bg
      (h-stack :gap 0.30 :align :center :width :fill :height :fill
        (box :width 0.30 :height 0)
        (label (substring (get r :name) 0 10)
          :width 4.4 :truncate true :font-size 8.2 :color :fg :bg :transparent)
        (box :width 3.6 :height 0.76 :h-align :center :v-align :center
             :corner-radius 3 :background-color :mixer-strip-bg
          (label role :font-size 7.2 :color :dim :bg :transparent))
        (box :flex 1 :height 0.1)
        (dropdown
          :key (str "seq-route-target-" track-idx "-" slot-idx "-" mod-slot)
          :debug-name (str "seq-route-target-" slot-idx "-" mod-slot)
          :value (get r :target)
          :options sequencer-route-target-options
          :width 9.8 :height 0.84 :font-size 8.0
          :on-change (lambda (target)
            (host-command "set-sequencer-device-route"
              (dict :track track-idx :slot slot-idx
                    :mod-slot mod-slot :target target))))
        (box :width 0.25 :height 0)))))

(def seq-settings-body (track-idx slot-idx seq total-count)
  (let ((routes (get seq :routes))
        (slot-id (get seq :id)))
    (box :debug-name (str "sequencer-settings-panel-" slot-idx)
         :width 24.4 :height 9.9 :padding 0.30
      (v-stack :width :fill :height :fill :gap 0.22 :align :start
        (seq-mode-bar track-idx slot-idx (get seq :mode))
        (seq-quantize-and-reset-bar track-idx slot-idx
          (or (get seq :quantize) "Semitone")
          (or (get seq :reset) "Play"))
        (box :width :fill :height 0.03 :background-color :mixer-strip-border)
        (v-stack :width :fill :flex 1 :gap 0.14 :align :start
          (label "OUTPUTS / IO" :font-size 7.6 :color :dim :bg :transparent)
          (if (= (len routes) 0)
            (box :width :fill :flex 1 :h-align :center :v-align :center
              (label "No modulator outputs" :font-size 9.0 :color :dim :bg :transparent))
            (scroll :key (str "seq-routes-scroll-" track-idx "-" slot-idx)
                    :debug-name (str "seq-routes-scroll-" slot-idx)
                    :width :fill :flex 1
                    :edge-fade-color :instrument-panel-bg
              (v-stack :width :fill :gap 0.18
                (each routes |r idx|
                  (seq-route-row track-idx slot-idx r))))))
        (box :width :fill :height 0.03 :background-color :mixer-strip-border)
        (h-stack :width :fill :height 1.0 :gap 0.25 :align :center
          (seq-add-menu (str "seq-settings-chain-add-" track-idx "-" slot-id)
            track-idx "+ Chain" "" 6.2 0.90)
          (button "Edit Patch"
            :key (str "seq-settings-edit-" track-idx "-" slot-id)
            :debug-name (str "seq-settings-edit-" slot-idx)
            :height 0.90 :padding 0.35 :font-size 8.2
            :corner-radius 4
            :background-color :mixer-strip-bg
            :border-color :transparent
            :color :fg
            :on-click |x y r|
              (host-command "enter-edit-sequencer"
                (dict :track track-idx :slot slot-idx :name (get seq :name))))
          (box :flex 1 :height 0.1)
          (if (> slot-idx 0)
            (button "←"
              :width 1.6 :height 0.90 :padding 0 :font-size 8.5
              :corner-radius 4 :background-color :mixer-strip-bg
              :border-color :transparent :color :fg
              :on-click |x y r|
                (host-command "move-sequencer-device"
                  (dict :track track-idx :from slot-idx :to (- slot-idx 1))))
            (box :width 0 :height 0))
          (if (< (+ slot-idx 1) total-count)
            (button "→"
              :width 1.6 :height 0.90 :padding 0 :font-size 8.5
              :corner-radius 4 :background-color :mixer-strip-bg
              :border-color :transparent :color :fg
              :on-click |x y r|
                (host-command "move-sequencer-device"
                  (dict :track track-idx :from slot-idx :to (+ slot-idx 1))))
            (box :width 0 :height 0)))))))

;; ── Header actions menu (`•••`) ──────────────────────────────────────────

(def seq-header-actions-menu (track-idx slot-idx seq total-count)
  (let ((slot-id (get seq :id))
        (base (list "Edit" "Create Sequencer"))
        (with-left (if (> slot-idx 0) (append base (list "Move Left")) base))
        (options (if (< (+ slot-idx 1) total-count) (append with-left (list "Move Right")) with-left)))
    (pf/header-actions-menu
      (str "seq-header-actions-" track-idx "-" slot-id)
      options
      (lambda (item)
        (if (= item "Edit")
          (do
            (pf/fx-clear-selected-effect)
            (host-command "enter-edit-sequencer"
              (dict :track track-idx :slot slot-idx :name (get seq :name))))
          (if (= item "Create Sequencer")
            (do
              (pf/fx-clear-selected-effect)
              (host-command "enter-new-sequencer-editor" (dict :track track-idx)))
            (if (= item "Move Left")
              (host-command "move-sequencer-device"
                (dict :track track-idx :from slot-idx :to (- slot-idx 1)))
              (if (= item "Move Right")
                (host-command "move-sequencer-device"
                  (dict :track track-idx :from slot-idx :to (+ slot-idx 1)))
                nil))))))))

;; ── Sequencer Device Card ────────────────────────────────────────────────

(def seq-custom-or-default-body (track-idx slot-idx seq)
  (let ((custom (eseq.vanilla/custom-sequencer-ui track-idx seq)))
    (if custom
      custom
      (seq-default-params-body track-idx slot-idx (get seq :params)))))

(def sequencer-device-card (track-idx seq total-count)
  (let ((slot-idx (get seq :slot))
        (slot-id (get seq :id))
        (enabled (get seq :enabled))
        (selected (if (get seq :selected) true false))
        (settings-open (sequencer-settings-open? slot-id)))
    (box
      :key (str "seq-device-card-" track-idx "-" slot-id)
      :debug-name (str "sequencer-device-card-" slot-idx)
      :part "sequencer/panel"
      :device (get seq :display-name)
      :background (pf/panel-surface)
      :color :instrument-panel-bg
      :header :fx-panel-header-bg
      :selected-header :fx-panel-header-selected-bg
      :drop-types (list "instrument")
      :drop-meta (dict :kind "sequencer-device-strip" :track track-idx)
      :drop-hover-border-color :mixer-strip-selected-border
      :on-drop (lambda (event) (seq-handle-drop track-idx event))
      :padding 0
      :height st/fx-fixed-panel-height
      :selected (if selected 1 0)
      (v-stack :gap 0 :height :fill
        ;; Header: matches instrument & FX panels. Click header to select
        ;; (Backspace/Delete removes); Settings icon toggles Mode + IO + Chain.
        (box :debug-name (str "sequencer-device-header-" slot-idx)
             :width :fill :height 1.0 :padding 0 :v-align :center :h-align :start
             :on-click (lambda (info) (select-sequencer-device track-idx slot-idx))
          (h-stack :gap 0.45 :align :center :width :fill
            (pf/fx-panel-header-leading-spacer)
            (box :debug-name (str "sequencer-device-enabled-" slot-idx)
                 :width 1.45 :height 0.96 :v-align :center :h-align :center :padding 0
              (fx-enabled-dot
                :key (str "seq-enabled-dot-" track-idx "-" slot-id)
                :active (if enabled 1 0)
                :on-click |x y r|
                  (host-command "set-sequencer-device-enabled"
                    (dict :track track-idx :slot slot-idx :enabled (not enabled)))))
            (label (get seq :display-name)
              :debug-name (str "sequencer-device-title-" slot-idx)
              :v-align :center
              :font-size 11 :color (if enabled :fg :dim) :bg :transparent)
            (box :flex 1 :height 0.15)
            (button ""
              :key (str "seq-settings-toggle-" track-idx "-" slot-id)
              :debug-name (str "sequencer-device-settings-toggle-" slot-idx)
              :variant :ghost
              :icon :sliders
              :active settings-open
              :width 1.75 :height 0.76 :padding 0 :font-size 9.5
              :corner-radius 4
              :background-color :transparent
              :active-background-color :buffer-tab-selected-bg
              :border-color :transparent
              :color :dim
              :active-color :fg
              :on-click |x y r| (toggle-sequencer-settings! slot-id))
            (seq-header-actions-menu track-idx slot-idx seq total-count)
            (box :width 0.25 :height 0)))
        ;; Body: full 9.9-row height — custom ui.lisp, tight default grid, or Settings/IO.
        (pf/fx-panel-body (str "sequencer-device-body-" slot-idx)
          (if settings-open
            (seq-settings-body track-idx slot-idx seq total-count)
            (seq-custom-or-default-body track-idx slot-idx seq)))))))

(def sequencer-empty-add-card (track-idx)
  (box
    :key (str "seq-empty-add-card-" track-idx)
    :debug-name "sequencer-device-empty-card"
    :background (pf/panel-surface)
    :color :instrument-panel-bg
    :header :fx-panel-header-bg
    :selected-header :fx-panel-header-selected-bg
    :drop-types (list "instrument")
    :drop-meta (dict :kind "sequencer-device-strip" :track track-idx)
    :drop-hover-border-color :mixer-strip-selected-border
    :on-drop (lambda (event) (seq-handle-drop track-idx event))
    :padding 0
    :width 15.6
    :height st/fx-fixed-panel-height
    :selected 0
    (v-stack :gap 0 :width :fill :height :fill
      (box :debug-name "sequencer-empty-header"
           :width :fill :height 1.0 :padding 0 :v-align :center :h-align :start
        (h-stack :gap 0.4 :align :center :width :fill
          (pf/fx-panel-header-leading-spacer)
          (label "Sequencer" :font-size 11 :color :fg :bg :transparent)))
      (box :width :fill :flex 1 :padding 0.45 :h-align :center :v-align :center
        (v-stack :gap 0.55 :align :center
          (seq-add-menu (str "seq-empty-add-menu-" track-idx)
            track-idx "+ Add Sequencer" "" 12.6 1.25)
          (button "Create Sequencer"
            :key (str "seq-empty-create-btn-" track-idx)
            :debug-name "sequencer-empty-create-button"
            :width 12.6 :height 1.25 :padding 0 :font-size 9.0
            :corner-radius 5
            :background-color :instrument-group-bg
            :border-color :mixer-strip-border
            :color :fg
            :on-click |x y r|
              (host-command "enter-new-sequencer-editor" (dict :track track-idx)))
          (label "or drop device here" :font-size 8.2 :color :dimmer :bg :transparent))))))

;; Renders the track's pre-instrument Sequencer Device strip.
;; - On Rack tracks (`show-empty?` = true): controlled by `visible?` (the Rack
;;   rail's `:note-arrow` toggle), so clicking the toggle shows/hides the strip
;;   whether 0 or N sequencers are attached.
;; - On non-Rack tracks (`show-empty?` = false): shows whenever the track has
;;   at least one attached sequencer device.
(def sequencer-devices-strip (track-idx visible? &optional (show-empty? true) (trailing-gap 0))
  (subtree :key (str "sequencer-devices-strip-" track-idx "-" (if visible? 1 0) "-" (if show-empty? 1 0))
    (if (not visible?)
      (box :width 0 :height 0)
      (let ((t (track-by-index track-idx))
            (seqs (if t t.sequencers '()))
            (n (len seqs)))
        (let ((content
                (if (> n 0)
                  (h-stack :debug-name "sequencer-devices-strip"
                           :gap 0.2
                           :height st/fx-fixed-panel-height
                           :align :stretch
                    (each seqs |seq idx|
                      (sequencer-device-card track-idx seq n)))
                  (if show-empty?
                    (sequencer-empty-add-card track-idx)
                    nil))))
          (if (= content nil)
            (box :width 0 :height 0)
            (if (> trailing-gap 0)
              (h-stack :gap 0 :height st/fx-fixed-panel-height :align :stretch
                content
                (box :width trailing-gap :height 0))
              content)))))))
