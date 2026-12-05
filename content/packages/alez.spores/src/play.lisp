;; alez.spores.play — the Spores session and how it plays (docs/spores-spec.md
;; §1.2-1.5, §5.2-5.3).
;;
;; The session lives on the instance (`self.session`, saved with the project
;; by the kind): up to four songs, the base song (the first one, whose tempo
;; and key the others follow), and three cards. A card holds its four
;; options (alez.spores.session/card-options), which one its alt slot plays,
;; which slot is selected, the base ↔ alt crossfade, each slot's section and
;; loop, warp, transpose, fader and quantize.
;;
;; Playing is session audio clips (spec §5.3, docs/audio-session-clips-spec.md):
;; each stem is a clip on its slot's audio track, and a slot's tracks launch
;; it from a section's first downbeat, playing on through the song, looping
;; it, or looping just one section. The launch lands on the next bar
;; (Quantize on) or the next beat; stems launched together start on the same
;; frame however long each takes to decode. A launch is the track's current
;; clip across Stop: Play starts it from the top. Gains go through the rig's
;; gain macros, so the crossfade is a performance control rather than an
;; undo entry.
;;
;; A card in the session map:
;;   (dict :card :rhythm :options (…) :alt -1 :active :base :xfade 0
;;         :base-sec n :alt-sec n :base-loop nil :alt-loop nil
;;         :transpose 0 :gain 1 :quantize true :mute false)
;; (Each stem's tempo is its clip's, not the card's: see set-warp!.)
;; :alt is the option the alt slot plays (-1: none); a loop is (start len)
;; in seconds of the slot's song.

(module alez.spores.play)

(import eseq.kinds :refer (transport))
(import alez.spores.session :as ss)
(import alez.spores.rig :as rig)

(export empty-session song-of card-of card-index slot-song slot-option slot-sections
        slot-section slot-trim song-doc
        add-song! remove-song! set-base! choose-option! shuffle! set-section! section-at-time! step-section!
        set-tape-speed! tape-of toggle-loop! set-loop! set-warp! set-transpose! set-fader! set-xfade! set-quantize! toggle-mute!
        start-all! apply-gains! on-play-edge! slot-position playing-section shown-section tick-sections! slot-semitones slot-warp slot-clips
        analysis-cache load-song)

;; ── Library reads ─────────────────────────────────────────────────────────

;; Analysis documents by song hash, ((hash doc) …): reading one is a file
;; parse, and the cards re-render often.
(def analysis-cache (list))

(def song-doc (hash)
  (let ((hit (first (filter |p| (= (first p) hash) analysis-cache))))
    (if hit
      (nth hit 1)
      (let ((doc (song-analysis hash)))
        (do (when doc (set! analysis-cache (cons (list hash doc) analysis-cache)))
            doc)))))

;; A song from the library: (dict :hash :title :bpm :native-bpm :key :stems).
;; nil when it has no stems.
(def load-song (hash title)
  (let ((stems (song-stems hash))
        (doc (song-doc hash))
        (bpm (if doc (get doc :bpm) nil))
        (key (if doc (get (get doc :key) :value) nil)))
    (if (empty? stems)
      nil
      (dict :hash hash :title (if title title "") :stems stems
            :native-bpm (if (number? bpm) bpm 120) :bpm (if (number? bpm) bpm 120)
            :key (if (string? key) key "")))))

;; ── Session shape ─────────────────────────────────────────────────────────

(def new-card (card)
  (dict :card card :options (list) :alt -1 :active :base :xfade 0
        :base-sec -1 :alt-sec -1 :base-loop nil :alt-loop nil
        :transpose 0 :gain 1 :quantize true :mute false))

(def empty-session ()
  (dict :songs (list) :base 0 :cards (map new-card ss/cards)))

(def session-of (self) (if self.session self.session (empty-session)))

(def card-index (card)
  (cond ((= card :rhythm) 0) ((= card :vocals) 1) (else 2)))

(def card-of (self card) (nth (get (session-of self) :cards) (card-index card)))

(def song-of (self i)
  (let ((songs (get (session-of self) :songs)))
    (if (and (>= i 0) (< i (len songs))) (nth songs i) nil)))

;; The songs with their analysis attached (what the session rules read).
(def analysed-songs (self)
  (map |s| (merge s :analysis (song-doc s.hash)) (get (session-of self) :songs)))

(def put-card! (self c)
  (let ((s (session-of self)))
    (set! self.session (merge s :cards (set-nth s.cards (card-index c.card) c)))))

;; ── Slots ─────────────────────────────────────────────────────────────────

;; The option slot `slot` (:base or :alt) of card c plays, or nil.
(def slot-option (c slot)
  (let ((i (if (= slot :base) 0 c.alt)))
    (if (and (>= i 0) (< i (len c.options))) (nth c.options i) nil)))

(def slot-song (self c slot)
  (let ((o (slot-option c slot))) (if o (song-of self o.song) nil)))

(def slot-sections (self c slot)
  (let ((o (slot-option c slot)) (song (slot-song self c slot)))
    (if (and o song) (ss/sections (song-doc song.hash) o.roles) (list))))

(def slot-sec-key (slot) (if (= slot :base) :base-sec :alt-sec))
(def slot-loop-key (slot) (if (= slot :base) :base-loop :alt-loop))

;; The section slot plays from (its :n), or nil before any.
(def slot-section (self c slot)
  (let ((n (get c (slot-sec-key slot))) (secs (slot-sections self c slot)))
    (if (and (>= n 0) (< n (len secs))) (nth secs n) nil)))

;; The alt slot's LUFS match against the base (spec §1.2): the base stem's
;; loudest section against the alt section's.
(def slot-trim (self c slot)
  (if (= slot :base)
    1
    (let ((o (slot-option c :alt)) (base (slot-option c :base))
          (sec (slot-section self c :alt)))
      (if (or (= o nil) (= base nil) (= sec nil))
        1
        (let ((bsong (song-of self base.song))
              (bdoc (if bsong (song-doc bsong.hash) nil))
              (blufs (ss/list-max (map |r| (ss/stem-loudness bdoc r) base.roles) -70)))
          (ss/lufs-trim blufs sec.lufs (first o.roles)))))))

;; ── Retargeting ───────────────────────────────────────────────────────────

(def sr-of (doc) (let ((sr (if doc (get doc :sample-rate) nil))) (if (number? sr) sr 44100)))

;; The song's playable span from its first downbeat to its last, seconds.
(def song-span (doc)
  (let ((downs (if doc (filter number? (get doc :downbeats)) (list))))
    (if (< (len downs) 2)
      (list 0 (if doc (/ (ss/num-or (get doc :duration-frames) 0) (sr-of doc)) 0))
      (list (first downs) (nth downs (- (len downs) 1))))))

;; What each track was last launched with, ((track-index args token) …): a
;; launch identical to the track's latest is skipped (a relaunch would
;; restart it). Anything launched on the track since (a mixer stop, a
;; deleted clip, a project load) moves its :requested token, so the memo
;; only holds while its own launch is the track's latest.
(def launched (list))

