;; alez.neural.cascade-core — Scheduler-safe math and `:update` rule for `alez/neural:cascade`.
;; Zero UI imports so the scheduler VM loads only pure propagation logic.

(module alez.neural.cascade-core)

(export csc-max-nodes csc-acc-modes csc-carriers csc-curves
        csc-num-or csc-str-or
        csc-clamp csc-wrap01 csc-fold01 csc-apply-acc csc-shape
        csc-map-value csc-default-target csc-default-targets csc-target-at csc-update)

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

(def csc-default-target ()
  (dict :param "" :carrier "acc" :lo 0 :hi 1 :curve "lin"))

(def csc-default-targets ()
  (map (lambda (i) (csc-default-target)) (range 0 csc-max-nodes)))

(def csc-target-at (targets idx)
  (if (and targets (< idx (len targets)))
    (nth targets idx)
    (csc-default-target)))

;; Scheduler-side `:update` body entry point (imported via `:requires`).
(def csc-update (doc)
  (if (>= (energy) (param :threshold))
    (let ((idx (round (index)))
          (in-a (in-aux 0 0.5))
          (in-d (in-aux 1 1.0))
          (acc (csc-apply-acc in-a (param :acc-delta) (param :acc-mode)))
          (dec (csc-clamp (if (>= (param :dec-reset) 1) 1.0 (* in-d (param :dec-decay))) 0 1))
          (dur (max 0.0625 (* (delay) (param :dur-factor))))
          (target (csc-target-at (get doc :targets) idx)))
      (let ((pname (csc-str-or (get target :param) "")))
        (do
          (dampen-incoming (param :dampening))
          (set-state! :last-acc acc)
          (set-state! :last-dec dec)
          (if (= pname "")
            (emit :lock true :dur dur :aux0 acc :aux1 dec :vel (max 0.15 dec) :note (* acc 12) :params (list))
            (let ((val (csc-map-value acc dec target)))
              (emit :lock true :dur dur :aux0 acc :aux1 dec :vel (max 0.15 dec) :note (* acc 12)
                    :params (list pname val)))))))
    (recover-incoming (param :recovery))))
