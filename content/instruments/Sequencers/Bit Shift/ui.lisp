;; Custom UI for Bit Shift Sequencer Device (`defsequencer-ui`).
;; Plots the live generated notes via the `:sequencer-notes` `defwidget` array
;; feed above a tight 3x2 bit-math parameter bank.

(defwidget bit-shift-notes-viz
  :width 17.8 :height 2.35
  :state ((notes :floats 192))
  :shader
  (let ((u (+ 0.5 (* 0.5 (/ x (max width 0.001)))))
        (v (- 0.5 (* 0.5 (/ y (max height 0.001)))))
        (count (floor (/ (size notes) 4.0)))
        (bounds
          (if (> count 0.5)
            (let ((lo (sdf/fold (i count 48) (acc 127.0)
                        (min acc (notes (+ (* i 4.0) 2.0)))))
                  (hi (sdf/fold (i count 48) (acc 0.0)
                        (max acc (notes (+ (* i 4.0) 2.0)))))
                  (p0 (- lo 3.0))
                  (p1 (+ hi 3.0))
                  (span (max (- p1 p0) 24.0))
                  (mid (* 0.5 (+ p0 p1))))
              (vec2 (clamp (- mid (* 0.5 span)) 0.0 103.0) span))
            (vec2 48.0 36.0)))
        (min_p bounds.x)
        (span bounds.y)
        (bg (rgba 0.055 0.062 0.078 1.0))
        (tgrid (max (smoothstep 0.007 0.0 (abs (- u 0.25)))
                    (max (smoothstep 0.007 0.0 (abs (- u 0.50)))
                         (smoothstep 0.007 0.0 (abs (- u 0.75))))))
        (midi_at_v (+ min_p (* v span)))
        (oct_dist (abs (- (mod (+ midi_at_v 6.0) 12.0) 6.0)))
        (oct_line (smoothstep 0.35 0.0 oct_dist))
        (base0 (mix bg (rgba 0.18 0.21 0.27 1.0) (* tgrid 0.35)))
        (base1 (mix base0 (rgba 0.28 0.34 0.44 1.0) (* oct_line 0.40)))
        (note_h (clamp (/ 1.45 span) 0.045 0.095))
        (accum
          (sdf/fold (i count 48) (col base1)
            (let ((idx (* i 4.0))
                  (age (notes idx))
                  (dur (notes (+ idx 1.0)))
                  (midi (notes (+ idx 2.0)))
                  (vel (notes (+ idx 3.0)))
                  (x0 (- 1.0 age))
                  (x1 (- 1.0 (max 0.0 (- age dur))))
                  (w (max (- x1 x0) 0.022))
                  (cx (+ x0 (* 0.5 w)))
                  (cy (clamp (/ (- midi min_p) span) 0.04 0.96))
                  (dx (- (abs (- u cx)) (* 0.5 w)))
                  (dy (- (abs (- v cy)) (* 0.5 note_h)))
                  (inside (* (smoothstep 0.004 -0.002 dx)
                             (smoothstep 0.012 -0.004 dy)))
                  (head (* (smoothstep 0.009 0.0 (abs (- u x0)))
                           (smoothstep 0.012 -0.004 dy)))
                  (recency (clamp (- 1.0 (/ age 0.085)) 0.0 1.0))
                  (fade (clamp (- 1.0 (* age age age 0.55)) 0.35 1.0))
                  (intensity (+ 0.45 (* 0.55 (clamp vel 0.0 1.0))))
                  (cool (rgba 0.24 0.84 0.62 1.0))
                  (warm (rgba 1.0 0.72 0.22 1.0))
                  (tint (mix cool warm recency))
                  (lit (rgba (min 1.0 (* tint.r intensity))
                             (min 1.0 (* tint.g intensity))
                             (min 1.0 (* tint.b intensity))
                             1.0))
                  (with_bar (mix col lit (* inside fade 0.94)))
                  (with_head (mix with_bar (rgba 1.0 0.96 0.80 1.0) (* head fade 0.55))))
              with_head)))
        (fresh_pulse (if (> count 0.5) (clamp (- 1.0 (/ (notes 0) 0.06)) 0.0 1.0) 0.0))
        (edge (smoothstep 0.012 0.0 (abs (- u 0.992))))
        (edge_col (mix (rgba 0.38 0.44 0.54 1.0) (rgba 1.0 0.76 0.28 1.0) fresh_pulse))
        (final_col (mix accum edge_col (* edge (+ 0.30 (* 0.60 fresh_pulse))))))
    final_col))

(defsequencer-ui
  (box :height 9.9 :padding 0.24 :h-align :center :v-align :start
    (v-stack :gap 0.22 :align :center
      (box :width 17.8 :height 2.35 :corner-radius 5 :padding 0
           :border-width 1 :border-color :mixer-strip-border
        (bit-shift-notes-viz
          :notes (eseq.effects.sequencer-panel/seq-ui-notes-feed 4.0)))
      (v-stack :gap 0.14 :align :center
        (h-stack :gap 0.28 :align :center
          (eseq.effects.sequencer-panel/seq-ui-param-control "div" 5.75 3.25 1.60)
          (eseq.effects.sequencer-panel/seq-ui-param-control "seed" 5.75 3.25 1.60)
          (eseq.effects.sequencer-panel/seq-ui-param-control "xor_mask" 5.75 3.25 1.60))
        (h-stack :gap 0.28 :align :center
          (eseq.effects.sequencer-panel/seq-ui-param-control "gate_mask" 5.75 3.25 1.60)
          (eseq.effects.sequencer-panel/seq-ui-param-control "range" 5.75 3.25 1.60)
          (eseq.effects.sequencer-panel/seq-ui-param-control "accent" 5.75 3.25 1.60))))))
