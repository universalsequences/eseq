; ======================================================================
; drum kit shell: the parts of plaits/dsp/voice.cc a drum model uses (block
; clock, trigger, note, accent, output gain). The drum models carry their own
; envelopes and bypass the low-pass gate, as on the module.
; ======================================================================

(defmacro db-amp (db)
  (exp (* 0.1151292546 db)))

; ---- block clock (kBlockSize = 12) ----
(make-history h_bp)
(def bphase (read-history h_bp))
(write-history h_bp (% (+ bphase 1) 12))
(def bstart (eq bphase 0))

(def didx (pl-hold (clip (round drum) 0 2) bstart))

; ---- trigger: the note's gate, plus retrigger pulses, sampled per block ----
(def gate_hi (gt gate 0.5))
(make-history h_pending)
(def pending (max (read-history h_pending) (gt trigger 0.5)))
(write-history h_pending (gswitch bstart 0 pending))
(make-history h_prev_gate)
(def g_prev (pl-hold (read-history h_prev_gate) bstart))
(write-history h_prev_gate (gswitch bstart gate_hi (read-history h_prev_gate)))
(def rise (pl-hold (max pending (* gate_hi (- 1 g_prev))) bstart))

; ---- note: the host's C4 plays each drum at its own home pitch ----
(def midi (+ 69 (* 17.312340491 (log (/ (max pitch 1) 440))) (mod tune)))
(def home (selector (+ didx 1) @HOME@))
(def p_note (pl-hold (clip (+ (- midi 60) home) -119 120) bstart))

; ---- accent: Voice's level compression of the note velocity ----
(def vel (clip velocity 0 1))
(def accent (pl-hold (clip (/ (* 1.3 vel) (+ 0.3 vel)) 0 1) bstart))

(def p_tone (pl-hold (clip (mod tone) 0 1) bstart))
(def p_decay (pl-hold (clip (mod decay) 0 1) bstart))
(def p_character (pl-hold (clip (mod character) 0 1) bstart))
(def f0 (pl-note-to-freq p_note))
(def trig (* bstart rise))

; ---- drums (only the selected one runs) ----
@DRUMS@

; ---- output: the module's engine gain 0.8 and DAC scale ----
(def drum_out (clip (* (+ o_bd o_sd o_hh) 0.8 -0.99996948) -1 1))
(def out_level (pl-interp (db-amp (clip (mod level_db) -60 12)) bstart bphase 0))
(def voice_left (* drum_out out_level))
(def voice_right voice_left)
(out voice_left 1 @name left)
(out voice_right 2 @name right)
(use-defmacro voice-amp)
(out (voice-amp 0 voice_left voice_right) 3 @name amp @amp true)
