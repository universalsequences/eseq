;; Mnemosyne v2 — FiLM-Conditioned Autoregressive Neural-Acoustic Transformer Synthesizer
;; with a Live, Playable StreamingLLM KV Cache.
;;
;; Architecture (trained on 3,342 recordings across 34 instruments:
;;   14 TinySOL Orchestral + 15 Omnisphere Acoustic/Mallet/Synth + 5 Fairlight CMI):
;;   - Hop-gated (@hop 256 = 5.805 ms @ 44.1 kHz, 172.3 tokens/sec)
;;   - 3-layer Causal FiLM-Transformer: d_model=96, 4 heads (head_dim=24), SwiGLU d_ff=192
;;   - Per-layer AdaRMSNorm / FiLM conditioning from a 32-dim instrument/performance embedding
;;   - Half-Split RoPE + StreamingLLM KV Cache (T=48: 4 pinned Attack Sinks + 44 rolling)
;;   - 68-dim autoregressive neural-acoustic token:
;;       48 harmonic log-amps + 16 energy-calibrated RBJ noise bands + micro-pitch
;;       + physical inharmonicity B + ensemble partial spread + acoustic/Fairlight grit
;;   - Playable KV-Cache controls (musical centered tapers + soft-knee neural AGC):
;;       Freeze, Memory Mode (Note Reset / Phrase Carry), Focus (sharp <-> diffuse attention),
;;       Recall (present <-> attack nostalgia), Time Warp (RoPE clock), Evolve (AR feedback),
;;       and live Cross-Timbral Morphing across all 34 instruments.
;;
;; Audio-rate synthesis (44.1 kHz):
;;   - Asymmetric attack/release envelope smoother (0.5 ms attack / 4.2 ms decay)
;;   - 2-voice stereo unison 48-partial inharmonic stateful tensor phasor bank with
;;     golden-ratio dispersed phases (eliminates static zero-phase additive organ buzz!)
;;   - Energy-calibrated 16-band cascaded RBJ constant-Q filtered noise bank
;;   - Transformer-driven acoustic presence / Fairlight grit stage + soft headroom limiter.

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

;; ============================================================================
;; Musical Parameters (centered defaults = authentic trained acoustic realism)
;; ============================================================================

;; Sound & Cross-Timbral Morph (34 instruments: Orchestral, Omnisphere, Fairlight CMI)
(param inst_a @group timbre @default 0
  @options [
    "Violin" "Viola" "Cello" "Contrabass" "Flute" "Oboe" "Clarinet" "Bassoon" "Alto Sax"
    "Trumpet" "French Horn" "Trombone" "Tuba" "Accordion"
    "Flamenco Guitar" "Nylon Guitar" "Baritone Guitar" "Guitar Harmonics"
    "Glockenspiel" "Music Box" "Water Marimba" "Wood Resonator"
    "Melodica" "Rhodes Beads" "Analog Triumph" "Coiling Zim'bra"
    "In Memorium" "Distant Memories" "Agape Warmth"
    "CMI Strings" "CMI Pizzicato" "CMI Tremolo" "CMI Clav & Keys" "CMI Bells & Synth"])
(param inst_b @group timbre @default 14
  @options [
    "Violin" "Viola" "Cello" "Contrabass" "Flute" "Oboe" "Clarinet" "Bassoon" "Alto Sax"
    "Trumpet" "French Horn" "Trombone" "Tuba" "Accordion"
    "Flamenco Guitar" "Nylon Guitar" "Baritone Guitar" "Guitar Harmonics"
    "Glockenspiel" "Music Box" "Water Marimba" "Wood Resonator"
    "Melodica" "Rhodes Beads" "Analog Triumph" "Coiling Zim'bra"
    "In Memorium" "Distant Memories" "Agape Warmth"
    "CMI Strings" "CMI Pizzicato" "CMI Tremolo" "CMI Clav & Keys" "CMI Bells & Synth"])
(param morph @group timbre @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param tune @group timbre @default 0.0 @min -24.0 @max 24.0 @unit st @mod true @mod-mode additive @mod-depth-min -12.0 @mod-depth-max 12.0 @mod-unit st)
(param express @group timbre @default 1.0 @min 0.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)

;; Live StreamingLLM KV Cache Performance Deck (decoupled clocks + clear units!)
(param freeze @group kv_cache @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param memory_mode @group kv_cache @default 0 @options ["Note Reset" "Phrase Carry"])
(param focus @group kv_cache @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param recall @group kv_cache @default 0.0 @min -1.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param scatter @group kv_cache @default 0.0 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param speed @group kv_cache @default 1.0 @min 0.20 @max 2.5 @unit x @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param rate @group kv_cache @default 4.0 @min 0.2 @max 35.0 @unit Hz @mod true @mod-mode additive @mod-depth-min -12.0 @mod-depth-max 20.0 @mod-unit Hz)
(param evolve @group kv_cache @default 1.0 @min 0.0 @max 2.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param ev_rate @group kv_cache @default 4.0 @min 0.3 @max 14.0 @unit Hz @mod true @mod-mode additive @mod-depth-min -6.0 @mod-depth-max 10.0 @mod-unit Hz)

;; Grain Shape Curve (up to 6 editable breakpoints: x, y, bend in [-1, 1]; default = smooth Bell)
;; Trailing unused points (>= n_pts) are padded with the last active point by ui.lisp.
(param n_pts @group curve @default 3 @min 2 @max 6)
(param p0_x @group curve @default 0.00 @min 0.0 @max 1.0)
(param p0_y @group curve @default 0.00 @min 0.0 @max 1.0)
(param p0_b @group curve @default -0.25 @min -1.0 @max 1.0)
(param p1_x @group curve @default 0.50 @min 0.0 @max 1.0)
(param p1_y @group curve @default 1.00 @min 0.0 @max 1.0)
(param p1_b @group curve @default 0.25 @min -1.0 @max 1.0)
(param p2_x @group curve @default 1.00 @min 0.0 @max 1.0)
(param p2_y @group curve @default 0.00 @min 0.0 @max 1.0)
(param p2_b @group curve @default 0.00 @min -1.0 @max 1.0)
(param p3_x @group curve @default 1.00 @min 0.0 @max 1.0)
(param p3_y @group curve @default 0.00 @min 0.0 @max 1.0)
(param p3_b @group curve @default 0.00 @min -1.0 @max 1.0)
(param p4_x @group curve @default 1.00 @min 0.0 @max 1.0)
(param p4_y @group curve @default 0.00 @min 0.0 @max 1.0)
(param p4_b @group curve @default 0.00 @min -1.0 @max 1.0)
(param p5_x @group curve @default 1.00 @min 0.0 @max 1.0)
(param p5_y @group curve @default 0.00 @min 0.0 @max 1.0)
(param p5_b @group curve @default 0.00 @min -1.0 @max 1.0)

