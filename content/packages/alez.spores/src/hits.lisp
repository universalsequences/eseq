;; alez.spores.hits — the scheduler side of a card's Hit mode
;; (docs/audio-slice-events-spec.md §6). No UI imports: the scheduler VM
;; loads only this and eseq.chop.
;;
;; `hit-tick` runs every sixteenth with the instance's document. Its `hits`
;; field holds one entry per card in Hit mode, written by
;; alez.spores.play/sync-hits!:
;;
;;   (dict :on true :every 4 :len 2 :chance 1 :pick "follow" :held 0
;;         :pitch 0 :beats 16 :chops (chop …))
;;
;; :chops is the card's section, one chop per stem track (eseq.chop), and
;; :beats how long that section is. Every :every sixteenths, with
;; probability :chance, the card fires :len sixteenths of each chop: the
;; part the loop would be playing now ("follow"), the part it was playing
;; when Hold was picked ("hold", :held), or any sixteenth ("random").

(module alez.spores.hits)

(import eseq.chop)

(export hit-tick hit-step)

(def hit-num (v d) (if (number? v) v d))

;; The sixteenth of its section a card in Hit mode fires at sixteenth `step`
;; of the song.
(def hit-step (h step steps)
  (let ((pick (get h :pick)))
    (if (= pick "hold")
      (eseq.chop/chop-wrap (hit-num (get h :held) 0) steps)
      (if (= pick "random")
        (min (- steps 1) (floor (* (gen-rand) steps)))
        (eseq.chop/chop-wrap step steps)))))

(def hit-card! (h step)
  (let ((chops (get h :chops))
        (every (max 1 (round (hit-num (get h :every) 4))))
        (len-steps (max 0.25 (hit-num (get h :len) 2)))
        (chance (hit-num (get h :chance) 1))
        (steps (max 1 (round (* 4 (hit-num (get h :beats) 16)))))
        (pitch (hit-num (get h :pitch) 0)))
    (if (and (= (get h :on) true) (list? chops) (not (empty? chops))
             (= (eseq.chop/chop-wrap step every) 0)
             (or (>= chance 1) (< (gen-rand) chance)))
      (let ((s (hit-step h step steps)))
        (for-each
          (lambda (c)
            ;; From the chosen sixteenth to the section's end: :dur cuts the
            ;; hit at its musical length whatever the source's tempo or
            ;; the transpose, so it never runs out of source early.
            (let ((from (* s (/ c.len steps))))
              (eseq.chop/chop-hit (eseq.chop/chop-sub c from (- c.len from))
                                  :dur (* len-steps 0.25) :pitch pitch)))
          chops))
      nil)))

;; The spores kind's generator :tick.
(def hit-tick (doc)
  (let ((hits (get doc :hits))
        (step (round (* 4 (gen-beat)))))
    (if (list? hits)
      (for-each (lambda (h) (if (map? h) (hit-card! h step) nil)) hits)
      nil)))
