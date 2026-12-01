;; Clock Burst Sequencer Device (docs/sequencer-devices-spec.md)
;; Multiplies the bar-phase `clock` by `base_div` normally and jumps to
;; `burst_div` while an incoming trigger's burst window is active.

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param base_div  @default 8.0  @min 1.0  @max 64.0  @mod true @mod-mode additive)
(param burst_div @default 32.0 @min 2.0  @max 128.0 @mod true @mod-mode additive)
(param window    @default 0.25 @min 0.02 @max 1.5   @unit s @mod true @mod-mode additive)
(param dur_steps @default 0.5  @min 0.1  @max 4.0   @mod true @mod-mode additive)

(make-history burst_env)
(make-history prev_phase)

(def trig_on (gt trigger 0.5))
(def coef (exp (/ -6.907755 (* (max (mod window) 0.005) 48000.0))))
(def env_next (gswitch trig_on 1.0 (* (read-history burst_env) coef)))
(def _w_env (write-history burst_env env_next))

(def in_burst (gt env_next 0.15))
(def mult (gswitch in_burst (floor (max (mod burst_div) 1.0)) (floor (max (mod base_div) 1.0))))
(def scaled (* clock mult))
(def phase (- scaled (floor scaled)))
(def prev_p (read-history prev_phase))
(def _w_p (write-history prev_phase phase))

(def pulse (lt (- phase prev_p) -0.5))
(def vel_out (clip (+ 0.45 (* 0.55 env_next)) 0.1 1.0))
(def dur_out (gswitch in_burst (* (mod dur_steps) 0.35) (mod dur_steps)))

(out pulse   1 @modulator 1 @name trig @role trigger)
(out vel_out 2 @modulator 2 @name vel  @role velocity)
(out dur_out 3 @modulator 3 @name dur  @role duration)
(out phase   4 @modulator 4 @name ramp @role mod)
