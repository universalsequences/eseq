;; The step param grid (epic eseq-10fh): every track's steps drawn as cells
;; that show one step parameter, as alez.lanes' rows do, while a param
;; of the step strip (*step-strip*) is pressed in.
;;
;; A param is a seqv mode (0 velocity, 1 duration, 3 transpose, 4 pan,
;; 7 retrig, 8 retrig rate). A click on a param's name in the strip locks
;; it in on every track (and another lets it out), which is when the cells
;; can be dialed. Dragging a param's value in the strip shows it on the
;; selected track alone, for as long as the drag lasts. eseq.sequencer's
;; track-grid draws the cells.
;;
;; A cell: gray while its step is off, the track's color while on, filled to
;; the param's value (from the bottom; transpose and pan from the middle,
;; up or down). Pointer: the factory grid's gestures
;; (eseq.step-grid-interactions), plus alez.lanes' dial: drag a step UP or
;; DOWN to set the param. The first motion decides (sideways out of the step
;; is the factory gesture); a dial hides the pointer and holds it on the
;; step until release. Dialing a selected step writes the whole selection.

(module eseq.step-param-grid)

(import eseq.seq-core-state)
(import eseq.step-grid-interactions :as sgi)
(import eseq.seqv-track-params :as tp)
(import eseq.kinds :refer (selection transport take-governed))

(export step-param-view
        locked-mode
        held-mode
        mode-active?
        toggle-mode!
        hold!
        release!
        param-step-cell)

;; ── view state ──────────────────────────────────────────────────────────────

;; `mode`: the param locked in (a click on its name in the strip), -1 for
;; none. `held`: the param whose value is being dragged in the strip right
;; now, -1 for none; it shows on the selected track for as long as the drag
;; lasts, over the lock.
(def-kind step-param-view
  :key ()
  :state ((mode -1)
          (held -1)))

;; The locked-in param (every track shows it) and the held one (the
;; selected track shows it, over the lock); -1 for none.
(def locked-mode () step-param-view.mode)
(def held-mode () step-param-view.held)

;; Whether `mode` is the locked-in param (what the strip lights).
(def mode-active? (mode) (= step-param-view.mode mode))

;; Lock `mode` in; locking the param that is already in lets it out again.
(def toggle-mode! (mode)
  (set! step-param-view.mode (if (mode-active? mode) -1 mode)))

;; `mode`'s value in the strip is pressed / let go.
(def hold! (mode)
  (unless (= step-param-view.held mode)
    (set! step-param-view.held mode)))

(def release! ()
  (unless (= step-param-view.held -1)
    (set! step-param-view.held -1)))

;; One step's readout while a dial writes it ("" otherwise); `editing` is 1
;; while it shows. Keyed by the step, so a dial re-renders one label.
(def-kind step-param-readout
  :key (step)
  :state ((text :any :default "")
          (editing 0)))

(def readout-of (s) (step-param-readout s))

(def set-readout! (s text)
  (let ((r (readout-of s)))
    (set! r.text text)
    (set! r.editing (if (= text "") 0 1))))

;; ── the params ──────────────────────────────────────────────────────────────

;; What a dial may write and how fast: `:per-row` is what one cell of
;; vertical drag adds.
(def dial-spec (mode)
  (match mode
    0 (dict :min 0 :max 1 :quantum 0.01 :per-row 0.25)
    1 (dict :min 0.05 :max 32 :quantum 0.05 :per-row 0.5)
    3 (dict :min -48 :max 48 :quantum 1 :per-row 3)
    4 (dict :min -1 :max 1 :quantum 0.01 :per-row 0.5)
    7 (dict :min 0 :max 16 :quantum 1 :per-row 2)
    _ (dict :min 1 :max 64 :quantum 1 :per-row 4)))

(def step-value (s mode)
  (match mode
    0 s.velocity
    1 s.duration
    3 s.transpose
    4 s.pan
    7 s.retrig
    _ s.retrig-rate))

