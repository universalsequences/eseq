;; Built-in effect panel shell, enable controls, and instrument header controls.
(module eseq.effects.effect-panels)

(import eseq.kinds :refer (song))
(import eseq.view-kit :refer (color-rgba nothing))
(import eseq.effects.devices :as dv)
(import eseq.effects.state :as st :refer (effect-mods instrument-view))
(import eseq.effects.param-controls :as pc)
(import eseq.effects.drag-drop :as dd)
(import eseq.macro-state :as ms)
(import eseq.effects.panel-frame :as pf)
(import eseq.effects.panel-bodies :as pb)

(export enabled-param
        visible-params
        enabled-toggle
        fx-panel
        midi-fx-panel
        instrument-synth-button
        instrument-toggle-mods-view
        instrument-mods-toggle-button
        instrument-sound-binding-badge
        instrument-keys-button
        instrument-pads-button
        effect-mods-toggle-button
        effect-toggle-mods-view)

;; Migration aliases (module spec §10). Callers are still-unconverted lisp
;; files — effects/panel-frame.lisp,
;; effects/instrument-panel.lisp, effects/sampler-panel.lisp,
;; effects/modulator-panel.lisp, effects/buffers.lisp, ui/seq-panels.lisp —
;; plus Rust test harnesses that eval the flat spellings
;; (src/ui/state_values/tests.rs). Bare callers cannot see qualified names,
;; so unchanged spellings still need identity aliases. Converted callers
;; (eseq.effects.param-grid for visible-params) import this module instead —
;; no alias for visible-params. The aliases are deleted as callers convert.
;; defwidget names (header, fx-enabled-dot, fx-mini-save-icon) are a flat
;; keyspace that never qualifies (hazard e) — no aliases, no renames.

(defwidget header
  :shader
  (rgba 1 1 1 1))

(def enabled-param (params)
  (find-by-key params :name "enabled"))

(def visible-params (params)
  (filter |p| (not (= (get p :name) "enabled")) params))

(defwidget fx-enabled-dot
  :width 1.55 :height 1.0
  :paint-margin 0.1
  :state (active)
  :shader
  (sdf/fill (sdf/circle 0.86)
    (material :color (if (> active 0.5) :device-enabled :device-disabled))))

(def enabled-toggle (p fx subtree-key)
  (subtree :key subtree-key
    (box :width 1.55 :height 0.99 :v-align :center :h-align :center :padding 0
      (v-stack :gap 0 :align :center
        (if p
          (fx-enabled-dot
            :active (pc/fx-param-value-for fx p)
            :on-click |x y r|
              (if fx
                (pc/fx-toggle-effect-value fx p)
                (pc/fx-toggle-instrument-value p)))
          (box :width 1.55 :height 1.0))))))

(defwidget fx-mini-save-icon
  :width 1.7 :height 0.8
  :paint-margin 0.2
  :state (active)
  :shader
  (let ((fg-col :save-icon-fg)
        (bg-col (if (= active 1) :preset-save-active-bg :mixer-strip-bg)))
    (sdf/layer
      (sdf/fill
        (sdf/rounded-rect width height 0.5)
        (material :color bg-col))
      (sdf/fill
        (sdf/translate 0.0 -0.42
          (sdf/rounded-rect 0.50 0.20 0.08))
        (material :color fg-col))
      (sdf/fill
        (sdf/translate 0.16 -0.42
          (sdf/rounded-rect 0.10 0.16 0.06))
        (material :color bg-col))
      (sdf/fill
        (sdf/translate 0.0 0.27
          (sdf/rounded-rect 0.54 0.22 0.08))
        (material :color fg-col)))))

