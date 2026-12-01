;; Gravity Bounce Sequencer Device (docs/sequencer-devices-spec.md)
;; Physical elastic-rebound sequencer: each incoming step trigger fires an
;; immediate downbeat hit and launches a ball upward; each rebound emits a
;; sample-exact trigger whose timing accelerates (`bounce < 1`, gravity) or
;; decelerates (`bounce > 1`, anti-gravity). Outputs pitch climb/drop in raw
;; semitones, impact velocity, shrinking duration, and continuous height/energy
;; modulation lanes to shape synth timbre in lockstep with the physics.

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param init_hz    @default 4.5  @min 0.5  @max 24.0 @unit hz @mod true @mod-mode additive)
(param bounce     @default 0.74 @min 0.35 @max 1.30          @mod true @mod-mode additive)
(param bounces    @default 8.0  @min 1.0  @max 16.0          @mod true @mod-mode additive)
(param pitch_step @default 2.0  @min -12  @max 12   @unit st @mod true @mod-mode additive)
(param vel_curve  @default 0.80 @min 0.10 @max 1.50          @mod true @mod-mode additive)
(param dur_scale  @default 0.75 @min 0.10 @max 2.00          @mod true @mod-mode additive)

(make-history pos_y)
(make-history vel_y)
(make-history v0_latched)
(make-history hit_idx)
(make-history active_flag)
(make-history vel_latched)
(make-history energy_env)

(def dt (/ 1.0 (max samplerate 1.0)))
(def trig_on (gt trigger 0.5))
(def g 9.81)

;; Initial upward launch velocity chosen so first flight time T0 = 1 / init_hz:
;; T0 = 2 * v0 / g  =>  v0 = 0.5 * g / init_hz.
(def launch_v0 (/ (* 0.5 g) (max (mod init_hz) 0.25)))
(def max_hits (floor (max (mod bounces) 1.0)))
(def restit (clip (mod bounce) 0.25 1.35))

(def prev_y (read-history pos_y))
(def prev_vy (read-history vel_y))
(def prev_v0 (max (read-history v0_latched) 0.001))
(def prev_hits (read-history hit_idx))
(def prev_active (gt (read-history active_flag) 0.5))
(def prev_vel (gswitch (gt (read-history vel_latched) 0.01) (read-history vel_latched) 0.85))

;; Step physics when active (not on trigger sample, which launches cleanly).
(def vy_step (- prev_vy (* g dt)))
(def y_step (+ prev_y (* vy_step dt)))

;; Detect floor rebound: was active, descending, crossed y <= 0, and hits left.
(def can_bounce (* prev_active (* (lt prev_vy 0.0) (lte y_step 0.0))))
(def next_bounce_idx (+ prev_hits 1.0))
(def within_count (lt next_bounce_idx max_hits))
;; Cap minimum rebound velocity so ultra-tiny rebounds don't turn into DC noise.
(def rebound_vy (* (abs vy_step) restit))
(def min_rebound_v (* 0.5 g 0.008))
(def rebound_valid (* can_bounce (* within_count (gt rebound_vy min_rebound_v))))
;; Clamp rebound_vy upper bound so anti-gravity (`bounce > 1`) stays finite.
(def clamped_rebound_vy (min rebound_vy 40.0))

;; Incoming step trigger fires immediately (hit 0) and launches ball upward.
(def y_next (gswitch trig_on 0.0
              (gswitch rebound_valid 0.0
                (gswitch prev_active (max y_step 0.0) 0.0))))
(def vy_next (gswitch trig_on launch_v0
               (gswitch rebound_valid clamped_rebound_vy
                 (gswitch (* can_bounce (- 1.0 rebound_valid)) 0.0
                   (gswitch prev_active vy_step 0.0)))))
(def active_next (gswitch trig_on 1.0
                   (gswitch (* can_bounce (- 1.0 rebound_valid)) 0.0
                     (gswitch prev_active 1.0 0.0))))
(def hits_next (gswitch trig_on 0.0
                 (gswitch rebound_valid next_bounce_idx prev_hits)))
(def v0_next (gswitch trig_on launch_v0 prev_v0))
(def vel_base_next (gswitch trig_on (clip velocity 0.1 1.0) prev_vel))

(def _wy (write-history pos_y y_next))
(def _wvy (write-history vel_y vy_next))
(def _wv0 (write-history v0_latched v0_next))
(def _wh (write-history hit_idx hits_next))
(def _wa (write-history active_flag active_next))
(def _wvl (write-history vel_latched vel_base_next))

;; Emit 1-sample trigger on incoming step OR valid elastic rebound.
(def pulse (min (+ trig_on rebound_valid) 1.0))

;; Pitch climbs/falls per bounce in raw semitones (routed through track FTS!).
(def note_st (clip (* hits_next (mod pitch_step)) -36.0 36.0))

;; Velocity follows impact curve (decays when vel_curve < 1, swells when > 1).
(def vel_out (clip (* vel_base_next (pow (max (mod vel_curve) 0.05) hits_next)) 0.08 1.0))

;; Expected flight time T = 2 * vy / g, converted to approximate 16th-steps (~0.125s/step at 120bpm).
(def flight_sec (max (/ (* 2.0 (abs vy_next)) g) 0.012))
(def dur_out (clip (* (/ flight_sec 0.125) (mod dur_scale)) 0.06 4.0))

;; Continuous normalized arc height (0..1) and smooth kinetic energy envelope.
(def apex_h (max (/ (* v0_next v0_next) (* 2.0 g)) 0.001))
(def height_mod (clip (/ y_next apex_h) 0.0 1.0))
(def energy_target (gswitch (gt active_next 0.5) (clip (/ (abs vy_next) (max v0_next 0.001)) 0.0 1.0) 0.0))
(def energy_coef (exp (/ -1.0 (* 0.025 (max samplerate 1.0)))))
(def energy_next (+ (* (read-history energy_env) energy_coef) (* energy_target (- 1.0 energy_coef))))
(def _we (write-history energy_env energy_next))

(out pulse       1 @modulator 1 @name trig   @role trigger)
(out note_st     2 @modulator 2 @name note   @role note)
(out vel_out     3 @modulator 3 @name vel    @role velocity)
(out dur_out     4 @modulator 4 @name dur    @role duration)
(out height_mod  5 @modulator 5 @name height @role mod)
(out energy_next 6 @modulator 6 @name energy @role mod)
