;; alez.viz.faces — visualizers written as fragment shaders over list data.
;;
;; Each face below is an ordinary `defwidget`: a :shader that runs once per
;; pixel and returns a colour. What makes them visualizers is the array
;; state, `(name :floats n)` in :state, which the shader reads by index:
;;
;;   (name i)        the i-th float (i is clamped into the array, so an
;;                   index past either end reads the nearest entry)
;;   (size name)     how many floats the instance gave (missing ones read 0)
;;
;; An instance gives an array either a list of numbers (flat or nested),
;;
;;   (bars-face :bins (list 0.1 0.5 0.9))
;;
;; or a live audio feed, a dict the host fills on every repaint:
;;
;;   (scope-face :wave (dict :feed :scope :frames 1024 :source :master))
;;   (bars-face  :bins (dict :feed :spectrum :fft-size 2048))
;;   (fall-face  :spec (dict :feed :waterfall :bins 64))
;;
;; (`alez.viz.ui` builds those dicts: scope-feed, spectrum-feed,
;; waterfall-feed.) Limits: 8 arrays and 4096 floats per widget, and the
;; arrays take 2 of a widget's 16 state floats.
;;
;; Shader coordinates: x runs -width..width left to right and y runs
;; -height..height top to bottom, where the shorter side is 1 (so a circle
;; of radius 1 touches the nearer edges). Most faces start by turning those
;; into u (0..1 left to right) and v (0..1 bottom to top).
;;
;; The shader language has no loops. To visit every entry of an array per
;; pixel, unroll with a macro (see `each-event` and events-face); otherwise
;; index by position, as the other faces do.
;;
;; Edit a face and re-evaluate its form (or save the file): the tab redraws
;; with the new shader. A shader that does not compile is an evaluation
;; error naming the widget.

(module alez.viz.faces)

(export scope-face bars-face fall-face ring-face lane-face events-face each-event
        fall-bins events-shown)

;; ── scope ───────────────────────────────────────────────────────────────────
;; `wave`: samples -1..1, oldest first. The trace is lit wherever the pixel
;; sits between two neighbouring samples (so steep edges stay solid), with
;; an exponential glow around it. `gain` scales the samples; `thickness`
;; is the trace's half-height as a fraction of the widget's.
(defwidget scope-face
  :width 60 :height 6
  :state (gain thickness (wave :floats 1024))
  :shader
  (let ((u (* 0.5 (+ (/ x width) 1.0)))
        (v (/ y height))                           ; -1 top .. 1 bottom
        (p (* u (- (size wave) 1.0)))
        (a (* gain (wave (floor p))))
        (b (* gain (wave (+ (floor p) 1.0))))
        (lo (min a b))
        (hi (max a b))
        (s (* -1.0 (/ v 0.92)))                    ; the sample this pixel row stands for
        (d (max (- lo s) (- s hi) 0.0))            ; distance outside the lo..hi span
        (core (smoothstep (* 1.5 thickness) (* 0.5 thickness) d))
        (glow (* 0.35 (exp (* -18.0 d))))
        (grid (* 0.08 (smoothstep 0.012 0.0 (abs v))))
        (ink (rgba 0.45 0.95 0.80 1.0)))
    (+ (rgba 0.03 0.04 0.05 1.0)
       (* ink (rgba (+ core glow grid) (+ core glow grid) (+ core glow grid) 0.0)))))

;; ── spectrum bars ───────────────────────────────────────────────────────────
;; `bins`: levels 0..1, low frequencies first; one bar each. A bar is cool at
;; its foot and warm at its top, with a bright cap on its level.
(defwidget bars-face
  :width 40 :height 7
  :state ((bins :floats 128))
  :shader
  (let ((u (* 0.5 (+ (/ x width) 1.0)))
        (v (- 1.0 (* 0.5 (+ (/ y height) 1.0))))   ; 0 bottom .. 1 top
        (cell (* u (size bins)))
        (level (bins (floor cell)))
        (inside (if (and (> (fract cell) 0.14) (< (fract cell) 0.86)) 1.0 0.0))
        (body (* inside (if (< v level) 1.0 0.0)))
        (cap (* inside (smoothstep 0.03 0.0 (abs (- v level)))))
        (cool (rgba 0.16 0.42 0.95 1.0))
        (warm (rgba 1.00 0.55 0.18 1.0))
        (ink (mix cool warm (clamp (* v 1.25) 0.0 1.0))))
    (+ (rgba 0.03 0.04 0.05 1.0)
       (* ink (rgba body body body 0.0))
       (rgba (* 0.9 cap) (* 0.9 cap) (* 0.9 cap) 0.0))))