(def launch-current? (ti args)
  (let ((hit (first (filter |p| (= (first p) ti) launched)))
        (st (audio-clip-status ti)))
    (and hit (= (nth hit 1) args) (= (nth hit 2) st.requested))))

(def remember-launch! (ti args token)
  (set! launched (cons (list ti args token) (filter |p| (not (= (first p) ti)) launched))))

;; The transport's launch quantize (the same one scene and clip launches
;; use): "off" switches at once.
(def launch-quantize ()
  (let ((lq transport.launch-quantize)) (if (and (string? lq) (not (= lq ""))) lq "1/16")))

;; Whether a launch waits for the bar: the transport's launch quantize is a
;; bar (the card's Quantize on). Anything finer switches at once, in phase.
(def waits-for-bar? (c)
  (and c.quantize (= (launch-quantize) "1 bar")))

;; Launch the slot's tracks' clips of its option at its section (or loop).
;; On the next bar when it waits for one (waits-for-bar?); otherwise at once
;; and in phase, as a scene switch keeps its patterns' place: the section
;; plays from where it would be had it started on the bar just gone, so
;; when in the beat the click lands does not matter. `q` overrides.
;; Stopped, the launch is current for the next Play, which starts it from
;; the top.
(def play-slot! (self c slot q)
  (let ((o (slot-option c slot))
        (song (slot-song self c slot))
        (sec (slot-section self c slot))
        (doc (if song (song-doc song.hash) nil))
        (sr (sr-of doc))
        (span (song-span doc))
        (lp (get c (slot-loop-key slot)))
        (start-s (cond (lp (nth lp 0)) (sec sec.downbeat) (else (nth span 0))))
        (loop-start (if lp (nth lp 0) (nth span 0)))
        (loop-len (if lp (nth lp 1) (- (nth span 1) (nth span 0))))
        (quant (cond (q q) (else :bar)))
        (in-phase (and (= q nil) (not (waits-for-bar? c)))))
    (when (and o song (> loop-len 0))
      (for-each |k| (let ((ti (rig/slot-track c.card slot k))
                          (t (rig/rig-track self ti))
                          (hash (if (< k (len o.stems)) (nth o.stems k) nil)))
                      (when (and t hash)
                        (let ((clip (audio-clip-ensure t.index hash))
                              (named (name-clip! t.index clip
                                       (str (ss/song-label song) " · "
                                            (ss/role-label (if (< k (len o.roles)) (nth o.roles k) o.type)))))
                              (bpm (stem-bpm! t.index clip song.bpm))
                              (start (round (* start-s sr)))
                              (lo (round (* loop-start sr)))
                              (hi (round (* (+ loop-start loop-len) sr)))
                              (anchor (round (* (nth span 0) sr)))
                              (args (list clip start lo hi anchor bpm)))
                          (when (not (launch-current? t.index args))
                            (remember-launch! t.index args
                              (audio-clip-launch t.index clip :start start :loop (list lo hi)
                                :anchor anchor :quantize quant :in-phase in-phase))))))
                (if (= c.card :rhythm) (list 0 1) (list 0))))))

;; The speed (pitch) each slot's tracks play at: the card's transpose plus,
;; for a song other than the base, the key match (getTransposeDiff).
(def slot-semitones (self c slot)
  (let ((song (slot-song self c slot))
        (base (song-of self (get (session-of self) :base)))
        (auto (if (and song base (not (= song.hash base.hash))) (ss/transpose-diff base.key song.key) 0)))
    (+ c.transpose auto)))

(def tape-of (self) (let ((t (get (session-of self) :tape))) (if (number? t) t 0)))

(def apply-pitch! (self c)
  (for-each |slot| (let ((st (+ (slot-semitones self c slot)
                                (/ (ss/tape-speed-detune (tape-of self)) 100))))
                     (for-each |k| (let ((t (rig/rig-track self (rig/slot-track c.card slot k))))
                                     (when t (audio-track-pitch! t.index st)))
                               (if (= c.card :rhythm) (list 0 1) (list 0))))
            (list :base :alt)))

;; Each track's gain: fader × crossfade side × LUFS trim, 0 where the slot's
;; option has no stem for the track (a borrowed stem plays on the drums
;; track alone) or the card is muted.
(def apply-gains! (self c)
  (let ((sides (ss/xfade-gains c.card c.xfade))
        (fader (if c.mute 0 c.gain)))
    (for-each |slot| (let ((o (slot-option c slot))
                           (side (if (= slot :base) (nth sides 0) (nth sides 1)))
                           (trim (slot-trim self c slot)))
                       (for-each |k| (let ((ti (rig/slot-track c.card slot k))
                                           (present (and o (< k (len o.stems)) (nth o.stems k))))
                                       (rig/set-gain! self ti (if present (* fader side trim) 0)))
                                 (if (= c.card :rhythm) (list 0 1) (list 0))))
             (list :base :alt))))

(def refresh-card! (self c q)
  (do (put-card! self c)
      (apply-gains! self c)
      (apply-pitch! self c)
      (play-slot! self c :base q)
      (play-slot! self c :alt q)))

;; Every slot's gains, pitch and launch (an unchanged launch is kept: Play
;; starts each track's current clip from the top by itself).
(def start-all! (self)
  (for-each |card| (let ((c (card-of self card)))
                     (do (apply-gains! self c)
                         (apply-pitch! self c)
                         (play-slot! self c :base nil)
                         (play-slot! self c :alt nil)))
            ss/cards))

;; ── Songs ─────────────────────────────────────────────────────────────────

;; The cards' options from the songs; an alt choice that is gone falls back
;; to the base, a section that is gone to the loudest.
(def recompute! (self)
  (let ((s (session-of self))
        (songs (analysed-songs self)))
    (set! self.session
      (merge s :cards
        (map |c| (let ((opts (ss/card-options songs s.base c.card))
                       (alt (if (< c.alt (len opts)) c.alt -1))
                       (c2 (merge c :options opts :alt alt
                                  :active (if (< alt 0) :base c.active)
                                  :xfade (if (< alt 0) 0 c.xfade))))
                   (merge c2 :base-sec (default-sec self c2 :base c2.base-sec)
                             :alt-sec (if (< alt 0) -1 (default-sec self c2 :alt c2.alt-sec))))
             s.cards)))))

;; A slot's section index: `n` while valid; the base starts at the top of
;; the song (-1), an alt slot on its loudest section.
(def default-sec (self c slot n)
  (let ((secs (slot-sections self c slot)))
    (cond ((and (>= n 0) (< n (len secs))) n)
          ((= slot :base) -1)
          (else (let ((d (ss/default-section secs))) (if d d.n -1))))))

;; Add a song (hash) to the session, at most four. The first is the base:
;; its tempo becomes the project's. Others fold toward it.
(def add-song! (self hash title)
  (let ((s (session-of self))
        (song (load-song hash title)))
    (cond
      ((= song nil) (do (status "Spores: that sample has no stems yet") false))
      ((> (len (filter |x| (= x.hash hash) s.songs)) 0) false)
      ((>= (len s.songs) 4) (do (status "Spores: a session holds four songs") false))
      (else
        (let ((base (if (empty? s.songs) nil (nth s.songs s.base)))
              (song2 (if base (merge song :bpm (ss/fold-bpm song.native-bpm base.native-bpm)) song)))
          (do (set! self.session (merge s :songs (append s.songs (list song2))))
              (when (= base nil) (set-project-bpm! song2.native-bpm))
              (recompute! self)
              (for-each |card| (refresh-card! self (card-of self card) nil) ss/cards)
              true))))))

(def set-project-bpm! (bpm)
  (when (number? bpm) (set! transport.bpm (max 20 (min 300 (round bpm))))))

;; Make song i the base: its tempo and key lead, the others refold.
(def refold (x base)
  (merge x :bpm (if (= x.hash base.hash) x.native-bpm (ss/fold-bpm x.native-bpm base.native-bpm))))

(def reset-card (c)
  (merge c :alt -1 :active :base :xfade 0 :base-sec -1 :alt-sec -1 :base-loop nil :alt-loop nil))

(def set-base! (self i)
  (let ((s (session-of self)) (base (song-of self i)))
    (when base
      (let ((songs (map |x| (refold x base) s.songs))
            (cards (map reset-card s.cards)))
        (do (set! self.session (merge s :base i :songs songs :cards cards))
            (set-project-bpm! base.native-bpm)
            (recompute! self)
            (for-each |card| (refresh-card! self (card-of self card) nil) ss/cards))))))

(def remove-song! (self i)
  (let ((s (session-of self)))
    (when (and (>= i 0) (< i (len s.songs)))
      (do (set! self.session
            (merge s :songs (filter |x| (not (= x (nth s.songs i))) s.songs)
                     :base (if (> s.base i) (- s.base 1) (if (= s.base i) 0 s.base))
                     :cards (map |c| (merge c :alt -1 :active :base :xfade 0 :alt-sec -1 :alt-loop nil) s.cards)))
          (recompute! self)
          (for-each |card| (refresh-card! self (card-of self card) nil) ss/cards)))))

;; ── Cards ─────────────────────────────────────────────────────────────────

;; Option i on a card (a click on its chip, or the orb in card mode, spec
;; §2.6): option 0, the base song's own stem, is the base slot (crossfade
;; to 0); another loads into the alt slot on its loudest section and cuts
;; to it. Choosing what already plays does nothing.
(def choose-option! (self card i)
  (let ((c (card-of self card)))
    (cond
      ((or (< i 0) (>= i (len c.options))) false)
      ((= i 0)
       (when (not (and (= c.active :base) (= c.xfade 0)))
         (refresh-card! self (merge c :active :base :xfade 0) nil)))
      ((and (= i c.alt) (= c.active :alt)) false)
      (else
        (let ((c2 (merge c :alt i :active :alt :xfade 1 :alt-loop nil :alt-sec -1)))
          (refresh-card! self (merge c2 :alt-sec (default-sec self c2 :alt -1)) nil))))))

