;; Bit Shift Sequencer Device (docs/sequencer-devices-spec.md)
;; Classic gen~-style 8-bit integer shift register & bit-mask rhythm/melody
;; engine. Clocks an exact 8-bit register (`0..255`) at `div` subdivisions per
;; bar:
;; - `seed`: initial 8-bit pattern (resets deterministically on Play/Loop/Bar).
;; - `xor_mask`: feedback tap mask XOR'd into bit 0 (`0` = pure rotating loop
;;   of `seed`; non-zero = LFSR / bytebeat evolution).
;; - `gate_mask`: bitwise AND mask deciding which register states fire a hit
;;   (gives tight syncopated pockets & rests instead of nonstop blasts).
;; - `range`: integer pitch / chord-tone span (pair with `Chord Tone` or FTS).
;; - `accent`: bit-weighted velocity dynamics (ghost notes vs. hard accents).

(defmacro mod2 (n)
  (- n (* 2.0 (floor (* n 0.5)))))

(defmacro bit_at (v div_pow)
  (mod2 (floor (/ v div_pow))))

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2_in (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param div       @default 16.0  @min 1.0   @max 32.0  @mod true @mod-mode additive)
(param seed      @default 173.0 @min 1.0   @max 255.0 @mod true @mod-mode additive)
(param xor_mask  @default 90.0  @min 0.0   @max 255.0 @mod true @mod-mode additive)
(param gate_mask @default 213.0 @min 1.0   @max 255.0 @mod true @mod-mode additive)
(param range     @default 7.0   @min 0.0   @max 16.0  @mod true @mod-mode additive)
(param accent    @default 0.65  @min 0.0   @max 1.0   @mod true @mod-mode additive)

(make-history seeded)
(make-history reg_state)
(make-history prev_phase)
(make-history reg_slew)

(def is_seeded (gt (read-history seeded) 0.5))
(def _wseed (write-history seeded 1.0))

(def init_reg (clip (floor (mod seed)) 1.0 255.0))
(def reg_prev (gswitch is_seeded (read-history reg_state) init_reg))

;; Bar-clock subdivision tick (also fires cleanly on step 0 of the bar).
(def divs (floor (clip (mod div) 1.0 32.0)))
(def scaled (* clock divs))
(def phase (- scaled (floor scaled)))
(def prev_p (read-history prev_phase))
(def _wp (write-history prev_phase phase))
(def first_tick (- 1.0 is_seeded))
(def tick (min (+ (lt (- phase prev_p) -0.5) first_tick) 1.0))

;; Extract exact 8 bits of current register `reg_prev` (0..255).
(def b0 (bit_at reg_prev 1.0))
(def b1 (bit_at reg_prev 2.0))
(def b2 (bit_at reg_prev 4.0))
(def b3 (bit_at reg_prev 8.0))
(def b4 (bit_at reg_prev 16.0))
(def b5 (bit_at reg_prev 32.0))
(def b6 (bit_at reg_prev 64.0))
(def b7 (bit_at reg_prev 128.0))

;; Extract exact 8 bits of `xor_mask` for LFSR feedback parity.
(def xm (clip (floor (mod xor_mask)) 0.0 255.0))
(def x0 (bit_at xm 1.0))
(def x1 (bit_at xm 2.0))
(def x2 (bit_at xm 4.0))
(def x3 (bit_at xm 8.0))
(def x4 (bit_at xm 16.0))
(def x5 (bit_at xm 32.0))
(def x6 (bit_at xm 64.0))
(def x7 (bit_at xm 128.0))

;; Feedback bit: when `xor_mask == 0`, pure rotate-left (`b7`); otherwise XOR of
;; masked taps + `b7` so the register evolves cleanly without locking at zero.
(def tap_sum (+ (* b0 x0) (* b1 x1) (* b2 x2) (* b3 x3)
                (* b4 x4) (* b5 x5) (* b6 x6) (* b7 x7)))
(def fb_xor (mod2 (+ b7 tap_sum)))
(def fb_bit (gswitch (gt xm 0.5) fb_xor b7))

;; Shift left by 1 bit and insert `fb_bit` into bit 0; prevent all-zero lockup.
(def shifted (+ (* b6 128.0) (* b5 64.0) (* b4 32.0) (* b3 16.0)
                (* b2 8.0) (* b1 4.0) (* b0 2.0) fb_bit))
(def stepped (gswitch (lt shifted 0.5) init_reg shifted))
(def reg_next (gswitch tick stepped reg_prev))
(def _wreg (write-history reg_state reg_next))

;; Extract exact 8 bits of `gate_mask` to compute bitwise AND popcount.
(def gm (clip (floor (mod gate_mask)) 1.0 255.0))
(def g0 (bit_at gm 1.0))
(def g1 (bit_at gm 2.0))
(def g2 (bit_at gm 4.0))
(def g3 (bit_at gm 8.0))
(def g4 (bit_at gm 16.0))
(def g5 (bit_at gm 32.0))
(def g6 (bit_at gm 64.0))
(def g7 (bit_at gm 128.0))

;; Bits of `reg_next` for output evaluation on the tick sample.
(def n0 (bit_at reg_next 1.0))
(def n1 (bit_at reg_next 2.0))
(def n2 (bit_at reg_next 4.0))
(def n3 (bit_at reg_next 8.0))
(def n4 (bit_at reg_next 16.0))
(def n5 (bit_at reg_next 32.0))
(def n6 (bit_at reg_next 64.0))
(def n7 (bit_at reg_next 128.0))

(def masked_hits (+ (* n0 g0) (* n1 g1) (* n2 g2) (* n3 g3)
                    (* n4 g4) (* n5 g5) (* n6 g6) (* n7 g7)))
;; Fire when masked popcount parity + bit 0 is odd — crisp syncopated rests!
(def gate_open (gt (mod2 (+ masked_hits n0)) 0.5))
(def pulse (* tick gate_open))

;; 3-bit integer index (0..7) scaled cleanly to `0..range`.
(def low3 (+ n0 (* n1 2.0) (* n2 4.0)))
(def note_out (floor (* (/ low3 7.0) (clip (mod range) 0.0 16.0))))

;; Dynamic bit-weighted velocity: ghost notes around 0.42, accents up to 1.0.
(def density_weight (/ (+ n3 n4 n5 n6 n7) 5.0))
(def acc_amt (clip (mod accent) 0.0 1.0))
(def vel_out (clip (+ (- 1.0 (* acc_amt 0.58)) (* acc_amt 0.58 density_weight)) 0.25 1.0))

;; Accented hits hold slightly longer; ghost notes play staccato.
(def dur_out (clip (+ 0.35 (* density_weight 1.05)) 0.25 2.0))

;; Smooth slewed register CV (0..1) tightly coupled to the bit pattern.
(def cv_target (/ reg_next 255.0))
(def slew_c (clip (/ 1.0 (* 0.025 (max samplerate 1.0))) 0.0001 1.0))
(def prev_cv (read-history reg_slew))
(def next_cv (+ prev_cv (* (- cv_target prev_cv) slew_c)))
(def _wcv (write-history reg_slew next_cv))

(out pulse    1 @modulator 1 @name trig    @role trigger)
(out note_out 2 @modulator 2 @name note    @role note)
(out vel_out  3 @modulator 3 @name vel     @role velocity)
(out dur_out  4 @modulator 4 @name dur     @role duration)
(out next_cv  5 @modulator 5 @name reg_mod @role mod)
