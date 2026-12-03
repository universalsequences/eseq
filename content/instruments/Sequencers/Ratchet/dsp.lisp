;; Ratchet Sequencer Device (docs/sequencer-devices-spec.md)
;; Re-triggers at `rate` Hz after each incoming step trigger, stepping pitch
;; by `pitch_step` semitones and decaying velocity across the burst.

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param rate       @default 8.0  @min 0.5  @max 64.0 @unit hz @mod true @mod-mode additive)
(param decay      @default 0.35 @min 0.02 @max 2.0  @unit s  @mod true @mod-mode additive)
(param pitch_step @default 0.0  @min -12  @max 12   @unit st @mod true @mod-mode additive)
(param vel_decay  @default 0.75 @min 0.1  @max 1.0           @mod true @mod-mode additive)

(make-history prev_ramp)
(make-history burst_env)
(make-history hit_count)

(def trig_on (gt trigger 0.5))
(def ramp (phasor (mod rate) trigger))
(def prev_r (read-history prev_ramp))
(def _w_ramp (write-history prev_ramp ramp))

;; Envelope initialized to 1.0 on incoming trigger, decaying over `decay` seconds.
(def env_coef (exp (/ -6.907755 (* (max (mod decay) 0.005) 48000.0))))
(def env_next (gswitch trig_on 1.0 (* (read-history burst_env) env_coef)))
(def _w_env (write-history burst_env env_next))

;; Fire on incoming trigger OR on each phasor wrap while burst_env is active.
(def wrapped (lt (- ramp prev_r) -0.5))
(def active_wrap (* wrapped (gt env_next 0.05)))
(def pulse (min (+ trig_on active_wrap) 1.0))

;; Count hits within the burst for pitch stepping and velocity tilt.
(def prev_hits (read-history hit_count))
(def hits_next (gswitch trig_on 0.0 (+ prev_hits active_wrap)))
(def _w_hits (write-history hit_count hits_next))

(def note_st (* hits_next (mod pitch_step)))
(def vel_out (clip (* velocity (pow (max (mod vel_decay) 0.1) hits_next)) 0.05 1.0))

(out pulse    1 @modulator 1 @name trig @role trigger)
(out note_st  2 @modulator 2 @name note @role note)
(out vel_out  3 @modulator 3 @name vel  @role velocity)
(out env_next 4 @modulator 4 @name env  @role mod)
