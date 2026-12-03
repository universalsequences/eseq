;; Lorenz Chaos Sequencer Device (docs/sequencer-devices-spec.md)
;; Continuous Lorenz chaotic attractor perturbed by incoming triggers;
;; emits threshold-crossing triggers, raw semitone pitch (`x * range`),
;; velocity, and two continuous chaos modulation lanes (`y`, `z`).

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param speed    @default 6.0  @min 0.2  @max 40.0 @mod true @mod-mode additive)
(param rho      @default 28.0 @min 10.0 @max 45.0 @mod true @mod-mode additive)
(param range_st @default 12.0 @min 0.0  @max 36.0 @unit st @mod true @mod-mode additive)
(param thresh   @default 0.35 @min -0.8 @max 0.8  @mod true @mod-mode additive)

(make-history lx)
(make-history ly)
(make-history lz)
(make-history seeded)
(make-history prev_x)

(def is_seeded (gt (read-history seeded) 0.5))
(def _w_seed (write-history seeded 1.0))

(def trig_on (gt trigger 0.5))
(def x0 (gswitch is_seeded (read-history lx) 0.1))
(def y0 (gswitch is_seeded (read-history ly) 0.0))
(def z0 (gswitch is_seeded (read-history lz) 0.0))

;; Perturb x slightly on incoming step triggers to lock/excite the orbit.
(def xp (+ x0 (* trig_on 1.5)))
(def dt (/ (mod speed) 48000.0))
(def sigma 10.0)
(def beta 2.666667)

(def dx (* sigma (- y0 xp)))
(def dy (- (* xp (- (mod rho) z0)) y0))
(def dz (- (* xp y0) (* beta z0)))

(def x1 (clip (+ xp (* dx dt)) -30.0 30.0))
(def y1 (clip (+ y0 (* dy dt)) -35.0 35.0))
(def z1 (clip (+ z0 (* dz dt)) 0.0 60.0))

(def _wx (write-history lx x1))
(def _wy (write-history ly y1))
(def _wz (write-history lz z1))

(def xn (clip (/ x1 20.0) -1.0 1.0))
(def yn (clip (+ 0.5 (/ y1 50.0)) 0.0 1.0))
(def zn (clip (/ z1 50.0) 0.0 1.0))

(def prev_xn (read-history prev_x))
(def _wpx (write-history prev_x xn))

;; Rising crossing over `thresh` fires a trigger pulse.
(def th (mod thresh))
(def pulse (* (gte xn th) (lt prev_xn th)))
(def note_st (* xn (mod range_st)))
(def vel_out (clip (+ 0.3 (* 0.7 zn)) 0.1 1.0))

(out pulse   1 @modulator 1 @name trig @role trigger)
(out note_st 2 @modulator 2 @name note @role note)
(out vel_out 3 @modulator 3 @name vel  @role velocity)
(out yn      4 @modulator 4 @name y    @role mod)
(out zn      5 @modulator 5 @name z    @role mod)
