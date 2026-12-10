;; Sampler instrument panel state and controls.
(module eseq.effects.sampler-panel)

(import eseq.kinds :refer (selection))
(import eseq.effects.state :as st :refer (instrument-view key-lock-view))
(import eseq.effects.devices :as dv)
(import eseq.effects.param-controls :as pc)
(import eseq.effects.effect-panels :as ep)
(import eseq.effects.panel-frame :as pf)
(import eseq.effects.instrument-modulation :as im)
(import eseq.effects.pad-variants :as pv)
(import eseq.view-kit :refer (open-menu! menu-of prop-if))
;; Mutual import with eseq.effects.instrument-panel (it renders sampler-panel;
;; this file routes rack-targeted drops back to it). Load-once terminates the
;; cycle, per the panel-widgets <-> process-panel precedent.
(import eseq.effects.instrument-panel :as ip)

(export sampler-panel-content sampler-view
        sampler-reset-view
        sampler-param-knob
        sampler-panel)

;; sampler-reset-view is invoked by production Rust (src/ui/reactive_sync.rs
;; evals "(eseq.effects.sampler-panel/sampler-reset-view)" when the sampler's
;; sample changes).

;; `sbrowser-drop-sound-on-track` stays bare below: owned by eseq.browser (a
;; UI-root module that must not be imported from library code); reached
;; through its compat alias for eseq.browser/drop-sound-on-track.

;; The waveform's view: the visible window (start, in seconds, and duration,
;; 0 for the whole sample), the cursor, the marker being dragged ("none",
;; "start" or "end") and the picked slice. selected-slice -1 means "no
;; explicit pick": the waveform then highlights whichever slice the playhead
;; is inside, which is what you want while a pattern is running.
(def-kind sampler-view
  :key ()
  :state ((start 0.0)
          (duration 0)
          (cursor-time 0.0)
          (active-marker "none")
          (selected-slice -1)))

;; The waveform's context menu, and the sampler and range it was opened on
;; (track, rack slot or -1, start and end in seconds).
(def-kind sampler-region-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (target :any :default nil)))

(def open-sampler-region-menu (inst d event)
  (set! sampler-region-menu.target
    (dict :track (if (pc/instrument-rack-target? inst) (get inst :rack-track) (get inst :track))
          :rack-slot (if (pc/instrument-rack-target? inst) (get inst :rack-slot) -1)
          :start (sampler-shown-time "start" d d.start-time)
          :end (sampler-shown-time "end" d d.end-time)
          :selected sampler-view.selected-slice))
  (open-menu! sampler-region-menu event))