;; a/s/d: the card's next option, keeping the section label where the next
;; song has one (useShuffleSwap).
(def shuffle! (self card)
  (let ((c (card-of self card))
        (count (len c.options))
        (cur (if (= c.active :base) 0 c.alt))
        (next (if (> count 1) (mod (+ cur 1) count) 0))
        (label (let ((sec (slot-section self c c.active))) (if sec sec.label ""))))
    (if (= next 0)
      (choose-option! self card 0)
      (let ((c2 (merge c :alt next :active :alt :xfade 1 :alt-loop nil :alt-sec -1))
            (secs (slot-sections self c2 :alt))
            (same (first (filter |s| (= s.label label) secs)))
            (n (if same same.n (default-sec self c2 :alt -1))))
        (refresh-card! self (merge c2 :alt-sec n) nil)))))

;; Jump the selected slot to section n (q/w/e + digit, or a click on the
;; waveform). Clicking the section that plays again loops it (spec §1.2).
(def set-section! (self card n)
  (let ((c (card-of self card))
        (slot c.active)
        (secs (slot-sections self c slot)))
    (when (and (>= n 0) (< n (len secs)))
      (if (and (= n (get c (slot-sec-key slot))) (= (get c (slot-loop-key slot)) nil))
        (toggle-loop! self card)
        (refresh-slot! self (merge c (slot-sec-key slot) n (slot-loop-key slot) nil) slot)))))