;; Acoustic Physics & Output Stage
(param air @group synth @default 1.0 @min 0.0 @max 3.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 2.0)
(param stretch @group synth @default 0.0 @min -0.5 @max 1.5 @mod true @mod-mode additive @mod-depth-min -0.5 @mod-depth-max 1.5)
(param body @group synth @default 0.40 @min 0.0 @max 1.0 @mod true @mod-mode additive @mod-depth-min -1.0 @mod-depth-max 1.0)
(param release @group synth @default 0.25 @min 0.03 @max 3.0 @unit s)
(param level @group synth @default 0.90 @min 0.0 @max 1.5 @mod true @mod-mode additive @mod-depth-min -0.9 @mod-depth-max 0.6)

;; ============================================================================
;; Trained v2 FiLM-Transformer Weights (row-major JSON exported by train_v2.py)
;; ============================================================================

(def w-c1 (tensor @shape [43 32] @file "weights/w_c1.json"))
(def b-c1 (tensor @shape [1 32] @file "weights/b_c1.json"))
(def w-prev (tensor @shape [68 96] @file "weights/w_prev.json"))
(def w-cin (tensor @shape [32 96] @file "weights/w_cin.json"))
(def b-in (tensor @shape [1 96] @file "weights/b_in.json"))

(def l0-ln1 (tensor @shape [96] @file "weights/l0_ln1.json"))
(def l0-wfilm1 (tensor @shape [32 192] @file "weights/l0_wfilm1.json"))
(def l0-wq (tensor @shape [96 96] @file "weights/l0_wq.json"))
(def l0-wk (tensor @shape [96 96] @file "weights/l0_wk.json"))
(def l0-wv (tensor @shape [96 96] @file "weights/l0_wv.json"))
(def l0-wo (tensor @shape [96 96] @file "weights/l0_wo.json"))
(def l0-ln2 (tensor @shape [96] @file "weights/l0_ln2.json"))
(def l0-wfilm2 (tensor @shape [32 192] @file "weights/l0_wfilm2.json"))
(def l0-wgate (tensor @shape [96 192] @file "weights/l0_wgate.json"))
(def l0-wup (tensor @shape [96 192] @file "weights/l0_wup.json"))
(def l0-wdown (tensor @shape [192 96] @file "weights/l0_wdown.json"))

(def l1-ln1 (tensor @shape [96] @file "weights/l1_ln1.json"))
(def l1-wfilm1 (tensor @shape [32 192] @file "weights/l1_wfilm1.json"))
(def l1-wq (tensor @shape [96 96] @file "weights/l1_wq.json"))
(def l1-wk (tensor @shape [96 96] @file "weights/l1_wk.json"))
(def l1-wv (tensor @shape [96 96] @file "weights/l1_wv.json"))
(def l1-wo (tensor @shape [96 96] @file "weights/l1_wo.json"))
(def l1-ln2 (tensor @shape [96] @file "weights/l1_ln2.json"))
(def l1-wfilm2 (tensor @shape [32 192] @file "weights/l1_wfilm2.json"))
(def l1-wgate (tensor @shape [96 192] @file "weights/l1_wgate.json"))
(def l1-wup (tensor @shape [96 192] @file "weights/l1_wup.json"))
(def l1-wdown (tensor @shape [192 96] @file "weights/l1_wdown.json"))

(def l2-ln1 (tensor @shape [96] @file "weights/l2_ln1.json"))
(def l2-wfilm1 (tensor @shape [32 192] @file "weights/l2_wfilm1.json"))
(def l2-wq (tensor @shape [96 96] @file "weights/l2_wq.json"))
(def l2-wk (tensor @shape [96 96] @file "weights/l2_wk.json"))
(def l2-wv (tensor @shape [96 96] @file "weights/l2_wv.json"))
(def l2-wo (tensor @shape [96 96] @file "weights/l2_wo.json"))
(def l2-ln2 (tensor @shape [96] @file "weights/l2_ln2.json"))
(def l2-wfilm2 (tensor @shape [32 192] @file "weights/l2_wfilm2.json"))
(def l2-wgate (tensor @shape [96 192] @file "weights/l2_wgate.json"))
(def l2-wup (tensor @shape [96 192] @file "weights/l2_wup.json"))
(def l2-wdown (tensor @shape [192 96] @file "weights/l2_wdown.json"))

(def ln-f (tensor @shape [96] @file "weights/ln_f.json"))
(def w-out (tensor @shape [96 68] @file "weights/w_out.json"))
(def b-out (tensor @shape [1 68] @file "weights/b_out.json"))

;; ============================================================================
;; Static Constant Tables
;; ============================================================================

;; Silence token floor: (log(1e-5) + 6.0) / 5.0 = -1.102585 for 64 spectral bins, 0.0 for phys [64..67]
(def SILENCE-TOK (tensor @shape [1 68] @data [
  -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585
  -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585
  -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585
  -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585
  -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585
  -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585
  -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585
  -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585 -1.102585
  0.0 0.0 0.0 0.0]))

(def INST-IDX (tensor @shape [1 34] @data [
  0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16
  17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33]))

;; One-hot basis vectors for the 9 scalar conditioning slots (indices 34..42 of [1 43])
(def COND-OH-0 (tensor @shape [1 9] @data [1 0 0 0 0 0 0 0 0]))
(def COND-OH-1 (tensor @shape [1 9] @data [0 1 0 0 0 0 0 0 0]))
(def COND-OH-2 (tensor @shape [1 9] @data [0 0 1 0 0 0 0 0 0]))
(def COND-OH-3 (tensor @shape [1 9] @data [0 0 0 1 0 0 0 0 0]))
(def COND-OH-4 (tensor @shape [1 9] @data [0 0 0 0 1 0 0 0 0]))
(def COND-OH-5 (tensor @shape [1 9] @data [0 0 0 0 0 1 0 0 0]))
(def COND-OH-6 (tensor @shape [1 9] @data [0 0 0 0 0 0 1 0 0]))
(def COND-OH-7 (tensor @shape [1 9] @data [0 0 0 0 0 0 0 1 0]))
(def COND-OH-8 (tensor @shape [1 9] @data [0 0 0 0 0 0 0 0 1]))

;; StreamingLLM Attention Sink mask: first 4 slots [0..3] are pinned attack sinks
(def SINK-MASK (tensor @shape [1 1 48] @data [
  1 1 1 1 0 0 0 0 0 0 0 0 0 0 0 0
  0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0
  0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0]))

;; 48 KV-cache slot indices [1 1 48] and per-head granular phase/hash tables [4 1 1]
(def SLOT-IDX (tensor @shape [1 1 48] @data [
  0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15
  16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31
  32 33 34 35 36 37 38 39 40 41 42 43 44 45 46 47]))