(def fx-panel (title params fx)
  (let ((selected (pb/fx-panel-selected? fx))
        (collapsed (st/device-collapsed? (get fx :collapse-key))))
  (box
    ;; Folded, the panel is a thin strip (pf/fx-collapsed-strip): the body is
    ;; not built at all, so a folded effect costs no knobs.
    (if collapsed
      (pf/fx-collapsed-strip title params fx)
      (v-stack :gap 0 :height :fill
        (pf/fx-panel-header title params fx)
        (pf/fx-panel-body (if (get fx :midi-fx) "midi-fx-panel-content" "audio-fx-panel-content")
          (if (get fx :midi-fx)
            (pb/midi-fx-panel-body fx)
            (pb/audio-fx-panel-body fx params)))))
    :width (if collapsed st/fx-collapsed-panel-width nil)
    :tall-header (if collapsed 1 0)
    :part "fx/panel" :device title
    :hover-info (pf/fx-latency-hover-info (get fx :latency-samples) (get fx :latency-ms))
    :background (pf/panel-surface)
    :color :fx-panel-bg
    :header :fx-panel-header-bg
    :selected-header :fx-panel-header-selected-bg
    :height st/fx-fixed-panel-height
    :debug-name (if (get fx :midi-fx)
      (str "midi-fx-panel-root-" (get fx :slot-idx) "-" (get fx :name))
      (if (get fx :bus-fx)
        (str "bus-fx-panel-root-" (get fx :bus-idx) "-" (get fx :slot-idx) "-" title)
        (str "audio-fx-panel-root-" (get fx :slot-idx) "-" title)))
    :drop-types (pf/fx-effect-drop-types fx)
    :drop-meta (pf/fx-effect-drop-meta fx)
    :drop-hover-border-color :blue
    :on-drop (lambda (event) (dd/drop-on-effect event))
    :selected (if selected 1 0)
    :padding 0)))

(def midi-fx-panel (title params fx)
  (let ((selected (pb/fx-panel-selected? fx))
        (collapsed (st/device-collapsed? (get fx :collapse-key))))
  (box :key (str "midi-fx-panel-" (get fx :slot-idx) "-" (get fx :name))
    (if collapsed
      (pf/fx-collapsed-strip title params fx)
      (v-stack :gap 0 :height :fill
        (pf/fx-panel-header title params fx)
        (pf/fx-panel-body "midi-fx-panel-content"
          (subtree :key (str "midi-fx-panel-body-" (get fx :slot-idx) "-" (get fx :name))
            (pb/midi-fx-panel-body fx)))))
    :width (if collapsed st/fx-collapsed-panel-width nil)
    :tall-header (if collapsed 1 0)
    :part "fx/panel" :device title
    :hover-info (pf/fx-latency-hover-info (get fx :latency-samples) (get fx :latency-ms))
    :background (pf/panel-surface)
    :color :fx-panel-bg
    :header :fx-panel-header-bg
    :selected-header :fx-panel-header-selected-bg
    :height st/fx-fixed-panel-height
    :debug-name (str "midi-fx-panel-bg-" (get fx :slot-idx) "-" (get fx :name))
    :drop-types (pf/fx-effect-drop-types fx)
    :drop-meta (pf/fx-effect-drop-meta fx)
    :drop-hover-border-color :blue
    :on-drop (lambda (event) (dd/drop-on-effect event))
    :selected (if selected 1 0)
    :padding 0)))

(def instrument-tab-button (text idx width)
  (box :width width :height 1.2 :align :center
    :bg (if (= instrument-view.tab idx) :dark-gray :transparent)
    :on-click |x y r| (set! instrument-view.tab idx)
    (label text :font-size 11
      :color (if (= instrument-view.tab idx) :white :dim)
      :bg :transparent)))

(def instrument-header-button (text active width click)
  (box :width width :height 1.2 :align :center
    :bg (if active :dark-gray :transparent)
    :on-click click
    (label text :font-size 11
      :color (if active :white :dim)
      :bg :transparent)))

(def instrument-header-tab-button (text active width click)
  (v-stack :height 0.9 :gap 0
    (button text
      :width (* 1.2 width)
      :height 0.9
      :padding 0.55
      :font-size 11
      :active (if active 1 0)
      :background-color :mixer-strip-bg
      :active-background-color :mixer-strip-selected-bg
      :color :dim
      :active-color :fg
      :border-color :transparent
      :on-click click)))

(def instrument-synth-button ()
  (instrument-header-tab-button "synth" (and (= instrument-view.tab 0) (not instrument-view.mods-open)) 4.5
    (lambda (info) (do (set! instrument-view.tab 0) (set! instrument-view.mods-open false)))))

