; Rebirth 303: the TB-303 voice of ReBirth RB-338 2.01, ported from the
; Acid-Recall reimplementation (https://github.com/smldms/Acid-Recall,
; crates/orb-engine/src/tb303.rs and tables/mod.rs, GPL-3.0). See ATTRIBUTION.md.
;
; The port keeps the original's structure, constants and control rates:
;   VOICE    per sample: naive saw (the phase itself, -1..1) or a two-level
;            square, a one-pole pre-filter, a 2-pole resonant low-pass and a
;            DC blocker.
;   CONTROL  per 64-sample block: the cutoff smoother and the pitch glide.
;            Model "2.0" also runs the envelope, accent and amp once per block
;            and ramps the four filter coefficients across it in 32 steps,
;            between two resonance rows. Model "Vintage" runs them every 4
;            samples from one resonance row, without a ramp.
;   TABLES   the original's 8 x 1024 filter table and its pitch table are
;            closed-form, so they are evaluated here instead of stored.
;
; The knobs keep the original's 0..127 controller range and defaults.
; Accent = velocity at or above accent_thresh. Slide = a legato note (track
; mono + legato): the pitch glides and the envelope keeps running, as on a
; step that follows a slide step. Decay, accent amount and the accent
; smoothing are read at each note, as in the original; cutoff, resonance and
; env mod are live.
;
; The original runs at 44100 Hz. At other rates the block stays 64 samples and
; every per-block and per-sample coefficient is rescaled by 44100/samplerate.
;
; Param order is positional for projects: append new params at the end.

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param tune          @default 0    @min -12 @max 12 @unit st)
(param cutoff        @default 20   @min 0   @max 127 @mod true @mod-mode additive)
(param resonance     @default 90   @min 0   @max 127 @mod true @mod-mode additive)
(param env_mod       @default 20   @min 0   @max 127 @mod true @mod-mode additive)
(param decay         @default 100  @min 0   @max 127 @mod true @mod-mode additive)
(param accent        @default 64   @min 0   @max 127 @mod true @mod-mode additive)
; 0 = saw, 1 = square
(param waveform      @default 0    @min 0   @max 1)
; 0 = "ReBirth 2.0 sound", 1 = "Vintage"
(param model         @default 0    @min 0   @max 1)
(param accent_thresh @default 0.8  @min 0   @max 1)
(param level         @default 0.5  @min 0   @max 1)

(use-defmacro voice-amp)

(defmacro rb303-rise (x)
  (make-history rise_prev)
  (def rise_high (gt x 0.5))
  (def rise_now (* rise_high (lte (read-history rise_prev) 0.5)))
  (write-history rise_prev rise_high)
  rise_now)

(defmacro rb303-fall (x)
  (make-history fall_prev)
  (def fall_high (gt x 0.5))
  (def fall_now (* (- 1 fall_high) (gt (read-history fall_prev) 0.5)))
  (write-history fall_prev fall_high)
  fall_now)

; One entry of the filter table FILT (sub_100234A0): row `r` (0..7, by
; resonance) at cutoff index `fi` (0..1023). `rate` is 44100/samplerate.
; Returns the 2-pole feedback c0, c1, the input gain c2 and the pre-filter's
; feedback c3.
(defmacro rb303-row (fi r rate)
  (def row_t (* r 0.1428571492433548))
  (def row_pm (* (exp (* r 0.57661335)) 0.52))
  (def row_m (+ (* r 0.16666666666666666) 0.5))
  (def row_aw (+ (* row_t 0.4) 0.6))
  (def row_w (* 0.4 (exp (* (- fi 1023) 0.007213106674123465)) row_aw rate))
  (def row_e (/ fi 8))
  (def row_q (clip (- (* row_e row_e 0.000125) 0.3) 0 1))
  (def row_d (+ (* row_q row_pm) (* (- 1 row_q) row_m)))
  (def row_c0 (* (exp (/ (* row_w -3.141592654) row_d)) 2 (cos (* row_w 6.283185308))))
  (def row_c1 (exp (/ (* row_w -6.283185308) row_d)))
  (def row_c3 (exp (* (+ (* row_t 0.85) 0.15) row_w -6.283185308)))
  (def row_dq (gswitch (gt row_d 4) 3 row_d))
  (def row_c2 (/ (* (- 1 row_c3) (+ row_c1 (- 1 row_c0))) (* (+ row_dq 1) 0.8)))
  (tuple row_c0 row_c1 row_c2 row_c3))

