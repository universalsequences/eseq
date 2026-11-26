;; alez.phasor.core — Scheduler-safe coupled-phase dynamics for `alez/phasor:phasor`.
;; Zero UI imports so the scheduler VM loads only pure oscillator math.

(module alez.phasor.core)

(export ph-max-oscs ph-modes ph-curves ph-num-or ph-str-or ph-clamp ph-fract ph-shape ph-map-range
        ph-default-osc ph-default-oscs ph-default-matrix ph-osc-at ph-weight-at ph-tick)

(def ph-max-oscs 8)
(def ph-tau 6.283185307179586)
(def ph-modes (list "sin" "tri" "diff" "interf" "cross"))
(def ph-curves (list "lin" "exp" "log" "inv"))

(def ph-num-or (v d) (if (number? v) v d))
(def ph-str-or (v d) (if (string? v) v d))

(def ph-clamp (v lo hi) (max lo (min hi v)))

(def ph-fract (v)
  (let ((f (- v (floor v))))
    (if (< f 0) (+ f 1) f)))

(def ph-shape (u curve)
  (let ((x (ph-clamp u 0 1)))
    (if (= curve "exp") (* x x)
      (if (= curve "log") (sqrt x)
        (if (= curve "inv") (- 1 x) x)))))

(def ph-map-range (u lo hi curve)
  (+ lo (* (- hi lo) (ph-shape u curve))))

(def ph-default-osc (i)
  (let ((rates (list 0.25 0.375 0.5 0.75 1.0 1.25 1.5 2.0)))
    (dict :route 0
          :param ""
          :rate (nth rates (mod i (len rates)))
          :offset (* i 0.125)
          :mode "interf"
          :every 1
          :lo 0
          :hi 1
          :curve "lin")))

(def ph-default-oscs ()
  (map ph-default-osc (range 0 ph-max-oscs)))

(def ph-default-matrix ()
  (map (lambda (r)
         (map (lambda (c)
                (if (= c (mod (+ r 1) 4)) 0.65
                  (if (= r (mod (+ c 1) 4)) 0.35 0.0)))
              (range 0 ph-max-oscs)))
       (range 0 ph-max-oscs)))

(def ph-osc-at (oscs i)
  (if (and oscs (< i (len oscs))) (nth oscs i) (ph-default-osc i)))

(def ph-weight-at (mat r c)
  (if (and mat (< r (len mat)))
    (let ((row (nth mat r)))
      (if (and row (< c (len row))) (nth row c) 0))
    0))

;; Scheduler-side `:tick` (runs at :16 resolution with :before-steps true).
(def ph-tick (doc)
  (let ((count (ph-clamp (round (ph-num-or (get doc :count) 4)) 1 ph-max-oscs))
        (coupling (ph-num-or (get doc :coupling) 0.35))
        (reset-bars (max 0 (round (ph-num-or (get doc :reset-bars) 0))))
        (hold-steps (max 1 (round (ph-num-or (get doc :hold-steps) 1))))
        (oscs (or (get doc :oscs) (ph-default-oscs)))
        (mat (or (get doc :matrix) (ph-default-matrix)))
        (tick (gen-tick))
        (dt 0.0625))
    (let ((need-reset (or (= tick 0)
                          (and (> reset-bars 0)
                               (= (mod tick (* reset-bars 16)) 0)))))
      (let ((phases
              (map (lambda (i)
                     (let ((osc (ph-osc-at oscs i))
                           (k (str "p" i)))
                       (if need-reset
                         (ph-fract (ph-num-or (get osc :offset) 0))
                         (state-get k (ph-fract (ph-num-or (get osc :offset) 0))))))
                   (range 0 count))))
        (for-each
          (lambda (i)
            (let ((osc (ph-osc-at oscs i))
                  (phi (nth phases i))
                  (rate (ph-num-or (get osc :rate) 0.5))
                  (mode (ph-str-or (get osc :mode) "interf"))
                  (every (max 1 (round (ph-num-or (get osc :every) 1))))
                  (route (round (ph-num-or (get osc :route) -1)))
                  (pname (ph-str-or (get osc :param) ""))
                  (lo (ph-num-or (get osc :lo) 0))
                  (hi (ph-num-or (get osc :hi) 1))
                  (curve (ph-str-or (get osc :curve) "lin")))
              (let ((pull-sum
                      (reduce
                        (lambda (acc j)
                          (if (= j i)
                            acc
                            (let ((w (ph-weight-at mat j i)))
                              (if (= w 0)
                                acc
                                (+ acc (* w (sin (* ph-tau (- (nth phases j) phi)))))))))
                        0.0 (range 0 count)))
                    (w-sum
                      (reduce
                        (lambda (acc j)
                          (if (= j i) acc (+ acc (abs (ph-weight-at mat j i)))))
                        0.0 (range 0 count)))
                    (diff-sum
                      (reduce
                        (lambda (acc j)
                          (if (= j i)
                            acc
                            (let ((w (abs (ph-weight-at mat j i))))
                              (if (= w 0)
                                acc
                                (let ((d (ph-fract (- (nth phases j) phi))))
                                  (+ acc (* w (if (> d 0.5) (- 1 d) d))))))))
                        0.0 (range 0 count))))
                (let ((raw-next (+ phi (* dt rate) (* dt coupling 0.65 pull-sum)))
                      (crossed (>= raw-next 1.0))
                      (next-phi (ph-fract raw-next))
                      (norm-interf (if (> w-sum 0.0001)
                                     (ph-clamp (+ 0.5 (* 0.5 (/ pull-sum w-sum))) 0 1)
                                     (+ 0.5 (* 0.5 (sin (* ph-tau next-phi))))))
                      (norm-diff (if (> w-sum 0.0001)
                                   (ph-clamp (* 2.0 (/ diff-sum w-sum)) 0 1)
                                   next-phi)))
                  (let ((u (if (= mode "sin")
                             (+ 0.5 (* 0.5 (sin (* ph-tau next-phi))))
                             (if (= mode "tri")
                               (if (< next-phi 0.5) (* 2 next-phi) (* 2 (- 1 next-phi)))
                               (if (= mode "diff")
                                 norm-diff
                                 norm-interf))))
                        (should-emit (if (= mode "cross")
                                       crossed
                                       (= (mod tick every) 0))))
                    (do
                      (state-set! (str "p" i) next-phi)
                      (gen-mark u (str "v" i))
                      (if (and should-emit (>= route 0) (not (= pname "")))
                        (seq-emit :track route :at :now :dur (* hold-steps 0.25)
                                  :lock true
                                  :params (list pname (ph-map-range u lo hi curve)))
                        nil)))))))
          (range 0 count))))))
