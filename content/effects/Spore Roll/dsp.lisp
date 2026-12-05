; Spore Roll — the stutter / roll of Spores' gate quadrant
; (docs/spores-spec.md §1.4, §7.2) as a transport-locked beat repeat.
;
; Every `interval` 32nd notes a repeat window opens. Its first `grid` of
; audio plays through and is recorded; for the rest of the window that slice
; repeats. The window lasts `gate` of the interval. `amount` is the quadrant
; drive and picks the interval as Spores did: off at 0, every 64 32nds (two
; bars) above 0, 24 from 0.2, 16 from 0.6, and above 0.85 a continuous roll
; of 8 32nds (a quarter note) with the gate held open.
;
; DJ Mixer's synced loop cannot do this: its loop lengths are 1/16 to 2 bars
; in powers of two (no 24-32nd cycle) and it has no interval/gate pattern.
;
; Tempo and beat come from the host through the reserved `host_bpm` and
; `host_beat` params; with the transport stopped the pattern free-runs.

(def in_l (in 1 @name left))
(def in_r (in 2 @name right))

(param amount @default 0.5 @min 0 @max 1)
(param grid @default 1 @options ["1/32" "1/16" "1/8"])
(param gate @default 0.25 @min 0.05 @max 1)
; Written by the host (reserved names): tempo, and beats mod 8 (-1 stopped).
(param host_bpm @default 120 @min 20 @max 999)
(param host_beat @default -1 @min -1 @max 8)

; Slice buffer: an 1/8 note at 60 BPM and 192 kHz.
(def kCap 96000)
(def buf (tensor @shape [96001 2]))

; ----------------------------------------------------------------------
; beat position, 0..24 (24 beats = 192 32nds holds whole 64-, 24-, 16- and
; 8-32nd cycles)
; ----------------------------------------------------------------------

(def playing (gte host_beat 0))
(make-history h_was_playing)
(def start (and playing (not (read-history h_was_playing))))
(write-history h_was_playing playing)

(def bpm (clip host_bpm 20 999))
(def beat_inc (/ bpm (* 60 samplerate)))
(make-history h_host_prev)
(def host_changed (and playing (not (eq host_beat (read-history h_host_prev)))))
(write-history h_host_prev host_beat)
(make-history h_anchor)
(make-history h_count)
(def count_next (+ (read-history h_count) 1))
(def free_pos (+ (read-history h_anchor) (* count_next beat_inc)))
(def locked_pos (+ host_beat (* 8 (round (/ (- free_pos host_beat) 8)))))
(def resync (or start host_changed (gte count_next 1048576)))
(def beat (wrap (gswitch start host_beat (gswitch host_changed locked_pos free_pos)) 0 24))
(write-history h_anchor (gswitch resync beat (read-history h_anchor)))
(write-history h_count (gswitch resync 0 count_next))

; ----------------------------------------------------------------------
; repeat window
; ----------------------------------------------------------------------

(def amt (clip amount 0 1))
(def active (gt amt 0))
(def rolling (gt amt 0.85))
(def interval (gswitch rolling 8 (gswitch (gte amt 0.6) 16 (gswitch (gte amt 0.2) 24 64))))
(def gate_frac (gswitch rolling 1 (clip gate 0.05 1)))

(def pos32 (* beat 8))
(def in_cycle (- pos32 (* interval (floor (/ pos32 interval)))))
(def windowed (and active (lt in_cycle (* gate_frac interval))))

; Samples since the window opened: restarts when the cycle wraps.
(make-history h_cycle_prev)
(def wrapped (lt in_cycle (read-history h_cycle_prev)))
(write-history h_cycle_prev in_cycle)
(make-history h_s)
(def s (gswitch wrapped 0 (+ (read-history h_s) 1)))
(write-history h_s s)

(def grid_32 (gswitch (lt grid 0.5) 1 (gswitch (lt grid 1.5) 2 4)))
(def grid_len (clip (floor (* grid_32 (/ (* 60 samplerate) (* bpm 8)))) 64 kCap))
(def recording (lt s grid_len))
(def k (- s (* grid_len (floor (/ s grid_len)))))
(def rec (seq (poke buf (gswitch recording s kCap) 0 in_l)
              (poke buf (gswitch recording s kCap) 1 in_r)
              0))
; 1.5 ms fades at both ends of every repeat.
(def fade (* 0.0015 samplerate))
(def env (clip (min (/ (+ k 1) fade) (/ (- grid_len k) fade)) 0 1))
(def rep_l (* env (peek buf (+ k rec) 0)))
(def rep_r (* env (peek buf (+ k rec) 1)))

; Switch dry -> repeats once the slice is recorded; ~1 ms smoothing.
(def wet_target (gswitch (and windowed (not recording)) 1 0))
(def xc (exp (/ -1 (* 0.001 samplerate))))
(make-history h_wet)
(def wet (+ (* (- 1 xc) wet_target) (* xc (read-history h_wet))))
(write-history h_wet wet)

(out (mix in_l rep_l wet) 1 @name left)
(out (mix in_r rep_r wet) 2 @name right)
