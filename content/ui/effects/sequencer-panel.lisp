;; Pre-instrument modular Sequencer Device panels (docs/sequencer-devices-spec.md).
;;
;; Renders a track's ordered chain of pre-instrument Sequencer Devices flush to
;; the left of the Instrument Rack (or single instrument panel), sharing the
;; Rack's surface tokens and height so the sequencer strip feels like part of
;; the Rack rather than a separate Track FX chain.
(module eseq.effects.sequencer-panel)

(import eseq.kinds :refer (project tracks))
(import eseq.view-kit :refer (listed?))
(import eseq.effects.state :as st)
(import eseq.effects.panel-frame :as pf)
(import eseq.effects.param-controls :as pc)
(import eseq.effects.effect-panels :as ep)

(export sequencer-devices-strip
        sequencer-routes-open?
        toggle-sequencer-routes!)

;; Which sequencer slots currently show their Routes (I/O) table instead of
;; their parameter knob grid, keyed by stable slot id (`(get seq :id)`).
(def-kind sequencer-routes-view
  :key ()
  :state ((open-ids (list-of :number) :default '())))

(def sequencer-routes-open? (slot-id)
  (listed? slot-id sequencer-routes-view.open-ids))

(def toggle-sequencer-routes! (slot-id)
  (set! sequencer-routes-view.open-ids
    (if (sequencer-routes-open? slot-id)
      (filter (lambda (id) (not (= id slot-id))) sequencer-routes-view.open-ids)
      (cons slot-id sequencer-routes-view.open-ids))))

(def sequencer-mode-options
  '("Transform" "Layer" "Mod Only" "Bypass"))

(def sequencer-route-target-options
  '("Off" "Trigger" "Gate" "Velocity" "Duration"
    "Note (+step)" "Note (abs)"
    "Mod 1" "Mod 2" "Mod 3" "Mod 4"
    "Macro 1" "Macro 2" "Macro 3" "Macro 4"
    "Macro 5" "Macro 6" "Macro 7" "Macro 8"))

(def track-by-index (track-idx)
  (first (filter (lambda (t) (= t.index track-idx)) (tracks))))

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

(def seq-param-knob (track-idx slot-idx p)
  (let ((param-idx (get p :idx))
        (locked (get p :locked))
        (has-locks (get p :has-locks)))
    (box :key (str "seq-param-box-" track-idx "-" slot-idx "-" param-idx)
         :debug-name (str "seq-param-control-" slot-idx "-" param-idx)
         :width 5.8 :height 3.9 :padding 0.08
         :h-align :center :v-align :center
         :plock-any (if has-locks 1 0)
         :on-right-click (lambda (event)
           (when (or locked (seq-has-selection?))
             (host-command "clear-sequencer-device-plock"
               (dict :track track-idx :slot slot-idx :param-idx param-idx))))
      (knob-number
        :key (str "seq-param-knob-" track-idx "-" slot-idx "-" param-idx)
        :debug-name (str "seq-param-knob-" slot-idx "-" param-idx)
        :label (substring (get p :name) 0 12)
        :value (get p :value)
        :min (get p :min)
        :max (get p :max)
        :decimals (seq-param-decimals p)
        :width 5.6 :height 3.7 :knob-size 1.95
        :font-size 8.5 :label-font-size 8.4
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
          (host-command (if (seq-has-selection?)
                          "set-sequencer-device-plock"
                          "set-sequencer-device-param")
            (dict :track track-idx :slot slot-idx :param-idx param-idx :value v)))))))

(def seq-params-grid (track-idx slot-idx params cols)
  (let ((n (len params)))
    (if (= n 0)
      (box :width :fill :flex 1 :h-align :center :v-align :center
        (label "No parameters" :font-size 9.5 :color :dim :bg :transparent))
      (box :width :fill :flex 1 :h-align :center :v-align :center
        (v-stack :debug-name (str "seq-params-grid-" slot-idx)
                 :gap 0.22 :align :center
          (h-stack :gap 0.45 :align :center
            (each (range (min cols n)) |col|
              (seq-param-knob track-idx slot-idx (nth params col))))
          (if (> n cols)
            (h-stack :gap 0.45 :align :center
              (each (range (- n cols)) |offset|
                (seq-param-knob track-idx slot-idx (nth params (+ cols offset)))))
            (box :width 0 :height 0)))))))

(def seq-short-target (target)
  (if (= target "Trigger") "Trig"
    (if (= target "Velocity") "Vel"
      (if (= target "Duration") "Dur"
        (if (= target "Note (+step)") "+Note"
          (if (= target "Note (abs)") "=Note"
            target))))))

(def seq-route-pill-text (r)
  (str (get r :name) "→" (seq-short-target (get r :target))))

(def seq-routes-summary-bar (slot-id slot-idx routes)
  (let ((active (filter (lambda (r) (not (= (get r :target) "Off"))) routes)))
    (box :debug-name (str "seq-routes-summary-" slot-idx)
         :width :fill :height 1.2 :padding 0
         :v-align :center :h-align :start
         :on-click |x y r| (toggle-sequencer-routes! slot-id)
      (h-stack :gap 0.35 :align :center :width :fill
        (box :width 0.35 :height 0)
        (if (= (len active) 0)
          (label "All outputs off — click IO"
            :font-size 8.0 :color :dim :bg :transparent)
          (h-stack :gap 0.35 :align :center :flex 1
            (each (range (min 3 (len active))) |i|
              (let ((r (nth active i)))
                (box :padding 0.08 :corner-radius 3
                     :background-color :instrument-group-bg
                  (label (seq-route-pill-text r)
                    :font-size 7.6 :color :fg :bg :transparent))))
            (if (> (len active) 3)
              (label (str "+" (- (len active) 3))
                :font-size 7.6 :color :dim :bg :transparent)
              (box :width 0 :height 0))))
        (box :width 0.3 :height 0)))))

(def seq-route-row (track-idx slot-idx r)
  (let ((mod-slot (get r :mod-slot))
        (role (get r :role)))
    (box :key (str "seq-route-row-" track-idx "-" slot-idx "-" mod-slot)
         :debug-name (str "seq-route-row-" slot-idx "-" mod-slot)
         :width :fill :height 1.38 :padding 0
         :corner-radius 4
         :background-color :instrument-group-bg
      (h-stack :gap 0.35 :align :center :width :fill :height :fill
        (box :width 0.35 :height 0)
        (label (substring (get r :name) 0 10)
          :width 4.8 :truncate true :font-size 8.6 :color :fg :bg :transparent)
        (box :width 3.8 :height 0.85 :h-align :center :v-align :center
             :corner-radius 3 :background-color :mixer-strip-bg
          (label role :font-size 7.6 :color :dim :bg :transparent))
        (box :flex 1 :height 0.1)
        (dropdown
          :key (str "seq-route-target-" track-idx "-" slot-idx "-" mod-slot)
          :debug-name (str "seq-route-target-" slot-idx "-" mod-slot)
          :value (get r :target)
          :options sequencer-route-target-options
          :width 9.8 :height 0.96 :font-size 8.4
          :on-change (lambda (target)
            (host-command "set-sequencer-device-route"
              (dict :track track-idx :slot slot-idx
                    :mod-slot mod-slot :target target))))
        (box :width 0.3 :height 0)))))

(def seq-routes-panel (track-idx slot-idx routes)
  (if (= (len routes) 0)
    (box :width :fill :flex 1 :h-align :center :v-align :center
      (label "No modulator outputs" :font-size 9.5 :color :dim :bg :transparent))
    (scroll :key (str "seq-routes-scroll-" track-idx "-" slot-idx)
            :debug-name (str "seq-routes-scroll-" slot-idx)
            :width :fill :flex 1
            :edge-fade-color :instrument-panel-bg
      (v-stack :width :fill :gap 0.24 :padding 0.28
        (each routes |r idx|
          (seq-route-row track-idx slot-idx r))))))

(def sequencer-device-card (track-idx seq total-count)
  (let ((slot-idx (get seq :slot))
        (slot-id (get seq :id))
        (enabled (get seq :enabled))
        (params (get seq :params))
        (routes (get seq :routes))
        (routes-open (sequencer-routes-open? slot-id))
        (cols (max 2 (ceil (/ (len params) 2))))
        (card-w (if routes-open
                  26.2
                  (max 26.0 (+ 1.6 (* cols 6.25)))))
        (is-last (= slot-idx (- total-count 1))))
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
      :width card-w
      :height st/fx-fixed-panel-height
      :selected 0
      (v-stack :gap 0 :width :fill :height :fill
        ;; Header: enable dot, name, mode picker, IO toggle, optional +, remove
        (box :debug-name (str "sequencer-device-header-" slot-idx)
             :width :fill :height 1.0 :padding 0 :v-align :center :h-align :start
          (h-stack :gap 0.30 :align :center :width :fill
            (pf/fx-panel-header-leading-spacer)
            (box :debug-name (str "sequencer-device-enabled-" slot-idx)
                 :width 1.45 :height 0.96 :v-align :center :h-align :center :padding 0
              (fx-enabled-dot
                :key (str "seq-enabled-dot-" track-idx "-" slot-id)
                :active (if enabled 1 0)
                :on-click |x y r|
                  (host-command "set-sequencer-device-enabled"
                    (dict :track track-idx :slot slot-idx :enabled (not enabled)))))
            (label (substring (get seq :display-name) 0 18)
              :flex 1 :truncate true :v-align :center
              :font-size 10.2 :color (if enabled :fg :dim) :bg :transparent)
            (dropdown
              :key (str "seq-mode-" track-idx "-" slot-id)
              :debug-name (str "sequencer-device-mode-" slot-idx)
              :value (get seq :mode)
              :options sequencer-mode-options
              :width 9.0 :height 0.78 :font-size 8.2
              :on-change (lambda (mode)
                (host-command "set-sequencer-device-mode"
                  (dict :track track-idx :slot slot-idx :mode mode))))
            (button "IO"
              :key (str "seq-io-toggle-" track-idx "-" slot-id)
              :debug-name (str "sequencer-device-io-toggle-" slot-idx)
              :variant :ghost
              :active routes-open
              :width 1.95 :height 0.76 :padding 0 :font-size 8.0
              :corner-radius 4
              :background-color :mixer-strip-bg
              :active-background-color :buffer-tab-selected-bg
              :color :dim
              :active-color :fg
              :on-click |x y r| (toggle-sequencer-routes! slot-id))
            (if is-last
              (seq-add-menu (str "seq-chain-add-" track-idx "-" slot-id) track-idx :plus "" 1.55 0.76)
              (box :width 0 :height 0))
            (button "×"
              :key (str "seq-remove-" track-idx "-" slot-id)
              :debug-name (str "sequencer-device-remove-" slot-idx)
              :variant :ghost
              :width 1.3 :height 0.76 :padding 0 :font-size 9.5
              :background-color :transparent
              :border-color :transparent
              :color :dim
              :on-click |x y r|
                (host-command "remove-sequencer-device"
                  (dict :track track-idx :slot slot-idx)))
            (box :width 0.28 :height 0)))
        ;; Body: Params grid + compact routing bar, OR full Routes table
        (pf/fx-panel-body (str "sequencer-device-body-" slot-idx)
          (if routes-open
            (box :width :fill :height 9.9 :padding 0.14
              (seq-routes-panel track-idx slot-idx routes))
            (v-stack :width :fill :height 9.9 :gap 0
              (box :width :fill :flex 1 :padding 0.24
                (seq-params-grid track-idx slot-idx params cols))
              (box :width :fill :height 0.03 :background-color :mixer-strip-border)
              (seq-routes-summary-bar slot-id slot-idx routes))))))))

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
    :width 15.2
    :height st/fx-fixed-panel-height
    :selected 0
    (v-stack :gap 0 :width :fill :height :fill
      (box :debug-name "sequencer-empty-header"
           :width :fill :height 1.0 :padding 0 :v-align :center :h-align :start
        (h-stack :gap 0.4 :align :center :width :fill
          (pf/fx-panel-header-leading-spacer)
          (label "Sequencer" :font-size 10.5 :color :fg :bg :transparent)))
      (box :width :fill :flex 1 :padding 0.5 :h-align :center :v-align :center
        (v-stack :gap 0.55 :align :center
          (label "Pre-instrument seq" :font-size 9.2 :color :dim :bg :transparent)
          (seq-add-menu (str "seq-empty-add-menu-" track-idx) track-idx :plus "" 2.4 1.3)
          (label "Add or drop device" :font-size 8.4 :color :dimmer :bg :transparent))))))

;; Renders the track's pre-instrument Sequencer Device strip (or empty add card
;; when `show-empty?` is true, e.g. when the Rack's Seq rail tab is toggled on).
;; Returns a zero-width box when the track has no sequencer devices and
;; `show-empty?` is false.
(def sequencer-devices-strip (track-idx show-empty?)
  (subtree :key (str "sequencer-devices-strip-" track-idx "-" (if show-empty? 1 0))
    (let ((t (track-by-index track-idx))
          (seqs (if t t.sequencers '()))
          (n (len seqs)))
      (if (> n 0)
        (h-stack :debug-name "sequencer-devices-strip"
                 :gap 0.2
                 :height st/fx-fixed-panel-height
                 :align :stretch
          (each seqs |seq idx|
            (sequencer-device-card track-idx seq n)))
        (if show-empty?
          (sequencer-empty-add-card track-idx)
          (box :width 0 :height 0))))))
