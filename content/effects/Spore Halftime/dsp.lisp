; Spore Halftime — the "halftime" engine of Spores (zp-shield, 2023), ported
; from its zen graph (docs/spores-spec.md §7.1; every node is in
; .local/spores-research/zen-halftime-extract.md). The input runs through a
; small Schroeder reverb per channel and is recorded, L/R swapped, into a
; one-bar loop. Four overlapping grain voices read it back:
;
; - halftime: the read head sweeps half the bar every 4 beats and the grains
;   play an octave down: tape halftime, eight grains a beat.
; - granular: a granular delay (gd, 0..0.7): four grains a beat, each voice
;   delayed by a 128th-note step (delay_div: 8th- or triplet-based), slight
;   pitch jitter, pan spray, allpass diffusion and feedback into the reverb.
; - reverse: the whole bar backwards, once a bar; flanger lengthens the
;   reverb's allpass diffusion.
;
; The wet signal replaces the input by max(granular, halftime, reverse_wet);
; with halftime off, 0.4 of the opposite channel's reverb is mixed back in.
;
; Tempo and beat come from the host: `host_bpm` and `host_beat` are reserved
; names the host writes (beats mod 8 at each block start, -1 when stopped);
; the clock re-locks to the transport every block and free-runs while
; stopped. Transport start resets the clock like the original's start click.
;
; Deliberate differences from the original, all from the spec's port rules:
; - sample-count constants (reverb, diffuser and predelay lengths, the
;   granular delay step, the filters' 44.1 kHz omega) follow the sample rate;
; - no second buffer and no tempo-change crossfade: a tempo change glides
;   the bar length over 1.5 s (as the original) but starts from the current
;   tempo rather than from 0;
; - the octave-up voice the original could never reach (gd > 0.75) is gone;
; - `random` scales every random draw (0 = none, for parity checks);
; - the write head and the grain clocks count samples (float32 phases drift).
;
; zen semantics kept exactly: one-poles, biquads and histories output the
; previous sample's value; delays write before they read; latches pass the
; new value on their trigger sample.

(scalar-loop)

(def in_l (in 1 @name left))
(def in_r (in 2 @name right))

; ======================================================================
; params
; ======================================================================

(param halftime @default 1 @min 0 @max 1)
(param granular @default 0 @min 0 @max 0.7)
(param reverse @default 0 @min 0 @max 1)
(param reverse_wet @default 0 @min 0 @max 1)
(param flanger @default 0 @min 0 @max 1)
(param delay_div @default 0 @options ["8th" "triplet"])
(param random @default 1 @min 0 @max 1)
; Written by the host (reserved names): tempo, and beats mod 8 (-1 stopped).
(param host_bpm @default 120 @min 20 @max 999)
(param host_beat @default -1 @min -1 @max 8)

(def sr_scale (/ samplerate 44100))

; Recording buffer: one bar, up to 768000 frames (one bar at 60 BPM and
; 192 kHz), plus the interpolation frame past the end.
(def kCap 768000)
(def buf (tensor @shape [768001 2]))
; Delay rings for the reverb, diffusers and predelay (2251 * 0.886 samples
; at 44.1 kHz is the longest; 8.7k at 192 kHz).
(def kRing 16384)

; ======================================================================
; zen primitives
; ======================================================================

; zen.filter.onepole: y = (1-c)x + c*y, output is the previous y.
(defmacro zop (x c)
  (def zx x)
  (def zc c)
  (make-history h)
  (def prev (read-history h))
  (write-history h (+ (* (- 1 zc) zx) (* zc prev)))
  prev)

; The same one-pole for slowly gliding delay lengths, run on the distance to
; the target, e = x - y: e[n] = c * (e[n-1] + x[n] - x[n-1]). A float32 y
; stalls short of a constant target once (1-c)(x-y) rounds away (197.73 for
; 197.75, which detunes the delays); e decays all the way.
(defmacro zglide (x c)
  (def gx x)
  (make-history hx)
  (make-history he)
  (def px (read-history hx))
  (def pe (read-history he))
  (write-history he (* c (+ pe (- gx px))))
  (write-history hx gx)
  (- px pe))

; zen.phasor / zen.accum: output before the increment; reset outputs `lo`.
(defmacro zaccum (inc reset lo hi)
  (def zi inc)
  (make-history h)
  (def o (gswitch (gt reset 0) lo (read-history h)))
  (def m (+ o zi))
  (write-history h (gswitch (gte m hi) (- m (- hi lo)) m))
  o)

; zen.phasor at a period of `period` samples, counted in samples: summing a
; float32 increment drifts by tens of samples within a minute, which moves
; grain starts against the read head.
(defmacro zramp (period reset)
  (def zp period)
  (make-history h)
  (def q (gswitch (gt reset 0) 0 (read-history h)))
  (def qn (+ q 1))
  (write-history h (gswitch (gte qn zp) (- qn zp) qn))
  (/ q zp))

; zen.rampToTrig: 1 on the sample a ramp wraps or resets.
(defmacro ztrig (r)
  (def zr r)
  (make-history h)
  (def p (read-history h))
  (write-history h zr)
  (def den (+ zr p))
  (def q (gswitch (eq den 0) 0 (/ (- zr p) (gswitch (eq den 0) 1 den))))
  (def c (lt 0.5 (abs q)))
  (make-history hc)
  (def pc (read-history hc))
  (write-history hc c)
  (gt c pc))

; zen.filter.vactrol: one-pole toward ctl, T60 rise/fall in ms.
(defmacro zvactrol (ctl rise fall)
  (def zc ctl)
  (zop zc (exp (/ -6.907755278921
                  (max 1 (* (+ (* rise zc) (* fall (- 1 zc))) (/ samplerate 1000)))))))

; zen.dcblock
(defmacro zdcblock (x)
  (def zx x)
  (make-history h)
  (def p (read-history h))
  (write-history h (+ (* 0.001 zx) (* 0.999 p)))
  (- zx p))

; zen.filter.biquad, highpass mode, gain 1: RBJ Direct Form I, output is the
; previous y.
(defmacro zhp (x fc q)
  (def zx x)
  (def w (* fc (/ twopi samplerate)))
  (def cs (cos w))
  (def alpha (/ (* (sin w) 0.5) q))
  (def a0i (/ 1 (+ 1 alpha)))
  (def b0 (* (* (+ 1 cs) 0.5) a0i))
  (def b1 (* (- 0 (+ 1 cs)) a0i))
  (def a1 (* (* -2 cs) a0i))
  (def a2 (* (- 1 alpha) a0i))
  (make-history x1) (make-history x2) (make-history y1) (make-history y2)
  (def px1 (read-history x1))
  (def px2 (read-history x2))
  (def py1 (read-history y1))
  (def py2 (read-history y2))
  (def y (- (+ (* b0 zx) (* b1 px1) (* b0 px2)) (+ (* a1 py1) (* a2 py2))))
  (write-history x2 px1)
  (write-history x1 zx)
  (write-history y2 py1)
  (write-history y1 y)
  py1)

; One shared write position for every delay ring (zen's delays all count
; samples from the start).
(make-history h_wi)
(def wi (read-history h_wi))
(write-history h_wi (gswitch (gte (+ wi 1) kRing) 0 (+ wi 1)))

; zen.delay: write x, read d samples back, linear interpolation.
(defmacro zdelay (x d)
  (def zx x)
  (def zd d)
  (def ring (tensor @shape [16384]))
  (def wpos (seq (poke ring wi zx) wi))
  (def r (- wpos zd))
  (def rw (gswitch (lt r 0) (+ r kRing) r))
  (def i0 (floor rw))
  (def fr (- rw i0))
  (def i1 (gswitch (gte (+ i0 1) kRing) 0 (+ i0 1)))
  (+ (* (- 1 fr) (peek ring i0)) (* fr (peek ring i1))))

; Wrap into [0, n) for a runtime n. DGenLisp's (wrap x 0 n) with a non-literal
; n compiles to a bare fmodf, which leaves negative x negative.
(defmacro wrapn (x n)
  (def wx x)
  (def wn n)
  (- wx (* wn (floor (/ wx wn)))))

; Linear read of the recording buffer (the neighbour past the bar is the
; stale frame at `len`, as in zen's flat buffer).
(defmacro bufread (pos ch)
  (def bp pos)
  (def b0 (floor bp))
  (def bf (- bp b0))
  (+ (* (- 1 bf) (peek buf b0 ch)) (* bf (peek buf (+ b0 1) ch))))

; ======================================================================
; controls (the original's macro curves, extract §2)
; ======================================================================

(def ht (clip halftime 0 1))
(def gd (clip granular 0 0.7))
(def rvw (clip reverse_wet 0 1))
(def fl (clip flanger 0 1))
(def ht_on (gt ht 0))
(def gd_on (gt gd 0))
(def rv (or (gt reverse 0.5) (and (not ht_on) (not gd_on) (gt rvw 0))))
(def gd_only (and gd_on (not ht_on)))

(def bpm (max host_bpm 1))
(def bps (/ bpm 60))
(def wet_target (max gd ht rvw))
(def ret_target (gswitch ht_on 0 0.4))
(def grains_per_beat (gswitch gd_only 4 8))
(def base_rate (gswitch (and (not ht_on) (or rv gd_on)) 1 0.5))
(def dir (gswitch rv -1 1))
(def read_wrap (gswitch (or rv gd_only) 1 0.5))
(def collide_thr (gswitch rv 0.1 0.005))
(def gd_clk (gswitch ht_on 0 gd))
; Granular delay step: a 16th of an 8th (or triplet 8th) note, in samples.
(def div_k (gswitch (gt delay_div 0.5) 3 2))
(def gdt (gswitch gd_on (* (/ 60 (* bpm div_k)) (/ samplerate 16)) 0.1))
(def delay_time (gswitch ht_on 0.1 gdt))
(def g4 (gswitch ht_on 0 (* 0.4 gd)))
(def rev_fbk (gswitch ht_on 0.7 (+ 0.83 (* 0.2 gd))))
(def rev_wet (gswitch ht_on (* 0.5 gd) (min 1 (sqrt (* 1.25 gd)))))
(def ap_size (+ 0.53125 (* 0.4 fl)))
(def jitter (* gd gd))
(def pan_spray (* 0.8 (* jitter jitter)))

; ======================================================================
; clock: beat position locked to the host transport
; ======================================================================

(def playing (gte host_beat 0))
(make-history h_was_playing)
(def start (and playing (not (read-history h_was_playing))))
(write-history h_was_playing playing)

; The host writes host_beat once per block; between writes the position is
; anchor + n * increment (exact, no float accumulation). A new host value
; re-anchors, keeping the 16-beat cycle continuous (host beats are mod 8).
(def beat_inc (/ bps samplerate))
(make-history h_host_prev)
(def host_changed (and playing (not (eq host_beat (read-history h_host_prev)))))
(write-history h_host_prev host_beat)
(make-history h_anchor)
(make-history h_count)
(def count_next (+ (read-history h_count) 1))
(def free_pos (+ (read-history h_anchor) (* count_next beat_inc)))
(def locked_pos (+ host_beat (* 8 (round (/ (- free_pos host_beat) 8)))))
(def rebase (gte count_next 1048576))
(def resync (or start host_changed rebase))
(def beat16 (wrap (gswitch start host_beat (gswitch host_changed locked_pos free_pos)) 0 16))
(write-history h_anchor (gswitch resync beat16 (read-history h_anchor)))
(write-history h_count (gswitch resync 0 count_next))

(def r4 (wrap (/ beat16 4) 0 1))
(def r8 (wrap (/ beat16 8) 0 1))
(def r16 (/ beat16 16))
(def clk (mix (mix r8 r4 rv) r16 gd_clk))
(def rd (wrap (mix clk (- 1 clk) rv) 0 read_wrap))

; Bar length: the tempo glides over 1.5 s (T60), starting at the current one.
(make-history h_bpm_init)
(make-history h_bps)
(def bps_prev (gswitch (read-history h_bpm_init) (read-history h_bps) bps))
(def bps_c (exp (/ -6.907755278921 (* 1.5 samplerate))))
(write-history h_bps (+ (* (- 1 bps_c) bps) (* bps_c bps_prev)))
(write-history h_bpm_init 1)
(def bar_len (clip (floor (/ (* 4 samplerate 60) (max (* 60 bps_prev) 1))) 2 (- kCap 1)))
(def reader_point (* bar_len rd))

; Write head: one cycle per bar, reset at transport start.
; Counted in whole frames: a float32 phase times the length lands a frame
; short now and then (zen ran in double), which skips a frame of the bar.
(make-history h_widx)
(def w_idx (gswitch start 0 (wrapn (+ (read-history h_widx) 1) bar_len)))
(write-history h_widx w_idx)
(def ph_w (/ w_idx bar_len))

; Read meets write: read a quarter bar behind for a while.
(make-history h_elapsed)
(def elapsed (read-history h_elapsed))
(write-history h_elapsed (min (+ elapsed 1) 10000))
(def near (lt (abs (- ph_w rd)) (zop collide_thr 0.99)))
(def safe_xf (gswitch (lt elapsed 10000) 0 (zvactrol near 30 100)))

; ======================================================================
; reverb (before the buffer): HP, predelay, 4 negative-feedback combs,
; 3 series allpasses
; ======================================================================

(defmacro comb (x dlen fb damp fbk)
  (def cx x)
  (make-history h)
  (def y (- cx (* (zop (read-history h) damp) fb fbk)))
  (write-history h (zdelay y dlen))
  y)

(defmacro allpass (x len g)
  (def ax x)
  (def ag g)
  (make-history h)
  (def d (zdelay (read-history h) len))
  (write-history h (+ ax (* ag d)))
  (- d (* ag ax)))

(defmacro spore-verb (audio dt)
  (def va audio)
  (def x (zhp va (+ 250 157.65470708285085) 1))
  (def pre (zdelay x (* (zglide 197.74798943970217 0.999) sr_scale)))
  (def tt (* (zglide (+ 0.054 dt) 0.999) sr_scale))
  (def damp 0.22654983819895225)
  (def c1 (comb pre (* 1687 tt) 0.989895807663518 damp rev_fbk))
  (def c2 (comb pre (* 2251 tt) 0.997589421843211 damp rev_fbk))
  (def c3 (comb pre (* 2053 tt) 0.97392884878566 damp rev_fbk))
  (def c4 (comb pre (* 1601 tt) 0.9982101402496141 damp rev_fbk))
  (def m (+ (* 0.33 c1) (* 0.3 c4) (* 0.3 c3) (* 0.32 c2)))
  (def aps (* (zglide (* 0.8091214883990276 (+ ap_size 0.11363636363636354)) 0.999) sr_scale))
  (def apc 0.7513152350708764)
  (def ap1 (allpass m (* 1051 aps) (* 0.7792909876129062 apc)))
  (def ap2 (allpass ap1 (* 336.76588628762545 aps) (* 0.6009999580491412 apc)))
  (def ap3 (allpass ap2 (* 105.03722212902069 aps) (* 0.5423775230891266 apc)))
  (* 0.5 (mix va ap3 (zop rev_wet 0.99))))

; Feedback: the previous sample's post-grain signal, DC-blocked.
(make-history h_pre_l)
(make-history h_pre_r)
(def fb_amt (* 1.25 gd))
(def rev_l (spore-verb (+ in_l (* (zdcblock (read-history h_pre_l)) fb_amt)) (+ 0.8047703655844507 0.027)))
(def rev_r (spore-verb (+ in_r (* (zdcblock (read-history h_pre_r)) fb_amt)) 0.8047703655844507))

; Record, channels swapped. Every grain read below indexes from `written`.
(def written (seq (poke buf w_idx 0 rev_r) (poke buf w_idx 1 rev_l) 0))

; ======================================================================
; grains: 4 voices a quarter period apart
; ======================================================================

(def grain_period (/ samplerate (* bps grains_per_beat)))
(def voice_delay (zglide delay_time 0.999))
(def voice_gain_blend (zop ht 0.99))

(defmacro grain (i nz_win nz_rate)
  (def ph0 (zramp grain_period start))
  (def t0 (ztrig ph0))
  (def ph (wrap (+ ph0 (* i (latch 0.25 t0))) 0 1))
  (def trig (ztrig ph))
  (def vdel (latch (* i (latch voice_delay t0)) trig))
  (def rate (latch (+ base_rate (* (sin (* nz_rate (+ i 1))) 0.0242 jitter)) trig))
  (def pos (* (zaccum rate trig 0 100000) dir))
  (def gidx (wrapn (- (+ (latch reader_point trig) pos written) vdel 1) bar_len))
  (def gidx_s (wrapn (- gidx (* 0.25 bar_len)) bar_len))
  (def s0 (mix (bufread gidx 0) (bufread gidx_s 0) safe_xf))
  (def s1 (mix (bufread gidx 1) (bufread gidx_s 1) safe_xf))
  (def gain (* 1.5 (mix (- 1.2 (* 0.4 (/ i 3))) 1.736842105263158 voice_gain_blend)))
  ; window: triangle -> trapezoid -> raised cosine, random attack position
  (def duty (latch (- 0.47443829428482925 (* 0.2 g4)) trig))
  (def a (- (+ 0.4196810479134968 (* 0.1 ht) (latch (* 0.3 (sin (* nz_win i))) trig)) g4))
  (def wdt (+ 0.19424893748456226 (* 0.2 g4)))
  (def tri (gswitch (lt ph duty) (/ ph duty) (/ (- 1 ph) (- 1 duty))))
  (def trap (clip (+ (/ (- tri (- 1 a)) (- 1 wdt)) (- 1 a)) 0 1))
  (def win (mix trap (* 0.5 (- 1 (cos (* pi trap)))) 0.5946611010863118))
  (def pan (* (- (* 2 (latch nz_win trig)) 1) pan_spray))
  (def v3 (gswitch (eq i 3) 0.8 1))
  (def g (* gain win v3 0.5))
  (tuple (* s0 g (- 1 pan)) (* s1 g (+ 1 pan))))

; Random draws: one uniform draw a sample, spread into independent-looking
; values per use (identical (noise) forms would collapse into one draw).
(def nz (noise))
(defmacro nzk (k) (* (wrap (* nz k) 0 1) random))
(def (g0l g0r) (grain 0 (nzk 1) (nzk 3.1415927)))
(def (g1l g1r) (grain 1 (nzk 13.0) (nzk 17.0)))
(def (g2l g2r) (grain 2 (nzk 19.0) (nzk 23.0)))
(def (g3l g3r) (grain 3 (nzk 29.0) (nzk 31.0)))
(def sum_l (+ g0l g1l g2l g3l))
(def sum_r (+ g0r g1r g2r g3r))

; ======================================================================
; post: highpasses, diffusion (granular), feedback tap, mix
; ======================================================================

(defmacro diffuse (x len g)
  (def dx x)
  (make-history h)
  (def d (zdelay (read-history h) len))
  (def u (* g (- dx d)))
  (write-history h u)
  (+ u d))

(def hp_l (zhp sum_l 130.9278350515464 2))
(def hp_r (zhp sum_r 114.20731707317073 1))
(def dg (* 0.8615431566766657 0.7767175381034088))
(def dlen (* 0.6963235799658382 sr_scale))
(def df_l (diffuse (diffuse hp_l (* 152 dlen) dg) (* 235 dlen) dg))
(def df_r (diffuse (diffuse hp_r (* 152 dlen) dg) (* 235 dlen) dg))
(def pre_l (mix hp_l df_l gd))
(def pre_r (mix hp_r df_r gd))
(write-history h_pre_l pre_l)
(write-history h_pre_r pre_r)

(def ret (zop ret_target 0.999))
(def wet (zop wet_target 0.99))
(out (mix in_l (+ pre_l (* rev_r ret)) wet) 1 @name left)
(out (mix in_r (+ pre_r (* rev_l ret)) wet) 2 @name right)
