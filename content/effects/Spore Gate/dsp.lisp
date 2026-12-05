; Spore Gate — the tempo-synced trance gate of Spores' gate quadrant
; (docs/spores-spec.md §1.4, §7.2). A square gain pattern locked to the
; transport: open for the first `duty` of every step, down by `depth` for
; the rest, with the edges smoothed.
;
; `amount` is the quadrant drive. It scales the depth and, with rate on
; auto, picks the step the way Spores' display read it: 1/4 below 0.7,
; triplet 1/8 below 0.95, else 1/16. At amount 0 the gate is open.
;
; Tempo and beat come from the host through the reserved `host_bpm` and
; `host_beat` params. The beat position re-locks to the transport at every
; block, free-runs while the transport is stopped, and restarts at the
; transport's position when it starts.

(def in_l (in 1 @name left))
(def in_r (in 2 @name right))

(param amount @default 1 @min 0 @max 1)
(param rate @default 0 @options ["auto" "1/4" "1/8T" "1/16"])
(param depth @default 1 @min 0 @max 1)
(param duty @default 0.5 @min 0.05 @max 0.95)
(param smoothing @default 3 @min 0.5 @max 30 @unit ms)
; Written by the host (reserved names): tempo, and beats mod 8 (-1 stopped).
(param host_bpm @default 120 @min 20 @max 999)
(param host_beat @default -1 @min -1 @max 8)

; ----------------------------------------------------------------------
; beat position, 0..24 (24 beats holds whole 1/4, 1/8T and 1/16 cycles)
; ----------------------------------------------------------------------

(def playing (gte host_beat 0))
(make-history h_was_playing)
(def start (and playing (not (read-history h_was_playing))))
(write-history h_was_playing playing)

; Between host writes the position is anchor + n * increment (no float
; accumulation); a new host value re-anchors to the nearest matching beat
; (host beats are mod 8).
(def beat_inc (/ (max host_bpm 1) (* 60 samplerate)))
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
; gate
; ----------------------------------------------------------------------

(def amt (clip amount 0 1))
(def auto_step (gswitch (lt amt 0.7) 1 (gswitch (lt amt 0.95) 0.3333333333 0.25)))
(def sel (round rate))
(def step (gswitch (eq sel 1) 1 (gswitch (eq sel 2) 0.3333333333 (gswitch (eq sel 3) 0.25 auto_step))))
(def phase (wrap (/ beat step) 0 1))
(def open (lt phase (clip duty 0.05 0.95)))
(def target (gswitch open 1 (- 1 (* (clip depth 0 1) amt))))

(def smooth_c (exp (/ -1 (* (max smoothing 0.1) (/ samplerate 1000)))))
(make-history h_gain)
(def gain (+ (* (- 1 smooth_c) target) (* smooth_c (read-history h_gain))))
(write-history h_gain gain)

(out (* in_l gain) 1 @name left)
(out (* in_r gain) 2 @name right)
