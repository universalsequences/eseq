;; alez.spore.kind — the Spore module (`spore` instance kind): a joystick of
;; four macros.
;;
;; The orb in the middle of the spore is the stick. Drag it and it travels
;; up to `reach` from the centre; whichever quadrant it is in drives that
;; quadrant's macro with its distance from the centre (0 at the middle, 1 at
;; full reach), and the other three sit at 0. Each quadrant is an ordinary
;; owned project macro, so `map` on a quadrant arms it like any Macros knob:
;; click green parameters to map as many as you like, and edit the amounts in
;; the drawer below. Letting go springs the orb back to the centre with a
;; jiggle (an underdamped spring run by the kind's :on-tick), the quadrant
;; macros following it down to 0. Press Shift while dragging to pin the spot the orb is on:
;; the pin keeps driving its quadrant while the orb moves into another, so
;; two quadrants play at once; releasing Shift lifts the pin.

(module alez.spore.kind)

(import alez.spore.orb)
(import alez.spore.tweak :refer (tweak-panel))
(import eseq.kinds :refer (macros))
(import eseq.macro-state :refer (clear-mapping-arm))
(import eseq.macros :refer (macro-ensure-owned macro-armed? macro-toggle-inline-arm macro-inline-mapping-list))

(export spore-panel spore-init-defaults quadrant-macros spore-pointer spore-tick)

;; How far the orb travels from the centre, in spore units (the original
;; site clamped it to 0.26).
(def reach 0.26)

;; Quadrants in spore space (y up), counter-clockwise from up-right.
(def quadrants
  (list (dict :n 1 :name "Up Right" :sx 1 :sy 1)
        (dict :n 2 :name "Up Left" :sx -1 :sy 1)
        (dict :n 3 :name "Down Left" :sx -1 :sy -1)
        (dict :n 4 :name "Down Right" :sx 1 :sy -1)))

;; ── Quadrant macros ────────────────────────────────────────────────────────

(def slot-key (inst-id n)
  (str "instance/" inst-id "/q-" n))

(def slot-scene-name (inst-id n)
  (str "%instance/" inst-id "/q-" n))

(def quadrant-macros (self)
  (filter (lambda (m) (= m.owner-instance self.id)) (macros)))

;; Quadrant n's macro, or nil while the host has not created it yet.
(def quadrant-macro (self n)
  (let ((key (slot-key self.id n)))
    (first (filter (lambda (m) (= m.script-key key)) (quadrant-macros self)))))

;; :on-create — one macro per quadrant.
(def spore-init-defaults (self)
  (map (lambda (q) (macro-ensure-owned (slot-key self.id q.n) q.name self.id (slot-scene-name self.id q.n)))
       quadrants))

;; The quadrant (1-4) of point (x, y), counter-clockwise from up-right.
(def quadrant-of (x y)
  (if (>= y 0) (if (>= x 0) 1 2) (if (< x 0) 3 4)))

;; One point's pull on quadrant n: its distance from the centre as a
;; fraction of reach in its own quadrant, 0 elsewhere.
(def pull (n x y)
  (if (= n (quadrant-of x y))
    (min 1 (/ (sqrt (+ (* x x) (* y y))) reach))
    0))

;; Write each quadrant macro's value for the orb at (x, y) and, while Shift
;; holds a pin, the pin at (px, py): each quadrant takes the stronger of the
;; two pulls, so the pin keeps its quadrant on while the orb drives another.
;; Only changed values are written.
(def drive-quadrants! (self x y pinned px py)
  (let ((ms (quadrant-macros self)))
    (when (not (empty? ms))
      (map (lambda (q)
             (let ((key (slot-key self.id q.n))
                   (m (first (filter (lambda (x) (= x.script-key key)) ms)))
                   (v (max (pull q.n x y) (if pinned (pull q.n px py) 0))))
               (when (and (not (= m nil)) (not (= m.value v)))
                 (set! m.value v))))
           quadrants))))

;; ── Release spring ─────────────────────────────────────────────────────────

;; Letting go springs the orb home: an underdamped spring (about 3 Hz,
;; damping ratio 0.22) overshoots the centre a few times, a jiggle, and the
;; quadrant macros follow it. Integrated in small substeps so a slow frame
;; never blows it up; it settles in about a second.
(def spring-omega (* 2 3.14159 3.0))
(def spring-zeta 0.22)
(def spring-substep (/ 1 240))
(def spring-rest 0.0005)

;; One substep of the spring for one axis: (position velocity).
(def spring-step (x v h)
  (let ((a (- (* (- 0 (* spring-omega spring-omega)) x) (* 2 spring-zeta spring-omega v))))
    (let ((v2 (+ v (* a h))))
      (list (+ x (* v2 h)) v2))))

;; Advance (x y vx vy) by dt in substeps.
(def spring-advance (x y vx vy dt)
  (if (<= dt 0)
    (list x y vx vy)
    (let ((h (min dt spring-substep))
          (sx (spring-step x vx (min dt spring-substep)))
          (sy (spring-step y vy (min dt spring-substep))))
      (spring-advance (nth sx 0) (nth sy 0) (nth sx 1) (nth sy 1) (- dt h)))))

;; :on-tick — once let go, step the spring and drive the quadrants; asleep
;; (falsy) once the orb rests at the centre. Held, it idles awake: a
;; release written this frame may only be readable next frame.
(def spore-tick (self dt &optional (drive true))
  (cond
    ((= self.press 1) true)
    ;; Already resting at the origin: skip spring integration, redundant
    ;; field writes, and macro scans.
    ((and (= self.orb-x 0) (= self.orb-y 0) (= self.vel-x 0) (= self.vel-y 0)) false)
    (else
      (let ((s (spring-advance self.orb-x self.orb-y self.vel-x self.vel-y (min dt 0.1)))
            (x (nth s 0)) (y (nth s 1)) (vx (nth s 2)) (vy (nth s 3))
            (rest (and (< (abs x) spring-rest) (< (abs y) spring-rest)
                       (< (abs vx) (* 20 spring-rest)) (< (abs vy) (* 20 spring-rest)))))
        (if rest
          (do (set! self.orb-x 0) (set! self.orb-y 0)
              (set! self.vel-x 0) (set! self.vel-y 0)
              (when drive (drive-quadrants! self 0 0 false 0 0))
              false)
          (do (set! self.orb-x x) (set! self.orb-y y)
              (set! self.vel-x vx) (set! self.vel-y vy)
              (when drive (drive-quadrants! self x y false 0 0))
              true))))))

;; ── Gesture ────────────────────────────────────────────────────────────────

;; The pin follows Shift while the orb is held: pressing it drops the pin
;; where the orb is (`at-x`, `at-y`), releasing it lifts the pin. Returns
;; (pinned px py) for this event. Instance writes land at the end of the
;; frame (reading self.pin-x back here would see the old value), so callers
;; use the returned pin, not the fields.
(def follow-shift! (self shift at-x at-y)
  (cond
    ((and shift (= self.pin 0))
     (do (set! self.pin-x at-x)
         (set! self.pin-y at-y)
         (set! self.pin 1)
         (list true at-x at-y)))
    ((and shift (= self.pin 1))
     (list true self.pin-x self.pin-y))
    ((= self.pin 1)
     (do (set! self.pin 0)
         (list false 0 0)))
    (else (list false 0 0))))

;; Grab anywhere on the spore: the orb keeps its offset from the pointer, so
;; it never jumps. The press point (relative to the orb's lit centre, as the
;; shader wants it) lights the gummy ring where the orb was grabbed. Shift
;; while holding pins the current spot (see follow-shift!); letting go
;; returns the orb to the centre and every quadrant to 0.
(def spore-pointer (self p &optional (drive true))
  (let ((half (alez.spore.orb/frame-half))
        (holding (= self.press 1)))
    (cond
      ((= p.phase :down)
       (let ((px (* p.x half))
             ;; Shader y points down; spore y points up.
             (py (* (- 0 p.y) half)))
         (do (set! self.grab-x (- px self.orb-x))
             (set! self.grab-y (- py self.orb-y))
             (set! self.press-x (- px (* self.orb-x 1.11)))
             (set! self.press-y (- py (* self.orb-y 1.11)))
             ;; Catching the orb mid-jiggle holds it where it is.
             (set! self.vel-x 0)
             (set! self.vel-y 0)
             (set! self.press 1))))
      ;; Shift pressed or released mid-gesture, the pointer still.
      ((= p.phase :modifiers)
       (when holding
         (let ((pin (follow-shift! self p.shift self.orb-x self.orb-y)))
           (when drive
             (drive-quadrants! self self.orb-x self.orb-y (nth pin 0) (nth pin 1) (nth pin 2))))))
      ((= p.phase :drag)
       (let ((px (* p.x half))
             (py (* (- 0 p.y) half))
             (tx (- px self.grab-x))
             (ty (- py self.grab-y))
             (d (sqrt (+ (* tx tx) (* ty ty))))
             (k (if (> d reach) (/ reach d) 1))
             (ox (* tx k))
             (oy (* ty k)))
         ;; The pin is Shift's alone (the :modifiers phase drops and lifts
         ;; it); moving never changes it, whatever was held at the press.
         (do (set! self.orb-x ox)
             (set! self.orb-y oy)
             (when drive
               (drive-quadrants! self ox oy (= self.pin 1) self.pin-x self.pin-y)))))
      ;; Letting go hands the orb to the release spring (spore-tick).
      ((= p.phase :up)
       (do (set! self.press 0)
           (set! self.pin 0)
           (set! self.vel-x 0)
           (set! self.vel-y 0)
           (when drive (drive-quadrants! self self.orb-x self.orb-y false 0 0))
           (instance-tick-wake self)))
      (else nil))))