(def HEAD-OFF (tensor @shape [4 1 1] @data [0.0 0.27 0.61 0.89]))
(def HEAD-HASH (tensor @shape [4 1 1] @data [12.9898 78.233 39.346 93.719]))
(def HEAD-SEED (tensor @shape [4 1 1] @data [0.13 1.71 3.29 5.47]))

;; Harmonic indices 1..48
(def HARM-K (tensor @shape [1 48] @data [
  1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16
  17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32
  33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48]))
(def HARM-K2 (* HARM-K HARM-K))

;; Golden-ratio dispersed initial phase offsets (cycles in [0, 1)) for twin unison banks.
;; Breaks zero-phase organ buzz into organic acoustic dispersion!
(def PHASE-DISP-A (tensor @shape [1 48] @data [
  0.618034 0.236068 0.854102 0.472136 0.090170 0.708204 0.326238 0.944272
  0.562306 0.180340 0.798374 0.416408 0.034442 0.652476 0.270510 0.888544
  0.506578 0.124612 0.742646 0.360680 0.978714 0.596748 0.214782 0.832816
  0.450850 0.068884 0.686918 0.304952 0.922986 0.541020 0.159054 0.777088
  0.395122 0.013156 0.631190 0.249224 0.867258 0.485292 0.103326 0.721360
  0.339394 0.957428 0.575462 0.193496 0.811530 0.429564 0.047598 0.665632]))

(def PHASE-DISP-B (tensor @shape [1 48] @data [
  0.651966 0.033932 0.415898 0.797864 0.179830 0.561796 0.943762 0.325728
  0.707694 0.089660 0.471626 0.853592 0.235558 0.617524 0.999490 0.381456
  0.763422 0.145388 0.527354 0.909320 0.291286 0.673252 0.055218 0.437184
  0.819150 0.201116 0.583082 0.965048 0.347014 0.728980 0.110946 0.492912
  0.874878 0.256844 0.638810 0.020776 0.402742 0.784708 0.166674 0.548640
  0.930606 0.312572 0.694538 0.076504 0.458470 0.840436 0.222402 0.604368]))

;; Golden-angle partial detune pattern in [-1, 1] (fundamental k=1 locked to 0.0!)
(def DETUNE-PAT (tensor @shape [1 48] @data [
  0.000000 -0.996165 0.793127 -0.173178 -0.538705 0.967251 -0.892005 0.343350
  0.381661 -0.909297 0.958924 -0.506366 -0.215120 0.816743 -0.990607 0.643538
  0.044243 -0.708670 0.999755 -0.768255 0.127964 0.573382 -0.978453 0.864544
  -0.296369 -0.420167 0.923456 -0.945435 0.459891 0.253823 -0.841471 0.985146
  -0.609053 -0.088369 0.739181 -0.997798 0.739181 -0.088369 -0.609053 0.985146
  -0.841471 0.253823 0.459891 -0.945435 0.923456 -0.420167 -0.296369 0.864544]))

;; Stereo pan weights across harmonics & noise bands (fundamental stays dead center!)
(def HARM-PAN (tensor @shape [1 48] @data [
  0.0 0.22 -0.32 0.42 -0.52 0.62 -0.68 0.74 -0.78 0.80 -0.84 0.84 -0.88 0.88 -0.90 0.90
  -0.92 0.92 -0.94 0.94 -0.95 0.95 -0.96 0.96 -0.98 0.98 -0.98 0.98 -1.0 1.0 -1.0 1.0
  -1.0 1.0 -1.0 1.0 -1.0 1.0 -1.0 1.0 -1.0 1.0 -1.0 1.0 -1.0 1.0 -1.0 1.0]))

(def BAND-PAN (tensor @shape [1 16] @data [
  -0.18 0.24 -0.34 0.44 -0.54 0.64 -0.74 0.80 -0.84 0.84 -0.88 0.88 -0.94 0.94 -0.98 0.98]))
;; Gentle low-band leakage guard (100..350 Hz) trims harmonic-subtraction mud while keeping mid/high air crisp
(def BAND-CLEAN (tensor @shape [1 16] @data [
  0.18 0.28 0.44 0.65 0.85 0.95 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0 1.0]))

;; ============================================================================
;; Helpers & FiLM-Conditioned StreamingLLM Transformer Layer Macro
;; ============================================================================

(defmacro rising-edge (sig)
  (make-history prev)
  (def hi (gt sig 0.5))
  (def edge (* hi (lte (read-history prev) 0.5)))
  (write-history prev hi)
  edge)

;; Exact piecewise-bent segment evaluator matching eseqlisp curve_editor.rs::bend_progress
;; Works on both scalar and [4 1 1] tensor phase inputs simultaneously!
(defmacro curve-seg (ph xa ya ba xb yb)
  (def span (max 0.0001 (- xb xa)))
  (def t (clip (/ (- ph xa) span) 0.0 1.0))
  (def p (exp (* (clip ba -1.0 1.0) 2.07944154)))
  (def bt (* (gt t 0.00001) (pow (max t 0.00001) p)))
  (+ ya (* (- yb ya) bt)))

;; Evaluates a 6-point (5-segment) editable curve on phase ph in [0, 1].
;; Trailing unused slots are padded with (last_x, last_y, 0.0) so all n_pts in [2..6] work seamlessly!
(defmacro eval-grain-curve (ph x0 y0 b0 x1 y1 b1 x2 y2 b2 x3 y3 b3 x4 y4 b4 x5 y5)
  (def s0 (curve-seg ph x0 y0 b0 x1 y1))
  (def s1 (curve-seg ph x1 y1 b1 x2 y2))
  (def s2 (curve-seg ph x2 y2 b2 x3 y3))
  (def s3 (curve-seg ph x3 y3 b3 x4 y4))
  (def s4 (curve-seg ph x4 y4 b4 x5 y5))
  (def m0 (lt ph x1))
  (def m1 (* (gte ph x1) (lt ph x2)))
  (def m2 (* (gte ph x2) (lt ph x3)))
  (def m3 (* (gte ph x3) (lt ph x4)))
  (def m4 (gte ph x4))
  (clip (+ (* m0 s0) (* m1 s1) (* m2 s2) (* m3 s3) (* m4 s4)) 0.0 1.0))

