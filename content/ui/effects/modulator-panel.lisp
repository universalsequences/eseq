;; Modulator instrument panel controls.
(module eseq.effects.modulator-panel)

(import eseq.effects.state :as st :refer (instrument-view))
(import eseq.effects.param-controls :as pc)
(import eseq.effects.effect-panels :as ep)
(import eseq.effects.panel-frame :as pf)
(import eseq.effects.devices :as dv)
(import eseq.effects.instrument-modulation :as im)

(export modulator-panel modulator-panel-body)

;; No compat aliases: the only external caller of `modulator-panel` is the
;; converted eseq.effects.instrument-panel, which imports this module;
;; `modulator-panel-body` is eseq.effects' device-panel-body's. Every
;; Rust mention of "modulator-panel" is a :debug-name string, not a call.
;; `ui-accent-orange` stays bare: owned by effects/custom-ui-lego.lisp,
;; reached through its identity compat alias while that file converts.
;;
;; The instrument has four modes (its "mode" param): simple (the rise / fall
;; slew), adsr, curve and lfo. Each draws its own controls beside a picture
;; of what it plays. Knobs go through the shared param controls, so with the
;; mods tab open a knob of a modulatable param edits the selected slot's
;; depth for it, as on any instrument; the editors (adsr, curve) and the
;; switches always edit the param itself. The editors write in batches
;; (`store-params`): a gesture is one undo step.

(def modulator-param (inst name)
  (find-by-key (get inst :synth) :name name))

;; p's own value as a plain number (not a binding, and never a modulation
;; depth): what decides which controls show, and what the curve editor draws.
;; With steps selected that is their p-lock, which is also where an edit
;; then goes; otherwise the instrument's own value, not whatever lock the
;; playhead happens to be passing, so an edit never copies a lock into it.
(def param-number (p fallback)
  (let ((prm (dv/param-of false p)))
    (if prm
      (if (seq-has-selection?) prm.value prm.base)
      fallback)))

;; p's value as a live binding (never a modulation depth), for a picture
;; that follows a knob drag without the panel re-rendering.
(def param-shown (p fallback)
  (if p (pc/instrument-param-base-value p) fallback))

;; Write several params as one edit: one undo step per gesture, and the
;; audio thread never sees half of it. `pairs` is a list of (param value);
;; `commit` ends the gesture (pass false while a drag is still going). With
;; steps selected the values become their p-locks, like any knob.
(def store-params (inst pairs gesture title commit)
  (host-command
    (if (seq-has-selection?) "set-instrument-plock-batch" "set-instrument-param-batch")
    (dict :track (get inst :track)
          :updates (map (lambda (pair) (dict :param-idx (get (nth pair 0) :idx) :value (nth pair 1)))
                     (filter |pair| (nth pair 0) pairs))
          :gesture gesture
          :label title
          :commit commit)))

(def accent () (eseq.effects.custom-ui-lego/ui-accent-orange))
(def accent-fill () (rgba 1.0 0.48 0.18 0.16))