;; ── Panel ──────────────────────────────────────────────────────────────────

(def quadrant-card (self q)
  (let ((m (quadrant-macro self q.n)))
    (box :key (str "spore-q-" self.id "-" q.n)
      :debug-name (str "spore-quadrant-" q.n)
      :width 9 :height 5.9 :padding 0.25 :corner-radius 6
      :background-color :instrument-group-bg
      :border-width (if (macro-armed? m) 1 0)
      :border-color (if (macro-armed? m) :rack-mapping-border :transparent)
      (if (= m nil)
        (label q.name :font-size 8.5 :color :dim :bg :transparent)
        (v-stack :gap 0.18 :align :center
          (subtree :key (str "spore-q-name-" self.id "-" q.n)
            (text-input :debug-name (str "spore-quadrant-name-" q.n)
              :width 8.4 :height 0.92 :font-size 8.5 :value m.name
              :on-change (lambda (name) (set! m.name name))))
          (knob-number :debug-name (str "spore-quadrant-level-" q.n)
            :value #'m.value :min 0 :max 1 :decimals 2
            :width 8.4 :height 2.85 :knob-size 2.05 :font-size 8.5 :label-font-size 8
            :text-color :fg
            :on-change (lambda (v) (set! m.value v)))
          (button (if (> (len m.mappings) 0) (str "map · " (len m.mappings)) "map")
            :debug-name (str "spore-quadrant-map-" q.n)
            :width 8.4 :height 0.92 :font-size 8.0 :corner-radius 4
            :active (if (macro-armed? m) 1 0)
            :background-color :fx-panel-bg
            :active-background-color :rack-mapping-bg
            :border-color :transparent
            :color (if (> (len m.mappings) 0) :green :dim)
            :active-color :black
            :on-click (lambda (event)
              (when (macro-toggle-inline-arm m)
                (set! self.show-mappings true)))))))))