;; A click on the card's waveform at `t` seconds of the slot's audio jumps to
;; the section under it (the same rules as set-section!).
(def section-at-time! (self card t)
  (let ((c (card-of self card))
        (hit (ss/section-at (slot-sections self c c.active) t)))
    (when hit (set-section! self card hit.n))))

(def refresh-slot! (self c slot)
  (do (put-card! self c)
      (apply-gains! self c)
      (play-slot! self c slot nil)))

;; While looping, arrows step the section (wrapping).
(def step-section! (self card d)
  (let ((c (card-of self card)) (slot c.active)
        (secs (slot-sections self c slot)) (n (get c (slot-sec-key slot))))
    (when (> (len secs) 0)
      (let ((m (mod (+ (max n 0) d (len secs)) (len secs)))
            (lp (get c (slot-loop-key slot))))
        (refresh-slot! self
          (merge c (slot-sec-key slot) m
                   (slot-loop-key slot) (if lp (section-loop (nth secs m) (song-bpm self c slot) 4) nil))
          slot)))))

(def song-bpm (self c slot)
  (let ((song (slot-song self c slot))) (if song song.bpm 120)))

;; A loop of `bars` bars from section s's first downbeat (seconds).
(def section-loop (s bpm bars)
  (list s.downbeat (min (- s.end s.downbeat) (* bars 4 (/ 60 bpm)))))

