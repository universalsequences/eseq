;; Logistic Map Sequencer Device (docs/sequencer-devices-spec.md)
;; Classic bifurcation chaos engine (`x_{n+1} = r * x_n * (1 - x_n)`) clocked
;; by the bar clock and perturbed by incoming step triggers. Sweep `r` (or
;; p-lock it per step!) to morph continuously from locked period-2/period-4
;; grooves into deterministic edge-of-chaos melodies & fractal accents, while
;; slewed state (`state`) and jump velocity (`chaos`) modulate synth timbre.

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param r         @default 3.78  @min 2.60  @max 3.99           @mod true @mod-mode additive)
(param div       @default 16.0  @min 1.0   @max 32.0           @mod true @mod-mode additive)
(param density   @default 0.68  @min 0.05  @max 1.00           @mod true @mod-mode additive)
(param range_st  @default 14.0  @min 0.0   @max 36.0  @unit st @mod true @mod-mode additive)
(param seed_kick @default 0.35  @min 0.0   @max 1.00           @mod true @mod-mode additive)
(param slew      @default 0.025 @min 0.002 @max 0.25  @unit s  @mod true @mod-mode additive)

(make-history x_state)
(make-history dx_state)
(make-history seeded)
(make-history prev_phase)
(make-history mod_x_slew)
(make-history mod_dx_slew)

(def is_seeded (gt (read-history seeded) 0.5))
(def _ws (write-history seeded 1.0))

(def trig_on (gt trigger 0.5))
(def x0 (gswitch is_seeded (read-history x_state) 0.413))
(def dx0 (read-history dx_state))

;; Bar-clock subdivision pulse.
(def subdiv (floor (max (mod div) 1.0)))
(def scaled (* clock subdiv))
(def phase (- scaled (floor scaled)))
(def prev_p (read-history prev_phase))
(def _wp (write-history prev_phase phase))
(def tick (lt (- phase prev_p) -0.5))

;; Perturb orbit when an incoming step trigger arrives and `seed_kick > 0`.
(def kick_amt (mod seed_kick))
(def kick_on (* trig_on (gt kick_amt 0.001)))
(def kick_raw (+ x0 (* kick_amt 0.271828)))
(def kick_wrap (- kick_raw (floor kick_raw)))
(def x_kicked (gswitch kick_on (clip (+ 0.05 (* 0.90 kick_wrap)) 0.02 0.98) x0))

;; Iterate logistic map on every clock tick (or incoming step trigger).
;; Guard rails at [0.0001, 0.9999] stay strictly outside the true invariant
;; range for r <= 3.995 (max = 3.995 * 0.25 = 0.99875), so the top of the
;; parabola never flattens into a spurious limit cycle.
(def step_now (min (+ tick trig_on) 1.0))
(def r_val (clip (mod r) 2.5 3.995))
(def x_iter (clip (* r_val (* x_kicked (- 1.0 x_kicked))) 0.0001 0.9999))
(def x_next (gswitch step_now x_iter x_kicked))
(def dx_next (gswitch step_now (abs (- x_iter x_kicked)) dx0))

(def _wx (write-history x_state x_next))
(def _wdx (write-history dx_state dx_next))

;; Fire when x exceeds (1 - density) on clock ticks, or on incoming step trigger.
(def thresh (- 1.0 (clip (mod density) 0.02 1.0)))
(def gate_pass (gte x_next thresh))
(def pulse (min (+ (* tick gate_pass) trig_on) 1.0))

;; Unclamped raw semitone offset centered around 0; flows through track FTS.
(def note_st (* (- (* x_next 2.0) 1.0) (mod range_st)))
;; Velocity tracks orbital height + chaotic jump energy.
(def vel_out (clip (+ 0.22 (* 0.58 x_next) (* 0.35 dx_next)) 0.10 1.0))
;; Chaotic jumps get crisp staccato; calm orbits get longer legato steps.
(def dur_out (clip (+ 0.15 (* 1.35 (max (- 1.0 (* dx_next 1.8)) 0.0))) 0.12 2.2))

;; Slewed continuous modulation lanes (`state` and `chaos`).
(def slew_coef (exp (/ -1.0 (* (max (mod slew) 0.001) (max samplerate 1.0)))))
(def sx (+ (* (read-history mod_x_slew) slew_coef) (* x_next (- 1.0 slew_coef))))
(def chaos_raw (clip (* dx_next 2.4) 0.0 1.0))
(def sdx (+ (* (read-history mod_dx_slew) slew_coef) (* chaos_raw (- 1.0 slew_coef))))
(def _wsx (write-history mod_x_slew sx))
(def _wsdx (write-history mod_dx_slew sdx))

(out pulse   1 @modulator 1 @name trig  @role trigger)
(out note_st 2 @modulator 2 @name note  @role note)
(out vel_out 3 @modulator 3 @name vel   @role velocity)
(out dur_out 4 @modulator 4 @name dur   @role duration)
(out sx      5 @modulator 5 @name state @role mod)
(out sdx     6 @modulator 6 @name chaos @role mod)
