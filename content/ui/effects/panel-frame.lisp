;; Common panel framing, headers, and effect selection helpers.
(module eseq.effects.panel-frame)

(import eseq.kinds :refer (browser))

(import eseq.effects.panel-widgets :as pw)
(import eseq.effects.effect-panels :as ep)
(import eseq.effects.param-controls :as pc)
(import eseq.effects.process-panel :as pp)
(import eseq.effects.track-panels :as tp)
(import eseq.effects.state :as st)
(import eseq.effects.devices :as dv)

(export panel-surface
        fx-panel-body
        fx-panel-header-leading-spacer
        fx-effect-chain-kind
        fx-copy-values-to-all-scenes
        instrument-copy-values-to-all-scenes
        header-actions-menu
        instrument-header-actions-menu
        rack-header-actions-menu
        rack-copy-values-to-all-scenes
        fx-effect-drop-meta
        fx-effect-drop-types
        fx-panel-header
        fx-collapsed-strip
        fx-clear-delete-selection
        fx-clear-selected-effect
        device-output-meter
        fx-latency-hover-info)

;; Migration aliases (module spec §10). This is the cycle hub of effects/:
;; the still-unconverted instrument-panel, sampler-panel, modulator-panel and
;; panel-bodies call these names by their flat spelling, and bare callers
;; cannot see qualified names, so every alias is an identity alias. The two
;; copy-values entry points are also eval'd by name from Rust test harnesses
;; (src/ui/state_values/tests.rs). Deleted as the caller files convert.
;; Converted callers (effect-panels, process-panel, param-controls,
;; effect-modulation, filter-core, str8-delay) import this module instead.

;; The widget every effect, instrument, sampler, modulator and process card
;; paints as its background (eseq.effects.panel-widgets/fx-panel-bg). One
;; function, so a package restyles every card with a single override; the
;; widget gets each card's :color, :header, :selected-header and :selected.
(def panel-surface () "fx-panel-bg")

;; Status-bar hover text for an effect or instrument card, matching Ableton's
;; bottom-left latency strip.
(def fx-latency-hover-info (samples ms)
  (let ((n (round (or samples 0))))
    (if (> n 0)
      (str "Latency: " n " samples (" (fmt "{:.1}" (or ms 0)) " ms)")
      "Latency: 0 samples")))

(def fx-panel-body (debug-name children)
  (box
    (v-stack :gap 0
      children)
    :debug-name debug-name
    :on-click (lambda (info) (fx-clear-selected-effect))
    :padding 0
    :flex 1
    :v-align :start
    :h-align :start))

(def fx-panel-header-leading-spacer ()
  (box :width 0.4 :height 0))

(def fx-effect-chain-kind (fx)
  (if (get fx :rack-fx)
    "rack"
    (if (get fx :midi-fx)
    "midi"
    (if (get fx :bus-fx) "bus" "audio"))))

(def fx-copy-values-to-all-scenes (fx)
  (host-command "copy-effect-values-to-all-scenes"
    (dict :chain (fx-effect-chain-kind fx)
          :track (get fx :track-idx)
          :bus (if (get fx :bus-fx) (get fx :bus-idx) nil)
          :slot (get fx :slot-idx))))

(def instrument-copy-values-to-all-scenes (inst)
  (host-command "copy-instrument-values-to-all-scenes"
    (dict :track (get inst :track)
          :rack-slot (get inst :rack-slot))))

;; Rack-wide copy: every slot's instrument values, base note, gain/pan/
;; mute/solo/voices and slot FX, plus the macro knobs.  Sent from the rack
;; header menu; the per-slot menu above only covers the selected slot.
(def rack-copy-values-to-all-scenes (inst)
  (host-command "copy-instrument-values-to-all-scenes"
    (dict :track (get inst :track) :rack true)))

(def rack-copy-all-scenes-label "Copy rack (all slots) to all scenes")

