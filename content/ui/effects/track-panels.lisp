;; Track-level parameter, accumulator, and parameter-lock panels.
(module eseq.effects.track-panels)

(import eseq.kinds :refer (selection transport project mute-group-options lock-param!
                           mod-role-options mod-steps-options unlock-param! lock-rack-macro! unlock-rack-macro! stamp-variant!))
(import eseq.view-kit :refer (index-of color-rgba rgb-part track-color-part))
(import eseq.effects.state :as st)
(import eseq.effects.devices :as dv)
(import eseq.effects.param-controls :as pc)
(import eseq.effects.pad-variants :as pv)
(import eseq.drum-rack-v2)
;; The header pill + chip *step* shares with the *processes* dock.
(import eseq.panel-header :as header)
(import eseq.effects.scale-editor :as se)

(export plock-table
        poly?
        plock-row-selected?
        clear-plock-row!
        delete-selected-plock-row
        plock-chip-click
        track-plocks-panel
        step-parameters-panel
        step-strip-panel
        track-parameters-panel
        track-settings-block
        open-mod-roles
        toggle-polyphony
        open-polyphony-menu
        apply-polyphony-to-all-scenes
        polyphony-context-menu)

;; src/ui/input.rs reads plock-row-selected? by its qualified name.

;; The drum rack slot the track settings and the instrument header edit: the
;; current rack's selected slot (a rack's voices are its slots'), else nil.
(def settings-rack-slot ()
  (let ((t selection.track) (i selection.rack-slot))
    (if (and t t.rack (>= i 0)) (dv/rack-slot-device t.index i) nil)))

;; Whether the edited owner plays polyphonically (a rack slot: more than one
;; voice), and its voices.
(def poly? ()
  (let ((sd (settings-rack-slot)) (t selection.track))
    (if sd (> sd.voices 1) (if t t.poly false))))

(def voices ()
  (let ((sd (settings-rack-slot)) (t selection.track))
    (if sd sd.voices (if t t.max-polyphony 1))))

;; Both track settings and the instrument header edit the same selected owner.
;; Rack playback uses the slot's voice count, not the parent track's poly flag.
(def toggle-polyphony ()
  (do
    (eseq.seq-core-state/cool-off-follow)
    (if (settings-rack-slot)
      (host-command "set-rack-slot-max-polyphony"
        (dict :track selection.track.index :slot selection.rack-slot
              :value (if (poly?) 1 6)))
      (seq-set-track-param :poly (if (poly?) 0 1)))))