;; One full FiLM-Conditioned StreamingLLM Transformer layer with RoPE, persistent KV cache (@hop 256),
;; Attention Sinks (@sinks 4), Live Freeze, Hard Reset, SDPA, and SwiGLU FFN.
;; Returns (tuple x_out attn_weights).
(defmacro film-transformer-layer (x c-emb pos step write-en reset bias temp-sig ln1 wfilm1 wq wk wv wo ln2 wfilm2 wgate wup wdown)
  (make-history kh @shape [4 48 24] @hop 256)
  (make-history vh @shape [4 48 24] @hop 256)
  (def f1 (matmul c-emb wfilm1))
  (def g1 (shrink f1 @ranges [0:1,0:96]))
  (def b1 (shrink f1 @ranges [0:1,96:192]))
  (def h1 (+ (* (rms-norm x ln1 @eps 1e-5) (+ 1.0 g1)) b1))
  (def q (rope (reshape (matmul h1 wq) @shape [4 1 24]) pos @base 10000.0))
  (def k-new (rope (reshape (matmul h1 wk) @shape [4 1 24]) pos @base 10000.0))
  (def v-new (reshape (matmul h1 wv) @shape [4 1 24]))
  (def k-cache (write-history kh (kv-cache-update (read-history kh) k-new step write-en reset @sinks 4)))
  (def v-cache (write-history vh (kv-cache-update (read-history vh) v-new step write-en reset @sinks 4)))
  (def (attn-out attn-w) (sdpa q k-cache v-cache @bias bias @temp temp-sig @return-weights true))
  (def x1 (+ x (matmul (reshape attn-out @shape [1 96]) wo)))
  (def f2 (matmul c-emb wfilm2))
  (def g2 (shrink f2 @ranges [0:1,0:96]))
  (def b2 (shrink f2 @ranges [0:1,96:192]))
  (def h2 (+ (* (rms-norm x1 ln2 @eps 1e-5) (+ 1.0 g2)) b2))
  (def ffn-gate (silu (matmul h2 wgate)))
  (def ffn-up (matmul h2 wup))
  (def x2 (+ x1 (matmul (* ffn-gate ffn-up) wdown)))
  (tuple x2 attn-w))

;; ============================================================================
;; Frame-Rate Event Capture (zero missed triggers between 256-sample hops!)
;; ============================================================================

(def hit (max (rising-edge trigger) (rising-edge gate)))
(make-history onset-cnt-h)
(def onset-cnt (+ (read-history onset-cnt-h) hit))
(write-history onset-cnt-h onset-cnt)

(def latched-pitch (latch (max pitch 20.0) (max hit (gt gate 0.5))))
(def latched-vel (latch (clip velocity 0.1 1.0) (max hit (gt gate 0.5))))
(def base-pitch (max latched-pitch 20.0))

;; Shared 256-sample hop tick for bringing hop outputs cleanly back to audio rate
(def hop-tick (eq (accum 1 0 0 256) 0))

;; Sample musical controls at hop rate (@hop 256)
(def h-ocnt (hop-hold onset-cnt 256))
(def h-pitch (hop-hold base-pitch 256))
(def h-vel (hop-hold latched-vel 256))
(def h-gate (hop-hold (gt gate 0.5) 256))
(def h-inst-a (hop-hold (clip (floor (+ inst_a 0.5)) 0 33) 256))
(def h-inst-b (hop-hold (clip (floor (+ inst_b 0.5)) 0 33) 256))
(def h-morph (hop-hold (clip (mod morph) 0.0 1.0) 256))
(def h-tune (hop-hold (clip (mod tune) -24.0 24.0) 256))
(def h-freeze (hop-hold (gt (mod freeze) 0.5) 256))
(def h-phrase (hop-hold (gt memory_mode 0.5) 256))
(def h-focus (hop-hold (clip (mod focus) -1.0 1.0) 256))
(def h-recall (hop-hold (clip (mod recall) -1.0 1.0) 256))
(def h-scatter (hop-hold (clip (mod scatter) 0.0 1.0) 256))
(def h-speed (hop-hold (clip (mod speed) 0.20 2.5) 256))
(def h-rate (hop-hold (clip (mod rate) 0.2 35.0) 256))
(def h-evolve (hop-hold (clip (mod evolve) 0.0 2.0) 256))
(def h-ev-rate (hop-hold (clip (mod ev_rate) 0.3 14.0) 256))

;; Sample editable 6-point grain curve breakpoints at hop rate (@hop 256)
(def hc-x0 (hop-hold (clip p0_x 0.0 1.0) 256))
(def hc-y0 (hop-hold (clip p0_y 0.0 1.0) 256))
(def hc-b0 (hop-hold (clip p0_b -1.0 1.0) 256))
(def hc-x1 (hop-hold (clip p1_x 0.0 1.0) 256))
(def hc-y1 (hop-hold (clip p1_y 0.0 1.0) 256))
(def hc-b1 (hop-hold (clip p1_b -1.0 1.0) 256))
(def hc-x2 (hop-hold (clip p2_x 0.0 1.0) 256))
(def hc-y2 (hop-hold (clip p2_y 0.0 1.0) 256))
(def hc-b2 (hop-hold (clip p2_b -1.0 1.0) 256))
(def hc-x3 (hop-hold (clip p3_x 0.0 1.0) 256))
(def hc-y3 (hop-hold (clip p3_y 0.0 1.0) 256))
(def hc-b3 (hop-hold (clip p3_b -1.0 1.0) 256))
(def hc-x4 (hop-hold (clip p4_x 0.0 1.0) 256))
(def hc-y4 (hop-hold (clip p4_y 0.0 1.0) 256))
(def hc-b4 (hop-hold (clip p4_b -1.0 1.0) 256))
(def hc-x5 (hop-hold (clip p5_x 0.0 1.0) 256))
(def hc-y5 (hop-hold (clip p5_y 0.0 1.0) 256))

;; Musical tapers from centered macros -> exact attention parameters:
;; - focus=0 -> temp=1.0; focus=-1 -> temp=0.43 (sharp); focus=+1 -> temp=2.34 (diffuse)
(def h-temp (exp (* h-focus 0.85)))
;; - recall<0 -> tight recent window; recall>0 -> smooth quadratic ease-in into Attack-Sink granular depth
;;   (C1-continuous zero slope at recall=0.0 eliminates any sharp cliff when crossing zero!)
(def h-recency-slope (gswitch (lt h-recall 0.0) (* (* -1.0 h-recall) 0.12) (* (* -1.0 h-recall) 0.05)))
(def mod-raw (clip (+ (max 0.0 h-recall) (* 0.70 h-scatter)) 0.0 1.0))
(def mod-depth (* mod-raw mod-raw))

;; ============================================================================
;; Hop-Rate Autoregressive FiLM-Transformer + Live StreamingLLM KV Cache (@hop 256)
;; ============================================================================

(make-history st-ocnt-h @shape [1] @hop 256)
(make-history st-inited-h @shape [1] @hop 256)
(make-history st-step-h @shape [1] @hop 256)
(make-history st-pos-h @shape [1] @hop 256)
(make-history st-age-h @shape [1] @hop 256)

(def prev-ocnt (sum (read-history st-ocnt-h)))
(def prev-inited (sum (read-history st-inited-h)))
(def prev-step (sum (read-history st-step-h)))
(def prev-pos (sum (read-history st-pos-h)))
(def prev-age (sum (read-history st-age-h)))