;; Loop the selected slot's section (default 4 bars), or stop looping.
(def toggle-loop! (self card)
  (let ((c (card-of self card)) (slot c.active)
        (lp (get c (slot-loop-key slot)))
        (sec (or (slot-section self c slot) (playing-section self c slot))))
    (if lp
      (refresh-slot! self (merge c (slot-loop-key slot) nil) slot)
      (when sec
        (refresh-slot! self (merge c (slot-sec-key slot) sec.n
                                     (slot-loop-key slot) (section-loop sec (song-bpm self c slot) 4))
                       slot)))))

;; A loop dragged on the expanded card: start and length in seconds.
(def set-loop! (self card start len)
  (let ((c (card-of self card)) (slot c.active))
    (refresh-slot! self (merge c (slot-loop-key slot) (list start (max 0.25 len))) slot)))

;; ── Each stem's tempo lives on its clip ───────────────────────────────────
;;
;; A stem's sample BPM is its clip's (audio-clip-set! :sample-bpm), as a
;; clip's warp is in a DAW: ÷2 / ×2 picked for one stem stays with it,
;; whatever card or option plays it next. A clip that has none yet takes its
;; song's tempo folded toward the base (ss/fold-bpm). Launches carry no
;; :sample-bpm of their own (a launch's override would win over the clip's),
;; and an edit to a playing clip relaunches it legato, so a change is heard
;; at once.