;; The rack header's ••• menu: the rack-wide copy, then the caller's
;; `extra` items, each handled by (on-extra item).
(def rack-header-actions-menu (inst &optional (extra '()) (on-extra nil))
  (header-actions-menu
    (str "rack-header-actions-" (get inst :track))
    (cons rack-copy-all-scenes-label extra)
    (lambda (item)
      (if (= item rack-copy-all-scenes-label)
        (rack-copy-values-to-all-scenes inst)
        (if on-extra (on-extra item) nil)))))

(def header-actions-menu (debug-name options action)
  (menu-button
    :key debug-name
    :debug-name debug-name
    :icon "•••"
    :options options
    :width 1.85 :height 0.70 :font-size 10
    :bg-color :mixer-strip-bg
    :text-color :dim
    :menu-bg :dropdown-menu-bg
    :menu-border-color :dropdown-menu-border
    :hover-bg :dropdown-hover-bg
    :on-change (lambda (item) (action item))))

(def fx-header-actions-menu (fx title)
  (header-actions-menu
    (str "effect-header-actions-" (fx-effect-chain-kind fx) "-"
         (if (get fx :bus-fx) (get fx :bus-idx) (get fx :track-idx)) "-"
         (get fx :slot-idx))
    (if (fx-editable? fx)
      (list "Copy current values to all scenes" "Edit")
      (list "Copy current values to all scenes"))
    (lambda (item)
      (if (= item "Edit")
        (fx-edit-source fx title)
        (fx-copy-values-to-all-scenes fx)))))

;; The header's fold button, beside the ••• menu: folds the panel to its
;; thin strip, and unfolds it from the strip. The only fold gesture: a click
;; on the header (or the strip) selects the effect.
(def fx-toggle-collapsed (fx)
  (st/toggle-device-collapsed! (get fx :collapse-key)))

(defwidget fx-collapse-icon
  ;; The enable dot's size (ep/fx-enabled-dot).
  :width 1.55 :height 1.0
  :paint-margin 0.1
  :shader
  (sdf/layer
    (sdf/fill (sdf/rounded-rect 0.86 0.86 0.6)
      (material :color :mixer-strip-bg))
    (sdf/fill (sdf/rounded-rect 0.46 0.09 0.04)
      (material :color :fg))))

(def fx-collapse-button (fx)
  (box :key (str "fx-collapse-" (fx-enabled-toggle-key fx))
    :debug-name "fx-collapse-button"
    :width 1.55 :height 0.99 :padding 0 :h-align :center :v-align :center
    (v-stack :gap 0 :align :center
      (fx-collapse-icon
        :on-click |x y r| (fx-toggle-collapsed fx)))))

;; Only user-authored audio/bus effects have source to open; the Edit item
;; lives in the ••• menu rather than as a header button so it is not hit by
;; accident.
(def fx-editable? (fx)
  (and (not (get fx :rack-fx)) (not (get fx :midi-fx)) (not (get fx :builtin))))

(def fx-edit-source (fx title)
  (do
    (fx-clear-selected-effect)
    (host-command "enter-edit-effect"
      (if (get fx :bus-fx)
        (dict :name title :slot (get fx :slot-idx) :bus (get fx :bus-idx))
        (dict :name title :slot (get fx :slot-idx))))))

(def instrument-group-rack (inst)
  (host-command "group-track-to-instrument-rack"
    (dict :track (get inst :track))))

(def instrument-edit-source (inst)
  (host-command "enter-edit-instrument"
    (dict :name (if (get inst :name) (get inst :name) browser.instrument))))

;; Inside a rack the instrument header belongs to one slot, so say so: the
;; rack-wide copy lives in the rack header's own menu.
(def instrument-copy-all-scenes-label (inst)
  (if (= (get inst :rack-slot) nil)
    "Copy current values to all scenes"
    (str "Copy slot " (+ (get inst :rack-slot) 1) " values to all scenes")))

(def instrument-header-action-options (inst)
  (append
    (append
      (list (instrument-copy-all-scenes-label inst))
      (if (and (= (get inst :rack-slot) nil)
               (not (= (get inst :type) "modulator")))
        (list "Group Rack")
        (list)))
    (if (and (not (= (get inst :type) "sampler"))
             (not (= (get inst :type) "modulator"))
             (not (= (get inst :type) "rack")))
      (list "Edit")
      (list))))

(def instrument-run-header-action (inst item)
  (if (= item "Group Rack")
    (instrument-group-rack inst)
    (if (= item "Edit")
      (instrument-edit-source inst)
      (instrument-copy-values-to-all-scenes inst))))

(def instrument-header-actions-menu (inst)
  (header-actions-menu
    (str "instrument-header-actions-"
         (get inst :track) "-"
         (if (= (get inst :rack-slot) nil) "main" (get inst :rack-slot)))
    (instrument-header-action-options inst)
    (lambda (item) (instrument-run-header-action inst item))))

(def fx-effect-drag-kind (fx)
  (if (get fx :rack-fx)
    "rack-effect-instance"
    (if (get fx :midi-fx)
    "midi-effect-instance"
    (if (get fx :bus-fx) "bus-effect-instance" "audio-effect-instance"))))

(def fx-effect-drag-payload (fx title)
  (dict :kind (fx-effect-drag-kind fx)
        :chain (fx-effect-chain-kind fx)
        :track (if (get fx :rack-fx) (get fx :track-idx) (dv/current-track-index))
        :rack-slot (if (get fx :rack-fx) (get fx :rack-slot) -1)
        :bus (if (get fx :bus-fx) (get fx :bus-idx) -1)
        :slot (get fx :slot-idx)
        :name title
        :builtin (get fx :builtin)))

(def fx-effect-drop-meta (fx)
  (dict :kind "fx-slot"
        :chain (fx-effect-chain-kind fx)
        :track (if (get fx :rack-fx) (get fx :track-idx) (dv/current-track-index))
        :rack-slot (if (get fx :rack-fx) (get fx :rack-slot) -1)
        :bus (if (get fx :bus-fx) (get fx :bus-idx) -1)
        :slot (get fx :slot-idx)))

(def fx-effect-drop-types (fx)
    (if (get fx :midi-fx)
    (list "midi-effect" "effect-instance")
    (if (get fx :bus-fx)
      (list "audio-effect" "effect-instance")
      (if (get fx :rack-fx)
        (list "audio-effect" "effect-instance")
        (list "audio-effect" "effect-instance")))))

;; Make `fx` the selected effect (the delete, copy and paste target).
(def fx-select-effect (fx)
  (if (get fx :midi-fx)
    (pw/select-midi-effect (get fx :slot-idx))
    (if (get fx :rack-fx)
      (pw/select-rack-effect
        (get fx :track-idx)
        (get fx :rack-slot)
        (get fx :slot-idx))
      (if (get fx :bus-fx)
        (pw/select-bus-effect (get fx :bus-idx) (get fx :slot-idx))
        (pw/select-effect (get fx :slot-idx))))))

(def fx-enabled-toggle-key (fx)
  (if (get fx :midi-fx)
    (str "midi-fx-enabled-" (get fx :slot-idx))
    (if (get fx :bus-fx)
      (str "bus-fx-enabled-" (get fx :bus-idx) "-" (get fx :slot-idx))
      (str "audio-fx-enabled-" (get fx :slot-idx)))))

;; A folded panel's name: one character per row, top to bottom (labels do
;; not rotate), as many as the strip holds.
(def fx-collapsed-title-rows 9)

(def fx-collapsed-title (title)
  (let ((n (min (len title) fx-collapsed-title-rows)))
    (v-stack :gap 0 :align :center
      (each (range n) |i|
        (label (substring title i (+ i 1))
          :height 0.82 :font-size 10 :h-align :center
          :color :fg :bg :transparent)))))

(def fx-display-title (fx title)
  (let ((display (get fx :display-name)))
    (if (and display (not (= display ""))) display title)))

;; A folded effect panel's content: the enable dot and the fold button in
;; its double-height header, then the name down the strip. The whole strip
;; is the header: it selects (for delete, copy) and drags; the fold button
;; unfolds it.
(def fx-collapsed-strip (title params fx)
  (box :width :fill :height :fill :padding 0 :v-align :start :h-align :center
    :debug-name (if (get fx :midi-fx) "midi-fx-panel-collapsed" "audio-fx-panel-collapsed")
    :drag-type "effect-instance"
    :drag-payload (fx-effect-drag-payload fx title)
    :on-click (lambda (info) (fx-select-effect fx))
    (v-stack :gap 0 :align :center :width :fill
      ;; The strip's header is two rows tall (the panel's :tall-header): the
      ;; enable dot, then the fold button under it.
      (ep/enabled-toggle (ep/enabled-param params) fx (fx-enabled-toggle-key fx))
      (box :width :fill :height 1 :padding 0 :h-align :center :v-align :center
        (fx-collapse-button fx))
      (box :width 0.1 :height 0.25)
      (fx-collapsed-title (fx-display-title fx title)))))

