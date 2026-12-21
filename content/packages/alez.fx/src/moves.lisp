;; alez.fx.moves — push effects ("moves") as data (docs/spores-push-moves-spec.md).
;;
;; A move is one opinionated effect setup played from an X/Y pad (in Spores,
;; the orb): push it (hold its key) or latch it (click its button), aim it
;; at some stems or all, and drag. Engaged, it owns the pad; released, it
;; rests (a delay's tail keeps ringing).
;;
;; A move (a dict):
;;   :id :label :icon :key        the key is held to push; Shift + key latches
;;   :x-labels (left right) :y-labels (down up)   what the pad's axes do
;;   :strip   (dev …)   devices on the stem's own chain, in series
;;   :return  (dev …)   devices on the stem's return bus, fed by its track
;;                      sends; the first should be the input gate (a
;;                      Utility at −70 dB) so a release lets the tail ring
;;   :channels (channel …)
;;
;; A channel is one macro per stem, driven 0 … 1:
;;   :id
;;   :value   |x y| → 0 … 1 while engaged (x, y: the pad, 0 … 1, centre 0.5)
;;   :rest    the value while not engaged, or nil to hold the last one
;;            (a delay time that would otherwise glide its tail)
;;   :release seconds to glide down to :rest (0 = at once)
;;   :targets ((tag param lo hi curve) …)   lo/hi in display units, or
;;            (:beats n) for a division enum's option nearest n beats
;;
;; Device :init values are display units too, or (:beats n).
;;
;; Every move's devices stay loaded and at rest (adding a device costs tens
;; of ms and can click), so a bank is bounded by MAX_CUSTOM_FX = 8 devices
;; per chain, counting every move's :strip on one chain and every :return on
;; the other. Only one move may use the return (its gate closes the whole
;; return's input).
;;
;; Retune or add moves with `override` on `move-entries`.

(module alez.fx.moves)

(export move-entries move-entry move-devices move-tag)

(def dev (tag name init) (dict :tag tag :name name :init init :kind :builtin))
(def dgen (tag name init) (dict :tag tag :name name :init init :kind :dgen))

(def beats (n) (list :beats n))

;; A move's device tag, unique across a bank: "drip/echo".
(def move-tag (move tag) (str (substring (str move.id) 1) "/" (substring (str tag) 1)))

;; A move's devices on one side (:strip or :return), tags made bank-unique.
(def move-devices (move side)
  (map |d| (merge d :tag (move-tag move d.tag)) (get move side)))

(def factory-moves
  (list
    ;; Drip: an echo throw. Hold to feed the echo; let go and it keeps
    ;; dripping. X: echo time (tape glides between them), Y: feedback.
    (dict :id :drip :label "Drip" :icon :drip :key "t"
          :x-labels (list "short" "long") :y-labels (list "drops" "flood")
          :strip (list)
          :return (list (dev :gate "Utility" (list (list "gain" -70)))
                        (dev :echo "Space Echo" (list (list "sync" 1) (list "sync div" (beats 0.5))
                                                      (list "dry" 0) (list "echo volume" 1.1)
                                                      (list "reverb volume" 0.35) (list "treble" -0.2)
                                                      ;; Age > 0 hisses forever and never lets
                                                      ;; the idle echo sleep (3 of them, always on).
                                                      (list "tape age" 0))))
          :channels (list
                      (dict :id :in :value |x y| 1 :rest 0 :release 0
                            :targets (list (list :gate "gain" -70 0 "linear")))
                      (dict :id :time :value |x y| x :rest nil :release 0
                            :targets (list (list :echo "sync div" (beats 0.25) (beats 1) "linear")))
                      (dict :id :feed :value |x y| y :rest nil :release 0
                            :targets (list (list :echo "intensity" 30 92 "linear")))))
    ;; Dance: a beat repeat locked to the transport (Spore Roll): every
    ;; quarter note it records a slice from the beat and repeats it to the
    ;; next one, so it lands on the grid even pressed mid-beat. X: the slice,
    ;; 1/32 1/16 1/8 (stepped, so a drag never smears it). Y up: chop it into
    ;; a trance gate. (The DJ Mixer's roll looped the last N beats from the
    ;; press, off the grid, and smeared as its length moved.)
    (dict :id :dance :label "Dance" :icon :dance :key "g"
          :x-labels (list "1/32" "1/8") :y-labels (list "roll" "chop")
          :strip (list (dgen :roll "Spore Roll" (list (list "amount" 0) (list "grid" 1) (list "gate" 1)))
                       (dgen :chop "Spore Gate" (list (list "amount" 0) (list "depth" 1)
                                                      (list "rate" (beats 0.25)))))
          :return (list)
          :channels (list
                      ;; amount above 0.85 is the continuous roll.
                      (dict :id :on :value |x y| 1 :rest 0 :release 0
                            :targets (list (list :roll "amount" 0 1 "linear")))
                      (dict :id :len :value |x y| x :rest nil :release 0
                            :targets (list (list :roll "grid" 0 2 "linear")))
                      (dict :id :chop :value |x y| (clamp (- (* 2 y) 1) 0 1) :rest 0 :release 0
                            :targets (list (list :chop "amount" 0 1 "linear")))))
    ;; Wash: dissolve into a whirlpool. X: filter, low-pass left, high-pass
    ;; right, clean in the middle. Y: how deep the reverb swallows it. Let
    ;; go and it surfaces over a second.
    (dict :id :wash :label "Wash" :icon :wash :key "b"
          :x-labels (list "dark" "thin") :y-labels (list "mist" "deep")
          :strip (list (dev :lp "Filter" (list (list "mode" 0) (list "cutoff" 20000) (list "resonance" 1.6) (list "wet" 0)))
                       (dev :hp "Filter" (list (list "mode" 1) (list "cutoff" 20) (list "resonance" 1.6) (list "wet" 0)))
                       ;; mix is a linear crossfade: keep it under half and
                       ;; lift the reverb with its makeup gain.
                       (dev :verb "Reverb" (list (list "mix" 0) (list "size" 0.9) (list "decay" 0.8)
                                                 (list "in lo cut" 60) (list "in hi cut" 14000)
                                                 (list "wet gain" 18))))
          :return (list)
          :channels (list
                      (dict :id :lp :value |x y| (clamp (- 1 (* 2 x)) 0 1) :rest 0 :release 0.3
                            :targets (list (list :lp "cutoff" 20000 220 "log-domain")
                                           (list :lp "wet" 0 100 "log")))
                      (dict :id :hp :value |x y| (clamp (- (* 2 x) 1) 0 1) :rest 0 :release 0.3
                            :targets (list (list :hp "cutoff" 20 3500 "log-domain")
                                           (list :hp "wet" 0 100 "log")))
                      (dict :id :verb :value |x y| (+ 0.3 (* 0.7 y)) :rest 0 :release 1.2
                            :targets (list (list :verb "mix" 0 48 "log")
                                           (list :verb "decay" 0.5 0.97 "linear")))))))

(def move-entries () factory-moves)

(def move-entry (id) (first (filter |m| (= m.id id) (move-entries))))
