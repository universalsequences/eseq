;; alez.cells.core — Scheduler-safe excitable cellular ring for `alez/cells:cells`.
;; Zero UI imports so the scheduler VM loads only pure cellular dynamics.

(module alez.cells.core)

(export cl-max-cells cl-modes cl-curves cl-num-or cl-str-or cl-clamp cl-shape cl-map-range
        cl-default-cell cl-default-cells cl-cell-at cl-tick)

(def cl-max-cells 16)
(def cl-modes (list "heat" "fire" "refrac"))
(def cl-curves (list "lin" "exp" "log" "inv"))

(def cl-num-or (v d) (if (number? v) v d))
(def cl-str-or (v d) (if (string? v) v d))

(def cl-clamp (v lo hi) (max lo (min hi v)))

(def cl-shape (u curve)
  (let ((x (cl-clamp u 0 1)))
    (if (= curve "exp") (* x x)
      (if (= curve "log") (sqrt x)
        (if (= curve "inv") (- 1 x) x)))))

(def cl-map-range (u lo hi curve)
  (+ lo (* (- hi lo) (cl-shape u curve))))

(def cl-default-cell (i)
  (dict :route 0 :param "" :mode "heat" :lo 0 :hi 1 :curve "lin" :seed -1))

(def cl-default-cells ()
  (map cl-default-cell (range 0 cl-max-cells)))

(def cl-cell-at (cells i)
  (if (and cells (< i (len cells))) (nth cells i) (cl-default-cell i)))

(def cl-latest-at (evs cutoff)
  (reduce
    (lambda (best ev)
      (if (<= (get ev :beat) cutoff) ev best))
    nil evs))

;; Scheduler `:tick` (16th grid, `:before-steps true`).
(def cl-tick (doc)
  (let ((count (cl-clamp (round (cl-num-or (get doc :count) 8)) 4 cl-max-cells))
        (spread (cl-clamp (cl-num-or (get doc :spread) 0.58) 0 1.5))
        (asym (cl-clamp (cl-num-or (get doc :asym) 0.25) -1 1))
        (threshold (cl-clamp (cl-num-or (get doc :threshold) 0.42) 0.05 2))
        (cool (cl-clamp (cl-num-or (get doc :cool) 0.78) 0.05 0.99))
        (recover (cl-clamp (cl-num-or (get doc :recover) 0.72) 0.05 0.99))
        (every (max 1 (round (cl-num-or (get doc :every) 1))))
        (auto-bars (max 0 (round (cl-num-or (get doc :auto-bars) 2))))
        (hold-steps (max 1 (round (cl-num-or (get doc :hold-steps) 1))))
        (poke-seq (cl-num-or (get doc :poke-seq) 0))
        (poke-cell (round (cl-num-or (get doc :poke-cell) -1)))
        (cells (or (get doc :cells) (cl-default-cells)))
        (tick (gen-tick))
        (beat (gen-beat)))
    (if (= (mod tick every) 0)
      (let ((last-poke (state-get "poke-seq" -1))
            (new-poke (and (> poke-seq last-poke) (>= poke-cell 0) (< poke-cell count)))
            (auto-spark (and (> auto-bars 0)
                             (or (= tick 0) (= (mod tick (* auto-bars 16)) 0))))
            (cutoff (+ beat 0.001)))
        (do
          (if new-poke (state-set! "poke-seq" poke-seq) nil)
          (let ((heats (map (lambda (i) (state-get (str "h" i) 0.0)) (range 0 count)))
                (refracs (map (lambda (i) (state-get (str "r" i) 0.0)) (range 0 count)))
                (seed-sparks
                  (map (lambda (i)
                         (let ((cell (cl-cell-at cells i)))
                           (let ((seed-track (round (cl-num-or (get cell :seed) -1))))
                             (if (< seed-track 0)
                               false
                               (let ((sb-key (str "sb" i))
                                     (last-sb (state-get (str "sb" i) -999))
                                     (ev (cl-latest-at (gen-track-events seed-track) cutoff)))
                                 (if (and ev (> (get ev :beat) (+ last-sb 0.0001)))
                                   (do (state-set! sb-key (get ev :beat)) true)
                                   false))))))
                       (range 0 count)))
                (w-left (* spread (+ 0.5 (* 0.5 asym))))
                (w-right (* spread (- 0.5 (* 0.5 asym)))))
            (let ((next-states
                    (map (lambda (i)
                           (let ((h (nth heats i))
                                 (r (nth refracs i))
                                 (hl (nth heats (mod (- (+ i count) 1) count)))
                                 (hr (nth heats (mod (+ i 1) count))))
                             (let ((poked (or (and new-poke (= i poke-cell))
                                              (and (= i 0) auto-spark)
                                              (nth seed-sparks i)))
                                   (incoming (+ (* w-left hl) (* w-right hr))))
                               (if poked
                                 (list 1.0 1.0 1.0)
                                 (let ((drive (* (+ (* h cool) incoming) (max 0 (- 1 r)))))
                                   (if (>= drive threshold)
                                     (list 1.0 1.0 1.0)
                                     (list (cl-clamp (+ (* h cool) (* 0.35 incoming)) 0 1)
                                           (cl-clamp (* r recover) 0 1)
                                           0.0)))))))
                         (range 0 count))))
              (for-each
                (lambda (i)
                  (let ((st (nth next-states i))
                        (nh (nth st 0))
                        (nr (nth st 1))
                        (fired (nth st 2))
                        (cell (cl-cell-at cells i)))
                    (let ((route (round (cl-num-or (get cell :route) -1)))
                          (pname (cl-str-or (get cell :param) ""))
                          (mode (cl-str-or (get cell :mode) "heat"))
                          (lo (cl-num-or (get cell :lo) 0))
                          (hi (cl-num-or (get cell :hi) 1))
                          (curve (cl-str-or (get cell :curve) "lin")))
                      (let ((u (if (= mode "refrac") nr nh))
                            (should-emit (if (= mode "fire") (> fired 0.5) true)))
                        (do
                          (state-set! (str "h" i) nh)
                          (state-set! (str "r" i) nr)
                          (gen-mark nh (str "h" i))
                          (if (and should-emit (>= route 0) (not (= pname "")))
                            (seq-emit :track route :at :now :dur (* hold-steps 0.25)
                                      :lock true
                                      :params (list pname (cl-map-range u lo hi curve)))
                            nil))))))
                (range 0 count))))))
      nil)))