;; With the mods tab open a modulatable knob sits in the same highlight box
;; as on any instrument (double-click it to drop the selected slot's lane).
(def sized-knob (p label-text key decimals width)
  (pc/param-mod-wrapper false p (str key "-mod")
    (subtree :key key
      (knob-number :label label-text
        :value (pc/fx-param-value p)
        :min (pc/instrument-param-control-min p) :max (pc/instrument-param-control-max p) :decimals decimals
        :font-size 12 :label-font-size 11
        :text-color :dim :label-color :dim
        :track-color :dim
        :width width :height 4.15 :knob-size 2.55
        :value-align :center
        :on-change (lambda (v) (pc/instrument-set-param-control-value p v))))))

(def modulator-knob (p label-text key)
  (sized-knob p label-text key 0 7.0))

;; A knob for the param called name, or a note that the instrument lacks it.
(def knob-for (inst name label-text decimals)
  (let ((p (modulator-param inst name)))
    (if p
      (sized-knob p label-text (str "modulator-" name "-knob") decimals 5.6)
      (label (str "missing: " name) :font-size 10 :color :red :bg :transparent))))

(def switch-for (inst name title width)
  (let ((p (modulator-param inst name))
        (active (> (param-number (modulator-param inst name) 0) 0.5)))
    (v-stack :width width :height 1.72 :gap 0.10 :align :start
      (label title :font-size 8.2 :width width :height 0.52 :color :dim :bg :transparent)
      (button (if active "ON" "OFF")
        :debug-name (str "modulator-" name "-switch")
        :width width :height 0.88 :padding 0 :font-size 9
        :background-color (if active (accent) :mixer-control-bg)
        :color (if active :black :dim)
        :on-click |x y r| (if p (pc/fx-set-instrument-value p (if active 0 1)) false)))))

(def dropdown-for (inst name title width)
  (let ((p (modulator-param inst name)))
    (v-stack :width width :height 1.72 :gap 0.10 :align :start
      (label title :font-size 8.2 :width width :height 0.52 :color :dim :bg :transparent)
      (dropdown :value (if p (pc/fx-param-text-value-for false p) "")
        :debug-name (str "modulator-" name "-dropdown")
        :options (if p (get p :options) '())
        :on-change (lambda (v) (if p (pc/fx-set-instrument-option p v) false))
        :width width :height 0.88 :font-size 8.5))))

(def picture-box (width debug-name child)
  (box :width width :height 5.9 :padding 0.22
    :background-color :mod-panel-bg
    :corner-radius 8
    :debug-name debug-name
    child))

;; ── simple: rise / fall ──

(def simple-body (inst)
  (let ((rise-p (modulator-param inst "rise"))
        (fall-p (modulator-param inst "fall"))
        (d (dv/inst-device inst)))
    (h-stack :height 6.2 :gap 1.05 :align :center
      (if rise-p
        (modulator-knob rise-p "rise ms" "modulator-rise-knob")
        (label "missing: rise" :font-size 10 :color :red :bg :transparent))
      (if fall-p
        (modulator-knob fall-p "fall ms" "modulator-fall-knob")
        (label "missing: fall" :font-size 10 :color :red :bg :transparent))
      (box :width 0.45 :height 1)
      (picture-box 12.8 "modulator-curve-wrapper"
        (modulator-curve
          :width 12.25 :height 5.45
          :rise (param-shown rise-p 0)
          :fall (param-shown fall-p 0)
          :phase (if d #'d.modulator-phase 0)
          :level (if d #'d.modulator-level 0)
          :max-ms (if rise-p (get rise-p :max) 5000)
          :background-color :instrument-control-bg
          :grid-color :dim
          :curve-color (accent)
          :fill-color (accent-fill))))))

;; ── adsr ──

(def adsr-body (inst)
  (let ((attack (modulator-param inst "attack"))
        (decay (modulator-param inst "decay"))
        (sustain (modulator-param inst "sustain"))
        (release (modulator-param inst "release")))
    (h-stack :height 6.2 :gap 0.5 :align :center
      (knob-for inst "attack" "atk ms" 0)
      (knob-for inst "decay" "dec ms" 0)
      (knob-for inst "sustain" "sus" 2)
      (knob-for inst "release" "rel ms" 0)
      (picture-box 15.4 "modulator-adsr-wrapper"
        (adsr-editor
          :attack (param-shown attack 5)
          :decay (param-shown decay 200)
          :sustain (param-shown sustain 0.6)
          :release (param-shown release 300)
          :attack-max (if attack (get attack :max) 20000)
          :decay-max (if decay (get decay :max) 20000)
          :release-max (if release (get release :max) 20000)
          :width 14.9 :height 5.45
          :background-color :instrument-control-bg
          :on-change (lambda (env)
            (store-params inst
              (list (list attack (get env :attack))
                    (list decay (get env :decay))
                    (list sustain (get env :sustain))
                    (list release (get env :release)))
              "modulator-adsr" "Edit modulator envelope"
              (not (get env :active)))))))))

;; ── curve ──

(def curve-point-param (inst index field)
  (modulator-param inst (str "curve p" (+ index 1) " " field)))

;; The drawn curve as the editor wants it: (x y bend) per point in use.
(def curve-points (inst)
  (map |index|
    (list (param-number (curve-point-param inst index "x") 0)
          (param-number (curve-point-param inst index "y") 0)
          (param-number (curve-point-param inst index "bend") 0))
    (range (round (param-number (modulator-param inst "curve points") 0)))))

;; (param value) pairs that store `point` as breakpoint `index`.
(def curve-point-pairs (inst index point)
  (list (list (curve-point-param inst index "x") (nth point 0))
        (list (curve-point-param inst index "y") (nth point 1))
        (list (curve-point-param inst index "bend") (nth point 2))))

(def curve-store (inst pairs commit)
  (store-params inst pairs "modulator-curve" "Edit modulator curve" commit))

;; One edit from the curve editor, stored as one batch. A drag frame writes
;; the dragged point alone. Adding or removing a point shifts every point
;; after it, so those go out together with the new count. Release (:commit)
;; rewrites the point once more to close the gesture; a removal has no
;; release after it and closes its own.
(def curve-apply (inst ev)
  (let ((kind (get ev :kind))
        (index (get ev :index))
        (points (get ev :points)))
    (if (or (= kind :move) (= kind :bend))
      (curve-store inst (curve-point-pairs inst index (nth points index)) false)
      (if (= kind :commit)
        (curve-store inst (curve-point-pairs inst index (nth points index)) true)
        (if (or (= kind :add) (= kind :remove))
          (curve-store inst
            (reduce (lambda (pairs i) (append pairs (curve-point-pairs inst i (nth points i))))
              (list (list (modulator-param inst "curve points") (len points)))
              (range index (len points)))
            (= kind :remove))
          false)))))

(def curve-body (inst)
  (let ((d (dv/inst-device inst))
        (synced (> (param-number (modulator-param inst "curve sync") 1) 0.5))
        (stretched (= (pc/fx-param-text-value-for false (modulator-param inst "curve time")) "stretch")))
    (h-stack :height 6.2 :gap 0.6 :align :center
      (v-stack :width 11.6 :gap 0.3 :align :start
        (h-stack :gap 0.3 :align :start
          (dropdown-for inst "curve time" "time" 6.2)
          (switch-for inst "curve loop" "loop" 4.6))
        ;; Stretch takes its length from each note; the length controls are
        ;; what a held key falls back to, so they stay.
        (h-stack :gap 0.3 :align :start
          (if synced
            (dropdown-for inst "curve div" (if stretched "length (keys)" "length") 6.2)
            (box :width 6.2 :height 1.72))
          (switch-for inst "curve sync" "sync" 4.6)))
      (if synced
        (box :width 0 :height 0)
        (knob-for inst "curve length" "len ms" 0))
      (knob-for inst "curve release" "rel ms" 0)
      (subtree :key (str "modulator-curve-editor-" (get inst :track))
        (picture-box 20.4 "modulator-curve-editor-wrapper"
          (curve-editor
            :width 19.9 :height 5.45
            :points (curve-points inst)
            :max-points 16
            :phase (if d #'d.modulator-phase -1)
            :background-color :instrument-control-bg
            :grid-color :dim
            :curve-color (accent)
            :fill-color (accent-fill)
            :on-change (lambda (ev) (curve-apply inst ev))))))))

;; ── lfo ──

;; The instrument's shapes in `lfo-curve`'s numbering: the first six agree,
;; "ramp down" is its descending saw.
(def lfo-picture-shape (shape)
  (if (>= shape 6) 8 shape))

(def lfo-body (inst)
  (let ((d (dv/inst-device inst))
        (synced (> (param-number (modulator-param inst "lfo sync") 0) 0.5))
        (shape (round (param-number (modulator-param inst "lfo shape") 0))))
    (h-stack :height 6.2 :gap 0.6 :align :center
      (v-stack :width 13.0 :gap 0.3 :align :start
        (h-stack :gap 0.3 :align :start
          (dropdown-for inst "lfo shape" "shape" 8.1)
          (switch-for inst "lfo sync" "sync" 4.6))
        (h-stack :gap 0.3 :align :start
          (switch-for inst "lfo retrig" "retrig" 4.6)
          (switch-for inst "lfo gate" "gate" 4.6))
        (if synced
          (dropdown-for inst "lfo div" "division" 8.1)
          (box :width 0 :height 0)))
      (if synced
        (box :width 0 :height 0)
        (knob-for inst "lfo rate" "rate hz" 2))
      (knob-for inst "lfo width" (if (= shape 2) "width" "peak") 2)
      (knob-for inst "lfo phase" "phase" 0)
      (knob-for inst "lfo amount" "amount" 2)
      (picture-box 12.8 "modulator-lfo-wrapper"
        (lfo-curve
          :width 12.25 :height 5.45
          :shape (lfo-picture-shape shape)
          :pw (param-shown (modulator-param inst "lfo width") 0.5)
          :phase-offset (param-shown (modulator-param inst "lfo phase") 0)
          :phase (if d #'d.modulator-phase -1)
          :background-color :instrument-control-bg
          :grid-color :dim
          :curve-color (accent)
          :fill-color (accent-fill))))))

;; The panel's body without its header: the mode picker, then the selected
;; mode's controls beside its picture. Views that draw their own frame
;; (eseq.effects' device-panel-body) show this alone.
(def modulator-panel-body (inst)
  (let ((mode-p (modulator-param inst "mode"))
        (mode (if (modulator-param inst "mode")
                (pc/fx-param-text-value-for false (modulator-param inst "mode"))
                "simple")))
    (box
      :padding 0.15
      :height :fill
      :flex 1
      :debug-name "modulator-panel-body"
      (box
        :background-color :instrument-control-bg
        :corner-radius 16
        :padding 1
        :width :fill
        :height :fill
        (h-stack :width :fill :height :fill :gap 0.9 :align :center
          (if mode-p
            (dropdown-for inst "mode" "mode" 7.6)
            (box :width 0 :height 0))
          (if (= mode "adsr")
            (adsr-body inst)
            (if (= mode "curve")
              (curve-body inst)
              (if (= mode "lfo")
                (lfo-body inst)
                (simple-body inst)))))))))

(def modulator-panel (inst)
  (box :background (pf/panel-surface) :color :instrument-panel-bg :header :fx-panel-header-bg :selected-header :fx-panel-header-selected-bg :selected 0 :padding 0
    :height st/fx-fixed-panel-height
    :debug-name "modulator-panel"
    :hover-info (pf/fx-latency-hover-info 0 0)
    (v-stack :gap 0 :height :fill
      (box :debug-name "modulator-header-box" :width :fill :height st/fx-panel-header-height :padding 0 :v-align :center :h-align :start
        (h-stack :gap 0.5 :align :center :width :fill
          (pf/fx-panel-header-leading-spacer)
          (ep/enabled-toggle (ep/enabled-param (get inst :synth)) false "modulator-enabled")
          (label "Modulator" :font-size 11 :color :white :bg :transparent)
          (ep/instrument-synth-button)
          (ep/instrument-mods-toggle-button)
          (box :flex 1 :height 0.15)
          (pf/instrument-header-actions-menu inst)))
      (pf/fx-panel-body "modulator-panel-content"
        (if instrument-view.mods-open
          (h-stack :debug-name "modulator-mods-inline-body" :height :fill :gap 0.45 :align :stretch
            (im/mod-control-panel inst)
            (modulator-panel-body inst))
          (modulator-panel-body inst))))))
