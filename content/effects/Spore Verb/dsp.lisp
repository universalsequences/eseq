; Spore Verb — the small reverb that sits before Spores' recording buffer
; (docs/spores-spec.md §7.2; zen graph in
; .local/spores-research/zen-halftime-extract.md §3.6), on its own. Per
; channel: a 407 Hz highpass, a 198-sample predelay, four parallel comb
; filters with damped NEGATIVE feedback, and three series allpasses. The
; left channel's combs run 3 % longer than the right's, which is all the
; stereo spread there is.
;
; Controls map onto the original's: size is its "delay-rate" (comb length
; scale, default 0.805 as in Spores), flanger stretches the allpass
; diffusion (Spores' flanger), feedback is the comb feedback (0.83 with
; Spores' granular delay off), damping the one-pole in the comb loop.
;
; Sample-count constants follow the sample rate (the original assumed
; 44.1 kHz). As in the original, one-poles, biquads and histories output the
; previous sample's value and delays write before they read. Spores mixes the
; wet signal at half level (0.5 * mix(dry, wet, amount)); here mix = 0 is
; the dry signal at unity.

(scalar-loop)

(def in_l (in 1 @name left))
(def in_r (in 2 @name right))

(param size @default 0.805 @min 0.1 @max 1)
(param flanger @default 0 @min 0 @max 1)
(param feedback @default 0.83 @min 0 @max 1)
(param damping @default 0.227 @min 0 @max 0.95)
(param mix @default 0.35 @min 0 @max 1)

(def sr_scale (/ samplerate 44100))
(def kRing 16384)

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

; One shared write position for every delay ring.
(make-history h_wi)
(def wi (read-history h_wi))
(write-history h_wi (gswitch (gte (+ wi 1) kRing) 0 (+ wi 1)))

; zen.delay: write x, read d samples back, linear interpolation. The longest
; line is 2251 * 1.054 samples at 44.1 kHz (10.3k at 192 kHz).
(defmacro zdelay (x d)
  (def zx x)
  (def zd d)
  (def ring (tensor @shape [16384]))
  (def wpos (seq (poke ring wi zx) wi))
  ; Split the delay into whole and fractional samples before subtracting
  ; from the write position: wpos - zd in float32 keeps only ~1/1000 of a
  ; sample at ring positions near 16k.
  (def zi (floor zd))
  (def fr (- 1 (- zd zi)))
  (def i0r (- wpos zi 1))
  (def i0 (gswitch (lt i0r 0) (+ i0r kRing) i0r))
  (def i1 (gswitch (gte (+ i0 1) kRing) 0 (+ i0 1)))
  (+ (* (- 1 fr) (peek ring i0)) (* fr (peek ring i1))))

; Comb with damped negative feedback: y = x - damp(y[n - len]) * g * fbk.
(defmacro comb (x dlen g damp fbk)
  (def cx x)
  (make-history h)
  (def y (- cx (* (zop (read-history h) damp) g fbk)))
  (write-history h (zdelay y dlen))
  y)

(defmacro allpass (x len g)
  (def ax x)
  (def ag g)
  (make-history h)
  (def d (zdelay (read-history h) len))
  (write-history h (+ ax (* ag d)))
  (- d (* ag ax)))

(def fbk (clip feedback 0 1))
(def damp (clip damping 0 0.95))
(def ap_size (+ 0.53125 (* 0.4 (clip flanger 0 1))))

(defmacro spore-verb (audio dt)
  (def va audio)
  (def x (zhp va (+ 250 157.65470708285085) 1))
  (def pre (zdelay x (* (zglide 197.74798943970217 0.999) sr_scale)))
  (def tt (* (zglide (+ 0.054 dt) 0.999) sr_scale))
  (def c1 (comb pre (* 1687 tt) 0.989895807663518 damp fbk))
  (def c2 (comb pre (* 2251 tt) 0.997589421843211 damp fbk))
  (def c3 (comb pre (* 2053 tt) 0.97392884878566 damp fbk))
  (def c4 (comb pre (* 1601 tt) 0.9982101402496141 damp fbk))
  (def m (+ (* 0.33 c1) (* 0.3 c4) (* 0.3 c3) (* 0.32 c2)))
  (def aps (* (zglide (* 0.8091214883990276 (+ ap_size 0.11363636363636354)) 0.999) sr_scale))
  (def apc 0.7513152350708764)
  (def ap1 (allpass m (* 1051 aps) (* 0.7792909876129062 apc)))
  (def ap2 (allpass ap1 (* 336.76588628762545 aps) (* 0.6009999580491412 apc)))
  (allpass ap2 (* 105.03722212902069 aps) (* 0.5423775230891266 apc)))

(def sz (clip size 0.1 1))
(def wet_l (spore-verb in_l (+ sz 0.027)))
(def wet_r (spore-verb in_r sz))
(def amount (zop (clip mix 0 1) 0.99))
(out (mix in_l wet_l amount) 1 @name left)
(out (mix in_r wet_r amount) 2 @name right)