(def quadrant-column (self top bottom)
  (v-stack :gap 0.5 :v-align :center :height :fill
    (quadrant-card self top)
    (box :flex 1)
    (quadrant-card self bottom)))

(def nth-quadrant (n)
  (first (filter (lambda (q) (= q.n n)) quadrants)))

;; Three sliders: shows and hides the quadrant knobs and the mapping toggle.
;; Bright while the controls show, dim while only the spore does.
(defwidget spore-controls-icon
  :width 2.2 :height 1.2
  :paint-margin 0.3
  :state (active)
  :shader
  (let ((ink (if (= active 1) :fg :dimmer)))
    (sdf/layer
      (sdf/fill (sdf/rounded-rect (* 0.92 width) (* 0.9 height) (* 0.5 height))
        (material :color (if (= active 1) :gray :transparent)))
      (sdf/fill (sdf/translate -0.32 0.0 (sdf/rounded-rect 0.04 0.4 0.02)) (material :color ink))
      (sdf/fill (sdf/translate 0.0 0.0 (sdf/rounded-rect 0.04 0.4 0.02)) (material :color ink))
      (sdf/fill (sdf/translate 0.32 0.0 (sdf/rounded-rect 0.04 0.4 0.02)) (material :color ink))
      (sdf/fill (sdf/translate -0.32 0.14 (sdf/rounded-rect 0.11 0.07 0.04)) (material :color ink))
      (sdf/fill (sdf/translate 0.0 -0.18 (sdf/rounded-rect 0.11 0.07 0.04)) (material :color ink))
      (sdf/fill (sdf/translate 0.32 0.05 (sdf/rounded-rect 0.11 0.07 0.04)) (material :color ink)))))

(def controls-toggle (self)
  (subtree :key (str "spore-controls-toggle-" self.id)
    (spore-controls-icon :debug-name "spore-toggle-controls"
      :active (if self.hide-knobs 0 1)
      :on-click |x y r| (set! self.hide-knobs (not self.hide-knobs)))))