; The coefficients at cutoff `c` (0..1), between rows `lo` and `lo + 1`
; (sub_10023800). Vintage passes frac 0.
(defmacro rb303-coefs (c lo frac rate)
  (def co_fi (floor (* c 1023)))
  (def (co_a0 co_a1 co_a2 co_a3) (rb303-row co_fi lo rate))
  (def (co_b0 co_b1 co_b2 co_b3) (rb303-row co_fi (+ lo 1) rate))
  (tuple (+ co_a0 (* (- co_b0 co_a0) frac))
         (+ co_a1 (* (- co_b1 co_a1) frac))
         (+ co_a2 (* (- co_b2 co_a2) frac))
         (+ co_a3 (* (- co_b3 co_a3) frac))))

; ---- events ----
(def gate_on (gt gate 0.5))
(def note_on (max (rb303-rise trigger) (rb303-rise gate)))
(def gate_fall (rb303-fall gate))
(make-history pitch_prev_h)
(def slide_ev (* gate_on (gt (abs (- pitch (read-history pitch_prev_h))) 0.0001)))
(write-history pitch_prev_h pitch)
; A slid note still re-reads the note-time values (note-on 0x10023CD4).
(def note_ev (max note_on slide_ev))

(def rate (/ 44100 samplerate))
(def vintage (gt model 0.5))
(def square (gt waveform 0.5))

; ---- block clock ----
; The original's step function runs right before a block, so a note or a
; gate-off starts a block here.
(make-history started_h)
(def first_run (lt (read-history started_h) 0.5))
(write-history started_h 1)
(make-history count_h)
(def count (gswitch (max note_on gate_fall first_run) 0 (wrap (+ (read-history count_h) 1) 0 64)))
(write-history count_h count)
(def block (eq count 0))
(def control (gswitch vintage (eq (% count 4) 0) block))
(def control_len (gswitch vintage 4 64))
(def pair (eq (% count 2) 0))

; ---- note-time values ----
(def p_reso (clip (mod resonance) 0 127))
(def acc_base (* (+ (* (latch p_reso note_ev) 0.00007874015748031496) 0.99) 0.999))
(def acc_coef (pow acc_base (* control_len rate)))
(def accented (latch (gte velocity accent_thresh) note_ev))
(def decay_k (- 1 (* (latch (clip (mod decay) 0 127) note_ev) 0.007874015748031496)))
(def env_rate (gswitch accented 0.9996899962425232 (- 0.99999 (* decay_k decay_k 0.0003))))
(def env_decay (pow env_rate (* control_len rate)))
(def acc_amount (* accented (latch (clip (mod accent) 0 127) note_ev) 0.023622047244094488))

; ---- pitch and glide ----
; The pitch table has 64 entries per semitone with entry 3072 at C2; the
; glide state counts sixteenths of an entry and truncates like the original's
; integer divide, (11*pitch + target) / 12 per block.
(def semis (+ (/ (* 12 (log (/ (max pitch 1) 65.40639132514966))) 0.6931471805599453) tune))
(def pitch_target (round (* (+ (* semis 64) 3072) 16)))
(make-history pitch_h)
(def pitch_base (gswitch note_on pitch_target (read-history pitch_h)))
(def pitch_now
  (gswitch block
    (floor (+ pitch_target (* (- pitch_base pitch_target) (pow 0.9166666666666666 rate))))
    pitch_base))
(write-history pitch_h pitch_now)
(def phase_inc
  (/ (* 130.81278265029931 (exp (* (- (floor (/ pitch_now 16)) 3072) 0.0009025353913540954)))
     samplerate))

; ---- cutoff smoother ----
; y = (A*y1 + x*g) - b2*y2 per block, kept around 0.5 (the original's reset
; value). A new voice starts settled on the knob.
(def smooth_w (* 0.06283185167559864 rate))
(def smooth_a (* (exp (* -0.5 smooth_w)) 2 (cos smooth_w)))
(def smooth_b2 (exp (- smooth_w)))
(def smooth_g (+ (- 1 smooth_a) smooth_b2))
(def cut_x (- (+ (* (clip (mod cutoff) 0 127) 0.0022834645669291337) 0.46) 0.5))
(make-history cs1_h)
(make-history cs2_h)
(def cs1 (gswitch first_run cut_x (read-history cs1_h)))
(def cs2 (gswitch first_run cut_x (read-history cs2_h)))
(def cs_step (- (+ (* smooth_a cs1) (* cut_x smooth_g)) (* smooth_b2 cs2)))
(def cs_now (gswitch block cs_step cs1))
(write-history cs1_h cs_now)
(write-history cs2_h (gswitch block cs1 cs2))
(def cs (+ 0.5 cs_now))

; ---- envelope, accent and amp ----
(def guard (gswitch block 0.000001 0))
(make-history env_h)
(def env_pre (+ (gswitch note_on 1 (read-history env_h)) guard))
(def env_dec (* env_pre env_decay))
(write-history env_h (gswitch control env_dec env_pre))