;; src/ui/state_values/tests.rs slices the next def out of this file by its
;; exact flat def-header text (up to the following def's header text) and
;; evals it headerless (referring eseq.effects.state's instrument-view), so
;; the def keeps its flat name and its body its qualified calls — they must
;; resolve both inside this module and in that eval. Do not rename either
;; def below.
(def instrument-toggle-mods-view ()
  (do
    (set! instrument-view.tab 0)
    (if (not instrument-view.mods-open)
      (do
        (eseq.macro-state/clear-mapping-arm)
        (eseq.effects.param-controls/process-map-clear)
        (eseq.effects.param-controls/plock-map-clear!)
        (eseq.macro-state/rack-clear-mapping-arm)))
    (set! instrument-view.mods-open (not instrument-view.mods-open))))

(def instrument-mods-toggle-button ()
  (instrument-header-tab-button "mods" (and (= instrument-view.tab 0) instrument-view.mods-open) 4.0
    (lambda (info) (instrument-toggle-mods-view))))

;; Sound-binding badge (track-sound spec §2.10): Apple-esque dark-tinted pill
;; with color-tinted foreground and hairline border using the bound sound's
;; palette color. Clicking opens the Sound Palette on that track; when a
;; timeline clip is explicitly bound (Rule 1), a matching `×` pill clears the
;; selection back to the track's active sound.
(def sound-pill (key text padding padding-h bg border fg on-click)
  (box :key key
    :height 0.7 :padding padding :padding-h padding-h :v-align :center :h-align :center
    :corner-radius 5
    :background-color bg
    :border-width 0.5
    :border-color border
    :on-click on-click
    (label text :height 0.7 :font-size 8 :v-align :center :color fg :bg :transparent)))

;; Its own subtree: Play and Stop move the bound sound, which would otherwise
;; rebuild every control of the panel around it.
(def instrument-sound-binding-badge (inst)
  (subtree :key (str "sound-binding-" (get inst :track))
    (sound-binding-badge-body inst)))

(def sound-binding-badge-body (inst)
  (let ((d (if (= (get inst :rack-slot) nil) (dv/inst-device inst) nil))
        (track (get inst :track)))
    (if (or (= d nil) (= d.sound-binding ""))
      (nothing)
      ;; The host always publishes a tint (its fallback when uncolored).
      (let ((tint d.sound-binding-color)
            (bound-clip (and song.bound-clip (= song.bound-clip.track.index track)))
            (bg (color-rgba tint (if bound-clip 0.22 0.14)))
            (border (color-rgba tint (if bound-clip 0.45 0.30)))
            (fg (color-rgba tint 0.96)))
        (h-stack :key (str "sound-binding-badge-" track)
          :debug-name "instrument-sound-binding-badge"
          :height 0.7 :gap 0.18 :align :center
          (sound-pill (str "sound-binding-chip-" track) (substring d.sound-binding 0 24)
            0.3 0.42 bg border fg |x y r| (seq-sound-palette-open track))
          (if bound-clip
            (sound-pill (str "sound-binding-clear-" track) "×"
              0 0.28 bg border fg |x y r| (set! song.bound-clip nil))
            (nothing)))))))

(def instrument-keys-button ()
  (instrument-header-tab-button "keys" (= instrument-view.tab 1) 4.0
    (lambda (info) (do (set! instrument-view.tab 1) (set! instrument-view.mods-open false)))))

;; The pads tab (docs/rack-pad-variants-spec.md §6.1): only on a drum-rack
;; member, beside keys (a rack member can still be played chromatically).
(def instrument-pads-button ()
  (if (eseq.effects.pad-variants/pads-tab-available?)
    (instrument-header-tab-button "pads" (= instrument-view.tab 2) 4.0
      (lambda (info) (do (set! instrument-view.tab 2) (set! instrument-view.mods-open false))))
    (box :width 0 :height 0)))

(def effect-toggle-mods-view (fx)
  (let ((chain (pf/fx-effect-chain-kind fx))
        (track (pc/effect-mods-track fx))
        (slot (get fx :slot-idx))
        (rack-slot (if (get fx :rack-fx) (get fx :rack-slot) -1))
        (bus (if (get fx :bus-fx) (get fx :bus-idx) -1)))
    (if (and effect-mods.open
             (= effect-mods.chain chain)
             (= effect-mods.track track)
             (= effect-mods.slot slot)
             (= effect-mods.rack-slot rack-slot)
             (= effect-mods.bus bus))
      (set! effect-mods.open false)
      (do
        (ms/clear-mapping-arm)
        (pc/process-map-clear)
        (pc/plock-map-clear!)
        (ms/rack-clear-mapping-arm)
        (set! effect-mods.open true)
        (set! effect-mods.chain chain)
        (set! effect-mods.track track)
        (set! effect-mods.slot slot)
        (set! effect-mods.rack-slot rack-slot)
        (set! effect-mods.bus bus)))))

(def effect-mods-toggle-button (fx)
  (instrument-header-tab-button "mods" (pc/effect-mods-active? fx) 4.0
    (lambda (info) (effect-toggle-mods-view fx))))
