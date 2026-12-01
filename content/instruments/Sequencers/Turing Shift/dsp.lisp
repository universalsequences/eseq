;; Turing Shift Sequencer Device (docs/sequencer-devices-spec.md)
;; Music Thing Modular Turing Machine / Buchla Source of Uncertainty hybrid.
;; Maintains an 8-stage circular shift register clocked by the bar clock:
;; `lock = 1.0` freezes BOTH melody and rhythm into a tight repeating loop of
;; `length` steps (2..8); lowering `lock` lets new values slip into the loop;
;; incoming step triggers inject controlled mutations or accents!

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param lock     @default 0.82 @min 0.0   @max 1.00           @mod true @mod-mode additive)
(param length   @default 5.0  @min 2.0   @max 8.0            @mod true @mod-mode additive)
(param div      @default 16.0 @min 1.0   @max 32.0           @mod true @mod-mode additive)
(param density  @default 0.72 @min 0.10  @max 1.00           @mod true @mod-mode additive)
(param range_st @default 12.0 @min 0.0   @max 36.0  @unit st @mod true @mod-mode additive)
(param slew     @default 0.04 @min 0.004 @max 0.30  @unit s  @mod true @mod-mode additive)

(make-history seeded)
(make-history prev_phase)
(make-history rng_val)
(make-history rng_prob)
(make-history s0)
(make-history s1)
(make-history s2)
(make-history s3)
(make-history s4)
(make-history s5)
(make-history s6)
(make-history s7)
(make-history cv_slew)

(def is_seeded (gt (read-history seeded) 0.5))
(def _wseed (write-history seeded 1.0))

;; Seed register with a musical, non-trivial initial motif on sample 0.
(def r0 (gswitch is_seeded (read-history s0) 0.52))
(def r1 (gswitch is_seeded (read-history s1) 0.81))
(def r2 (gswitch is_seeded (read-history s2) 0.24))
(def r3 (gswitch is_seeded (read-history s3) 0.67))
(def r4 (gswitch is_seeded (read-history s4) 0.38))
(def r5 (gswitch is_seeded (read-history s5) 0.91))
(def r6 (gswitch is_seeded (read-history s6) 0.16))
(def r7 (gswitch is_seeded (read-history s7) 0.73))

(def rv0 (gswitch is_seeded (read-history rng_val) 0.618034))
(def rp0 (gswitch is_seeded (read-history rng_prob) 0.314159))

;; Bar-clock subdivision tick.
(def trig_on (gt trigger 0.5))
(def scaled (* clock (floor (max (mod div) 1.0))))
(def phase (- scaled (floor scaled)))
(def prev_p (read-history prev_phase))
(def _wp (write-history prev_phase phase))
(def tick (lt (- phase prev_p) -0.5))

;; Chaotic Weyl/Bernoulli pseudo-RNG stepped on every clock tick (or incoming trigger).
(def advance (min (+ tick trig_on) 1.0))
(def rv_raw (+ (* rv0 17.3191) 0.381966 (* trig_on 0.1913)))
(def rv_next (gswitch advance (- rv_raw (floor rv_raw)) rv0))
(def rp_raw (+ (* rp0 23.1407) 0.718281 (* rv_next 0.4142)))
(def rp_next (gswitch advance (- rp_raw (floor rp_raw)) rp0))
(def _wrv (write-history rng_val rv_next))
(def _wrp (write-history rng_prob rp_next))

;; Select recycled tap from stage (length - 1), supporting loop lengths 2..8.
(def loop_len (clip (floor (mod length)) 2.0 8.0))
(def tap
  (gswitch (lte loop_len 2.5) r1
    (gswitch (lte loop_len 3.5) r2
      (gswitch (lte loop_len 4.5) r3
        (gswitch (lte loop_len 5.5) r4
          (gswitch (lte loop_len 6.5) r5
            (gswitch (lte loop_len 7.5) r6 r7)))))))

;; Lock controls mutation probability: lock=1 -> never mutates; lock=0 -> always fresh.
(def mutate (gt rp_next (clip (mod lock) 0.0 1.0)))
(def incoming_val (gswitch mutate rv_next tap))

;; Shift register on clock ticks; incoming step trigger can accent without breaking lock.
(def n0 (gswitch tick incoming_val r0))
(def n1 (gswitch tick r0 r1))
(def n2 (gswitch tick r1 r2))
(def n3 (gswitch tick r2 r3))
(def n4 (gswitch tick r3 r4))
(def n5 (gswitch tick r4 r5))
(def n6 (gswitch tick r5 r6))
(def n7 (gswitch tick r6 r7))

(def _w0 (write-history s0 n0))
(def _w1 (write-history s1 n1))
(def _w2 (write-history s2 n2))
(def _w3 (write-history s3 n3))
(def _w4 (write-history s4 n4))
(def _w5 (write-history s5 n5))
(def _w6 (write-history s6 n6))
(def _w7 (write-history s7 n7))

;; Rhythm locks along with melody because gate compares register stage n1 vs density!
(def gate_pass (lte n1 (clip (mod density) 0.05 1.0)))
(def pulse (min (+ (* tick gate_pass) trig_on) 1.0))

(def note_st (* (- (* n0 2.0) 1.0) (mod range_st)))
(def vel_out (clip (+ 0.28 (* 0.72 n2)) 0.12 1.0))
(def dur_out (clip (+ 0.18 (* 1.45 n3)) 0.12 2.5))

;; Slewed CV modulation lane following the register melody.
(def s_coef (exp (/ -1.0 (* (max (mod slew) 0.002) (max samplerate 1.0)))))
(def slew_next (+ (* (read-history cv_slew) s_coef) (* n0 (- 1.0 s_coef))))
(def _wsl (write-history cv_slew slew_next))

(out pulse     1 @modulator 1 @name trig    @role trigger)
(out note_st   2 @modulator 2 @name note    @role note)
(out vel_out   3 @modulator 3 @name vel     @role velocity)
(out dur_out   4 @modulator 4 @name dur     @role duration)
(out n0        5 @modulator 5 @name step_cv @role mod)
(out slew_next 6 @modulator 6 @name slew_cv @role mod)