(make-history accenv_h)
(def acc_prev (read-history accenv_h))
(def acc_step (+ (* acc_coef acc_prev) (* env_pre (- 1 acc_coef) acc_amount)))
(def acc_now (gswitch control acc_step acc_prev))
(write-history accenv_h acc_now)

; 2.0: 1 while the gate is open, times 0.937 per block after it closes.
; Vintage: a one-pole toward the gate, 0.9 per 4 samples.
(make-history amp_h)
(def amp_pre (+ (read-history amp_h) guard))
(def amp_fb (gswitch vintage (pow 0.9 rate) (gswitch gate_on 0 (pow 0.937 rate))))
(def amp_in (gswitch vintage (- 1 (pow 0.9 rate)) 1))
(def amp_step (+ (* amp_pre amp_fb) (* gate_on amp_in)))
(def amp_now (gswitch control amp_step amp_pre))
(write-history amp_h amp_now)

; ---- filter coefficients ----
(def env_amount (+ (* (clip (mod env_mod) 0 127) 0.0029921259842519685) 0.08))
(def acc_cut (- 0.10166666666666667 (* p_reso 0.007874015748031496 0.06666666666666667)))
(def cut_base (+ (* acc_cut acc_step) cs))
(def cut_target (clip (+ cut_base (* (- env_dec 0.4) env_amount)) 0 1))
(def cut_retrig (clip (+ cut_base (* (- env_pre 0.4) env_amount)) 0 1))
(def reso_row (* p_reso 0.007873228751122952 7))
(def row_lo (gswitch vintage (floor (/ p_reso 16)) (floor reso_row)))
(def row_frac (gswitch vintage 0 (- reso_row (floor reso_row))))
(def (n0 n1 n2 n3) (rb303-coefs cut_target row_lo row_frac rate))
(def (r0 r1 r2 r3) (rb303-coefs cut_retrig row_lo row_frac rate))
(def gain_target (* n2 amp_step (+ acc_step 1)))

; 2.0: ramp to the target over the block's 32 sample pairs; a retriggered
; note starts from the coefficients at the undecayed envelope with the gain
; at 0. Vintage: the target at once.
(def retrig (* note_on (- 1 vintage)))
(def jump (* control vintage))
(make-history k0_h)
(make-history k1_h)
(make-history k2_h)
(make-history k3_h)
(make-history d0_h)
(make-history d1_h)
(make-history d2_h)
(make-history d3_h)
(def k0_s (gswitch retrig r0 (+ (read-history k0_h) (* pair (read-history d0_h)))))
(def k1_s (gswitch retrig r1 (+ (read-history k1_h) (* pair (read-history d1_h)))))
(def k2_s (gswitch retrig 0 (+ (read-history k2_h) (* pair (read-history d2_h)))))
(def k3_s (gswitch retrig r3 (+ (read-history k3_h) (* pair (read-history d3_h)))))
(def k0 (gswitch jump n0 k0_s))
(def k1 (gswitch jump n1 k1_s))
(def k2 (gswitch jump gain_target k2_s))
(def k3 (gswitch jump n3 k3_s))
(write-history k0_h k0)
(write-history k1_h k1)
(write-history k2_h k2)
(write-history k3_h k3)
(write-history d0_h (gswitch control (gswitch vintage 0 (* (- n0 k0_s) 0.03125)) (read-history d0_h)))
(write-history d1_h (gswitch control (gswitch vintage 0 (* (- n1 k1_s) 0.03125)) (read-history d1_h)))
(write-history d2_h (gswitch control (gswitch vintage 0 (* (- gain_target k2_s) 0.03125)) (read-history d2_h)))
(write-history d3_h (gswitch control (gswitch vintage 0 (* (- n3 k3_s) 0.03125)) (read-history d3_h)))

; ---- voice ----
(make-history phase_h)
(def phase_raw (+ (read-history phase_h) phase_inc))
(def phase (gswitch (gt phase_raw 1) (- phase_raw 2) phase_raw))
(write-history phase_h phase)
(def osc (gswitch square (gswitch (lte phase 0.0457763671875) -0.54931640625 0.54931640625) phase))

(make-history pre_h)
(def pre (+ (* (read-history pre_h) k3) osc))
(write-history pre_h pre)

(make-history y1_h)
(make-history y2_h)
(def y1 (read-history y1_h))
(def y (- (+ (* pre k2) (* y1 k0)) (* (read-history y2_h) k1)))
(write-history y2_h y1)
(write-history y1_h y)

(make-history dc_h)
(def voice (+ (- y y1) (* (read-history dc_h) (pow 0.985853374004364 rate))))
(write-history dc_h voice)

(def voice_out (* voice level))
(out voice_out 1 @name audio)
(out (voice-amp amp_now voice_out voice_out) 2 @name amp @amp true)