;; The param's field of step s, as a binding (the cell's `value`).
(def mode-ref (s mode)
  (match mode
    0 #'s.velocity
    1 #'s.duration
    3 #'s.transpose
    4 #'s.pan
    7 #'s.retrig
    _ #'s.retrig-rate))

(def set-step-value! (s mode v)
  (seq-set-track-step-param s.track.index s.index (tp/seqv-param-keyword mode) v))

(def signed (n) (str (if (> n 0) "+" "") n))

(def readout-text (mode v)
  (match mode
    0 (str (round (* v 100)))
    1 (str (/ (round (* v 100)) 100))
    3 (signed v)
    4 (signed (round (* v 100)))
    _ (str v)))

;; ── gestures ────────────────────────────────────────────────────────────────

(def governed? (t) (= t.governed take-governed))

;; The press in progress: its track, the pressed step and where (`press`),
;; and whether it turned into a dial.
(def gesture-track nil)
(def press nil)
(def dialing false)

;; Vertical travel (cells) inside the pressed step that makes a press a dial.
(def dial-threshold 0.28)

(def cell-down (s evt)
  (let ((t s.track))
    (unless (governed? t)
      ;; Read before selecting: a selection applies on the current track only.
      (let ((use-selection t.selected)
            (in-selection (if (and t.selected s.selected) true false)))
        ;; A press on a step ends any hold a lost release left behind.
        (release!)
        (set! eseq.seq-core-state/selected-bus -1)
        (set! selection.track t)
        (set! gesture-track t)
        (set! dialing false)
        (set! press (dict :step s :row evt.row :col evt.col :selected in-selection))
        (sgi/step-pointer-down-for-track t.index s.index evt use-selection)))))

(def dial-travel? (evt)
  (let ((dr (abs (- evt.row (get press :row))))
        (dc (abs (- evt.col (get press :col)))))
    (and (> dr dial-threshold) (> (* 2 dr) dc))))

(def dial-start? (s evt)
  (and press
       (= s (get press :step))
       (not (sgi/selection-click? evt))
       (not eseq.vanilla/step-hold-select)
       (not eseq.vanilla/step-drag-progressed)
       (dial-travel? evt)))

;; `raw` snapped to the param's quantum and range.
(def dial-value (p raw)
  (let ((q (get p :quantum)))
    (max (get p :min) (min (get p :max) (* q (round (/ raw q)))))))

(def dial-write (mode v)
  (unless (= v (get press :last))
    (set! press (merge press :last v))
    (if (get press :selected)
      (seq-set-step-param-plock (tp/seqv-param-keyword mode) v)
      (set-step-value! (get press :step) mode v))
    (set-readout! (get press :step) (readout-text mode v))))

;; A pointer jump (cells) no hand makes between two drag events: the hidden
;; pointer taking over. Such an event only re-bases the dial.
(def dial-jump 2.5)

(def dial-to (evt)
  (when press
    (let ((mode (get press :mode))
          (p (dial-spec mode))
          (travel (- (get press :row) evt.row))
          (raw (if (> (abs travel) dial-jump)
                 (get press :raw)
                 (max (get p :min)
                   (min (get p :max) (+ (get press :raw) (* travel (get p :per-row))))))))
      (set! press (merge press :row evt.row :raw raw))
      (dial-write mode (dial-value p raw)))))

;; The press turns into a dial: no longer a click, a move or a paint.
(def begin-dial (mode evt)
  (let ((s (get press :step)))
    (sgi/step-clear-drag-state)
    (when (and (not (get press :selected)) (seq-has-selection?))
      (seq-clear-selection))
    (eseq.seq-core-state/cool-off-follow)
    (set! press (merge press :mode mode :raw (step-value s mode) :last nil))
    (set! dialing true)
    (grab-pointer true)
    (dial-to evt)))

(def cell-drag (s mode evt)
  (if dialing
    (dial-to evt)
    (let ((t s.track))
      (when (and (= gesture-track t) (not (governed? t)))
        (if (dial-start? s evt)
          (begin-dial mode evt)
          (do (set! selection.track t)
              (sgi/step-select-drag-over-for-track t.index s.index evt)))))))

(def end-gesture ()
  (when press (set-readout! (get press :step) ""))
  (set! gesture-track nil)
  (set! press nil)
  (set! dialing false))

(def cell-up (s evt)
  (let ((t s.track))
    (if dialing
      ;; Resets the factory gesture state; no step is pending, so no click.
      (sgi/step-pointer-up -1 evt)
      (when (and (= gesture-track t) (not (governed? t)))
        (set! selection.track t)
        (sgi/step-pointer-up s.index evt)))
    (end-gesture)))

(def cell-double-click (s evt)
  (let ((t s.track))
    (unless (governed? t)
      (set! selection.track t)
      (sgi/step-double-click-for-track t.index s.index evt))))

;; ── the cell ────────────────────────────────────────────────────────────────

;; One step as a param cell. Off: the theme's off-step fill (`off-fill-*`,
;; alternating by beat as the plain steps do), lighter under the playhead. On: the track's color, dark, with a bright fill for
;; `value` (the param `mode`'s field): from the bottom for velocity (0..1),
;; duration (a step and a half fills it), retrig (eight fill it) and rate;
;; from the middle, up or down, for transpose (two octaves either way) and
;; pan. `selected` pales the fill and rims the cell. A p-locked step carries
;; a tick at its top in its variant's color (gray for sequencer-only locks).
;; A shader's state holds sixteen floats and this one uses them all, so the
;; step's index and the param share one, `slot` (`cell-slot`).
(defwidget seqv-param-step
  :width 3 :height 1
  :paint-margin 0.1
  :state (step track slot selected value off-fill-r off-fill-g off-fill-b)
  :shader
  (let ((mode (floor (/ slot 1024.0)))
        (index (- slot (* 1024.0 mode)))
        (on (if (= step.active 1) 1.0 0.0))
        ;; The track's own color, gray while the track is not heard.
        (tc (mix (vec3 0.46 0.46 0.48) track.color track.audible))
        (w (* width 0.93))
        (h (* height 0.9))
        (body (sdf/rounded-rect w h 0.09))
        (playing (if (= track.playhead index) 1.0 0.0))
        (off (+ (vec3 off-fill-r off-fill-g off-fill-b) (* 0.2 playing)))
        (lit (mix tc (vec3 1 1 1) (min 0.75 (+ (* 0.5 selected) (* 0.3 playing)))))
        (top (* 0.55 lit))
        (none (rgba 0 0 0 0))
        ;; 0..1 for the params that fill from the bottom
        (unit (if (= mode 0) (clamp value 0.0 1.0)
                (if (= mode 1) (clamp (/ value 1.5) 0.0 1.0)
                  (if (= mode 7) (clamp (/ value 8.0) 0.0 1.0)
                    (clamp (pow (/ (max value 1.0) 64.0) 0.5) 0.0 1.0)))))
        ;; -1..1 for the two that fill from the middle
        (signed (if (= mode 3) (clamp (/ value 24.0) -1.0 1.0) (clamp value -1.0 1.0)))
        (bipolar (if (= mode 3) 1.0 (if (= mode 4) 1.0 0.0)))
        (level (- h (* 2.0 h unit)))
        (reach (* -1.0 h signed))
        (band-lo (- (min 0.0 reach) (* 0.06 h)))
        (band-hi (+ (max 0.0 reach) (* 0.06 h)))
        (fill (if (> bipolar 0.5)
                (max body (max (- band-lo y) (- y band-hi)))
                (max body (- level y))))
        (lock step.lock-kind)
        (lock-col (if (= lock 2) (rgba step.variant-color 1.0) (rgba 0.545 0.545 0.588 1.0)))
        (tick (sdf/translate 0.0 (* -0.74 h) (sdf/rounded-rect (* w 0.13) (* h 0.06) 0.03))))
    (sdf/layer
      (sdf/fill body (rgba (mix off top on) 1.0))
      (sdf/fill fill (if (= on 1.0) (rgba lit 1.0) none))
      (sdf/fill tick (if (> lock 0.5) lock-col none))
      (sdf/stroke body 0.07
        (if (= selected 1) (rgba 1 1 1 0.95) none)))))

;; While a strip drag prints (transport playing and recording), the host
;; shows the held value on the edit step's own fields, so that the picker
;; being dragged reads it. A cell bound to that field would then look as if
;; the drag were editing the cursor step. So that one cell reads the value
;; the pattern holds instead, once, for as long as the drag lasts (it
;; re-binds on release).
(def print-shadowed? (s)
  (and (>= step-param-view.held 0)
       transport.playing
       transport.recording
       s.track.selected
       (= selection.edit-step s)))

(def cell-value (s mode)
  (if (print-shadowed? s)
    (seq-track-step-param-stored s.track.index s.index (tp/seqv-param-keyword mode))
    (mode-ref s mode)))

;; Whether step `index` sits in an alternate beat (the plain grid's
;; `step-odd`): beats alternate, and the pattern flips every two bars.
(def alt-beat? (index)
  (= 1 (mod (+ (floor (/ index 4)) (floor (/ index 32))) 2)))

;; A cell's `slot`: its step's index and its param in one number.
(def cell-slot (index mode) (+ index (* 1024 mode)))

;; Step s of track t as a param cell `width` by `height` (the plain step's
;; own size, so pressing a param in never moves the layout), showing param
;; `mode`. The readout (what a dial is writing) sits over the cell, in its
;; own subtree.
(def param-step-cell (t s mode width height)
  (box
    :key (str "param-step-" t.index "-" s.index)
    :width width :height height
    :background "seqv-param-step"
    :part "sequencer/step"
    :step s
    :track t
    :slot (cell-slot s.index mode)
    :selected #'s.selected
    :value (cell-value s mode)
    :off-fill (if (alt-beat? s.index)
                :sequencer-step-off-fill-alt
                :sequencer-step-off-fill)
    :h-align :center :v-align :center
    :on-mouse-down (lambda (evt) (cell-down s evt))
    :on-drag (lambda (evt) (cell-drag s mode evt))
    :on-mouse-up (lambda (evt) (cell-up s evt))
    :on-double-click (lambda (evt) (cell-double-click s evt))
    (subtree :key (str "param-step-readout-" t.tid "-" s.index)
      (label (let ((r (readout-of s))) r.text)
        :font-size 9 :color '(rgba 1 1 1 1) :bg :transparent
        :h-align :center))))