;; ── waterfall ───────────────────────────────────────────────────────────────
;; `spec`: spectra over time, `fall-bins` levels per row, newest row first.
;; Drawn newest at the top, through a black / violet / amber / white ramp.
;; The shader's 64.0 / 63.0 are `fall-bins`: change them together.
(def fall-bins 64)

(defwidget fall-face
  :width 40 :height 8
  :state ((spec :floats 4096))
  :shader
  (let ((u (* 0.5 (+ (/ x width) 1.0)))
        (w (* 0.5 (+ (/ y height) 1.0)))           ; 0 top .. 1 bottom
        (rows (floor (/ (size spec) 64.0)))
        (row (min (floor (* w rows)) (- rows 1.0)))
        (bin (min (floor (* u 64.0)) 63.0))
        (e (spec (+ (* row 64.0) bin)))
        (fade (- 1.0 (* 0.55 w)))                  ; older rows dim
        (t (* e fade))
        (low (mix (rgba 0.02 0.02 0.05 1.0) (rgba 0.45 0.12 0.70 1.0) (clamp (* t 2.5) 0.0 1.0)))
        (mid (mix low (rgba 1.00 0.62 0.15 1.0) (clamp (- (* t 2.5) 1.0) 0.0 1.0))))
    (mix mid (rgba 1.0 1.0 0.92 1.0) (clamp (- (* t 4.0) 3.0) 0.0 1.0))))

;; ── ring ────────────────────────────────────────────────────────────────────
;; `bins` bent round a circle, mirrored left and right with the lows at the
;; top; each level pushes the ring outward. `wave` (a scope) ripples the
;; inner edge, and the lowest bins light the middle.
(defwidget ring-face
  :width 16 :height 7
  :state ((bins :floats 64) (wave :floats 256))
  :shader
  (let ((r (length (vec2 x y)))
        (turn (fract (+ (/ (atan2 y x) 6.2831853) 0.25)))   ; 0 at the top, clockwise
        (side (abs (- (* 2.0 turn) 1.0)))                   ; 1 at the top, 0 at the bottom
        (level (bins (* (- 1.0 side) (- (size bins) 1.0))))
        (ripple (* 0.05 (wave (* turn (- (size wave) 1.0)))))
        (inner (+ 0.36 ripple))
        (outer (+ inner 0.03 (* 0.52 level)))
        (band (* (smoothstep (- inner 0.012) inner r) (smoothstep (+ outer 0.012) outer r)))
        (halo (* 0.30 (exp (* -9.0 (max (- r outer) 0.0)))) )
        (kick (* 0.5 (+ (bins 0.0) (bins 1.0))))
        (core (* kick (smoothstep (* 0.34 (+ 0.4 kick)) 0.0 r)))
        (cool (rgba 0.20 0.55 1.00 1.0))
        (warm (rgba 1.00 0.45 0.35 1.0))
        (ink (mix cool warm (clamp (* 1.6 level) 0.0 1.0)))
        (lit (+ band (* halo level))))
    (+ (rgba 0.03 0.04 0.05 1.0)
       (* ink (rgba lit lit lit 0.0))
       (rgba core (* 0.8 core) (* 0.6 core) 0.0))))

