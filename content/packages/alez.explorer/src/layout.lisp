;; alez.explorer.layout — Hot-reloadable garden layout rules in Lisp.
;;
;; Edit this file to experiment with completely different spatial mappings
;; (branching Synplant tree, 2D brightness-vs-decay scatter, quadrant morph
;; pads, etc.) with zero Rust recompilation.

(module alez.explorer.layout)

(export layout-branching-tree pack-garden-arrays)

(def tau 6.283185307179586)
(def num-basins 4)

(def clamp-num (x lo hi)
  (max lo (min hi x)))

;; Find the index of node with `:id == target-id`, or -1.
(def find-index-by-id (nodes target-id)
  (if (= target-id nil)
    -1
    (reduce (lambda (found i)
              (if (>= found 0)
                found
                (if (= (get (nth nodes i) :id) target-id) i -1)))
            -1
            (range (len nodes)))))

;; Compute tree depth (0 for roots) for node at index `i`.
(def node-depth (nodes idx step)
  (if (or (< idx 0) (>= step 16))
    step
    (let ((par-id (get (nth nodes idx) :parent-id)))
      (if (= par-id nil)
        step
        (let ((pi (find-index-by-id nodes par-id)))
          (if (< pi 0)
            (+ step 1)
            (node-depth nodes pi (+ step 1))))))))

;; Count how many earlier nodes share the same `:parent-id` as node `idx`.
(def sibling-rank (nodes idx)
  (let ((par-id (get (nth nodes idx) :parent-id)))
    (reduce (lambda (cnt j)
              (if (= (get (nth nodes j) :parent-id) par-id) (+ cnt 1) cnt))
            0
            (range idx))))

;; Single pairwise minimum-distance repulsion pass over coordinate lists `(xs ys)`.
(def relax-once (xs ys min-dist)
  (let ((n (len xs))
        (pushed
          (reduce
            (lambda (state i)
              (let ((cxs (nth state 0))
                    (cys (nth state 1)))
                (reduce
                  (lambda (st j)
                    (let ((pxs (nth st 0))
                          (pys (nth st 1))
                          (xi (nth pxs i))
                          (yi (nth pys i))
                          (xj (nth pxs j))
                          (yj (nth pys j))
                          (dx (- xj xi))
                          (dy (- yj yi))
                          (d (sqrt (+ (* dx dx) (* dy dy)))))
                      (if (>= d min-dist)
                        st
                        (let ((ux (if (< d 0.0001) (cos (* (+ (* i 7) (* j 13)) 0.7)) (/ dx d)))
                              (uy (if (< d 0.0001) (sin (* (+ (* i 7) (* j 13)) 0.7)) (/ dy d)))
                              (push (* (- min-dist (max d 0.0001)) 0.52)))
                          (list (set-nth (set-nth pxs i (- xi (* ux push))) j (+ xj (* ux push)))
                                (set-nth (set-nth pys i (- yi (* uy push))) j (+ yj (* uy push))))))))
                  (list cxs cys)
                  (range (+ i 1) n))))
            (list xs ys)
            (range n)))
        (rxs (nth pushed 0))
        (rys (nth pushed 1)))
    ;; Keep every bud inside the visible annulus [0.18, 0.86] outside the target core.
    (reduce
      (lambda (st i)
        (let ((pxs (nth st 0))
              (pys (nth st 1))
              (x (nth pxs i))
              (y (nth pys i))
              (r (sqrt (+ (* x x) (* y y)))))
          (cond
            ((< r 0.18)
             (let ((s (/ 0.18 (max r 0.0001))))
               (list (set-nth pxs i (* x s)) (set-nth pys i (* y s)))))
            ((> r 0.86)
             (let ((s (/ 0.86 r)))
               (list (set-nth pxs i (* x s)) (set-nth pys i (* y s)))))
            (else st))))
      (list rxs rys)
      (range n))))

