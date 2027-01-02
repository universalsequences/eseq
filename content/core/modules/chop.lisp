;; eseq.chop — chops of audio clips, and firing them from a sequencer
;; (docs/audio-slice-events-spec.md §5).
;;
;; A chop is plain data: a span of one clip on one audio track.
;;
;;   (dict :track t :clip id :offset frames :len frames)
;;
;; :offset counts source frames from the clip's start, :len is its length in
;; source frames. :rate, :pitch and :gain, when a chop carries them, are how
;; it always plays. Being data, a chop saves in a kind's :document and reads
;; back in its :generator, and a list of chops is a bank of pads.
;;
;; A view or command builds the bank where the clip can be read:
;;
;;   (import eseq.chop :refer (clip-chop chop-split))
;;   (set! self.pads (chop-split (clip-chop track clip) 16))
;;
;; and a :tick fires it. A tick sees a module it names in :requires, by its
;; qualified names:
;;
;;   :generator (:resolution :16 :requires (eseq.chop)
;;               ;; One pad a sixteenth, walking the bank.
;;               :tick (eseq.chop/chop-hit (eseq.chop/chop-nth self.pads (gen-tick)) :dur 0.25))
;;
;; Everything but `clip-chop` is pure and runs in a generator :tick;
;; `clip-chop` reads the clip, so it runs where `audio-clips` does (the UI).
;;
;; A chop can be saved as a value (docs/combo-values-spec.md): it is then
;; named by the audio it spans, not by a clip, and (chop-value ref) gives it
;; back as a chop of whichever clip holds that audio now:
;;
;;   (host-command "chop-save" (dict :chop (chop-nth pads 0) :name "kick"))
;;   :tick (eseq.chop/chop-hit (chop-value "kick") :dur 0.25)

(module eseq.chop)

(export chop clip-chop chop-sub chop-split chop-cuts chop-nth chop-wrap chop-with chop-hit combo-hit)

;; The span of `len` frames starting `offset` frames into `clip` on `track`.
(def chop (track clip offset len)
  (dict :track track :clip clip :offset offset :len len))

;; All of a clip, from its start to its end: its loop end, or for a clip
;; with none (a :loop end of 0) the end of its source. nil when `track`
;; holds no such clip, or when its length is not known yet: a clip with no
;; loop end whose source is still decoding (audio-clip-preload loads it).
(def clip-chop (track clip)
  (let ((hit (first (filter (lambda (x) (= x.id clip)) (audio-clips track))))
        (end (if hit
               (if (> (nth hit.loop 1) hit.start) (nth hit.loop 1) (get hit :frames))
               nil)))
    (if (and (number? end) (> end hit.start))
      (chop track clip 0 (- end hit.start))
      nil)))

;; `c` with some of its keys replaced: (chop-with c :pitch -12 :gain 0.5).
(def chop-with (c &rest pairs)
  (reduce (lambda (acc i) (merge acc (nth pairs (* 2 i)) (nth pairs (+ 1 (* 2 i)))))
          c (range 0 (floor (/ (len pairs) 2)))))

;; The part of `c` starting `from` frames in, `len` frames long, kept inside `c`.
(def chop-sub (c from len)
  (if (not (map? c))
    nil
    (let ((start (max 0 (min from (- c.len 1)))))
      (merge c :offset (+ c.offset start) :len (max 1 (min len (- c.len start)))))))

;; `c` cut into `n` equal chops, in order. Returns () when `c` is nil.
(def chop-split (c n)
  (if (not (map? c))
    (list)
    (let ((count (max 1 (round n)))
          (each (/ c.len count)))
      (map (lambda (i) (chop-sub c (* i each) each)) (range 0 count)))))

;; `c` cut at `cuts`: ascending frame positions from the start of `c`, such
;; as onsets. A leading 0 is implied; a cut outside `c` is ignored.
(def chop-cuts (c cuts)
  (if (not (map? c))
    (list)
    (let ((inside (filter (lambda (x) (and (number? x) (> x 0) (< x c.len))) cuts))
          (starts (cons 0 inside))
          (ends (append inside (list c.len))))
      (map (lambda (i) (chop-sub c (nth starts i) (- (nth ends i) (nth starts i))))
           (range 0 (len starts))))))

;; `i` wrapped into 0..n-1, for any integer `i` (-1 is n-1).
(def chop-wrap (i n)
  (mod (+ (mod (round i) n) n) n))

;; Chop `i` of a bank, wrapping around it both ways; nil for an empty bank.
(def chop-nth (chops i)
  (if (or (not chops) (empty? chops))
    nil
    (nth chops (chop-wrap i (len chops)))))

(def chop-num (v d) (if (number? v) v d))

;; Fire `c` from a generator :tick. :at and :dur are beats (a hit a
;; sixteenth long is :dur 0.25), :rate / :pitch / :gain multiply or add to
;; the chop's own, :fade is milliseconds or (in out). A nil chop fires
;; nothing, so an empty bank is silent rather than an error.
;;
;; :combo (an id or a name; or the chop's own :combo) plays it on a voice of
;; the project's voice pool, routed into that combo's submix bus, instead of
;; on the chop's track (docs/voice-pool-spec.md). :voice (or the chop's own
;; :voice) names which of the combo's chops it is, and so which mixer strip
;; it has: (chop-hit c :combo "verse" :voice :vocals).
(def chop-hit (c &key (at 0) (dur nil) (rate 1) (pitch 0) (gain 1) (fade 2) (combo nil) (voice nil))
  (if (not c)
    false
    (let ((r (* rate (chop-num (get c :rate) 1)))
          (p (+ pitch (chop-num (get c :pitch) 0)))
          (g (* gain (chop-num (get c :gain) 1)))
          (cb (if combo combo (get c :combo)))
          (v (if cb (if (not (= voice nil)) voice (get c :voice)) nil)))
      (if (number? dur)
        (seq-emit-slice :track c.track :clip c.clip :at at :offset c.offset :len c.len
                        :dur dur :rate r :pitch p :gain g :fade fade :combo cb :voice v)
        (seq-emit-slice :track c.track :clip c.clip :at at :offset c.offset :len c.len
                        :rate r :pitch p :gain g :fade fade :combo cb :voice v)))))

;; Fire every chop of a saved combo from a generator :tick
;; (docs/combo-values-spec.md). `value` is what (combo-value ref) or
;; (combo-saved combo) returns; each of its chops plays on its own voice of
;; `combo` (an id or a name). The keys are chop-hit's, applied to every
;; chop. A nil value, and a chop whose audio the project no longer holds,
;; fire nothing. Returns how many chops fired.
;;
;;   :tick (eseq.chop/combo-hit (combo-saved "A") :combo "A" :dur 4)
;;
;; The value's mutes and levels are strips, not part of a hit: recalling the
;; value into the combo sets them (host-command "combo-recall").
(def combo-hit (value &key (combo nil) (at 0) (dur nil) (rate 1) (pitch 0) (gain 1) (fade 2))
  (if (or (not (map? value)) (not combo))
    0
    (len (filter (lambda (entry)
                   (chop-hit entry.chop :combo combo :voice entry.voice
                             :at at :dur dur :rate rate :pitch pitch :gain gain :fade fade))
                 value.chops))))
