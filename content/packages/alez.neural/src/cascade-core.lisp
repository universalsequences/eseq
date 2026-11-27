;; alez.neural.cascade-core — Scheduler-safe math and `:update` rule for `alez/neural:cascade`.
;; Zero UI imports so the scheduler VM loads only pure propagation logic.

(module alez.neural.cascade-core)

(export csc-max-nodes csc-acc-modes csc-carriers csc-curves
        csc-num-or csc-str-or
        csc-clamp csc-wrap01 csc-fold01 csc-apply-acc csc-shape
        csc-map-value csc-default-targets csc-node-targets csc-emit-targets csc-update)

(def csc-max-nodes 16)
(def csc-acc-modes (list "fold" "wrap" "clamp" "reset"))
(def csc-carriers (list "acc" "dec" "mul" "inv"))
(def csc-curves (list "lin" "exp" "log" "inv"))

(def csc-num-or (v d) (if (number? v) v d))
(def csc-str-or (v d) (if (string? v) v d))

(def csc-clamp (v lo hi)
  (max lo (min hi v)))

(def csc-wrap01 (v)
  (let ((m (- v (floor v))))
    (if (< m 0) (+ m 1) m)))

(def csc-fold01 (v)
  (let ((t (- v (* 2 (floor (/ v 2))))))
    (let ((u (if (< t 0) (+ t 2) t)))
      (if (> u 1) (- 2 u) u))))

;; mode: 0=fold, 1=wrap, 2=clamp, 3=reset
(def csc-apply-acc (in-val delta mode)
  (let ((m (round mode)))
    (if (= m 3)
      (csc-clamp (+ 0.5 delta) 0 1)
      (let ((raw (+ in-val delta)))
        (if (= m 0)
          (csc-fold01 raw)
          (if (= m 1)
            (csc-wrap01 raw)
            (csc-clamp raw 0 1)))))))

(def csc-shape (u curve)
  (let ((x (csc-clamp u 0 1)))
    (if (= curve "exp")
      (* x x)
      (if (= curve "log")
        (sqrt x)
        (if (= curve "inv")
          (- 1 x)
          x)))))

(def csc-map-value (acc dec target)
  (let ((carrier (csc-str-or (get target :carrier) "acc"))
        (curve (csc-str-or (get target :curve) "lin"))
        (lo (csc-num-or (get target :lo) 0))
        (hi (csc-num-or (get target :hi) 1)))
    (let ((raw (if (= carrier "dec") dec
                 (if (= carrier "mul") (* acc dec)
                   (if (= carrier "inv") (- 1 acc) acc)))))
      (+ lo (* (- hi lo) (csc-shape raw curve))))))

;; Each node slot stores a list of mapped target dicts:
;;   (dict :track <idx> :param "<ParamRef>" :carrier "acc"|"dec"|"mul"|"inv"
;;         :lo <min> :hi <max> :curve "lin"|"exp"|"log"|"inv")
(def csc-default-targets ()
  (map (lambda (i) (list)) (range 0 csc-max-nodes)))

(def csc-node-targets (targets idx)
  (if (and (list? targets) (< idx (len targets)))
    (let ((entry (nth targets idx)))
      (if (list? entry) entry (list)))
    (list)))

;; Convert a node's mapped target dicts into `(track param value)` tuples
;; accepted by `(emit :lock true :targets ...)`.
(def csc-emit-targets (acc dec node-targets)
  (reduce
    (lambda (out t)
      (let ((track (round (csc-num-or (get t :track) -1)))
            (pname (csc-str-or (get t :param) "")))
        (if (and (>= track 0) (not (= pname "")))
          (append out (list (list track pname (csc-map-value acc dec t))))
          out)))
    (list)
    node-targets))

;; Scheduler-side `:update` body entry point (imported via `:requires`).
(def csc-update (doc)
  (if (>= (energy) (param :threshold))
    (let ((idx (round (index)))
          (in-a (in-aux 0 0.5))
          (in-d (in-aux 1 1.0))
          (acc (csc-apply-acc in-a (param :acc-delta) (param :acc-mode)))
          (dec (csc-clamp (if (>= (param :dec-reset) 1) 1.0 (* in-d (param :dec-decay))) 0 1))
          (dur (max 0.0625 (* (delay) (param :dur-factor))))
          (emits (csc-emit-targets acc dec (csc-node-targets (get doc :targets) idx))))
      (do
        (dampen-incoming (param :dampening))
        (set-state! :last-acc acc)
        (set-state! :last-dec dec)
        (emit :lock true :dur dur :aux0 acc :aux1 dec :vel (max 0.15 dec) :note (* acc 12)
              :targets emits)))
    (recover-incoming (param :recovery))))