;; Save Region… keeps the start/end range as a library sample of its own
;; (eseq.sample-region).
(def sampler-region-context-menu ()
  (apply menu-of sampler-region-menu
    (append
      (list
        (menu-item "Save Region…"
          :key "sampler-menu-save-region"
          :on-select (lambda (event)
            (do
              (set! sampler-region-menu.open false)
              (host-command "sample-region-open" sampler-region-menu.target)))))
      ;; Only a drum-rack member has pads to lay its chops on
      ;; (docs/rack-pad-variants-spec.md §11).
      (if (and (pv/pads-tab-available?) sampler-region-menu.target
               (< (get sampler-region-menu.target :rack-slot) 0))
        (list
          (menu-item "Chop to Pads…"
            :key "sampler-menu-chop-to-pads"
            :on-select (lambda (event)
              (do
                (set! sampler-region-menu.open false)
                (host-command "chop-to-pads-open" sampler-region-menu.target)))))
        '()))))

;; The same command as a button under the waveform: slice mode has no
;; context menu (a right-click there belongs to the slice markers), and
;; slice mode is where chopping starts.
(def sampler-chop-button (inst)
  (if (and (pv/pads-tab-available?) (not (pc/instrument-rack-target? inst)))
    (button "chop to pads" :key "sampler-chop-to-pads"
      :height 1.0 :padding 0.35 :font-size 9
      :on-click |x y r| (host-command "chop-to-pads-open"
        (dict :track (get inst :track) :rack-slot -1
              :selected sampler-view.selected-slice)))
    (box :width 0 :height 0)))

(def sampler-reset-view ()
  (set! sampler-view.start 0.0)
  (set! sampler-view.duration 0)
  (set! sampler-view.cursor-time 0.0)
  (set! sampler-view.selected-slice -1)
  (set! sampler-view.active-marker "none"))

;; ── Pad variants (docs/rack-pad-variants-spec.md §6.4) ──
;; With a variant pad focused on the pads tab, the waveform's range is that
;; pad's cut: it shows the variant's start/end and a drag writes them to the
;; variant, leaving the patch (the plain pad) alone.

;; The focused variant pad's value for the sampler param `name` (as the panel
;; shows it: start/end in percent), or nil. (0 is a value: compare with nil.)
(def sampler-variant-value (name)
  (let ((pad (pv/pads-authoring-pad)))
    (if pad (pv/pad-variant-value-of pad name) nil)))

;; The focused variant's start or end (`name`) in seconds, or nil.
(def sampler-variant-time (name d)
  (let ((v (sampler-variant-value name)))
    (if (= v nil) nil (* (/ v 100) d.sample-duration))))

;; The start or end the waveform shows, in seconds: the focused variant's,
;; else `fallback`.
(def sampler-shown-time (name d fallback)
  (let ((t (sampler-variant-time name d)))
    (if (= t nil) fallback t)))

(def sampler-set-variant-start-end (pad start-seconds end-seconds duration)
  (host-command "set-pad-variant-values"
    (dict :group-id pad.group.gid :note pad.note
          :params (list "start" "end")
          :values (list (* 100 (/ start-seconds duration))
                        (* 100 (/ end-seconds duration))))))

(def sampler-set-start-end (inst start-seconds end-seconds duration)
  (if (> duration 0)
    (let ((updates (list
          (dict :param-idx 2 :value (* 100 (/ start-seconds duration)))
          (dict :param-idx 3 :value (* 100 (/ end-seconds duration)))))
          (pad (pv/pads-authoring-pad)))
      (if pad
        (sampler-set-variant-start-end pad start-seconds end-seconds duration)
      (if (pc/instrument-rack-target? inst)
        (host-command
          (if (pc/instrument-key-lock-authoring-active?)
            "set-rack-slot-instrument-key-lock-batch"
            (if (seq-has-selection?)
              "set-rack-slot-instrument-plock-batch"
              "set-rack-slot-instrument-param-batch"))
          (dict :track (get inst :rack-track)
                :slot (get inst :rack-slot)
                :notes key-lock-view.notes
                :updates updates
                :gesture "sampler-range"
                :label "Set sampler range"))
        (host-command
          (if (pc/instrument-key-lock-authoring-active?)
            "set-instrument-key-lock-batch"
            (if (seq-has-selection?)
              "set-instrument-plock-batch"
              "set-instrument-param-batch"))
          (dict :track (get inst :track)
                :notes key-lock-view.notes
                :updates updates
                :gesture "sampler-range"
                :label "Set sampler range")))))))

(def sampler-clamp-start (next-start duration)
  (max 0 (min next-start (max 0 (- duration sampler-view.duration)))))

(def sampler-clamp-duration (next-duration duration)
  (max 0.001 (min next-duration (max 0.001 duration))))

(def handle-sampler-waveform-action (inst event duration)
  (match event.type
    :set-cursor
    (set! sampler-view.cursor-time event.time)
    :set-selection
    (sampler-set-start-end inst event.start event.end duration)
    :begin-marker-drag
    (set! sampler-view.active-marker (if (= event.marker :start) "start" "end"))
    :end-marker-drag
    (set! sampler-view.active-marker "none")
    :clear-selection
    (sampler-set-start-end inst 0 duration duration)
    :scroll-view
    (set! sampler-view.start (sampler-clamp-start (+ sampler-view.start event.delta-time) duration))
    :zoom-view
    (let ((cur-duration (if (= sampler-view.duration 0) duration sampler-view.duration)))
      (let ((anchor-ratio (/ (- event.anchor-time sampler-view.start) cur-duration))
            (next-duration (sampler-clamp-duration (/ cur-duration event.factor) duration)))
        (set! sampler-view.duration next-duration)
        (set! sampler-view.start (sampler-clamp-start (- event.anchor-time (* anchor-ratio next-duration)) duration))))
    :select-slice
    (do
      (set! sampler-view.selected-slice event.index)
      (set! sampler-view.cursor-time event.time))
    :add-slice
    (sampler-edit-slice inst :add event)
    :move-slice
    (do
      (set! sampler-view.selected-slice event.index)
      (sampler-edit-slice inst :move event))
    :delete-slice
    (sampler-edit-slice inst :delete event)
    :end-slice-drag
    (sampler-finish-slice-edit inst)
    _
    nil))

(def sampler-edit-slice (inst operation event)
  (host-command "edit-sampler-slice"
    (dict :track (if (pc/instrument-rack-target? inst) (get inst :rack-track) (get inst :track))
          :rack-slot (if (pc/instrument-rack-target? inst) (get inst :rack-slot) -1)
          :operation operation
          ;; 0 is falsey here, so a plain `(if (get event :index) ...)` would
          ;; send -1 for slice 0 and the host would drop the edit.
          :index (if (= (get event :index) nil) -1 (get event :index))
          :time (get event :time)
          :gesture "sampler-slice"
          :label "Edit sampler slice")))

(def sampler-finish-slice-edit (inst)
  (host-command "edit-sampler-slice"
    (dict :track (if (pc/instrument-rack-target? inst) (get inst :rack-track) (get inst :track))
          :rack-slot (if (pc/instrument-rack-target? inst) (get inst :rack-slot) -1)
          :operation :commit
          :index -1
          :time 0
          :gesture "sampler-slice"
          :label "Edit sampler slice")))

(def sampler-panel-drop-types (inst)
  (list "sample" "audio-clip" "audio-region" "instrument" "instrument-preset" "sound"))

(def sampler-panel-drop-meta (inst)
  (if (pc/instrument-rack-target? inst)
    (dict :kind "rack-selected-sampler"
          :track (get inst :rack-track)
          :slot (get inst :rack-slot))
    (dict :kind "sampler-panel" :track (get inst :track))))

;; Public and NOT renamed: crates/eseqlisp/src/editor/tests.rs
;; (inspect_source_span_opens_sampler_base_knob_fixture) searches this file's
;; TEXT for the literal header "(def sampler-param-knob" — keep it
;; byte-identical.
(def sampler-param-knob (p key)
  (pc/instrument-param-mod-wrapper p (str key "-mod-wrapper")
    (subtree :key (str key (pc/instrument-param-control-key-mode p))
      (knob-number :label (substring (sampler-param-display-name p) 0 12)
        :value (pc/fx-param-value p)
        :min (pc/instrument-param-control-min p) :max (pc/instrument-param-control-max p) :decimals 1
        :base-value (pc/instrument-param-base-value-prop p)
        :base-min (pc/instrument-param-base-min-prop p) :base-max (pc/instrument-param-base-max-prop p)
        :mod-offset (pc/param-mod-offset p)
        :mod-scale (pc/param-mod-scale p)
        :unit (pc/param-control-unit false p)
        :mod-range-0-slot (pc/instrument-param-knob-mod-slot-prop p 0) :mod-range-0-depth (pc/instrument-param-knob-mod-depth-prop p 0)
        :mod-range-1-slot (pc/instrument-param-knob-mod-slot-prop p 1) :mod-range-1-depth (pc/instrument-param-knob-mod-depth-prop p 1)
        :mod-range-2-slot (pc/instrument-param-knob-mod-slot-prop p 2) :mod-range-2-depth (pc/instrument-param-knob-mod-depth-prop p 2)
        :mod-range-3-slot (pc/instrument-param-knob-mod-slot-prop p 3) :mod-range-3-depth (pc/instrument-param-knob-mod-depth-prop p 3)
        :mod-range-4-slot (pc/instrument-param-knob-mod-slot-prop p 4) :mod-range-4-depth (pc/instrument-param-knob-mod-depth-prop p 4)
        :mod-range-5-slot (pc/instrument-param-knob-mod-slot-prop p 5) :mod-range-5-depth (pc/instrument-param-knob-mod-depth-prop p 5)
        :mod-range-6-slot (pc/instrument-param-knob-mod-slot-prop p 6) :mod-range-6-depth (pc/instrument-param-knob-mod-depth-prop p 6)
        :mod-range-7-slot (pc/instrument-param-knob-mod-slot-prop p 7) :mod-range-7-depth (pc/instrument-param-knob-mod-depth-prop p 7)
        :mod-range-8-slot (pc/instrument-param-knob-mod-slot-prop p 8) :mod-range-8-depth (pc/instrument-param-knob-mod-depth-prop p 8)
        :mod-range-9-slot (pc/instrument-param-knob-mod-slot-prop p 9) :mod-range-9-depth (pc/instrument-param-knob-mod-depth-prop p 9)
        :selected-mod-slot (pc/instrument-selected-mod-slot-prop p)
        :font-size 10.5 :label-font-size 10
        :text-color :dim :label-color :dim
        :plock-active (pc/param-plock-active-prop false p)
        :plock-default (pc/param-plock-default false p)
        :plock-color-r (pc/param-plock-color-r)
        :plock-color-g (pc/param-plock-color-g)
        :plock-color-b (pc/param-plock-color-b)
        :width 5.5 :height 2.8
        :knob-size 2.0
        :on-change (lambda (v) (pc/instrument-set-param-control-value p v))))))


(def sampler-param-number-picker (p key)
  (pc/instrument-param-mod-wrapper p (str key "-mod-wrapper")
    (subtree :key (str key (pc/instrument-param-control-key-mode p))
      (h-stack :align :baseline :gap 0.35
        (label (sampler-param-display-name p) :font-size 10 :color :white :bg :transparent)
        (number-picker
          :value (pc/fx-param-value p)
          :noui true
          :min (pc/instrument-param-control-min p) :max (pc/instrument-param-control-max p) :decimals 1
          ;; Tuning by mouse lands on whole semitones; typing (or a Shift
          ;; drag) still reaches the cents in between.
          :drag-snap (if (sampler-base-note-param? p) 1 0)
          :font-size 10.5
          :text-color :dim :edit-color :yellow
          :plock-active (pc/param-plock-active-prop false p)
          :plock-color-r (pc/param-plock-color-r)
          :plock-color-g (pc/param-plock-color-g)
          :plock-color-b (pc/param-plock-color-b)
          :text-align :left
          :width 4.0 :height 1.0
          :on-change (lambda (v) (pc/instrument-set-param-control-value p v)))))))

(def sampler-param-button (p key)
  (subtree :key key
    (v-stack :align :center :gap 0.5
      (label (substring (get p :name) 0 12) :font-size 10 :color :dim :bg :transparent)
      (button (if (pc/fx-param-on? p) "ON" "OFF")
        :width 3.2 :height 1.5 :padding 0 :font-size 10
        :background-color (if (pc/fx-param-on? p) :control-on-bg :sampler-toggle-off-bg)
        :color (if (pc/fx-param-on? p) :control-on-fg :dim)
        :border-color :transparent
        :plock-active (pc/param-plock-active-prop false p)
        :plock-color-r (pc/param-plock-color-r)
        :plock-color-g (pc/param-plock-color-g)
        :plock-color-b (pc/param-plock-color-b)
        :on-click |x y r| (pc/fx-set-instrument-value p (if (pc/fx-param-on? p) 0 1))))))

(def sampler-param-dropdown (p key)
  (subtree :key key
    (v-stack :align :center :gap 0.5
      (label (substring (get p :name) 0 12) :font-size 10 :color :dim :bg :transparent)
      (dropdown :value (pc/param-option-label false p)
        :value-index (pc/param-option-index false p)
        :options (get p :options)

        :bg-color :sampler-dropdown-bg
        :border-color :gray
        :border-width 0.05
        :plock-active (pc/param-plock-active-prop false p)
        :plock-color-r (pc/param-plock-color-r)
        :plock-color-g (pc/param-plock-color-g)
        :plock-color-b (pc/param-plock-color-b)
        :on-change (lambda (v) (pc/fx-set-instrument-option p v))
        :width 6.8 :height 1.0 :font-size 9))))

(def sampler-gate-button ()
  (let ((t selection.track)
        (gate (if t t.gate false)))
    (v-stack :align :center :gap 0.5
      (label "gate" :font-size 10 :color :dim :bg :transparent)
      (button (if gate "ON" "OFF")
        :width 3.2 :height 1.5 :padding 0 :font-size 10
        :background-color (if gate :control-on-bg :sampler-toggle-off-bg)
        :border-color :transparent
        :color (if gate :control-on-fg :dim)
        :on-click |x y r| (do (eseq.seq-core-state/cool-off-follow) (seq-set-track-param :gate (if gate 0 1)))))))

(def sampler-param-control (p)
  (let ((key (if (get p :idx)
          (str "sampler-param-" (get p :idx))
          (str "sampler-param-" (get p :name)))))
    (if (get p :boolean)
      (sampler-param-button p key)
      (if (get p :options)
        (sampler-param-dropdown p key)
        (sampler-param-knob p key)))))

(def sampler-param-control-number-picker (p)
  (let ((key (if (get p :idx)
          (str "sampler-param-" (get p :idx))
          (str "sampler-param-" (get p :name)))))
    (if (get p :boolean)
      (sampler-param-button p key)
      (if (get p :options)
        (sampler-param-dropdown p key)
        (sampler-param-number-picker p key)))))

(def sampler-param-by-name (params name)
  (nth (filter |p| (= (get p :name) name) params) 0))

(def sampler-base-note-param? (p)
  (= (get p :control) "base-note"))

;; The Beats `decay` param fades each warp slice out from its transient (0 =
;; slices sustain); the bare name read like an amp-envelope control.
(def sampler-param-display-name (p)
  (if (sampler-base-note-param? p)
    "base"
    (if (= (get p :name) "decay")
      "slice decay"
      (get p :name))))

;; Slice mode replaces the old `slice` dropdown: the Classic/Slice switch left
;; of the waveform is the only way to reach it. The mode is a two-value enum
;; (off / transient); markers are fine-tuned by dragging, not by a detector
;; picker.
(def sampler-slice-mode-param (params)
  (sampler-param-by-name params "slice"))

(def sampler-slice-active? (params)
  (let ((mode (sampler-slice-mode-param params)))
    (and mode (not (= (pc/fx-param-text-value-for false mode) "off")))))

(def sampler-mode-cell (mode text label active)
  (button text
    :width 5.2 :height 2.8 :padding 0 :font-size 9
    :background-color :transparent
    :active active
    :active-color :yellow
    :border-color :transparent
    :color :dimmer
    :plock-active (pc/param-plock-active-prop false mode)
    :plock-color-r (pc/param-plock-color-r)
    :plock-color-g (pc/param-plock-color-g)
    :plock-color-b (pc/param-plock-color-b)
    :on-click |x y r| (if active nil (pc/fx-set-instrument-option mode label))))

(def sampler-mode-switch (params)
  (let ((mode (sampler-slice-mode-param params)))
    (if mode
      (subtree :key "sampler-mode-switch"
        (v-stack :debug-name "sampler-mode-switch" :gap 0.18 :align :center :padding 0.2
          (sampler-mode-cell mode "classic" "off" (not (sampler-slice-active? params)))
          (sampler-mode-cell mode "slice" "transient" (sampler-slice-active? params))))
      (box :width 0.01 :height 0.01))))

(def sampler-small-params (params)
  ;; start/end are dead in slice mode: `resolve_slice` (audio/params.rs)
  ;; overwrites both on every trigger unless the step carries an explicit
  ;; start/end p-lock, and slices are detected across the whole sample rather
  ;; than inside that window. Showing editable fields that change nothing you
  ;; hear is worse than showing none, so they go with `loop`/`xfade`.
  (let ((sliced (sampler-slice-active? params)))
    (filter |p|
      (let ((name (get p :name)))
        (or (sampler-base-note-param? p)
            (= name "attack")
            (= name "release")
            (and (not sliced) (= name "start"))
            (and (not sliced) (= name "end"))))
      params)))

(def sampler-main-params (params)
  (let ((sliced (sampler-slice-active? params)))
  (filter |p|
    (let ((name (get p :name)))
      (and (not (= name "enabled"))
        ;; Loop/xfade shape one continuous playback window; in slice mode every
        ;; trigger is a bounded region picked by note, so they have no meaning.
        (not (and sliced (= name "loop")))
        (not (and sliced (= name "xfade")))
        (not (= name "warp"))
        (not (= name "mode"))
        (not (= name "bpm"))
        (not (= name "preserve"))
        (not (= name "fill"))
        (not (= name "slice"))
        (not (= name "sens"))
        (not (= name "slice base"))
        (not (sampler-base-note-param? p))
        (not (= name "attack"))
        (not (= name "release"))
        (not (= name "start"))
        (not (= name "end"))
        (not (= name "decay"))))
    params)))

(def sampler-bpm-control (p)
  (h-stack :gap 0.65 :align :start
    (pc/instrument-param-mod-wrapper p "sampler-param-bpm-mod-wrapper"
      (subtree :key (str "sampler-param-bpm" (pc/instrument-param-control-key-mode p))
        (knob-number :label "bpm"
          :value (pc/fx-param-value p)
          :min (pc/instrument-param-control-min p) :max (pc/instrument-param-control-max p) :decimals 1
          :base-value (pc/instrument-param-base-value-prop p)
          :base-min (pc/instrument-param-base-min-prop p) :base-max (pc/instrument-param-base-max-prop p)
          :mod-offset (pc/param-mod-offset p)
          :mod-scale (pc/param-mod-scale p)
          :unit (pc/param-control-unit false p)
          :mod-range-0-slot (pc/instrument-param-knob-mod-slot-prop p 0) :mod-range-0-depth (pc/instrument-param-knob-mod-depth-prop p 0)
          :mod-range-1-slot (pc/instrument-param-knob-mod-slot-prop p 1) :mod-range-1-depth (pc/instrument-param-knob-mod-depth-prop p 1)
          :mod-range-2-slot (pc/instrument-param-knob-mod-slot-prop p 2) :mod-range-2-depth (pc/instrument-param-knob-mod-depth-prop p 2)
          :mod-range-3-slot (pc/instrument-param-knob-mod-slot-prop p 3) :mod-range-3-depth (pc/instrument-param-knob-mod-depth-prop p 3)
          :mod-range-4-slot (pc/instrument-param-knob-mod-slot-prop p 4) :mod-range-4-depth (pc/instrument-param-knob-mod-depth-prop p 4)
          :mod-range-5-slot (pc/instrument-param-knob-mod-slot-prop p 5) :mod-range-5-depth (pc/instrument-param-knob-mod-depth-prop p 5)
          :mod-range-6-slot (pc/instrument-param-knob-mod-slot-prop p 6) :mod-range-6-depth (pc/instrument-param-knob-mod-depth-prop p 6)
          :mod-range-7-slot (pc/instrument-param-knob-mod-slot-prop p 7) :mod-range-7-depth (pc/instrument-param-knob-mod-depth-prop p 7)
          :mod-range-8-slot (pc/instrument-param-knob-mod-slot-prop p 8) :mod-range-8-depth (pc/instrument-param-knob-mod-depth-prop p 8)
          :mod-range-9-slot (pc/instrument-param-knob-mod-slot-prop p 9) :mod-range-9-depth (pc/instrument-param-knob-mod-depth-prop p 9)
          :selected-mod-slot (pc/instrument-selected-mod-slot-prop p)
          :font-size 10.5 :label-font-size 10
          :text-color :dim :label-color :dim
          :plock-active (pc/param-plock-active-prop false p)
          :plock-default (pc/param-plock-default false p)
          :plock-color-r (pc/param-plock-color-r)
          :plock-color-g (pc/param-plock-color-g)
          :plock-color-b (pc/param-plock-color-b)
          :width 6.0 :height 2.80
          :knob-size 2.0
          :on-change (lambda (v) (pc/instrument-set-param-control-value p v)))))
   
    )
  )

(def sampler-param-pickers (params inst)
  (h-stack :debug-name "sampler-small-param-row" :gap 0.85 :padding 0.55 :align :center
    (each (sampler-small-params params) |p pi|
      (sampler-param-control-number-picker p))))

(def sampler-slice-controls (params)
  (if (sampler-slice-active? params)
    (h-stack :debug-name "sampler-slice-enabled-params" :gap 0.85 :align :start
      (sampler-param-control (sampler-param-by-name params "sens"))
      (sampler-param-control (sampler-param-by-name params "slice base")))
    (box :width 0.01 :height 0.01)))

(def sampler-param-knobs (params inst)
  (h-stack :debug-name "sampler-main-param-row" :gap 0.45 :padding 0.13 :align :start
    (box :width 0.1)
    (sampler-gate-button)
    (each (sampler-main-params params) |p pi|
      (sampler-param-control p))
    (sampler-slice-controls params)
      (sampler-param-control (sampler-param-by-name params "warp"))
      (sampler-param-control (sampler-param-by-name params "mode"))
      (sampler-param-control (sampler-param-by-name params "preserve"))
      (sampler-param-control (sampler-param-by-name params "fill"))
      (sampler-param-control (sampler-param-by-name params "decay"))
      (sampler-bpm-control (sampler-param-by-name params "bpm"))
      ))

;; Slice markers (none outside slice mode).
(def sampler-visible-slices (slicing d)
  (if slicing d.slices (list)))

;; Parallel to slices — 1 where sensitivity keeps the marker as a real slice
;; boundary, 0 where it is deactivated (drawn dim, played through).
(def sampler-visible-slice-active (slicing d)
  (if slicing d.slice-active (list)))

;; No start/end control in slice mode means no start/end overlay either: the
;; markers and selection shading are just the graphical form of the same
;; discarded value.
;; A focused pad variant that sets the edge shows its own (a plain value: the
;; waveform re-renders as the variant changes); else the sampler's, bound.
(def sampler-selection-start-prop (slicing d)
  (if slicing nil
    (let ((t (sampler-variant-time "start" d)))
      (if (= t nil) #'d.start-time t))))

(def sampler-selection-end-prop (slicing d)
  (if slicing nil
    (let ((t (sampler-variant-time "end" d)))
      (if (= t nil) #'d.end-time t))))

;; The sampler's waveform: d's sample (d the sampler device, a track's or a
;; rack slot's), its slices and playback window. The picked slice is bound
;; (the waveform binds no other view prop).
(def sampler-waveform (inst d)
  (let ((duration d.sample-duration)
        (slicing (sampler-slice-active? (get inst :synth))))
    (subtree :key (str "sampler-waveform-" d.sample-buffer)
      ;; Right-click saves the range as a region. Not in slice mode, which
      ;; has no range and where a right-click on a marker deletes it.
      (apply box :width 89.7 :height 5.2 :padding 0.2
        (append
          (prop-if :on-right-click (if slicing nil |event| (open-sampler-region-menu inst d event)))
          (list
        (waveform
          :height 3.6
          :header-height 0.3
          :ruler-font-size 8
          :ruler-color :dimmer
          :ruler-bg :sampler-control-bg
          :grid-major-color :sampler-grid
          :grid-minor-color :black
          :bg :sampler-control-bg
          :focusable true
          ;; Slice mode turns the body into a slice picker: no
          ;; range drag, and no start/end handles to grab.
          :slice-select slicing
          :marker-selection (not slicing)
          :active-slice #'sampler-view.selected-slice
          :active-marker sampler-view.active-marker
          :marker-color :dim
          :active-marker-color :widget-knob-filled
          :waveform-color :yellow
          :inactive-waveform-color '(rgba 0.25 0.25 0.25 1)
          :buffer d.sample-buffer
          :view-start sampler-view.start
          :view-duration (if (= sampler-view.duration 0) duration sampler-view.duration)
          :cursor-time sampler-view.cursor-time
          :playhead-time #'d.playhead
          :slices (sampler-visible-slices slicing d)
          :slice-active (sampler-visible-slice-active slicing d)
          :selection-start (sampler-selection-start-prop slicing d)
          :selection-end (sampler-selection-end-prop slicing d)
          :time-ruler (dict :mode :seconds)
          :on-action |event| (handle-sampler-waveform-action inst event duration))))))))

(def sampler-panel-content (inst)
  (let ((d (dv/inst-device inst))
      (body
        (v-stack :gap 0.2
          (box :background-color :instrument-control-bg :corner-radius 10
            (v-stack :gap 0.0
              (box :height 0.01)
              (h-stack :debug-name "sampler-waveform-row" :gap 0.35 :align :start
                (sampler-mode-switch (get inst :synth))
                (v-stack :gap 0.0
                  (if (and d d.sample-buffer)
                    (sampler-waveform inst d)
                    (box :width 75 :height 4.2 :h-align :center :v-align :center
                      (label "No sample" :font-size 12 :color :dim :bg :transparent)))
                  (h-stack :gap 0.8 :align :center
                    (sampler-param-pickers (get inst :synth) inst)
                    (sampler-chop-button inst))))))
          (sampler-param-knobs (get inst :synth) inst)
          (sampler-region-context-menu))))
    (if (pv/pads-tab-active?)
      (h-stack :debug-name "sampler-pads-inline-body" :height :fill :gap 0.45 :align :stretch
        (pv/pads-tab-panel inst)
        body)
      (if instrument-view.mods-open
        (h-stack :debug-name "sampler-mods-inline-body" :height :fill :gap 0.45 :align :stretch
          (im/mod-control-panel inst)
          body)
        body))))

(def sampler-panel (inst)
  (box :background (pf/panel-surface) :color :instrument-panel-bg :header :fx-panel-header-bg :selected-header :fx-panel-header-selected-bg :selected 0 :padding 0
    :height st/fx-fixed-panel-height
    :debug-name "sampler-panel"
    :part "instrument/panel" :device (get inst :display-name)
    :hover-info (pf/fx-latency-hover-info 0 0)
    :drop-types (sampler-panel-drop-types inst)
    :drop-meta (sampler-panel-drop-meta inst)
    :drop-hover-border-color :mixer-strip-selected-border
    :on-drop (lambda (event)
      (if (pc/instrument-rack-target? inst)
        (ip/rack-selected-instrument-drop event)
        (eseq.browser/drop-sound-on-track event)))
    (v-stack :gap 0 :height :fill
      (box :debug-name "sampler-header-box" :width :fill :height 1 :padding 0 :v-align :center :h-align :start
        (h-stack :gap 0.5 :align :center :width :fill
          (pf/fx-panel-header-leading-spacer)
          (ep/enabled-toggle (ep/enabled-param (get inst :synth)) false "sampler-enabled")
          (label "Sampler" :v-align :center :font-size 11 :color :white :bg :transparent)
          (ep/instrument-synth-button)
          (ep/instrument-mods-toggle-button)
          (ep/instrument-pads-button)
          (box :flex 1 :height 0.15)
          (ep/instrument-sound-binding-badge inst)
          (ip/instrument-polyphony-control)
          (pf/instrument-header-actions-menu inst)
          (box :width 0.25 :height 0.1)))
      (pf/fx-panel-body "sampler-panel-content"
        (sampler-panel-content inst)))))