(def spore-header (self ms)
  (let ((armed (first (filter macro-armed? ms))))
    (h-stack :width :fill :height 1.35 :gap 0.4 :align :center
      (if armed
        (h-stack :gap 0.35 :align :center :flex 1
          (label (str "mapping " armed.name " — click any green parameter")
            :debug-name "spore-arm-banner" :width 31 :font-size 8.5 :color :green :bg :transparent)
          (button "done" :debug-name "spore-arm-done"
            :width 4.4 :height 1.0 :font-size 8.2 :corner-radius 4
            :background-color (rgba 0.18 0.85 0.42 0.26) :color :foreground
            :on-click (lambda (event) (clear-mapping-arm))))
        (if self.hide-knobs
          (box :flex 1)
          (label "drag the orb · each quadrant is a macro"
            :flex 1 :width 24 :font-size 8.5 :color :dim :bg :transparent)))
      (when (not self.hide-knobs)
       (button (if self.show-mappings "hide map" "mappings")
        :debug-name "spore-toggle-mappings"
        :width 6.4 :height 1.05 :font-size 8.2 :corner-radius 4
        :active (if self.show-mappings 1 0)
        :background-color :mixer-control-bg
        :active-background-color (rgba 0.35 0.65 0.95 0.22)
        :color :dim :active-color :foreground
        :on-click (lambda (event) (set! self.show-mappings (not self.show-mappings)))))
      (button "look" :debug-name "spore-toggle-look"
        :width 4.2 :height 1.05 :font-size 8.2 :corner-radius 4
        :active (if self.show-look 1 0)
        :background-color :mixer-control-bg
        :active-background-color (rgba 0.35 0.65 0.95 0.22)
        :color :dim :active-color :foreground
        :on-click (lambda (event) (set! self.show-look (not self.show-look))))
      (controls-toggle self))))

(def orb-view (self height)
  (alez.spore.orb/spore-orb :key (str "spore-orb-" self.id)
    :debug-name "spore-orb"
    :width :fill :height height :flex 1
    :orb-x #'self.orb-x :orb-y #'self.orb-y
    :press-x #'self.press-x :press-y #'self.press-y :press #'self.press
    :pin-x #'self.pin-x :pin-y #'self.pin-y :pin #'self.pin
    :on-pointer (lambda (p) (spore-pointer self p))))

;; The spore, with its look's tweak panel beside it while `look` is on.
(def spore-panel (self)
  (if self.show-look
    (box :width :fill :height :fill :background-color :buffer-bg
      (h-stack :width :fill :height :fill :align :stretch
        (box :flex 1 :height :fill (spore-body self))
        (tweak-panel "spore-look")))
    (spore-body self)))

(def spore-body (self)
  (let ((ms (quadrant-macros self))
        (armed (first (filter macro-armed? ms))))
    (box :key (str "spore-panel-" self.id)
      :debug-name "spore-panel"
      :width :fill :height :fill :padding 0.45
      :background-color :buffer-bg
      (v-stack :width :fill :height :fill :gap 0.4
        (spore-header self ms)
        (if (and self.hide-knobs (not armed))
          ;; Controls hidden: the spore alone, filling the panel.
          (orb-view self :fill)
        ;; The spore keeps its size; everything under the header scrolls
        ;; together, so a long mapping list never squeezes it out.
        (scroll :width :fill :flex 1
          (v-stack :width :fill :gap 0.4
            (h-stack :width :fill :height 18 :min-height 18 :shrink 0 :gap 0.5 :align :center
              (quadrant-column self (nth-quadrant 2) (nth-quadrant 3))
              (orb-view self 18)
              (quadrant-column self (nth-quadrant 1) (nth-quadrant 4)))
            (when (or self.show-mappings armed)
              (box :debug-name "spore-mapping-drawer"
                :width :fill :padding 0.35 :corner-radius 6 :background-color :bg
                (macro-inline-mapping-list (if armed (list armed) ms) (not armed)
                  (if armed
                    "Click any green parameter on a track, bus, or device tile to map it"
                    "Nothing mapped yet — click map on a quadrant, then click a green parameter")))))))))))

;; ── Tab icon: an orb in a four-lobed body ──────────────────────────────────

(defwidget spore-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((ink (rgba 1 1 1 1))
        (lobes (+ (sdf/circle 0.62) (* 0.18 (- (abs (* x y)) 0.1)))))
    (sdf/layer
      (sdf/stroke lobes 0.1 ink)
      (sdf/fill (sdf/circle 0.26) ink))))

(def-kind spore
  :document ()
  :state ((orb-x 0) (orb-y 0)
          (press-x 0) (press-y 0) (press 0)
          (grab-x 0) (grab-y 0)
          (pin-x 0) (pin-y 0) (pin 0)
          (vel-x 0) (vel-y 0)
          (show-mappings false)
          (hide-knobs false)
          (show-look false))
  :view spore-panel
  :icon "spore-tab-icon"
  :icon-fill '(0.18 0.78 0.48)
  :on-create spore-init-defaults
  :on-tick spore-tick)