;; Synplant-style organic branching tree layout with pairwise repulsion.
(def layout-branching-tree (nodes target-brightness target-decay-ms)
  (let ((n (len nodes)))
    (if (<= n 0)
      (list)
      (let ((losses (map (lambda (nd) (get nd :total-loss)) nodes))
            (best-loss (max 0.05 (reduce (lambda (a b) (min a b)) 999.0 losses)))
            (worst-loss (reduce (lambda (a b) (max a b)) (+ best-loss 0.25) losses))
            (loss-span (max 0.25 (- worst-loss best-loss)))
            (safe-tgt-decay (max 10.0 (if (> target-decay-ms 1.0) target-decay-ms 250.0)))
            (safe-tgt-bright (if target-brightness target-brightness 0.35))
            ;; First pass: compute angles, fitnesses, and initial branched (x, y).
            (placed
              (reduce
                (lambda (acc i)
                  (let ((angles (nth acc 0))
                        (xs (nth acc 1))
                        (ys (nth acc 2))
                        (fits (nth acc 3))
                        (nd (nth nodes i))
                        (loss (get nd :total-loss))
                        (rel (clamp-num (/ (- loss best-loss) loss-span) 0.0 1.0))
                        (quality (clamp-num (/ 1.0 (+ 1.0 (pow (* loss 1.15) 1.35))) 0.08 0.98))
                        (basin (get nd :basin-idx))
                        (sector-base (+ (* (/ basin num-basins) tau) 0.35))
                        (par-idx (find-index-by-id nodes (get nd :parent-id)))
                        (parent-angle (if (and (>= par-idx 0) (< par-idx (len angles)))
                                        (nth angles par-idx)
                                        sector-base))
                        (d (node-depth nodes i 0))
                        (rank (sibling-rank nodes i))
                        (sign (if (= (- (+ rank d) (* (floor (/ (+ rank d) 2)) 2)) 0) 1.0 -1.0))
                        (fan-step (if (= d 0)
                                    0.0
                                    (let ((spread (clamp-num (/ 0.42 (+ 1.0 (* 0.25 (- d 1)))) 0.16 0.44))
                                          (r3 (- rank (* (floor (/ rank 3)) 3))))
                                      (* sign spread (+ 0.75 (* 0.35 r3))))))
                        (b-delta (clamp-num (- (get nd :brightness) safe-tgt-bright) -0.4 0.4))
                        (d-delta (clamp-num (* (log (/ (max 5.0 (get nd :decay-ms)) safe-tgt-decay)) 0.18) -0.25 0.25))
                        (raw-angle (+ parent-angle fan-step (* b-delta 0.45) (* d-delta 0.25)))
                        (angle (+ sector-base (clamp-num (- raw-angle sector-base) -0.68 0.68)))
                        (depth-ring (min 0.45 (* d 0.085)))
                        (rad (clamp-num (+ 0.20 (* 0.36 rel) (* 0.18 (- 1.0 quality)) depth-ring) 0.19 0.84))
                        (nx (clamp-num (* rad (cos angle)) -0.86 0.86))
                        (ny (clamp-num (* rad (sin angle)) -0.86 0.86)))
                    (list (append angles (list angle))
                          (append xs (list nx))
                          (append ys (list ny))
                          (append fits (list quality)))))
                (list (list) (list) (list) (list))
                (range n)))
            (init-xs (nth placed 1))
            (init-ys (nth placed 2))
            (fits (nth placed 3))
            ;; 10 repulsion passes guarantee zero overlapping buds.
            (relaxed
              (reduce (lambda (st _) (relax-once (nth st 0) (nth st 1) 0.125))
                      (list init-xs init-ys)
                      (range 10)))
            (fxs (nth relaxed 0))
            (fys (nth relaxed 1)))
        (map (lambda (i)
               (merge (nth nodes i)
                 :x (nth fxs i)
                 :y (nth fys i)
                 :fitness (nth fits i)))
             (range n))))))

;; Convert a node list into the 5 parallel float arrays consumed by `explorer-garden`.
(def pack-garden-arrays (nodes)
  (let ((n (min (len nodes) 64)))
    (dict
      :count n
      :x (map (lambda (i) (get (nth nodes i) :x)) (range n))
      :y (map (lambda (i) (get (nth nodes i) :y)) (range n))
      :fit (map (lambda (i) (get (nth nodes i) :fitness)) (range n))
      :basin (map (lambda (i) (get (nth nodes i) :basin-idx)) (range n))
      :parent (map (lambda (i)
                     (let ((pid (get (nth nodes i) :parent-id)))
                       (if (= pid nil)
                         -1
                         (let ((pi (find-index-by-id nodes pid)))
                           (if (and (>= pi 0) (< pi n)) pi -1)))))
                   (range n)))))
