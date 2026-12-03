;; alez.wake.core — Scheduler-safe reactive echo/shadow logic for `alez/wake:wake`.
;; Zero UI imports so the scheduler VM loads only pure feature extraction & lock math.

(module alez.wake.core)

(export wk-max-lanes wk-extracts wk-curves wk-num-or wk-str-or wk-clamp wk-fold01 wk-shape wk-map-range
        wk-default-lane wk-default-lanes wk-lane-at wk-tick)

(def wk-max-lanes 8)
(def wk-extracts (list "env" "vel" "pitch" "density" "fold"))
(def wk-curves (list "lin" "exp" "log" "inv"))

(def wk-num-or (v d) (if (number? v) v d))
(def wk-str-or (v d) (if (string? v) v d))

(def wk-clamp (v lo hi) (max lo (min hi v)))

(def wk-fold01 (v)
  (let ((t (- v (* 2 (floor (/ v 2))))))
    (let ((u (if (< t 0) (+ t 2) t)))
      (if (> u 1) (- 2 u) u))))

(def wk-shape (u curve)
  (let ((x (wk-clamp u 0 1)))
    (if (= curve "exp") (* x x)
      (if (= curve "log") (sqrt x)
        (if (= curve "inv") (- 1 x) x)))))

(def wk-map-range (u lo hi curve)
  (+ lo (* (- hi lo) (wk-shape u curve))))

(def wk-default-lane (i)
  (let ((extracts (list "env" "pitch" "density" "fold" "vel" "env" "pitch" "density"))
        (delays (list 2 3 0 1 4 2 5 1)))
    (dict :src 0
          :dst 0
          :param ""
          :extract (nth extracts (mod i (len extracts)))
          :delay (nth delays (mod i (len delays)))
          :slew 0.25
          :decay 0.80
          :hold 2
          :lo 0
          :hi 1
          :curve "lin")))

(def wk-default-lanes ()
  (map wk-default-lane (range 0 wk-max-lanes)))

(def wk-lane-at (lanes i)
  (if (and lanes (< i (len lanes))) (nth lanes i) (wk-default-lane i)))

(def wk-latest-before (evs cutoff)
  (reduce
    (lambda (best ev)
      (if (<= (get ev :beat) cutoff) ev best))
    nil evs))

(def wk-count-window (evs cutoff window)
  (reduce
    (lambda (acc ev)
      (let ((b (get ev :beat)))
        (if (and (> b (- cutoff window)) (<= b cutoff)) (+ acc 1) acc)))
    0 evs))

;; Scheduler `:tick` (16th grid, runs after steps/graphs so `gen-track-events` sees all hits).
(def wk-tick (doc)
  (let ((count (wk-clamp (round (wk-num-or (get doc :count) 4)) 1 wk-max-lanes))
        (lanes (or (get doc :lanes) (wk-default-lanes)))
        (beat (gen-beat)))
    (for-each
      (lambda (i)
        (let ((lane (wk-lane-at lanes i))
              (src (round (wk-num-or (get lane :src) -1)))
              (dst (round (wk-num-or (get lane :dst) -1)))
              (pname (wk-str-or (get lane :param) ""))
              (extract (wk-str-or (get lane :extract) "env"))
              (delay-steps (max 0 (round (wk-num-or (get lane :delay) 2))))
              (slew (wk-clamp (wk-num-or (get lane :slew) 0.25) 0 0.96))
              (decay (wk-clamp (wk-num-or (get lane :decay) 0.80) 0.1 0.99))
              (hold-steps (max 1 (round (wk-num-or (get lane :hold) 2))))
              (lo (wk-num-or (get lane :lo) 0))
              (hi (wk-num-or (get lane :hi) 1))
              (curve (wk-str-or (get lane :curve) "lin")))
          (if (>= src 0)
            (let ((evs (gen-track-events src))
                  (cutoff (+ (- beat (* delay-steps 0.25)) 0.001))
                  (last-b-key (str "b" i))
                  (val-key (str "v" i))
                  (fold-key (str "f" i)))
              (let ((prev-b (state-get last-b-key -999))
                    (prev-v (state-get val-key 0.0))
                    (ev (wk-latest-before evs cutoff)))
                (let ((fresh (and ev (> (get ev :beat) (+ prev-b 0.0001)))))
                  (let ((target-v
                          (if (= extract "density")
                            (wk-clamp (/ (wk-count-window evs cutoff 4.0) 8.0) 0 1)
                            (if (= extract "env")
                              (if fresh (wk-clamp (get ev :vel) 0.25 1.0) (* prev-v decay))
                              (if (= extract "fold")
                                (if fresh
                                  (let ((nf (wk-fold01 (+ (state-get fold-key 0.15) 0.29))))
                                    (do (state-set! fold-key nf) nf))
                                  prev-v)
                                (if (= extract "pitch")
                                  (if fresh
                                    (wk-clamp (/ (+ (get ev :note) 24.0) 48.0) 0 1)
                                    prev-v)
                                  (if fresh (wk-clamp (get ev :vel) 0 1) prev-v)))))))
                    (let ((next-v (+ (* prev-v slew) (* target-v (- 1.0 slew))))
                          (changed (or fresh (> (abs (- next-v prev-v)) 0.004))))
                      (do
                        (if fresh (state-set! last-b-key (get ev :beat)) nil)
                        (state-set! val-key next-v)
                        (gen-mark next-v (str "m" i))
                        (if (and changed (>= dst 0) (not (= pname "")))
                          (seq-emit :track dst :at :now :dur (* hold-steps 0.25)
                                    :lock :sustain
                                    :params (list pname (wk-map-range next-v lo hi curve)))
                          nil)))))))
            nil)))
      (range 0 count))))
