;; Stutter Warp Sequencer Device (docs/sequencer-devices-spec.md)
;; Autechre `dragg1` / Squarepusher temporal-warp micro-edit engine.
;; On every incoming step trigger, emits a burst of `count` hits whose spacing
;; warps exponentially across the burst (`warp < 0` accelerates into buzzing
;; audio-rate comb territory; `warp > 0` stretches and drags like tape slowdown)
;; with continuous pitch bend, velocity crescendo/decrescendo, and progress CV.

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param rate       @default 12.0  @min 1.0   @max 64.0 @unit hz @mod true @mod-mode additive)
(param count      @default 6.0   @min 1.0   @max 16.0          @mod true @mod-mode additive)
(param warp       @default -0.45 @min -0.90 @max 0.90          @mod true @mod-mode additive)
(param pitch_bend @default 7.0   @min -24.0 @max 24.0 @unit st @mod true @mod-mode additive)
(param vel_tilt   @default -0.35 @min -1.00 @max 1.00          @mod true @mod-mode additive)
(param gate_pct   @default 0.65  @min 0.10  @max 1.50          @mod true @mod-mode additive)

(make-history phase_acc)
(make-history hit_idx)
(make-history active_flag)
(make-history vel_latched)

(def dt (/ 1.0 (max samplerate 1.0)))
(def trig_on (gt trigger 0.5))
(def total_hits (floor (max (mod count) 1.0)))
(def denom (max (- total_hits 1.0) 1.0))

(def prev_hit (read-history hit_idx))
(def prev_active (gt (read-history active_flag) 0.5))
(def prev_vel (gswitch (gt (read-history vel_latched) 0.01) (read-history vel_latched) 0.85))

;; Instantaneous firing rate warps exponentially across the burst:
;; warp < 0 -> rate climbs up to 5x faster; warp > 0 -> rate slows down to 0.2x.
(def cur_progress (clip (/ prev_hit denom) 0.0 1.0))
(def warp_factor (pow 5.0 (* (- 0.0 (clip (mod warp) -0.95 0.95)) cur_progress)))
(def inst_hz (clip (* (max (mod rate) 0.5) warp_factor) 0.4 160.0))

;; Integrate phase only while burst is active.
(def ph_step (+ (read-history phase_acc) (* inst_hz dt)))
(def wrapped (* prev_active (gte ph_step 1.0)))
(def next_hit (+ prev_hit 1.0))
(def more_hits (lt next_hit total_hits))
(def fire_sub (* wrapped more_hits))

;; Reset on incoming step trigger (hit 0 fires immediately!).
(def active_next (gswitch trig_on (gt total_hits 1.5)
                   (gswitch (* wrapped (- 1.0 more_hits)) 0.0
                     (gswitch prev_active 1.0 0.0))))
(def ph_next (gswitch trig_on 0.0
               (gswitch fire_sub (- ph_step (floor ph_step))
                 (gswitch prev_active (min ph_step 1.0) 0.0))))
(def hit_next (gswitch trig_on 0.0
                (gswitch fire_sub next_hit prev_hit)))
(def vel_base_next (gswitch trig_on (clip velocity 0.1 1.0) prev_vel))

(def _wph (write-history phase_acc ph_next))
(def _whi (write-history hit_idx hit_next))
(def _wac (write-history active_flag active_next))
(def _wvl (write-history vel_latched vel_base_next))

(def pulse (min (+ trig_on fire_sub) 1.0))
(def prog_out (clip (/ hit_next denom) 0.0 1.0))

;; Continuous semitone glide across the burst.
(def note_st (clip (* prog_out (mod pitch_bend)) -36.0 36.0))

;; Velocity tilt: negative fades out; positive builds a reverse-suction crescendo!
(def tilt (clip (mod vel_tilt) -1.0 1.0))
(def vel_scale (gswitch (gte tilt 0.0)
                 (+ (- 1.0 (* tilt 0.78)) (* prog_out (* tilt 0.78)))
                 (+ 1.0 (* prog_out (* tilt 0.78)))))
(def vel_out (clip (* vel_base_next vel_scale) 0.08 1.0))

;; Note duration shrinks/stretches dynamically with instantaneous hit spacing.
(def period_sec (/ 1.0 (max inst_hz 0.5)))
(def dur_out (clip (* (/ period_sec 0.125) (mod gate_pct)) 0.05 4.0))
(def speed_cv (clip (/ inst_hz 80.0) 0.0 1.0))

(out pulse    1 @modulator 1 @name trig     @role trigger)
(out note_st  2 @modulator 2 @name note     @role note)
(out vel_out  3 @modulator 3 @name vel      @role velocity)
(out dur_out  4 @modulator 4 @name dur      @role duration)
(out prog_out 5 @modulator 5 @name progress @role mod)
(out speed_cv 6 @modulator 6 @name speed_cv @role mod)