(def clip-sample-bpm (ti clip)
  (let ((hit (first (filter |x| (= x.id clip) (audio-clips ti))))
        (b (if hit (get hit :sample-bpm) nil)))
    (if (number? b) b nil)))

;; A stem's clip is named after its song and role ("Accordion · Vocals"),
;; for the Clip View and the mixer, when it has no name yet.
(def name-clip! (ti clip name)
  (let ((hit (first (filter |x| (= x.id clip) (audio-clips ti)))))
    (when (and hit (or (= (get hit :name) nil) (= (get hit :name) "")))
      (audio-clip-set! ti clip :name name))))

;; The clip's sample BPM, storing `default` on it first when it has none.
(def stem-bpm! (ti clip default)
  (let ((b (clip-sample-bpm ti clip)))
    (if b
      b
      (do (audio-clip-set! ti clip :sample-bpm default) default))))

;; The tracks (index clip) slot plays its option's stems on.
(def slot-clips (self c slot)
  (let ((o (slot-option c slot)))
    (if (= o nil)
      (list)
      (filter |p| (not (= p nil))
        (map |k| (let ((t (rig/rig-track self (rig/slot-track c.card slot k)))
                       (hash (if (< k (len o.stems)) (nth o.stems k) nil)))
                   (if (and t hash) (list t.index (audio-clip-ensure t.index hash)) nil))
             (if (= c.card :rhythm) (list 0 1) (list 0)))))))

;; The slot's warp step (spec §1.3, inverse: 2 is 1x, 4 half speed, 1
;; double): its first stem's clip BPM against the song's folded tempo.
(def slot-warp (self c slot)
  (let ((song (slot-song self c slot))
        (p (first (slot-clips self c slot)))
        (b (if p (clip-sample-bpm (nth p 0) (nth p 1)) nil)))
    (if (and song b (> song.bpm 0))
      (/ (round (* 200 (/ b song.bpm))) 100)
      2)))

;; 1x / ÷2 / ×2 and the ¼x … 4x ladder on the selected slot's stems: each
;; clip's sample BPM becomes the song's folded tempo × the step, taking
;; effect on the playing clip at once.
(def set-warp! (self card w)
  (let ((c (card-of self card)) (slot c.active) (song (slot-song self c slot)))
    (when (and song (not (= (slot-warp self c slot) w)))
      (do (for-each |p| (audio-clip-set! (nth p 0) (nth p 1) :sample-bpm (* song.bpm (ss/warp-ratio w)))
                    (slot-clips self c slot))
          ;; The clips are not reactive state: a new card revision redraws
          ;; the card's pills and BPM.
          (put-card! self (merge c :warp-rev (+ 1 (ss/num-or (get c :warp-rev) 0))))))))