(def hop-onset (max (gt h-ocnt prev-ocnt) (* (lt prev-inited 0.5) h-gate)))
(def now-inited (max prev-inited (max hop-onset h-gate)))
(write-history st-ocnt-h (* h-ocnt (tensor @shape [1] @data [1])))
(write-history st-inited-h (* now-inited (tensor @shape [1] @data [1])))

(def cache-reset (max (lt prev-inited 0.5) (* hop-onset (- 1 h-phrase))))
(def cur-step (gswitch cache-reset 0.0 prev-step))
(def cur-pos (gswitch cache-reset 0.0 prev-pos))
(def cur-age (gswitch hop-onset 0.0 prev-age))

;; Allow the first 6 hops (~35 ms: 4 Attack Sinks + 2 early body slots) to populate on a fresh
;; reset even if Freeze is pre-armed, so freezing a guitar pluck or glockenspiel from note-on
;; captures a lush resonant bloom; flipping Freeze mid-note (cur-step >= 6) locks immediately!
(def write-en (max (- 1 h-freeze) (lt cur-step 6.0)))
(def should-advance-step (max cache-reset write-en))

;; Decoupled clocks:
;; - `speed` (x) strictly controls the note's envelope & vibrato timeline (`cur-age`)
;; - `rate` (Hz) directly clocks the RoPE phase beat & 4-head KV-cache modulation whenever
;;   recall > 0 or scatter > 0 (after the first 6 onset hops so Attack Sinks 0..3 stay exact!)
(def base-hop-dt (/ 256.0 samplerate))
(def hop-dt (* base-hop-dt h-speed))
(def rope-rate-step (* twopi (* h-rate base-hop-dt)))
(def pos-step (gswitch (lt cur-step 6.0) h-speed (+ (* (- 1.0 mod-depth) h-speed) (* mod-depth rope-rate-step))))
(write-history st-step-h (* (+ cur-step should-advance-step) (tensor @shape [1] @data [1])))
(write-history st-pos-h (* (+ cur-pos pos-step) (tensor @shape [1] @data [1])))
(write-history st-age-h (* (+ cur-age hop-dt) (tensor @shape [1] @data [1])))

;; Build conditioning vector [1 43]:
;; [0..33]: unit-norm spherical blend of Instrument A & Instrument B
;; (keeps conditioning vector L2 norm = 1.0 at all morph positions so cross-timbral
;; hybrids never lose energy halfway between two instruments!)
(def oh-a (lt (abs (- INST-IDX h-inst-a)) 0.5))
(def oh-b (lt (abs (- INST-IDX h-inst-b)) 0.5))
(def inst-blend (+ (* (- 1 h-morph) oh-a) (* h-morph oh-b)))
(def inst-vec (/ inst-blend (sqrt (+ (sum (* inst-blend inst-blend)) 1e-8))))

;; [34..42]: pitch_norm, velocity, gate, is_onset, age_fast, age_mid, age_slow, vib_sin, vib_cos
(def midi-rel (+ (/ (log (/ h-pitch 261.6255653)) 0.69314718056) (/ h-tune 12.0)))
(def c-pitch (clip (/ midi-rel 2.0) -2.0 2.0))
(def c-age-fast (- 1 (exp (/ (* -1 cur-age) 0.035))))
(def c-age-mid (- 1 (exp (/ (* -1 cur-age) 0.20))))
(def c-age-slow (- 1 (exp (/ (* -1 cur-age) 1.00))))
(def c-vib-sin (sin (* twopi cur-age 5.5)))
(def c-vib-cos (cos (* twopi cur-age 5.5)))

(def cond-scalars (+
  (* c-pitch COND-OH-0)
  (* h-vel COND-OH-1)
  (* h-gate COND-OH-2)
  (* hop-onset COND-OH-3)
  (* c-age-fast COND-OH-4)
  (* c-age-mid COND-OH-5)
  (* c-age-slow COND-OH-6)
  (* c-vib-sin COND-OH-7)
  (* c-vib-cos COND-OH-8)))

(def cond-vec (+ (pad inst-vec @padding [0:0,0:9]) (pad cond-scalars @padding [0:0,34:0])))
(def c-emb (silu (+ (matmul cond-vec w-c1) b-c1)))

;; Autoregressive previous token [1 68] with temporal-innovation Evolve feedback:
;; - evolve in [0..1]: blends toward running temporal EMA -> stays 100% audible & calm (never silent!)
;; - evolve == 1.0:    exact identity (prev-tok == prev-tok-base -> bit-accurate trained parity!)
;; - evolve in (1..2]: amplifies frame-to-frame spectral motion (out - ema) with ZERO DC loudness shift,
;;                     unleashing wild chaotic formant/spectral mutations at comfortable volume!
(make-history prev-tok-h @shape [1 68] @hop 256)
(make-history ema-tok-h @shape [1 68] @hop 256)
(def prev-tok-raw (read-history prev-tok-h))
(def tok-reset-mix (gswitch hop-onset (- 1 (* h-phrase 0.35)) 0.0))
(def prev-tok-base (+ (* (- 1 tok-reset-mix) prev-tok-raw) (* tok-reset-mix SILENCE-TOK)))

(def ema-prev (read-history ema-tok-h))
(def ev-ema-a (clip (- 1.0 (exp (* -1.0 (* twopi (* h-ev-rate base-hop-dt))))) 0.008 0.38))
(def ema-alpha (gswitch (max hop-onset (lt cur-step 6.0)) 1.0 ev-ema-a))
(def ema-tok (+ ema-prev (* ema-alpha (- prev-tok-base ema-prev))))
(write-history ema-tok-h ema-tok)

(def ev-over (max 0.0 (- h-evolve 1.0)))
(def ev-gain (gswitch (lte h-evolve 1.0) h-evolve (+ 1.0 (* 1.8 ev-over) (* 2.8 (* ev-over ev-over)))))
(def prev-tok-unclamped (+ ema-tok (* ev-gain (- prev-tok-base ema-tok))))
(def prev-spec-c (clip (shrink prev-tok-unclamped @ranges [0:1,0:64]) -1.3 1.3))
(def prev-pdev-c (clip (shrink prev-tok-unclamped @ranges [0:1,64:65]) -0.8 0.8))
(def prev-phys-c (clip (shrink prev-tok-unclamped @ranges [0:1,65:68]) 0.0 1.0))
(def prev-tok (+
  (pad prev-spec-c @padding [0:0,0:4])
  (pad prev-pdev-c @padding [0:0,64:3])
  (pad prev-phys-c @padding [0:0,65:0])))

;; KV-cache metadata (valid slots & per-slot RoPE positions) using exact @sinks 4
(make-history valid-h @shape [1 48 1] @hop 256)
(make-history pos-h @shape [1 48 1] @hop 256)

(def valid-cache (write-history valid-h
  (kv-cache-update (read-history valid-h) (tensor @shape [1 1 1] @data [1]) cur-step write-en cache-reset @sinks 4)))