;; ── pattern lane ────────────────────────────────────────────────────────────
;; Control data: one track's steps as three lists (1/0 per step, velocity
;; 0..1, transpose in semitones). `track` is the track itself: the shader
;; reads its colour, length and playhead as live fields, so the playhead
;; moves without the view running again.
(defwidget lane-face
  :width 80 :height 2
  :state (track (gate :floats 256) (vel :floats 256) (pitch :floats 256))
  :shader
  (let ((u (* 0.5 (+ (/ x width) 1.0)))
        (v (- 1.0 (* 0.5 (+ (/ y height) 1.0))))
        (steps (max track.num-steps 1.0))
        (cell (* u steps))
        (i (floor cell))
        (f (fract cell))
        (on (gate i))
        (level (* on (vel i)))
        ;; a note sits at its pitch (two octaves either way fill the lane)
        (at (clamp (+ 0.5 (/ (pitch i) 48.0)) 0.08 0.92))
        (note (* level
                 (if (and (> f 0.10) (< f 0.90)) 1.0 0.0)
                 (smoothstep 0.24 0.10 (abs (- v at)))))
        (stem (* 0.22 level (if (and (> f 0.44) (< f 0.56) (< v at)) 1.0 0.0)))
        (beat (if (< (mod i 4.0) 0.5) 0.055 0.025))
        (bar (* beat (if (< f 0.04) 1.0 0.0)))
        (here (if (and (>= track.playhead 0.0) (< (abs (- i track.playhead)) 0.5)) 0.16 0.0))
        (lit (+ note stem)))
    (+ (rgba 0.03 0.04 0.05 1.0)
       (vec4 (* track.color lit) 0.0)
       (rgba (+ bar here) (+ bar here) (+ bar here) 0.0))))

;; ── events ──────────────────────────────────────────────────────────────────
;; Control data as the scheduler heard it: `ev` holds the newest
;; `events-shown` output notes, five floats each (node track beat transpose
;; velocity), newest first. Each is a dot at its beat (the newest beats on
;; the right, `window` beats across) and transpose, in its track's hue,
;; ringing outward for a beat after it plays. `now` is the scheduler's beat.

;; (each-event k n body): body once for each k = 0 .. n-1, summed. The
;; shader language has no loop, so this writes the n copies out.
(defmacro each-event (k n body)
  `(+ ,@(map (lambda (i) `(let ((,k ,i)) ,body)) (range n))))

;; The shader's 40 and `ev`'s 200 floats (40 x 5) are `events-shown`: change
;; them together.
(def events-shown 40)

(defwidget events-face
  :width 40 :height 8
  :state (now window (ev :floats 200))
  :shader
  (let ((u (* 0.5 (+ (/ x width) 1.0)))
        (v (- 1.0 (* 0.5 (+ (/ y height) 1.0))))
        (span (max window 1.0))
        ;; (vec3 …) around the sum states its type: a binding whose value
        ;; ends in nested lets is otherwise taken for a float.
        (dots
          (vec3 (alez.viz.faces/each-event k 40
            (let ((at (* k 5.0))
                  (age (- now (ev (+ at 2.0))))             ; beats since it played
                  (ex (- 1.0 (/ age span)))
                  (ey (clamp (+ 0.5 (/ (ev (+ at 3.0)) 48.0)) 0.06 0.94))
                  (dx (* (- u ex) (/ width height)))        ; in widget heights, like dy
                  (dy (- v ey))
                  (d (sqrt (+ (* dx dx) (* dy dy))))
                  (alive (if (and (>= age 0.0) (< age span)) (ev (+ at 4.0)) 0.0))
                  (dot (smoothstep 0.060 0.030 d))
                  (ring (* (max (- 1.0 age) 0.0)
                           (smoothstep 0.02 0.0 (abs (- d (* 0.16 age))))))
                  (hue (* 0.61803 (ev (+ at 1.0))))
                  (tint (vec3 (+ 0.55 (* 0.45 (cos (* 6.2831853 hue))))
                              (+ 0.55 (* 0.45 (cos (* 6.2831853 (+ hue 0.33)))))
                              (+ 0.55 (* 0.45 (cos (* 6.2831853 (+ hue 0.67))))))))
              (* tint (* alive (+ dot ring) (- 1.0 (* 0.6 (/ age span)))))))))
        (beat-line (* 0.05 (smoothstep 0.012 0.0
                             (abs (- (fract (+ (* (- 1.0 u) span) now)) 0.5))))))
    (+ (rgba 0.03 0.04 0.05 1.0)
       (vec4 dots 0.0)
       (rgba beat-line beat-line beat-line 0.0))))