(def set-transpose! (self card st)
  (let ((c (card-of self card)) (v (max -48 (min 48 (round st)))))
    (when (not (= c.transpose v))
      (let ((c2 (merge c :transpose v)))
        (do (put-card! self c2) (apply-pitch! self c2))))))

(def set-fader! (self card g)
  (let ((c2 (merge (card-of self card) :gain (max 0 (min 4 g)))))
    (do (put-card! self c2) (apply-gains! self c2))))

(def toggle-mute! (self card)
  (let ((c (card-of self card)))
    (let ((c2 (merge c :mute (not c.mute))))
      (do (put-card! self c2) (apply-gains! self c2)))))

;; Crossfade c (0 base … 1 alt). The selected slot flips past 0.48/0.52
;; (CrossFadeMenu hysteresis); an empty alt slot first takes option 1.
(def set-xfade! (self card x)
  (let ((c (card-of self card))
        (v (max 0 (min 1 x)))
        (active (cond ((< v 0.48) :base) ((> v 0.52) :alt) (else c.active))))
    (if (and (< c.alt 0) (> (len c.options) 1))
      (let ((c2 (merge c :alt 1 :alt-sec -1)))
        (refresh-card! self (merge c2 :alt-sec (default-sec self c2 :alt -1) :xfade v :active active) nil))
      (let ((c2 (merge c :xfade v :active active)))
        (do (put-card! self c2) (apply-gains! self c2))))))

;; Tape speed s (0 normal … 1 full slow-down, spec §1.3): the project
;; tempo drops to bpm/3 + (2/3)·bpm·(1−s) and every stem detunes −2000·s
;; cents, like a tape machine winding down. The tempo is a performance
;; value (set-live-bpm: no undo entry per slider step) in whole BPM, so it
;; moves in steps; the detune is continuous.
(def set-tape-speed! (self s)
  (let ((v (clamp s 0 1))
        (base (song-of self (get (session-of self) :base))))
    (do (set! self.session (merge (session-of self) :tape v))
        (when base
          (host-command "set-live-bpm" (max 20 (min 300 (round (ss/tape-speed-bpm base.native-bpm v))))))
        (for-each |card| (apply-pitch! self (card-of self card)) ss/cards))))

(def set-quantize! (self card on)
  (put-card! self (merge (card-of self card) :quantize on)))

;; ── Where each slot is ────────────────────────────────────────────────────

;; Seconds into the slot's song now: the source frame its track's clip
;; plays (audio-clip-status :position), nil while it plays nothing. Display
;; only: the audio thread owns the real position.
(def slot-position (self c slot)
  (let ((song (slot-song self c slot))
        (t (rig/rig-track self (rig/slot-track c.card slot 0)))
        (st (if t (audio-clip-status t.index) nil)))
    (if (or (= song nil) (= st nil) (= st.clip nil) (<= st.sample-rate 0))
      nil
      (/ st.position st.sample-rate))))

;; Whether the slot's launch is still waiting for its boundary (or its
;; buffer): what it will play is not what plays yet.
(def slot-pending? (self c slot)
  (let ((t (rig/rig-track self (rig/slot-track c.card slot 0)))
        (st (if t (audio-clip-status t.index) nil)))
    (and st st.pending)))

;; The section a card shows: a picked one at once, until its launch lands;
;; then the one the playhead is in.
(def shown-section (self c slot)
  (if (slot-pending? self c slot)
    (or (slot-section self c slot) (playing-section self c slot))
    (playing-section self c slot)))

(def playing-section (self c slot)
  (let ((t (slot-position self c slot)))
    (if (= t nil) (slot-section self c slot) (ss/section-at (slot-sections self c slot) t))))

;; Transport edges: Play starts every track's current clip from the top on
;; its own; the edge only brings gains and pitch up to date.
(def on-play-edge! (self playing)
  (when playing
    (for-each |card| (let ((c (card-of self card)))
                       (do (apply-gains! self c) (apply-pitch! self c)))
              ss/cards)))

(def tick-sections! (self) nil)