(def pos-cache (write-history pos-h
  (kv-cache-update (read-history pos-h) (* cur-pos (tensor @shape [1 1 1] @data [1])) cur-step write-en cache-reset @sinks 4)))

(def valid-row (reshape valid-cache @shape [1 1 48]))
(def pos-row (reshape pos-cache @shape [1 1 48]))
(def slot-age (max 0.0 (- cur-pos pos-row)))

;; Base additive attention bias [1 1 48]: causal validity + Recall recency slope
(def invalid-bias (* (- 1.0 valid-row) -1000000.0))
(def recency-bias (* (* -1.0 h-recency-slope) slot-age))
(def base-attn-bias (+ invalid-bias recency-bias))

;; In-Phase 4-Head KV-Cache Granular & FM Engine [4 1 48], clocked directly by `rate` (Hz):
;; - recall<=0 & scatter=0 (mod-depth=0): exact 0.0 bias (100% trained acoustic parity!)
;; - scatter=0..0.20: smooth continuous FM-like sine wave at exact `rate` Hz
;; - scatter=0.20..1.0: morphs into 4 independent Stepped S&H glitch read-heads at `rate` Hz!
;; - scan-u=0 locks IN-PHASE onto pinned Attack Sinks [0..3]; scan-u=1 sweeps into Sustain Body!
(make-history grain-ph-h @shape [1] @hop 256)
(def prev-gph (gswitch cache-reset 0.0 (sum (read-history grain-ph-h))))
(def cur-gph (+ prev-gph (* h-rate base-hop-dt)))
(write-history grain-ph-h (* cur-gph (tensor @shape [1] @data [1])))

(def h-ph (+ cur-gph (* h-scatter HEAD-OFF)))
(def h-ph-wrap (wrap h-ph 0.0 1.0))
;; Evaluate user's graphically drawn Grain Shape curve for all 4 Attention Heads [4 1 1]!
;; Top of curve (y=1.0) = Attack Sink peak / bright grain bite; Bottom (y=0.0) = Sustain Body trough!
(def smooth-y (eval-grain-curve h-ph-wrap
  hc-x0 hc-y0 hc-b0 hc-x1 hc-y1 hc-b1 hc-x2 hc-y2 hc-b2
  hc-x3 hc-y3 hc-b3 hc-x4 hc-y4 hc-b4 hc-x5 hc-y5))
(def step-idx (floor h-ph))
(def sh-u (wrap (* (sin (+ (* step-idx HEAD-HASH) HEAD-SEED)) 43758.5453) 0.0 1.0))
(def sh-y (eval-grain-curve sh-u
  hc-x0 hc-y0 hc-b0 hc-x1 hc-y1 hc-b1 hc-x2 hc-y2 hc-b2
  hc-x3 hc-y3 hc-b3 hc-x4 hc-y4 hc-b4 hc-x5 hc-y5))
(def step-mix (clip (/ (- h-scatter 0.20) 0.60) 0.0 1.0))
(def grain-y (+ (* (- 1.0 step-mix) smooth-y) (* step-mix sh-y)))

;; In-phase Attack-Sink strobe + KV spotlight [4 1 48] driven by drawn grain curve:
;; grain-y=1.0 (top of graph) locks onto pinned Attack Sinks [0..3]; grain-y=0.0 sweeps to Sustain Body!
(def sink-push (* mod-depth (+ -3.0 (* 8.5 grain-y))))
(def sink-bias (* SINK-MASK sink-push))
(def head-pos (- 31.5 (* grain-y 30.0)))
(def wide-sigma (+ 4.5 (* 18.0 (- 1.0 mod-raw))))
(def grain-sigma (max 1.2 (- wide-sigma (* step-mix 2.8))))
(def slot-dist (/ (- SLOT-IDX head-pos) grain-sigma))
(def grain-bias (* (* -9.0 mod-depth) (- 1.0 (exp (* -0.5 (* slot-dist slot-dist))))))

(def attn-bias (+ base-attn-bias sink-bias grain-bias))

;; Run the 3-Layer FiLM-Conditioned Causal Transformer with Live KV Cache!
(def x0 (+ (matmul prev-tok w-prev) (matmul c-emb w-cin) b-in))
(def (x1 aw0) (film-transformer-layer x0 c-emb cur-pos cur-step write-en cache-reset attn-bias h-temp
  l0-ln1 l0-wfilm1 l0-wq l0-wk l0-wv l0-wo l0-ln2 l0-wfilm2 l0-wgate l0-wup l0-wdown))
(def (x2 aw1) (film-transformer-layer x1 c-emb cur-pos cur-step write-en cache-reset attn-bias h-temp
  l1-ln1 l1-wfilm1 l1-wq l1-wk l1-wv l1-wo l1-ln2 l1-wfilm2 l1-wgate l1-wup l1-wdown))
(def (x3 aw2) (film-transformer-layer x2 c-emb cur-pos cur-step write-en cache-reset attn-bias h-temp
  l2-ln1 l2-wfilm1 l2-wq l2-wk l2-wv l2-wo l2-ln2 l2-wfilm2 l2-wgate l2-wup l2-wdown))

;; Final RMSNorm + output head + exact bounded squash matching train_v2.py
(def out-raw (+ (matmul (rms-norm x3 ln-f @eps 1e-5) w-out) b-out))
(def out-spec (* 1.3 (tanh (/ (shrink out-raw @ranges [0:1,0:64]) 1.3))))
(def out-pdev (* 0.8 (tanh (shrink out-raw @ranges [0:1,64:65]))))
(def out-phys (/ 1.0 (+ 1.0 (exp (* -1.0 (shrink out-raw @ranges [0:1,65:68]))))))
(def out-tok (+
  (pad out-spec @padding [0:0,0:4])
  (pad out-pdev @padding [0:0,64:3])
  (pad out-phys @padding [0:0,65:0])))

;; Close the autoregressive feedback loop for next hop!
(write-history prev-tok-h out-tok)

;; Decode neural spectral & physics frame -> physical synthesis controls
(def raw-harm (max 0.0 (- (exp (- (* (shrink out-spec @ranges [0:1,0:48]) 5.0) 6.0)) 1e-5)))
(def raw-noise (max 0.0 (- (exp (- (* (shrink out-spec @ranges [0:1,48:64]) 5.0) 6.0)) 1e-5)))