(def fx-panel-header (title params fx)
  (box :width :fill :height 1 :padding 0 :v-align :center :h-align :start
    :debug-name (if (get fx :midi-fx) "midi-fx-panel-header" "audio-fx-panel-header")
    :drag-type "effect-instance"
    :drag-payload (fx-effect-drag-payload fx title)
    :on-click (lambda (info) (fx-select-effect fx))
    (h-stack :gap 0.5 :align :center :width :fill
      (fx-panel-header-leading-spacer)
      (ep/enabled-toggle (ep/enabled-param params) fx (fx-enabled-toggle-key fx))
      (label (fx-display-title fx title) :v-align :center :font-size 11 :color :fg :bg :transparent)
      (if (pc/fx-has-modulators? fx)
        (ep/effect-mods-toggle-button fx)
        (box))
      (box :flex 1 :height 0.15)
      (fx-collapse-button fx)
      (if (get fx :rack-fx) (box) (fx-header-actions-menu fx title))
      (box :width 0.1 :height 0.2))))

(def fx-clear-delete-selection ()
  (do
    (tp/clear-plock-row!)
    ;; seq-clear-delete-target is a Rust native (src/ui/natives.rs) — bare.
    (seq-clear-delete-target)))

(def fx-clear-selected-effect ()
  (do
    (pp/clear-selection)
    (fx-clear-delete-selection)))

;; Ableton-style stereo meter on a device's output, drawn between devices:
;; instrument [meter] effect [meter] ... `source` is the device dict's :meter
;; selector (track, rack-slot, track-effect, rack-effect or bus-effect). It
;; names the device, not a graph node; the host resolves it to the device's
;; current output node, meters only visible meters and repaints them without
;; a reactive pass.
(def device-output-meter (source)
  (device-meter :source source
    :debug-name "device-output-meter"
    :width 0.7 :height st/fx-fixed-panel-height
    :inset 0.3 :bar-gap 0.1))