;; Right-click on the mono/poly button: copy just this choice to every scene.
;; The menu is an overlay, so the *fx* buffer renders it once; the button only
;; sets this state. The target (the track's position, the rack slot or -1) is
;; captured at open time so a selection change while the menu is up cannot
;; redirect it.
(def-kind polyphony-menu
  :key ()
  :state ((open false)
          (col 0)
          (row 0)
          (track -1)
          (rack-slot -1)))

(def open-polyphony-menu (event)
  (let ((t selection.track))
    (set! polyphony-menu.track (if t t.index -1))
    (set! polyphony-menu.rack-slot (if (settings-rack-slot) selection.rack-slot -1))
    (set! polyphony-menu.col (get event :col))
    (set! polyphony-menu.row (get event :row))
    (set! polyphony-menu.open true)))

(def apply-polyphony-to-all-scenes ()
  (do
    (set! polyphony-menu.open false)
    (host-command "apply-polyphony-to-all-scenes"
      (if (>= polyphony-menu.rack-slot 0)
        (dict :track polyphony-menu.track :rack-slot polyphony-menu.rack-slot)
        (dict :track polyphony-menu.track)))))

(def polyphony-context-menu ()
  (context-menu :is-open polyphony-menu.open
    :anchor-col polyphony-menu.col :anchor-row polyphony-menu.row
    :on-close (lambda () (set! polyphony-menu.open false))
    (menu-item (str "Apply " (if (poly?) "poly" "mono") " to all scenes")
      :key "polyphony-apply-all-scenes"
      :on-select (lambda (event) (apply-polyphony-to-all-scenes)))))

(def mute-group-value (label)
  (if (= label "1") 1
    (if (= label "2") 2
      (if (= label "3") 3
        (if (= label "4") 4
          (if (= label "5") 5
            (if (= label "6") 6
              (if (= label "7") 7
                (if (= label "8") 8
                  0)))))))))

(def set-timebase (label)
  (do
    (eseq.seq-core-state/cool-off-follow)
    (if (seq-has-selection?)
      (seq-plock-timebase label)
      (seq-set-timebase label))))

;; A track setting's (timebase, swing, swing-resolution) p-lock at the
;; displayed step: its `(dict :name :value)` row of t.setting-locks, else
;; nil. Each lockable control reads it in its own subtree, so a lock coming
;; or going re-renders that control alone.
(def setting-lock (t name)
  (first (filter (lambda (row) (= (get row :name) name)) t.setting-locks)))

;; The p-lock table (selection.plock-rows, eseq.kinds' plock-row). A device
;; param's or rack macro's lock edits through its kind setters; any other
;; row through the table's host commands, addressed by r.address.

(def plock-set-value (r v)
  (do
    (eseq.seq-core-state/cool-off-follow)
    (cond
      (r.param (lock-param! r.param (list r.step) v))
      (r.rack-macro (lock-rack-macro! r.rack-macro (list r.step) v))
      (else (host-command "set-track-plock-entry" (merge r.address :value v))))))

(def plock-set-option (r label)
  (do
    (eseq.seq-core-state/cool-off-follow)
    (if r.param
      (let ((i (index-of r.options label)))
        (if (< i 0) nil (lock-param! r.param (list r.step) i)))
      (host-command "set-track-plock-entry-option" (merge r.address :label label)))))

(def plock-clear (r)
  (cond
    (r.param (unlock-param! r.param (list r.step)))
    (r.rack-macro (unlock-rack-macro! r.rack-macro (list r.step)))
    (else (host-command "clear-track-plock-entry" r.address))))

;; The p-lock table's selected row (its index in selection.plock-rows), -1
;; none.
(def-kind plock-table
  :key ()
  :state ((row -1)))

(def plock-param-col-width 6.45)
(def plock-lock-col-width 6.35)
(def plock-def-col-width 4.25)
(def plock-col-gap 0.22)

(def plock-row-selected? ()
  (and (>= plock-table.row 0)
       (< plock-table.row (len selection.plock-rows))))

;; Deselect the table's row (an effect selection takes the delete key).
(def clear-plock-row! ()
  (if (= plock-table.row -1) false (set! plock-table.row -1)))

(def delete-selected-plock-row ()
  (if (plock-row-selected?)
    (let ((rows selection.plock-rows)
          (idx plock-table.row)
          (r (nth rows idx)))
      (if (= r.source "preview")
        (set! plock-table.row -1)
        (let ((next-count (- (len rows) 1)))
          (do
            (plock-clear r)
            (set! plock-table.row
              (if (<= next-count 0)
                -1
                (min idx (- next-count 1))))))))
    nil))

;; The def chip's color: the theme's p-lock base, as an :rgb.
(def plock-base-color ()
  (let ((b THEME.plock_base))
    (rgb (nth b 0) (nth b 1) (nth b 2))))

;; Stamp chip v's variant (nil: the def chip) onto the selected steps, or
;; preview its locks with none selected.
(def plock-chip-click (v)
  (do
    (eseq.seq-core-state/cool-off-follow)
    (set! plock-table.row -1)
    (if (> (len selection.steps) 0)
      (stamp-variant! selection.track selection.steps v)
      (host-command "preview-plock-variant" (dict :label (if v v.label "def"))))))

;; The chip label a step plays: its variant's, "def" with none.
(def plock-step-chip-label (s)
  (if s.variant s.variant.label "def"))

;; Whether any selected step plays the chip `chip-label`.
(def plock-selection-plays? (chip-label)
  (> (len (filter |s| (= (plock-step-chip-label s) chip-label) selection.steps)) 0))

;; Whether chip `chip-label` lights: with steps selected, every chip a
;; selected step plays (a mixed selection lights several); else the chip
;; the table shows (the selected or previewed variant).
(def plock-chip-current? (chip-label)
  (if (> (len selection.steps) 0)
    (plock-selection-plays? chip-label)
    (= selection.plock-variant chip-label)))

;; Remove every variant lock from the selected steps (one undo entry).
(def plock-clear-selection ()
  (do
    (eseq.seq-core-state/cool-off-follow)
    (set! plock-table.row -1)
    (stamp-variant! selection.track selection.steps nil)))

;; With steps selected: how many, and a clear button for their locks. The
;; chips below light the variants they play.
(def plock-selection-bar ()
  (let ((n (len selection.steps))
        (locked (> (len (filter |s| s.variant selection.steps)) 0)))
    (h-stack :debug-name "track-plock-selection-bar" :width :fill :gap 0.3 :align :center
      (label (str n (if (= n 1) " step selected" " steps selected"))
        :flex 1 :font-size 8.5 :color :dim :bg :transparent)
      (button "clear p-locks" :debug-name "track-plock-clear"
        :variant :ghost
        :disabled (not locked)
        :height 1.0 :font-size 8.5
        :on-click (lambda (event) (plock-clear-selection))))))

;; A variant chip (v, one of the track's variants), or the def chip (nil).
(def plock-chip (v)
  (let ((chip-label (if v v.label "def"))
      (color (if v v.color (plock-base-color)))
      (current (plock-chip-current? chip-label))
      (c (color-rgba color 1.0)))
    (box :debug-name (str "track-plock-chip-" (if v "variant" "def") "-" chip-label)
      :height 1.0
      :width 4.00
      :align :baseline
      :padding 0.014
      :background-color (if current
        (color-rgba color 0.11)
        :mixer-strip-bg
        )
      :border-width (if current 0.75 0.35)
      :border-color (if current c :mixer-strip-selected-bg)
      :corner-radius 4
      :on-click |x y r| (plock-chip-click v)
      (h-stack :gap 0.16 :align :baseline
        (box :width 0.18 :height 0.28
          :corner-radius 2
          :background-color (if v c :transparent)
          :border-width (if v 0 1)
          :border-color c)
        (box :width 0.2)
        (label (substring (if v v.name "base") 0 6)
          :v-align :baseline
          :align :center :flex 1
          :font-size 10.0 :color (if current :black :dim) :bg :transparent)
        (box :width 0.2 )
        ))))

(def plock-domain-title (domain)
  (if (= domain "inst")
    "INST"
    (if (= domain "seq")
      "SEQ"
      (if (= domain "fx")
        "FX"
        "NEURAL"))))

(def plock-domain-count (domain)
  (len (filter |r| (= r.domain domain) selection.plock-rows)))

;; A rack macro row is named by the macro's own name (rm.name, live while
;; it is renamed); any other row by its name.
(def plock-row-title (r)
  (if r.rack-macro r.rack-macro.name r.name))

(def plock-row-key (idx suffix)
  (str "track-plock-row-" idx "-" suffix))

;; The lock a row shows: its param's or rack macro's value, bound (a drag
;; repaints the row alone), else the row's own.
(def plock-row-value (r)
  (cond
    (r.param #'r.param.value)
    (r.rack-macro #'r.rack-macro.value)
    (else #'r.value)))

(def plock-group-header (domain)
  (box 
    (h-stack :gap 0.35 :align :center
      (label (plock-domain-title domain)
        :font-size 8.5 :color :dim :bg :transparent :width 4.5)
      (box :height 0.05 :width :fill :background-color (rgba 1 1 1 0.10)))))

(def plock-row (r idx)
  (subtree :key (str "track-plock-" idx "-" r.id)
    (box :width :fill
      :height 1.14
      :align :baseline
      :padding 0.07
      :background-color (if (= plock-table.row idx)
        (rgba 0.27 0.78 0.86 0.18)
        (if (= (mod idx 2) 0) (rgba 1 1 1 0.025) :transparent))
      :border-width (if (= plock-table.row idx) 1 0)
      :border-color (rgba 0.27 0.78 0.86 0.55)
      :corner-radius 2
      :on-click |x y r| (set! plock-table.row idx)
      (h-stack :width :fill :gap plock-col-gap :align :center
        (label (substring (plock-row-title r) 0 12)
          :key (plock-row-key idx "param")
          :font-size 9.2 :width plock-param-col-width
          :v-align :center
          :color (if (= plock-table.row idx) :white :dim)
          :bg :transparent)
        (if (= r.source "step")
          (if (> (len r.options) 0)
            (dropdown :value r.text
              :options r.options
              :key (plock-row-key idx "lock")
              :on-change (lambda (v) (plock-set-option r v))
              :width plock-lock-col-width :height 0.98 :font-size 8.4)
            (number-picker :value (plock-row-value r)
              :min r.min :max r.max :decimals 2
              :key (plock-row-key idx "lock")
              :noui true :font-size 9.2 :text-color :yellow :text-align :right
              :on-change (lambda (v) (plock-set-value r v))
              :width plock-lock-col-width :height 1.0))
          (label r.text
            :key (plock-row-key idx "lock")
            :font-size 9.2 :width plock-lock-col-width
            :h-align :right :color :yellow :bg :transparent))
        (label r.default-text
          :key (plock-row-key idx "def")
          :v-align :center
          :font-size 9.2 :width plock-def-col-width
          :h-align :right :color :dark-gray :bg :transparent)))))

(def plock-group (domain)
  (if (> (plock-domain-count domain) 0)
    (v-stack :gap 0.012
      (plock-group-header domain)
      (each selection.plock-rows |r idx|
        (if (= r.domain domain)
          (plock-row r idx)
          (box :height 0))))
    (box :height 0)))

;; ── pad variants (docs/rack-pad-variants-spec.md §6.3) ──
;; A drum-rack member's steps each play one of its pads: the plain pad or a
;; variant. Unlike a p-lock variant (discovered from the locks a step
;; carries), a pad variant is chosen and named on the pads tab; a step only
;; points at it. The chips read as pads: a square swatch and the pad's note.

;; The member's pads: its plain pad, then its variants in pad order.
(def pad-chip-pads (t)
  (if (and t t.pad)
    (cons t.pad (filter |p| (and (= p.track t) (> p.variant 0)) t.pad.group.pads))
    (list)))

(def pad-chip-color (p)
  (if (> p.variant 0)
    (let ((c (pv/pad-variant-rgb p.variant))) (rgb (nth c 0) (nth c 1) (nth c 2)))
    (plock-base-color)))

;; Whether a selected step plays pad p.
(def pad-chip-current? (p)
  (> (len (filter |s| (= (round s.pad-variant) p.variant) selection.steps)) 0))

;; With steps selected: they play pad p (one undo entry). Without: select
;; p on the pads tab, so its knobs edit it.
(def pad-chip-click (p)
  (do
    (eseq.seq-core-state/cool-off-follow)
    (if (> (len selection.steps) 0)
      (seq-set-step-param-plock :pad-variant p.variant)
      (let ((v pv/pad-variant-view)) (set! v.note p.note)))))

(def pad-chip (p)
  (let ((current (pad-chip-current? p))
      (color (pad-chip-color p))
      (c (color-rgba (pad-chip-color p) 1.0)))
    (box :debug-name (str "track-pad-chip-" p.variant)
      :height 1.0 :width 5.2 :align :baseline :padding 0.014
      :background-color (if current (color-rgba color 0.11) :mixer-strip-bg)
      :border-width (if current 0.75 0.35)
      :border-color (if current c :mixer-strip-selected-bg)
      :corner-radius 4
      :v-align :center
      :on-click |x y r| (pad-chip-click p)
      (h-stack :gap 0.16 :align :center
        (box :width 0.2)
        ;; a pad: a small square in the pad's colour (p-lock chips: a bar)
        (box :width 1.0 :height 0.42 :corner-radius 1 :background-color c)
        (label (substring (if (> p.variant 0) (if (= p.name "") (str "v" p.variant) p.name) "plain") 0 6)
          :v-align :center :flex 1
          :font-size 10.0 :color (if current :black :dim) :bg :transparent)
        (box :width 0.2)))))

(def track-pad-variant-strip (t)
  (if (and t t.pad (> (len (pad-chip-pads t)) 1))
    (v-stack :key "track-pad-variant-block" :gap 0.12 :width :fill
      (label "pad" :height 0.9 :bg :transparent :color :dim :font-size 8)
      (subtree :key "track-pad-variant-strip"
        (wrap :width :fill :gap 0.18 :row-gap 0.04 :align :start
          (each (pad-chip-pads t) |p idx|
            (subtree :key (list "track-pad-chip" p)
              (pad-chip p))))))
    (box :height 0)))

(def track-plocks-panel ()
  (let ((t selection.track))
    (box :debug-name "track-plocks-panel" :padding 0.72
      (v-stack :gap 0.30
        (if (and t (> (len selection.steps) 0))
          (plock-selection-bar)
          (box :height 0))

        ;; Variants mint and relabel live while a drag prints locks, so the
        ;; strip is a subtree (the variant list re-renders it, not the lock
        ;; table) and each chip one of its own, keyed by its variant (a
        ;; variant's color or name re-renders its chip; a new variant
        ;; reuses the others).
        (subtree :key "track-plock-variant-strip"
          (wrap :width :fill :gap 0.18 :row-gap 0.04 :align :start
            ;; The def chip (nil), then the track's variants.
            (each (if t (cons nil t.variants) (list)) |v idx|
              (subtree :key (if v (list "track-plock-chip-variant" v) "track-plock-chip-def")
                (plock-chip v)))))
        (track-pad-variant-strip t)
        (if (> (len selection.plock-rows) 0)
          (v-stack :key "track-plock-table" :width :fill :gap 0.1
            (h-stack :key "track-plock-table-header" :width :fill :gap plock-col-gap
              (label "PARAM" :key "track-plock-header-param"
                :font-size 8.2 :width plock-param-col-width :color :dark-gray :bg :transparent)
              (label "LOCK" :key "track-plock-header-lock"
                :font-size 8.2 :width plock-lock-col-width :h-align :right
                :color :dark-gray :bg :transparent)
              (label "DEF" :key "track-plock-header-def"
                :font-size 8.2 :width plock-def-col-width :h-align :right
                :color :dark-gray :bg :transparent))
            (plock-group "inst")
            (plock-group "seq")
            (plock-group "fx")
            (plock-group "neural"))
          )))))

(def step-set-param-direct (mode value)
  ;; The stopped-transport edit path: cursor step, or the p-lock path for a
  ;; selection.
  (do
    (eseq.seq-core-state/cool-off-follow)
    (if (seq-has-selection?)
      (seq-set-step-param-plock
        (eseq.seqv-track-params/seqv-param-keyword mode)
        (eseq.seqv-track-params/seqv-step-param-value mode value))
      (seq-set-step-param
        (eseq.seq-core-state/current-step)
        (eseq.seqv-track-params/seqv-param-keyword mode)
        (eseq.seqv-track-params/seqv-step-param-value mode value)))))

(def step-set-param (mode value)
  ;; Playing with record on: the drag arms live PRINT mode — the value lands
  ;; on the trigger steps the playhead passes, not the cursor step (bead
  ;; eseq-jc9), and only while the mouse is held (step-param-release ends
  ;; it). No cool-off-follow in that branch: the performer is watching the
  ;; playhead, so auto-follow must stay alive. The cursor step rides along
  ;; as the fallback target if the gate races off before dispatch.
  (if (and transport.playing transport.recording)
    (seq-print-step-param
      (eseq.seq-core-state/current-step)
      (eseq.seqv-track-params/seqv-param-keyword mode)
      (eseq.seqv-track-params/seqv-step-param-value mode value))
    (step-set-param-direct mode value)))

(def step-param-release (mode)
  ;; Hold-to-print: mouse-up on a picker ends that param's print
  ;; immediately. A no-op while nothing is latched (plain clicks, stopped
  ;; transport).
  (seq-print-step-param-release
    (eseq.seqv-track-params/seqv-param-keyword mode)))

(def step-duration-print-context? (mode)
  (and (= mode 1) transport.recording transport.playing))

(def step-param-min (mode)
  (if (step-duration-print-context? mode) 0.125
    (if (= mode 3) -48
      (if (= mode 1) 0
        (eseq.seqv-track-params/seqv-param-min mode)))))

(def step-param-max (mode)
  (if (step-duration-print-context? mode) 2
    (if (= mode 3) 48
      (if (= mode 1) 128
        (eseq.seqv-track-params/seqv-param-max mode)))))

;; Retrig rate (mode 8) drags on a log taper: equal drag distance is equal
;; interval, so the top of the range sweeps pitch evenly instead of crawling
;; through the rhythmic decade (docs/step-retrig-spec.md).
(def step-param-taper (mode)
  (if (= mode 8) "log"
    ;; Retrig count (mode 7) is 0..127 with most musical action at low counts.
    ;; Square keeps that range precise without making the first repeat require
    ;; the excessive travel of the old cube curve; 127/inf remains reachable.
    (if (= mode 7) "square" "linear")))

;; The retrig pickers span 0..127 / 1..1024 from a one-row strip; pin their
;; full-travel drag distance so a flick is not the whole range.
(def step-param-drag-rows (mode)
  (if (or (= mode 7) (= mode 8)) 24 0))

;; The value the picker for step param `key` shows: es's (the edited step,
;; selection.edit-step), 0 without one.
(def step-param-binding (es key)
  (if (= es nil)
    0
    (match key
      "transpose" #'es.transpose
      "velocity" #'es.velocity
      "duration" #'es.duration
      "pan" #'es.pan
      "retrig" #'es.retrig
      "retrig-rate" #'es.retrig-rate
      _ 0)))

(def step-param-picker (es mode key width)
  (box 
    :corner-radius 16 :width 12 :padding 0.2 :background-color :mixer-strip-bg 
    (h-stack :align :center :gap 0.24
      (box :width 0.5)
      (label (eseq.seqv-track-params/seqv-param-name mode) :font-size 10 :color :dim :bg :transparent :v-align :center :flex 1)
      (number-picker
        :key (str "step-param-" key) :part "step/param-picker"
        :value (step-param-binding es key)
        :min (step-param-min mode)
        :max (step-param-max mode)
        :taper (step-param-taper mode)
        :drag-rows (step-param-drag-rows mode)
        :decimals (eseq.seqv-track-params/seqv-param-decimals mode)
        :noui true
        :font-size 10
        :text-color :fg
        :on-change (lambda (v) (step-set-param mode v))
        :on-release (lambda () (step-param-release mode))
        :width width
        :height 1.15))))

;; Track t's colour, dimmed while `dim` (as the mixer paints its strips).
(def track-rgba (t dim)
  (rgba (track-color-part t 0 dim) (track-color-part t 1 dim) (track-color-part t 2 dim)
        1.0))

;; Track t's short label: its number and the start of its name (the
;; mixer's collapsed strip spells it so too).
(def track-short-label (t)
  (str (eseq.kinds/track-number t) " " (substring t.name 0 16)))

;; The current track's chip (eseq.panel-header's chip shape). A binding
;; cannot be negated, so the box binds t.audible as :muted with the silenced
;; look on its plain props and the heard look as the "muted" one.
(def step-track-badge ()
  (let ((t selection.track))
    (if t
      (box
        :key "step-track-badge"
        :width 11.55 :height 1.0
        :padding 0
        :corner-radius 38
        :v-align :center
        :muted #'t.audible
        :background-color (track-rgba t true)
        :muted-background-color (track-rgba t false)
        (label (track-short-label t)
          :width 11.55
          :font-size 10
          :v-align :center
          :h-align :center
          :active #'t.audible
          :color :dim
          :active-color :black
          :bg :transparent))
      (box :width 4.55 :height 1.0))))

;; "step N · M selected": the cursor step and the selection's size, in
;; their own subtree (the step panel reads the edit step alone).
(def step-selection-summary ()
  (subtree :key "step-selection-summary-subtree"
    (let ((cursor selection.cursor-step))
      (h-stack :key "step-selection-summary" :gap 0.15 :align :center
        (number-label :key "step-cursor-label"
          :value (if cursor (+ cursor.index 1) 1)
          :prefix "step " :decimals 0 :width 3.3
          :font-size 8 :color :dim :bg :transparent)
        (label "·" :font-size 8 :color :dim :bg :transparent)
        (number-label :key "step-selection-count-label"
          :value (len selection.steps)
          :suffix " selected" :decimals 0 :width 5.0
          :font-size 8 :color :dim :bg :transparent)))))

(def step-parameters-panel ()
  (let ((es selection.edit-step))
  (box :debug-name "step-parameters-panel" :padding 0.5
    (box :padding 0.0
      :background-color :transparent ;:mixer-strip-bg
      :corner-radius 16
      :border-color :transparent ;:mixer-strip-border    
      (v-stack :gap 0.55
        (header/pill
            (step-track-badge)
            (step-selection-summary))
          (v-stack :gap 0.25 
            (h-stack :gap 0.55 :align :center
              (step-param-picker es 3 "transpose" 4.2)
              (step-param-picker es 0 "velocity" 4.2)
              )
            (h-stack :gap 0.55 :align :center
              (step-param-picker es 1 "duration" 4.2)
              (step-param-picker es 4 "pan" 4.2)
              )
            (h-stack :gap 0.55 :align :center
              (step-param-picker es 7 "retrig" 4.2)
              (step-param-picker es 8 "retrig-rate" 4.2)
              ))
        
        
        )
      ))))

;; A member of a drum rack playing a groove: the scheduler replaces track
;; swing with the rack's groove (docs/rack-groove-spec.md, "UI"), so the
;; swing control shows disabled with a hint naming the groove instead of a
;; value that would do nothing.
(def groove-swing-hint (gr)
  (let ((pg gr.pool-groove))
    (v-stack :gap 0.15 :align :center
      (label "swing" :font-size 8 :color :dim :bg :transparent :v-align :center)
      (box :key "track-swing-groove-hint"
        :debug-name "track-swing-groove-hint"
        :width 5.2 :height 1.0 :padding 0
        :h-align :center :v-align :center
        :background-color '(rgba 0.12 0.13 0.14 1.0)
        :corner-radius 3
        (label (str "groove")
          :font-size 8 :color :blue :bg :transparent :v-align :center))
      (label (substring (eseq.drum-rack-v2/pool-groove-label pg) 0 12)
        :font-size 6.5 :color :dim :bg :transparent :v-align :center))))

;; The lockable settings: each shows its lock at the displayed step (the
;; p-lock accent) over the track's own value.
(def swing-resolution-control (t)
  (subtree :key "track-swing-resolution-control"
    (let ((lock (setting-lock t "swing-resolution")))
      (v-stack :align :center :gap 0.15
        (label "swing res" :font-size 8 :color :dim :bg :transparent :v-align :center)
        (dropdown :value (if lock (get lock :value) t.swing-resolution)
          :key "track-swing-resolution"
          :options '("1/16" "1/8" "1/4" "1/2")
          :on-change (lambda (v) (eseq.seq-core-state/cool-off-follow) (seq-set-swing-resolution v))
          :plock-active (if lock 1 0)
          :plock-color-r (pc/param-plock-color-r)
          :plock-color-g (pc/param-plock-color-g)
          :plock-color-b (pc/param-plock-color-b)
          :width 6.0 :height 1.0 :font-size 9)))))

(def swing-control (t)
  (subtree :key "track-swing-control"
    (let ((lock (setting-lock t "swing")))
      (v-stack :gap 0.15 :align :center
        (label "swing" :font-size 8 :color :dim :bg :transparent :v-align :center)
        (number-picker :value (if lock (get lock :value) #'t.swing) :min 50 :max 75 :decimals 1
          :key "track-swing"
          :border-color :none
          :noui false :font-size 10 :text-color :dim
          :plock-active (if lock 1 0)
          :plock-default t.swing
          :plock-color-r (pc/param-plock-color-r)
          :plock-color-g (pc/param-plock-color-g)
          :plock-color-b (pc/param-plock-color-b)
          :on-change (lambda (v) (eseq.seq-core-state/cool-off-follow) (seq-set-track-param :swing v))
          :width 5.2 :height 1.0)))))

(def timebase-control (t)
  (subtree :key "track-timebase-control"
    (let ((lock (setting-lock t "timebase")))
      (v-stack :align :center :gap 0.15
        (label "timebase" :font-size 8 :color :dim :bg :transparent :v-align :center)
        (dropdown :value (if lock (get lock :value) t.timebase)
          :key "track-timebase"
          :options st/seq-timebase-options
          :on-change (lambda (v) (set-timebase v))
          :plock-active (if lock 1 0)
          :plock-color-r (pc/param-plock-color-r)
          :plock-color-g (pc/param-plock-color-g)
          :plock-color-b (pc/param-plock-color-b)
          :width 6.0 :height 1.0 :font-size 9)))))

;; ── The step strip (*step-strip*, the *sequencer* footer; epic eseq-10fh) ──
;; *step* as one row pinned under the track rows: the six step params, the
;; variants as a grid of color swatches, a drum-rack member's pads as
;; another, and the selection's clear button. What does not fit a narrow
;; tile is clipped. The padlock opens the shown step's locks under the row
;; (`strip-lock-list`); the full lock table stays in *step*, which is no
;; longer in the default layout.

;; The step params' icons: small line drawings in one dim ink, blue while
;; `on` (the param is pressed in). A shader cannot read a Lisp global, so
;; each spells the colours. One widget per param; drawing units run -1..1
;; across the box.
;; Velocity: four rising bars.
(defwidget strip-icon-velocity
  :width 1 :height 1
  :state (on)
  :shader
  (sdf/layer
    (sdf/fill (sdf/translate -0.60 0.42 (sdf/rect 0.11 0.14)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (sdf/translate -0.20 0.28 (sdf/rect 0.11 0.28)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (sdf/translate 0.20 0.12 (sdf/rect 0.11 0.44)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (sdf/translate 0.60 -0.04 (sdf/rect 0.11 0.60)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))))

;; Transpose: a note head on a staff line.
(defwidget strip-icon-transpose
  :width 1 :height 1
  :state (on)
  :shader
  (sdf/layer
    (sdf/fill (- (abs (sdf/circle 0.34)) 0.075) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (- (sdf/line -0.85 0.0 -0.34 0.0) 0.07) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (- (sdf/line 0.34 0.0 0.85 0.0) 0.07) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))))

;; Duration: a span between two stops.
(defwidget strip-icon-duration
  :width 1 :height 1
  :state (on)
  :shader
  (sdf/layer
    (sdf/fill (- (sdf/line -0.70 -0.38 -0.70 0.38) 0.075) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (- (sdf/line 0.70 -0.38 0.70 0.38) 0.075) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (- (sdf/line -0.70 0.0 0.70 0.0) 0.075) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))))

;; Pan: a centre line with a dot to one side.
(defwidget strip-icon-pan
  :width 1 :height 1
  :state (on)
  :shader
  (sdf/layer
    (sdf/fill (- (sdf/line 0.0 -0.55 0.0 0.55) 0.07) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (- (abs (sdf/translate -0.50 0.0 (sdf/circle 0.20))) 0.07) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (sdf/translate 0.50 0.0 (sdf/circle 0.22)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))))

;; Retrig: a hit and its repeats.
(defwidget strip-icon-retrig
  :width 1 :height 1
  :state (on)
  :shader
  (sdf/layer
    (sdf/fill (- (abs (sdf/translate -0.48 0.0 (sdf/circle 0.26))) 0.075) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (sdf/translate 0.14 0.0 (sdf/circle 0.14)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (sdf/translate 0.62 0.0 (sdf/circle 0.14)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))))

;; Rate: a grid of ticks.
(defwidget strip-icon-rate
  :width 1 :height 1
  :state (on)
  :shader
  (sdf/layer
    (sdf/fill (sdf/translate -0.34 -0.34 (sdf/circle 0.19)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (sdf/translate 0.34 -0.34 (sdf/circle 0.19)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (sdf/translate -0.34 0.34 (sdf/circle 0.19)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))
    (sdf/fill (sdf/translate 0.34 0.34 (sdf/circle 0.19)) (rgba (mix (vec3 0.62 0.65 0.70) (vec3 0.36 0.64 1.0) on) 1.0))))

;; The p-lock grid's label: a padlock.
(defwidget strip-icon-plock
  :width 1 :height 1
  :state (on)
  :shader
  ;; Lit while the strip's lock list is open.
  (let ((ink (if (> on 0) :clock-fg (if hit/hover (rgba 0.82 0.85 0.90 1.0) (rgba 0.62 0.65 0.70 1.0)))))
    (sdf/layer
      (sdf/fill (- (abs (sdf/translate 0.0 -0.36 (sdf/circle 0.46))) 0.12) ink)
      (sdf/fill (sdf/translate 0.0 0.42 (sdf/rounded-rect 0.78 0.54 0.14)) ink))))

;; Whether the strip shows the shown step's locks under its row (the
;; padlock's click).
(def-kind strip-view
  :key ()
  :state ((locks-open false)))

(def strip-plock-label ()
  (box :key "strip-plock-toggle" :debug-name "strip-plock-toggle"
    :width 1.9 :height 1.35 :background "strip-icon-plock" :on (if strip-view.locks-open 1 0)
    :on-click |x y r| (set! strip-view.locks-open (not strip-view.locks-open))))

(def strip-pad-label ()
  (badge ""
    :icon :sampler
    :track-r 0.62 :track-g 0.65 :track-b 0.70
    :font-size 19 :width 3.0 :height 1.35 :padding 0
    :h-align :left
    :background-color :transparent
    :border-color :transparent
    :highlight-color :transparent
    :shadow-color :transparent
    :color :dim
    :bg :transparent))

(def strip-param-icon (mode)
  (match mode
    0 "strip-icon-velocity" 1 "strip-icon-duration" 3 "strip-icon-transpose"
    4 "strip-icon-pan" 7 "strip-icon-retrig" _ "strip-icon-rate"))

;; The strip's row: no padding above or below, so a divider runs its whole
;; height.
(def strip-item-height 1.69)

;; The hairline that closes a segment of the strip.
(def strip-divider ()
  (box :width 0.07 :height strip-item-height :background-color :mixer-strip-border))

;; A step param in the strip: a flat segment (no plate of its own) of its
;; icon, its name in full and step-param-picker's control, closed by a
;; divider. The icon and name are the param grid's switch.
(def strip-param (es mode key)
  (let ((on (eseq.step-param-grid/mode-active? mode)))
    (box :selected on :selected-background-color :mixer-strip-selected-bg
    (h-stack :align :center :gap 0.1
      (box :width 0.25)
      ;; The icon and name lock the param in on every track's steps, cell by
      ;; cell (eseq.step-param-grid): a click in, another out. Lit while
      ;; locked.
      (box :key (str "strip-param-toggle-" key) :debug-name (str "strip-param-toggle-" key)
        :background-color :transparent
        ;; The click also drops a hold left behind by a lost release.
        :on-click (lambda (event)
          (do (eseq.step-param-grid/release!)
            (eseq.step-param-grid/toggle-mode! mode)))
        (h-stack :align :center :gap 0.15
          (box :width 2.0 :height 1.3 :background (strip-param-icon mode) :on (if on 1 0))
          (label (eseq.seqv-track-params/seqv-param-name mode)
            :font-size 10 :active on :active-color :white :color :dim :bg :transparent :v-align :center)))
      (box :width 0.2)
      (number-picker
        :key (str "strip-param-" key) :part "step/param-picker"
        :value (step-param-binding es key)
        :min (step-param-min mode)
        :max (step-param-max mode)
        :taper (step-param-taper mode)
        :drag-rows (step-param-drag-rows mode)
        :decimals (eseq.seqv-track-params/seqv-param-decimals mode)
        :noui true
        :font-size 10
        :text-color :fg
        ;; Holding the value shows the param on the selected track's steps:
        ;; from the press to the release, and never for a typed value (which
        ;; has no release to end it).
        :on-press (lambda () (eseq.step-param-grid/hold! mode))
        :on-change (lambda (v) (step-set-param mode v))
        :on-release (lambda ()
          (do (eseq.step-param-grid/release!)
            (step-param-release mode)))
        :width 3.6
        :height 1.1)
      (box :width 0.35)
      (strip-divider)))))

;; A variant in the strip's grid (v, or nil for base): a swatch of its color
;; with no name. Lit (lifted toward white) while a selected step plays it or,
;; with none selected, while it is the one previewed; dim otherwise. A click
;; is the chip's: stamp it onto the selected steps, or preview it.
(def plock-swatch-gap 0.12)
(def plock-swatch-width 1.56)
(def plock-swatch-height (/ (- strip-item-height (* 3 plock-swatch-gap)) 2))

;; A swatch's pad, the transport's scene pad in small: its color pulled down
;; at rest, lifted toward white while lit. `vacant` is a slot with no variant:
;; the grid always shows at least four, so one swatch never sits alone.
(defwidget strip-swatch-bg
  :width 1 :height 1
  :state (active vacant cr cg cb)
  :paint-margin 0.1
  :shader
  (sdf/fill (sdf/rounded-rect width height 0.22)
    (material :color
      (if (> vacant 0)
        :mixer-strip-selected-bg
        (if (> active 0)
          (rgba (+ 0.45 (* 0.55 cr)) (+ 0.45 (* 0.55 cg)) (+ 0.45 (* 0.55 cb)) 1)
          (if hit/hover
            (rgba (+ (* 0.55 cr) 0.12) (+ (* 0.55 cg) 0.12) (+ (* 0.55 cb) 0.12) 1)
            (rgba (* 0.55 cr) (* 0.55 cg) (* 0.55 cb) 1)))))))

(def empty-swatch (key)
  (box :key key :width plock-swatch-width :height plock-swatch-height
    :background "strip-swatch-bg" :vacant 1 :active 0 :cr 0 :cg 0 :cb 0))

;; `items` as the grid's slots, two to a column: each (list true item), then
;; empty ones, (list false index), up to an even count of at least four.
(def swatch-slots (items)
  (let ((n (len items))
        (total (max 4 (* 2 (ceil (/ n 2))))))
    (append (map (lambda (item) (list true item)) items)
            (map (lambda (i) (list false i)) (range n total)))))

;; The grid: `swatch` draws an item, keyed by `key` of it.
(def swatch-grid (items key swatch)
  (h-stack :gap plock-swatch-gap :align :start
    (each (chunks (swatch-slots items) 2) |column idx|
      (v-stack :key (str "swatch-column-" idx) :gap plock-swatch-gap
        (each column |slot|
          (if (first slot)
            (subtree :key (key (nth slot 1)) (swatch (nth slot 1)))
            (empty-swatch (str "swatch-empty-" (nth slot 1)))))))))

(def plock-swatch (v)
  (let ((chip-label (if v v.label "def"))
        (color (if v v.color (plock-base-color)))
        (current (plock-chip-current? chip-label)))
    (box :debug-name (str "strip-plock-swatch-" chip-label)
      :width plock-swatch-width :height plock-swatch-height
      :background "strip-swatch-bg" :vacant 0 :active (if current 1 0)
      :cr (rgb-part color 0) :cg (rgb-part color 1) :cb (rgb-part color 2)
      :on-click |x y r| (plock-chip-click v))))

;; A drum-rack pad in the strip's second grid: the plock swatch's shape in
;; the pad's color (the plain pad in the base gray), lit while a selected
;; step plays it. A click is the pad chip's.
(def pad-swatch (p)
  (let ((color (pad-chip-color p))
        (current (pad-chip-current? p)))
    (box :debug-name (str "strip-pad-swatch-" p.variant)
      :width plock-swatch-width :height plock-swatch-height
      :background "strip-swatch-bg" :vacant 0 :active (if current 1 0)
      :cr (rgb-part color 0) :cg (rgb-part color 1) :cb (rgb-part color 2)
      :on-click |x y r| (pad-chip-click p))))

;; ── The selected track's pattern settings: Steps, Timebase, Swing ────────
;; Moved off every sequencer row into the footer: they edit the selected
;; track. Timebase and swing p-lock the selected steps, and show the
;; displayed step's lock, as the row's controls did.

;; One setting: a divider, then its name and control (strip-param's shape
;; mirrored, without the icon or the param grid's switch): the segment sits
;; at the strip's right edge, so nothing closes it there.
(def strip-setting (name control)
  (h-stack :align :center :gap 0.1
    (strip-divider)
    (box :width 0.35)
    (label name :font-size 10 :color :dim :bg :transparent :v-align :center)
    (box :width 0.2)
    control
    (box :width 0.85)))

(def strip-steps-control (t)
  (number-picker :key "strip-pattern-steps"
    :value #'t.num-steps :min 1 :max 256 :step 1 :decimals 0
    :noui true :font-size 10 :text-color :fg
    :on-change (lambda (v)
      (do (eseq.seq-core-state/cool-off-follow)
          (seq-set-track-param :num-steps (max 1 (round v)))))
    :width 3.0 :height 1.1))

(def strip-timebase-control (t)
  (subtree :key (list "strip-pattern-timebase" t.tid)
    (let ((lock (setting-lock t "timebase")))
      (box :width 5.6 :height 1.1 :v-align :center :background-color :transparent
        (dropdown :key "strip-pattern-timebase-dropdown"
          :value (if lock (get lock :value) t.timebase)
          :options st/seq-timebase-options
          :on-change (lambda (v) (set-timebase v))
          :plock-active (if lock 1 0)
          :badge false
          :border-color :transparent
          :corner-radius 12
          :plock-color-r (pc/param-plock-color-r)
          :plock-color-g (pc/param-plock-color-g)
          :plock-color-b (pc/param-plock-color-b)
          :width 5.6 :height 0.9 :font-size 10)))))

(def strip-swing-control (t)
  (subtree :key (list "strip-pattern-swing" t.tid)
    ;; A rack member playing its rack's groove has no swing of its own.
    (if (eseq.drum-rack-v2/groove-of-track t)
      (box :key "strip-pattern-swing-groove" :width 4.2 :height 1.1 :v-align :center
        (label "groove" :width 4.2 :h-align :center
          :font-size 9 :color :blue :bg :transparent))
      (let ((lock (setting-lock t "swing")))
       (box :width 4.2 :height 1.1 :v-align :center :background-color :transparent
        (number-picker :key "strip-pattern-swing-picker"
          :value (if lock (get lock :value) #'t.swing)
          :min 50 :max 75 :step 0.5 :decimals 1 :unit "%"
          :noui true :font-size 10 :text-color :fg
          :plock-active (if lock 1 0)
          :plock-default t.swing
          :plock-color-r (pc/param-plock-color-r)
          :plock-color-g (pc/param-plock-color-g)
          :plock-color-b (pc/param-plock-color-b)
          :on-change (lambda (v)
            (do (eseq.seq-core-state/cool-off-follow)
                (seq-set-track-param :swing v)))
          :width 4.2 :height 1.1))))))

;; The segment, for a step track; nothing for none or an audio track
;; (which plays regions, not steps). The strip right-aligns it.
(def strip-pattern-settings (t)
  (if (and t (not (= t.instrument-type "audio")))
    (h-stack :gap 0.0 :align :start
      (strip-item (strip-setting "Steps" (strip-steps-control t)))
      ;; The pattern's loop (clip-edit-target spec §5.2), shown only while
      ;; it is not the whole pattern; set from the piano roll.
      (when (or (> t.loop-start 0) (< t.loop-end t.num-steps))
        (strip-item (strip-setting "Loop"
          (label (str (+ t.loop-start 1) "–" t.loop-end)
            :key "strip-pattern-loop" :font-size 10 :color :fg :bg :transparent
            :v-align :center))))
      (strip-item (strip-setting "Timebase" (strip-timebase-control t)))
      (strip-item (strip-setting "Swing" (strip-swing-control t))))
    (box :width 0 :height 0)))

;; With steps selected, the button that clears their locks.
(def strip-lock-summary ()
  (let ((selected (> (len selection.steps) 0))
        (locked (> (len (filter |s| s.variant selection.steps)) 0)))
    (h-stack :key "strip-lock-summary" :gap 0.3 :align :center
      (if selected
        (button "clear" :debug-name "strip-plock-clear"
          :variant :ghost
          :disabled (not locked)
          :width 3.6 :height 1.0 :font-size 8.5
          :on-click (lambda (event) (plock-clear-selection)))
        (box :width 0 :height 0)))))

;; One lock in the strip's list: its name, then its value (editable for a
;; lock at a step; a previewed variant's reads only). Right-click clears it.
(def strip-lock-cell (r idx)
  (subtree :key (str "strip-lock-" idx "-" r.id)
    (box :key (str "strip-lock-cell-" idx) :height 1.2 :corner-radius 4
      :background-color :mixer-strip-selected-bg
      :on-right-click (lambda (event) (if (= r.source "step") (plock-clear r) nil))
      (h-stack :align :center :gap 0.3
        (box :width 0.35)
        (label (plock-row-title r) :font-size 9 :color :dim :bg :transparent :v-align :center)
        (if (= r.source "step")
          (if (> (len r.options) 0)
            (dropdown :value r.text :options r.options
              :key (str "strip-lock-value-" idx)
              :on-change (lambda (v) (plock-set-option r v))
              :badge false :border-color :transparent
              :width 6.0 :height 0.95 :font-size 9)
            (number-picker :value (plock-row-value r)
              :min r.min :max r.max :decimals 2
              :key (str "strip-lock-value-" idx)
              :noui true :font-size 10 :text-color :plock
              :on-change (lambda (v) (plock-set-value r v))
              :width 4.2 :height 1.0))
          (label r.text :font-size 10 :color :plock :bg :transparent :v-align :center))
        (box :width 0.3)))))

;; The list, under the strip's row while the padlock is on.
(def strip-lock-list ()
  (if strip-view.locks-open
    (v-stack :key "strip-lock-list" :width :fill :gap 0
      (box :width :fill :height 0.06 :background-color :mixer-strip-border)
      (box :width :fill :padding 0.35 :background-color :mixer-strip-bg
        (if (> (len selection.plock-rows) 0)
          (wrap :width :fill :gap 0.3 :row-gap 0.3 :align :start
            (each selection.plock-rows |r idx| (strip-lock-cell r idx)))
          (label (if (> (len selection.steps) 0) "No locks on this step" "Select a step to see its locks")
            :font-size 9 :color :dim :bg :transparent :height 1.2 :v-align :center))))
    (box :width 0 :height 0)))

;; One item of the strip, centred on the row's height.
(def strip-item (body)
  (box :height strip-item-height :v-align :center :background-color :transparent
    body))

(def step-strip-panel ()
  (let ((es selection.edit-step)
        (t selection.track))
    (v-stack :debug-name "step-strip" :width :fill :gap 0
      ;; The hairline between the track rows and the strip.
      (box :width :fill :height 0.06 :background-color :mixer-strip-border)
      ;; One row, never taller: what does not fit a narrow tile is clipped
      ;; at its right edge rather than wrapped under.
      (box :width :fill :padding 0 :background-color :mixer-strip-bg
        (h-stack :width :fill :gap 0.0 :align :start
          (strip-item (strip-param es 3 "transpose"))
          (strip-item (strip-param es 0 "velocity"))
          (strip-item (strip-param es 1 "duration"))
          (strip-item (strip-param es 4 "pan"))
          (strip-item (strip-param es 7 "retrig"))
          (strip-item (strip-param es 8 "retrig-rate"))
          ;; The variants as a grid of unnamed swatches in their own
          ;; colors, two to a column: base (nil) first, then the track's
          ;; variants in order, down then across.
          (subtree :key "strip-plock-variant-strip"
            (strip-item
              (h-stack :gap 0 :align :center
                (box :width 0.3)
                (strip-plock-label)
                (box :width 0.4)
                (swatch-grid (if t (cons nil t.variants) (list))
                  (lambda (v) (if v (list "strip-plock-swatch" v) "strip-plock-swatch-def"))
                  plock-swatch)
                (box :width 0.35))))
          ;; A drum-rack member's pads (its plain pad, then its variants) as
          ;; a second grid of swatches behind a divider; nothing for any
          ;; other track.
          (subtree :key "strip-pad-variant-strip"
            (if (and t t.pad (> (len (pad-chip-pads t)) 1))
              (strip-item
                (h-stack :gap 0 :align :center
                  (strip-divider)
                  (box :width 0.3)
                  (strip-pad-label)
                  (box :width 0.15)
                  (swatch-grid (pad-chip-pads t)
                    (lambda (p) (list "strip-pad-swatch" p))
                    pad-swatch)
                  (box :width 0.35)))
              (box :width 0 :height 0)))
          (subtree :key "strip-lock-summary-subtree"
            (strip-item (strip-lock-summary)))
          ;; The selected track's Steps / Timebase / Swing, pushed to the
          ;; strip's right edge, away from the step's own params.
          (box :flex 1 :height 0 :background-color :transparent)
          (subtree :key (list "strip-pattern-settings" (if t t.tid nil))
            (strip-pattern-settings t))))
      (subtree :key "strip-lock-list-run" (strip-lock-list)))))

;; ── The expanded track's settings (eseq.sequencer's expanded row) ─────────
;; What *track* held beyond Steps / Timebase / Swing (the step strip's): poly,
;; voices, priority, trigger, mods, swing resolution, mute group and scale,
;; for track `t`. The panel helpers these controls share edit the selected
;; track, so each control selects `t` first (`select!`, the sequencer's
;; select-track-for-edit); the scale editor and the mod-role table take the
;; block over while `t` is the track they are open on.

(def settings-item (text control)
  (v-stack :gap 0.15 :align :center
    (label text :font-size 8 :color :dim :bg :transparent :v-align :center)
    control))

(def block-poly? (t) (if t.selected (poly?) t.poly))
(def block-voices (t) (if t.selected (voices) t.max-polyphony))

(def settings-block-body (t select!)
  (let ((poly (block-poly? t))
        (tid t.tid))
    (wrap :width 26 :gap 0.9 :row-gap 0.35 :align :start
      (settings-item "poly"
        (button (if poly "ON" "OFF") :key (str "block-poly-" tid)
          :width 3.0 :height 1.0
          :background-color (if poly :control-on-bg :poly-off-bg)
          :border-color :none
          :font-size 10
          :color (if poly :control-on-fg :poly-off-fg)
          :on-click |x y r| (do (select! t) (toggle-polyphony))))
      (settings-item "voices"
        (number-picker :key (str "block-voices-" tid)
          :value (block-voices t) :min 1 :max 12 :decimals 0
          :border-color :none
          :noui false :font-size 10 :text-color :fg :tri-color :fg
          :on-change (lambda (v)
            (do (select! t)
                (eseq.seq-core-state/cool-off-follow)
                (if (settings-rack-slot)
                  (host-command "set-rack-slot-max-polyphony"
                    (dict :track t.index :slot selection.rack-slot :value v))
                  (seq-set-track-param :voices v))))
          :width 3.4 :height 1.0))
      (if t.supports-mono-trigger
        (settings-item "priority"
          (dropdown :key (str "block-priority-" tid)
            :value t.voice-priority :options '("Last" "High" "Low")
            :on-change (lambda (v)
              (do (select! t)
                  (seq-set-track-param :voice-priority
                    (if (= v "High") 1 (if (= v "Low") 2 0)))))
            :width 6.0 :height 1.0 :font-size 9)))
      (if t.supports-mono-trigger
        (settings-item "trigger"
          (dropdown :key (str "block-trigger-" tid)
            :value t.mono-trigger :options '("retrig" "legato")
            :on-change (lambda (v)
              (do (select! t)
                  (seq-set-track-param :mono-trigger (if (= v "legato") 1 0))))
            :width 6.0 :height 1.0 :font-size 9)))
      (if (= t.instrument-type "modulator")
        nil
        (let ((on (mods-in-use? t)))
          (settings-item "mods"
            (button (if on "ON" "OFF") :key (str "block-mods-" tid)
              :width 3.0 :height 1.0 :font-size 10
              :border-color :none
              :background-color (if on :control-on-bg :poly-off-bg)
              :color (if on :control-on-fg :poly-off-fg)
              :on-click |x y r| (do (select! t) (open-mod-roles))))))
      (let ((lock (setting-lock t "swing-resolution")))
        (settings-item "swing res"
          (dropdown :key (str "block-swing-resolution-" tid)
            :value (if lock (get lock :value) t.swing-resolution)
            :options '("1/16" "1/8" "1/4" "1/2")
            :on-change (lambda (v)
              (do (select! t)
                  (eseq.seq-core-state/cool-off-follow)
                  (seq-set-swing-resolution v)))
            :plock-active (if lock 1 0)
            :plock-color-r (pc/param-plock-color-r)
            :plock-color-g (pc/param-plock-color-g)
            :plock-color-b (pc/param-plock-color-b)
            :width 6.0 :height 1.0 :font-size 9)))
      (settings-item "mute group"
        (dropdown :key (str "block-mute-group-" tid)
          :value (nth mute-group-options t.mute-group)
          :options mute-group-options
          :on-change (lambda (v)
            (do (select! t)
                (eseq.seq-core-state/cool-off-follow)
                (seq-set-track-param :mute-group (mute-group-value v))))
          :width 5.4 :height 1.0 :font-size 9))
      (settings-item "scale"
        (h-stack :gap 0.3 :align :center
          (dropdown :key (str "block-scale-" tid)
            :value t.fts
            :options project.fts-options
            :on-change (lambda (v)
              (do (select! t)
                  (eseq.seq-core-state/cool-off-follow)
                  (seq-set-fts v)))
            :width 8.6 :height 1.0 :font-size 9)
          (button "" :key (str "block-scale-editor-" tid)
            :icon :sliders
            :corner-radius 24
            :color :dim
            :variant :ghost
            :width 3.6 :height 1.0
            :on-click |x y r| (do (select! t) (se/open-scale-editor))))))))

(def track-settings-block (t select!)
  (subtree :key (str "track-settings-block-" t.tid)
    (box :debug-name "track-settings-block" :padding 0.5
      (if (and t.selected (se/editor-open?))
        (se/scale-editor-panel)
        (if (and t.selected mod-roles-view.open)
          (mod-roles-panel)
          (settings-block-body t select!))))))

(def track-parameters-panel ()
  (if (se/editor-open?)
    (se/scale-editor-panel)
    (if mod-roles-view.open
      (mod-roles-panel)
      (track-settings-strip))))

;; Mod input roles (docs/mod-input-roles-spec.md): the "mods" button swaps
;; the settings strip for a table of the track's four ext mod inputs, each
;; one a modulator (the default) or a trigger / value the track plays from.
(def-kind mod-roles-view
  :key ()
  :state ((open false)))

(def mod-role-keys '(:mod-role-1 :mod-role-2 :mod-role-3 :mod-role-4))

;; Whether any ext input of `t` does more than modulate.
(def mods-in-use? (t)
  (> (len (filter (lambda (role) (not (= role "modulator"))) (or t.mod-roles '()))) 0))

(def open-mod-roles () (set! mod-roles-view.open true))

;; Lit while any input does more than modulate; opens the role table.
(def mods-button (t)
  (let ((on (mods-in-use? t)))
    (v-stack :align :center :gap 0.15
      (label "mods" :font-size 8 :color :dim :bg :transparent :v-align :center)
      (button (if on "ON" "OFF")
        :key "track-mod-roles-open"
        :debug-name "track-mod-roles-open"
        :width 3.0 :height 1.0 :font-size 10
        :border-color :none
        :background-color (if on :control-on-bg :poly-off-bg)
        :color (if on :control-on-fg :poly-off-fg)
        :on-click |x y r| (open-mod-roles)))))

;; Inputs the mixer strip shows: extra mod outputs take their ports.
(def shown-mod-inputs (t) (min 4 (- 5 (max 1 (or t.mod-outputs 0)))))

(def mod-role-row (t index)
  (if (>= index (shown-mod-inputs t))
    (box :width 0 :height 0)
    (mod-role-row-shown t index)))

(def mod-role-row-shown (t index)
  (h-stack :gap 0.4 :align :center
    (label (str "ext" (+ index 1)) :font-size 9 :color :dim :bg :transparent
      :width 2.2 :v-align :center)
    (dropdown :value (nth (or t.mod-roles '()) index)
      :key (str "track-mod-role-" (+ index 1))
      :options mod-role-options
      :on-change (lambda (v) (seq-set-track-param (nth mod-role-keys index) v))
      :width 8.6 :height 1.0 :font-size 9)))

;; Header (close, title, steps mode) over a 2x2 grid of the four inputs:
;; the table fits the settings strip's height.
(def mod-roles-panel ()
  (let ((t selection.track))
    (if t
      (box :debug-name "mod-roles-panel" :padding 0.0
        (v-stack :gap 0.3
          (h-stack :gap 0.4 :align :center
            (button "‹"
              :key "mod-roles-close"
              :debug-name "mod-roles-close"
              :variant :ghost
              :width 1.6 :height 1.0 :font-size 12
              :on-click |x y r| (set! mod-roles-view.open false))
            (label "step trigger behavior:" :font-size 9 :color :dim :bg :transparent :v-align :center)
            (dropdown :value t.mod-steps
              :key "track-mod-steps"
              :options mod-steps-options
              :on-change (lambda (v) (seq-set-track-param :mod-steps v))
              :width 7.4 :height 1.0 :font-size 9))
          (h-stack :gap 1.2 :align :top
            (v-stack :gap 0.3
              (mod-role-row t 0)
              (mod-role-row t 2))
            (v-stack :gap 0.3
              (mod-role-row t 1)
              (mod-role-row t 3)))
        ))
    (box :width 0 :height 0))))

(def track-settings-strip ()
  (let ((t selection.track))
    (if t
      (settings-strip t)
      (box :width 0 :height 0))))

(def settings-strip (t)
              (let ((poly (poly?)))
                (box :debug-name "track-parameters-strip" :padding 0.0
                  (v-stack :gap 0.25
                    (h-stack :gap 1.05 :align :center
                      (v-stack :gap 0.15 :align :center
                        (label "steps" :font-size 8 :color :dim :bg :transparent :v-align :center)
                        (number-picker :value #'t.num-steps :min 1 :max 256 :decimals 0
                          :border-color :none
                          :noui false :font-size 10 :text-color :fg
                          :tri-color :fg
                          :on-change (lambda (v) (do (eseq.seq-core-state/cool-off-follow) (seq-set-track-param :num-steps v)))
                          :width 4.2 :height 1.0))
                      
                      (v-stack :align :center :gap 0.15
                        (label "poly" :font-size 8 :color :dim :bg :transparent :v-align :center)
                        (button  (if poly "ON" "OFF") :width 3.0 :height 1.0
                          :background-color (if poly :control-on-bg :poly-off-bg)
                          :border-color :none
                          :font-size 10
                          :color (if poly :control-on-fg :poly-off-fg)
                          :on-click |x y r| (toggle-polyphony)
                          )
                        )
                      (v-stack :gap 0.15 :align :center
                        (label "voices" :font-size 8 :color :dim :bg :transparent :v-align :center)
                        (number-picker :value (voices) :min 1 :max 12 :decimals 0
                          :border-color :none
                          :noui false :font-size 10 :text-color :fg :tri-color :fg
                          :on-change (lambda (v) (do (eseq.seq-core-state/cool-off-follow)
                              (if (settings-rack-slot)
                                (host-command "set-rack-slot-max-polyphony"
                                  (dict :track t.index :slot selection.rack-slot :value v))
                                (seq-set-track-param :voices v))))
                          :width 3.4 :height 1.0)
                        )
                      (if t.supports-mono-trigger
                        (v-stack :align :center :gap 0.15
                          (label "priority"  :font-size 8 :color :dim :bg :transparent :v-align :center)
                          (dropdown :value t.voice-priority :options '("Last" "High" "Low")
                            :on-change (lambda (v)
                              (seq-set-track-param :voice-priority
                                (if (= v "High") 1 (if (= v "Low") 2 0))))
                            :width 6.0 :height 1.0 :font-size 9)))
                      (if t.supports-mono-trigger
                        (v-stack :align :center :gap 0.15
                          (label "trigger"  :font-size 8 :color :dim :bg :transparent :v-align :center)
                          (dropdown :value t.mono-trigger :options '("retrig" "legato")
                            :on-change (lambda (v)
                              (seq-set-track-param :mono-trigger (if (= v "legato") 1 0)))
                            :width 6.0 :height 1.0 :font-size 9)))
                      (if (= t.instrument-type "modulator") nil (mods-button t))
                      )
                    (h-stack :gap 1.05 :align :center
                      (swing-resolution-control t)
                      (v-stack :align :center :gap 0.22
                        (let ((gr (eseq.drum-rack-v2/groove-of-track t)))
                          (if gr (groove-swing-hint gr) (swing-control t))))
                      (timebase-control t)
                      
                      (v-stack :align :center :gap 0.15
                        (label "mute group" :font-size 8 :color :dim :bg :transparent :v-align :center)
                        (dropdown :value (nth mute-group-options t.mute-group)
                          :options mute-group-options
                          :on-change (lambda (v)
                            (do
                              (eseq.seq-core-state/cool-off-follow)
                              (seq-set-track-param :mute-group (mute-group-value v))))
                          :width 5.4 :height 1.0 :font-size 9))
                      )
                    (v-stack :align :center :gap 0.5
                      	(v-stack :align :left :gap 0.15
                        (label "   scale" :font-size 8 :color :dim :bg :transparent :v-align :center)
                        (h-stack :gap 0.3 :align :center
                          (dropdown :value t.fts
                            :options project.fts-options
                            :on-change (lambda (v) (do (eseq.seq-core-state/cool-off-follow) (seq-set-fts v)))
                            :width 8.6 :height 1.0 :font-size 9)
                          (se/scale-settings-button)))        )
                    )
                  )
                ))