;; Tightened Soft-Knee Neural Loudness Guard + Graphical Grain Envelope Contour:
;; - Under mod-depth=0 (recall<=0 & scatter=0): grain-env == 1.000 (100% untouched acoustic realism!)
;; - Under recall>0 / scatter>0: gently sculpts grain amplitude along your drawn curve (peaks punch,
;;   troughs dip softly up to ~6 dB) so Tooth / Tukey / Rise / Double curves feel unmistakably tactile!
(def spec-rms (sqrt (+ (* 0.5 (sum (* raw-harm raw-harm))) (sum (* raw-noise raw-noise)) 1e-6)))
(def agc-ceil 0.24)
(def agc-scale (/ agc-ceil (+ agc-ceil (* 0.90 (max 0.0 (- spec-rms agc-ceil))))))
(def grain-mean-y (* 0.25 (sum grain-y)))
(def grain-env (- 1.0 (* 0.52 (* mod-depth (- 1.0 grain-mean-y)))))
(def nz-grain-env (- 1.0 (* 0.15 (* mod-depth (- 1.0 grain-mean-y)))))
(def hop-harm-amps (* raw-harm (* agc-scale grain-env)))
(def hop-noise-envs (* raw-noise (* agc-scale nz-grain-env)))

(def hop-pdev (sum out-pdev))
(def hop-inharm (sum (shrink out-phys @ranges [0:1,0:1])))
(def hop-spread (sum (shrink out-phys @ranges [0:1,1:2])))
(def hop-grit (sum (shrink out-phys @ranges [0:1,2:3])))

;; Precompute stretched partial frequency ratios k * sqrt(1 + B * k^2) and twin detune ratios
;; at hop rate (@hop 256) instead of 44.1 kHz audio rate (saves 2.1M sqrt/sec per voice!)
(def h-stretch-knob (hop-hold (clip (mod stretch) -0.5 1.5) 256))
(def h-eff-inh (clip (+ hop-inharm (* 0.60 h-stretch-knob)) 0.0 1.65))
(def h-inharm-b (* 0.008 (* h-eff-inh h-eff-inh)))
(def h-eff-spread (clip (+ hop-spread (* 0.50 h-stretch-knob)) 0.0 1.60))
(def hop-k-stretch (* HARM-K (sqrt (+ 1.0 (* h-inharm-b HARM-K2)))))
(def hop-det-ratio (* h-eff-spread 0.0055 DETUNE-PAT))
(def hop-k-a (* hop-k-stretch (+ 1.0 hop-det-ratio)))
(def hop-k-b (* hop-k-stretch (- 1.0 hop-det-ratio)))

;; Live Attention Telemetry (from Layer 2 attention weights [4 1 48])
(def hop-sink-focus (* 0.25 (sum (* aw2 (expand SINK-MASK @shape [4 1 48])))))
(def hop-attn-spread (- 1.0 (* 0.25 (sum (* aw2 aw2)))))
(def hop-cache-fill (/ (sum valid-row) 48.0))
(def head-mean-w (tensor @shape [1 4] @data [0.25 0.25 0.25 0.25]))
(def hop-kv-attn (reshape (matmul head-mean-w (reshape aw2 @shape [4 48])) @shape [48]))
(def hop-kv-bias (reshape (+ (reshape recency-bias @shape [1 48])
                             (matmul head-mean-w (reshape (+ sink-bias grain-bias) @shape [4 48])))
                          @shape [48]))
(def p-kv-attn (probe hop-kv-attn @id "kv_attn" @view bars @hop 256 @name "KV Attention"))
(def p-kv-bias (probe hop-kv-bias @id "kv_bias" @view bars @hop 256 @name "KV Bias"))

;; ============================================================================
;; Audio-Rate Synthesis (44.1 kHz): Asymmetric Smoother + Unison Inharmonic Bank
;; ============================================================================

;; Latch hop-rate predictions cleanly to audio rate
(def target-harm (latch hop-harm-amps hop-tick))
(def target-noise (latch hop-noise-envs hop-tick))
(def target-pdev (latch hop-pdev hop-tick))
(def target-k-a (latch hop-k-a hop-tick))
(def target-k-b (latch hop-k-b hop-tick))
(def target-grit (latch hop-grit hop-tick))

