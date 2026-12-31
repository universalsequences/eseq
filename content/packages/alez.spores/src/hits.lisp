;; alez.spores.hits — the scheduler side of a card's Hit sequencer
;; (docs/audio-slice-events-spec.md §6). No UI imports: the scheduler VM
;; loads only this and eseq.chop.
;;
;; `hit-tick` runs every sixteenth with the instance's document. Its `hits`
;; field holds one entry per card in Hit mode, written by
;; alez.spores.play/sync-hits!:
;;
;;   (dict :on true :rate 2 :len 8 :swing 57 :pitch 0
;;         :steps ((dict :type "chop" :pad 0 :rev false :stutter false :pitch 0) …)
;;         :banks ((dict :full chop :pads (chop0 chop1 …)) …))
;;
;; Every `:rate` sixteenths (1 = 1/16, 2 = 1/8, 4 = 1/4), the card steps
;; through `:steps` (wrapping at `:len`). A "chop" brick fires its pad across
;; every stem bank, extended across any trailing "tie" bricks; "rest" and
;; "tie" emit nothing. Odd steps delay by `:swing` (50 = straight).

(module alez.spores.hits)

(import eseq.chop)

(export hit-tick)

(def hit-num (v d) (if (number? v) v d))

;; Count consecutive "tie" bricks immediately after `slot` (wrapping at `n`).
(def count-ties (steps slot n)
  (reduce (lambda (acc k)
            (if (nth acc 1)
              (let ((b (nth steps (eseq.chop/chop-wrap (+ slot k) n))))
                (if (and (map? b) (= (get b :type) "tie"))
                  (list (+ (nth acc 0) 1) true)
                  (list (nth acc 0) false)))
              acc))
          (list 0 true)
          (range 1 n)))

;; Emit one chop brick for one stem bank (forward extends to section end so
;; tied bricks ring naturally; reverse stays strictly inside the pad chop).
(def fire-bank-brick! (bank pad-idx at dur rev stutter pitch)
  (let ((full (get bank :full))
        (pads (get bank :pads))
        (pad (eseq.chop/chop-nth pads pad-idx)))
    (if (and pad full)
      (let ((span (if rev
                    pad
                    (let ((rel (- pad.offset full.offset)))
                      (eseq.chop/chop-sub full rel (- full.len rel)))))
            (rate (if rev -1 1)))
        (if stutter
          (do (eseq.chop/chop-hit span :at at :dur (* dur 0.48) :rate rate :pitch pitch)
              (eseq.chop/chop-hit span :at (+ at (* dur 0.5)) :dur (* dur 0.48) :rate rate :pitch pitch :gain 0.8))
          (eseq.chop/chop-hit span :at at :dur dur :rate rate :pitch pitch)))
      nil)))

(def hit-card! (h step)
  (let ((banks (get h :banks))
        (steps (get h :steps))
        (rate (max 1 (round (hit-num (get h :rate) 2))))
        (swing (hit-num (get h :swing) 50))
        (card-pitch (hit-num (get h :pitch) 0)))
    (if (and (= (get h :on) true)
             (list? banks) (not (empty? banks))
             (list? steps) (not (empty? steps))
             (= (eseq.chop/chop-wrap step rate) 0))
      (let ((n (max 1 (min (len steps) (round (hit-num (get h :len) (len steps))))))
            (hit-idx (floor (/ step rate)))
            (slot (eseq.chop/chop-wrap hit-idx n))
            (step-beats (* rate 0.25))
            (at (if (= (eseq.chop/chop-wrap hit-idx 2) 1)
                  (* (/ (max 0 (- swing 50)) 100) step-beats 2)
                  0))
            (scrub (get h :scrub)))
        (if (number? scrub)
          (let ((pad-idx (round scrub)))
            (for-each
              (lambda (bank) (fire-bank-brick! bank pad-idx at step-beats false false card-pitch))
              banks))
          (let ((brick (nth steps slot)))
            (if (and (map? brick) (= (get brick :type) "chop"))
              (let ((ties (nth (count-ties steps slot n) 0))
                    (dur (* (+ 1 ties) step-beats))
                    (pad-idx (round (hit-num (get brick :pad) 0)))
                    (rev (= (get brick :rev) true))
                    (stutter (= (get brick :stutter) true))
                    (pitch (+ card-pitch (hit-num (get brick :pitch) 0))))
                (for-each
                  (lambda (bank) (fire-bank-brick! bank pad-idx at dur rev stutter pitch))
                  banks))
              nil))))
      nil)))

;; The spores kind's generator :tick.
(def hit-tick (doc)
  (let ((hits (get doc :hits))
        (step (round (* 4 (gen-beat)))))
    (if (list? hits)
      (for-each (lambda (h) (if (map? h) (hit-card! h step) nil)) hits)
      nil)))
