;; Polyrhythm Phase Sequencer Device (docs/sequencer-devices-spec.md)
;; Steve Reich / Autechre polymetric phase-interference engine. Runs two
;; coupled bar-clock streams (`div_a` vs `div_b`) where Stream B continuously
;; precesses by `drift` Hz. Stream A plays base pitch while Stream B plays
;; `interval` semitones away; whenever A & B coincide within a narrow clash
;; window, an automatic high-speed micro-flam burst erupts at `clash_hz`!
;; Incoming step triggers snap the drift accumulator back to phase 0.

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param div_a     @default 5.0  @min 1.0  @max 24.0          @mod true @mod-mode additive)
(param div_b     @default 7.0  @min 1.0  @max 24.0          @mod true @mod-mode additive)
(param drift     @default 0.08 @min -0.5 @max 0.5  @unit hz @mod true @mod-mode additive)
(param interval  @default 7.0  @min -24  @max 24   @unit st @mod true @mod-mode additive)
(param clash_hz  @default 24.0 @min 0.0  @max 48.0 @unit hz @mod true @mod-mode additive)
(param dur_steps @default 0.65 @min 0.10 @max 4.00          @mod true @mod-mode additive)

(make-history prev_pa)
(make-history prev_pb)
(make-history drift_phase)
(make-history clash_env)
(make-history prev_flam)
(make-history last_note)

(def dt (/ 1.0 (max samplerate 1.0)))
(def trig_on (gt trigger 0.5))

;; Continuous phase precession for Stream B (evolves freely across bars;
;; incoming step triggers nudge phase slightly for interactive groove shifts).
(def dp_raw (+ (read-history drift_phase) (* (mod drift) dt) (* trig_on 0.035)))
(def dp_next (- dp_raw (floor dp_raw)))
(def _wdp (write-history drift_phase dp_next))

;; Stream A & Stream B wrapped bar-clock phases.
(def sa (* clock (floor (max (mod div_a) 1.0))))
(def pa (- sa (floor sa)))
(def sb (+ (* clock (floor (max (mod div_b) 1.0))) dp_next))
(def pb (- sb (floor sb)))

(def pulse_a (lt (- pa (read-history prev_pa)) -0.5))
(def pulse_b (lt (- pb (read-history prev_pb)) -0.5))
(def _wpa (write-history prev_pa pa))
(def _wpb (write-history prev_pb pb))

;; Measure phase proximity between Stream A and Stream B on every pulse.
(def diff_ab (abs (- pa pb)))
(def circ_dist (min diff_ab (- 1.0 diff_ab)))
(def near_clash (lt circ_dist 0.14))
(def clash_hit (* (min (+ pulse_a pulse_b) 1.0) (* near_clash (gt (mod clash_hz) 0.5))))

;; Short burst envelope triggered by polymetric clashes (~160ms).
(def c_coef (exp (/ -6.907755 (* 0.16 (max samplerate 1.0)))))
(def c_env (gswitch clash_hit 1.0 (* (read-history clash_env) c_coef)))
(def _wce (write-history clash_env c_env))

;; High-speed micro-flam phasor active only during clash window.
(def flam_r (phasor (max (mod clash_hz) 1.0) clash_hit))
(def prev_fl (read-history prev_flam))
(def _wfl (write-history prev_flam flam_r))
(def flam_wrap (* (lt (- flam_r prev_fl) -0.5) (gt c_env 0.12)))

(def pulse (min (+ pulse_a (+ pulse_b (+ flam_wrap trig_on))) 1.0))

;; Assign pitch per voice: A = 0 st, B = +interval, clash flam = +12 st (or 2x interval).
(def iv (mod interval))
(def note_now (gswitch flam_wrap (clip (+ iv 12.0) -36.0 36.0)
                (gswitch pulse_b iv
                  (gswitch (+ pulse_a trig_on) 0.0 (read-history last_note)))))
(def _wn (write-history last_note note_now))

(def vel_out (gswitch flam_wrap (clip (* 0.85 c_env) 0.15 1.0)
               (gswitch clash_hit 1.0
                 (gswitch pulse_b 0.72 0.88))))
(def dur_out (gswitch flam_wrap (clip (* (mod dur_steps) 0.25) 0.06 1.0) (mod dur_steps)))

;; Mod outputs: living phase interference wave + slow precession ramp.
(def interf (+ 0.5 (* 0.5 (cos (* 6.2831853 (- pa pb))))))

(out pulse    1 @modulator 1 @name trig      @role trigger)
(out note_now 2 @modulator 2 @name note      @role note)
(out vel_out  3 @modulator 3 @name vel       @role velocity)
(out dur_out  4 @modulator 4 @name dur       @role duration)
(out interf   5 @modulator 5 @name interf    @role mod)
(out dp_next  6 @modulator 6 @name drift_lfo @role mod)