;; Live probes for UI telemetry (read from the engine's last-triggered display voice)
(def hop-grain-phase (gswitch (gt mod-depth 0.0001) (wrap cur-gph 0.0 1.0) -1.0))
(def target-grain-phase (latch hop-grain-phase hop-tick))
(def p-sink (probe (latch hop-sink-focus hop-tick) @id "sink_focus" @name "Sink Focus"))
(def p-spread (probe (latch hop-attn-spread hop-tick) @id "attn_spread" @name "Attn Spread"))
(def p-fill (probe (latch hop-cache-fill hop-tick) @id "cache_fill" @name "Cache Fill"))

;; Asymmetric 1-pole smoother: 0.5 ms razor-sharp attack (plucks, clavs, bells, chiff)
;; + 4.2 ms silky decay (zero hop-rate zipper noise!)
(def atk-sm-a (- 1.0 (exp (/ -1.0 (* 0.0005 samplerate)))))
(def rel-sm-a (- 1.0 (exp (/ -1.0 (* 0.0042 samplerate)))))
(def nz-atk-a (- 1.0 (exp (/ -1.0 (* 0.0018 samplerate)))))
(def nz-rel-a (- 1.0 (exp (/ -1.0 (* 0.0100 samplerate)))))
(def phys-sm-a (- 1.0 (exp (/ -1.0 (* 0.006 samplerate)))))

(make-history ha-sm-h @shape [1 48])
(make-history ne-sm-h @shape [1 16])
(make-history pd-sm-h)
(make-history gr-sm-h)

(def ha-prev (read-history ha-sm-h))
(def ha-diff (- target-harm ha-prev))
(def ha-a (+ rel-sm-a (* (gt ha-diff 0.0) (- atk-sm-a rel-sm-a))))
(def ha-sm (+ ha-prev (* ha-a ha-diff)))
(write-history ha-sm-h ha-sm)

(def ne-prev (read-history ne-sm-h))
(def ne-diff (- target-noise ne-prev))
(def ne-a (+ nz-rel-a (* (gt ne-diff 0.0) (- nz-atk-a nz-rel-a))))
(def ne-sm (+ ne-prev (* ne-a ne-diff)))
(write-history ne-sm-h ne-sm)

(def pd-sm (+ (read-history pd-sm-h) (* phys-sm-a (- target-pdev (read-history pd-sm-h)))))
(write-history pd-sm-h pd-sm)
(def gr-sm (+ (read-history gr-sm-h) (* phys-sm-a (- target-grit (read-history gr-sm-h)))))
(write-history gr-sm-h gr-sm)

;; ---- 2-Voice Stereo Unison Inharmonic Partial Bank (2 x 48 Independent Phasors) ----
(def tune-semi (+ (clip (mod tune) -24.0 24.0) (* pd-sm (clip (mod express) 0.0 2.0))))
(def f0-hz (clip (* base-pitch (exp (* tune-semi 0.057762265046662105))) 20.0 (* 0.45 samplerate)))

;; Stretched twin partial frequencies (ratio computed at hop rate -> ultra-fast audio rate!)
(def freqs-a (* f0-hz target-k-a))
(def freqs-b (* f0-hz target-k-b))
(def nyq-roll (clip (/ (- (* 0.46 samplerate) freqs-a) (* 0.04 samplerate)) 0.0 1.0))
(def amp-nyq (* ha-sm nyq-roll))

;; Twin detuned partial banks with golden-ratio dispersed initial phases
(def ph-a (+ (stateful-phasor freqs-a) PHASE-DISP-A))
(def ph-b (+ (stateful-phasor freqs-b) PHASE-DISP-B))

(def sigs-a (* amp-nyq (sin (* twopi ph-a))))
(def sigs-b (* amp-nyq (sin (* twopi ph-b))))

;; Stereo body dispersion: mono-compatible at body=0, lush true stereo unison + partial spread at body>0
(def b-amt (clip (mod body) 0.0 1.0))
(def pan-l (+ 0.5 (* -0.42 b-amt HARM-PAN)))
(def pan-r (+ 0.5 (* 0.42 b-amt HARM-PAN)))
(def sum-a-l (sum (* sigs-a pan-l)))
(def sum-a-r (sum (* sigs-a pan-r)))
(def sum-b-l (sum (* sigs-b pan-l)))
(def sum-b-r (sum (* sigs-b pan-r)))
(def uni-bias (* 0.22 b-amt))
(def harm-l (* 1.41421356 (+ (* (+ 0.5 uni-bias) sum-a-l) (* (- 0.5 uni-bias) sum-b-l))))
(def harm-r (* 1.41421356 (+ (* (- 0.5 uni-bias) sum-a-r) (* (+ 0.5 uni-bias) sum-b-r))))

;; ---- 16-Band Independent-Source PRE-FILTER Constant-Q RBJ Filtered Noise Bank (Q=1.3) ----
;; 16 independent unit-variance white channels eliminate 40.5 dB comb-filter phasing;
;; envelopes modulate excitation BEFORE the 4th-order bandpass filters (zero post-filter AM splatter!).
(def band-fc (tensor @shape [1 16] @data [
  100 141.368126 199.84947 282.52345 399.398106 564.621617 798.194998 1128.39331
  1595.18847 2255.08805 3187.97571 4506.78151 6371.15255 9006.77896 12732.7146 18000]))
(def band-w0 (/ (* twopi band-fc) samplerate))
(def band-alpha (/ (sin band-w0) 2.6))
(def band-b0 (/ band-alpha (+ 1.0 band-alpha)))
(def band-a1 (/ (* -2.0 (cos band-w0)) (+ 1.0 band-alpha)))
(def band-a2 (/ (- 1.0 band-alpha) (+ 1.0 band-alpha)))
(def band-norm (gswitch (lt samplerate 46050)
  (tensor @shape [1 16] @data [19.105194 16.069021 13.515776 11.368928 9.564260 8.048009 6.775347 5.709200 4.819365 4.081945 3.479152 2.999745 2.641153 2.418125 2.405293 3.134936])
  (gswitch (lt samplerate 68100)
    (tensor @shape [1 16] @data [19.931989 16.764340 14.100477 11.860525 9.977442 8.395057 7.066477 5.952823 5.022275 4.249426 3.614986 3.106013 2.717421 2.458065 2.378620 2.776049])
    (tensor @shape [1 16] @data [28.187522 23.707407 19.939493 16.770651 14.105784 11.864988 9.981193 8.398207 7.069120 5.955036 5.024120 4.250951 3.616227 3.106989 2.718133 2.458467]))))

(def wn16 (* 1.7320508 (reshape (noise @size 16) @shape [1 16])))
(def nz-exc (* (* wn16 (* band-norm BAND-CLEAN)) ne-sm))
(make-tensor-history nx1 @shape [1 16])
(make-tensor-history nx2 @shape [1 16])
(def wx1 (read-tensor-history nx1))
(def wx2 (read-tensor-history nx2))
(write-tensor-history nx2 wx1)
(write-tensor-history nx1 nz-exc)
(make-tensor-history s1y1 @shape [1 16])
(make-tensor-history s1y2 @shape [1 16])
(make-tensor-history s2y1 @shape [1 16])
(make-tensor-history s2y2 @shape [1 16])
(def s1-1 (read-tensor-history s1y1))
(def s1-2 (read-tensor-history s1y2))
(def s2-1 (read-tensor-history s2y1))
(def s2-2 (read-tensor-history s2y2))
(def stage1 (- (* band-b0 (- nz-exc wx2)) (+ (* band-a1 s1-1) (* band-a2 s1-2))))
(def stage2 (- (* band-b0 (- stage1 s1-2)) (+ (* band-a1 s2-1) (* band-a2 s2-2))))
(write-tensor-history s1y2 s1-1)
(write-tensor-history s1y1 stage1)
(write-tensor-history s2y2 s2-1)
(write-tensor-history s2y1 stage2)
(def noise-bands stage2)

(def b-pan-l (+ 0.5 (* -0.44 b-amt BAND-PAN)))
(def b-pan-r (+ 0.5 (* 0.44 b-amt BAND-PAN)))
(def n-gain (clip (mod air) 0.0 3.0))
(def noise-l (* n-gain 1.41421356 (sum (* noise-bands b-pan-l))))
(def noise-r (* n-gain 1.41421356 (sum (* noise-bands b-pan-r))))

;; ---- Acoustic Presence / Fairlight Grit + Gate/Release Envelope ----
(def pre-l (+ harm-l noise-l))
(def pre-r (+ harm-r noise-r))
(def grit-amt (* 0.22 gr-sm))
(def shaped-l (+ pre-l (* grit-amt (- (tanh (* pre-l 2.6)) pre-l))))
(def shaped-r (+ pre-r (* grit-amt (- (tanh (* pre-r 2.6)) pre-r))))

(make-history env-h)
(def gate-on (gt gate 0.5))
(def atk-c (- 1.0 (exp (/ -1.0 (* 0.0012 samplerate)))))
(def rel-c (- 1.0 (exp (/ -1.0 (* (clip release 0.03 3.0) samplerate)))))
(def env-prev (read-history env-h))
(def env (gswitch gate-on (+ env-prev (* atk-c (- 1.0 env-prev))) (* env-prev (- 1.0 rel-c))))
(write-history env-h env)

(def out-gain (* env (clip (mod level) 0.0 1.5)))
(def raw-l (* shaped-l out-gain))
(def raw-r (* shaped-r out-gain))

;; Warm soft saturation headroom
(def left (/ (tanh (* raw-l 0.88)) 0.88))
(def right (/ (tanh (* raw-r 0.88)) 0.88))

(def p-grain-phase (probe (gswitch (gt env 0.001) target-grain-phase -1.0) @id "grain_phase" @name "Grain Phase"))
(def probe-keep (* 0.0 (+ p-sink p-spread p-fill p-grain-phase)))

(out (+ left probe-keep) 1 @name left)
(out (+ right probe-keep) 2 @name right)
(use-defmacro voice-amp)
(out (voice-amp env left right) 3 @name amp @amp true)
