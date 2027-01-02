;; alez.spores.play — the Spores session and how it plays (docs/spores-spec.md
;; §1.2-1.5, §5.2-5.3).
;;
;; The session lives on the instance (`self.session`, saved with the project
;; by the kind): up to four songs, the base song (the first one, whose tempo
;; and key the others follow), and three cards. A card holds its four
;; options (alez.spores.session/card-options), which one its alt slot plays,
;; which slot is selected, the base ↔ alt crossfade, each slot's section and
;; loop, transpose, fader and quantize.
;;
;; Playing is session audio clips (spec §5.3, docs/audio-session-clips-spec.md):
;; each playable segment of a loaded song is its own bar-aligned looped clip
;; in an explicit clip slot on its rig track, with its start, loop window,
;; anchor, sample BPM and per-downbeat warp markers stored directly on the
;; clip. Launches carry no timing overrides, so the mixer, Clip View, scenes
;; and arrangement all see and edit the exact same bar-locked clips. Gains go
;; through the rig's gain macros, so the crossfade is a performance control
;; rather than an undo entry.
;;
;; A card in the session map:
;;   (dict :card :rhythm :options (…) :alt -1 :active :base :xfade 0
;;         :base-sec n :alt-sec n :base-loop nil :alt-loop nil
;;         :transpose 0 :gain 1 :quantize true :mute false)
;; :hit, when a card has one, is its Hit mode (hit-of): (dict :on :every
;; :len :chance :pick :held).
;; :alt is the option the alt slot plays (-1: none); :base-loop / :alt-loop
;; holds a narrowed custom loop (start len) in seconds when toggled on.

(module alez.spores.play)

(import eseq.kinds :refer (transport))
(import alez.spores.session :as ss)
(import alez.spores.rig :as rig)
(import eseq.chop :as chop)

(export empty-session song-of card-of card-index card-slot card-base-slot
        slot-active? occupied-slots first-other-slot option-song ui-option-song
        slot-song slot-option slot-sections slot-section slot-trim song-doc
        spores-ui sync-ui-session! set-session! bump-wave-rev!
        ui-songs ui-base ui-repitch? ui-wave-rev ui-song-of ui-base-song ui-card-of
        ui-slot-song ui-slot-original? ui-slot-stems ui-slot-roles ui-slot-sections
        ui-slot-section ui-slot-semitones ui-slot-warp ui-shown-section
        card-song-original? slot-original? slot-stems slot-roles toggle-original! toggle-slot-original!
        card-warp-mode set-warp-mode!
        repitch? toggle-repitch! set-bpm! sync-repitch-bpm! varispeed-semitones
        encode-session decode-saved-row reset-launch-memo!
        add-song! add-song-to-card! move-slot! remove-card-slot! remove-song! set-base!
        release-orphan-clips! live-clip-sources
        choose-option! shuffle! set-section! section-at-time! step-section!
        set-tape-speed! tape-of toggle-loop! set-loop! card-loop-lengths card-loop-index card-loop-label toggle-playhead-loop! loop-at-playhead! set-card-loop-length! stars refresh-stars! star-record starred? toggle-star! recall-star! star-card set-warp! set-transpose! set-fader! set-xfade! set-quantize! toggle-mute!
        hit-of hit-on? set-hit! toggle-hit! cycle-hit-rate! cycle-hit-len! cycle-hit-chops! set-hit-swing!
        hit-rates hit-lens hit-chop-modes hit-rate-options hit-len-options hit-chop-options
        set-hit-rate-label! set-hit-len-label! set-hit-chop-label!
        hit-label hit-chop-label sync-hits!
        hit-slice-times hit-play-slot hit-quantized-slot audition-hit-pad!
        hit-scrub-of set-hit-scrub! hit-active-pad
        stamp-hit-pad! clear-hit-step! toggle-hit-step-type! toggle-hit-step-flag! nudge-hit-step-pitch!
        deal-hit-groove! mutate-hit-steps! rotate-hit-steps! flip-hit-steps! clear-hit-steps!
        hits-dirty? start-all! apply-gains! on-play-edge! slot-position playing-section shown-section tick-sections! slot-semitones slot-warp slot-clips
        card-tick-state
        analysis-cache load-song)

;; ── Library reads ─────────────────────────────────────────────────────────

;; Analysis documents by song hash (`dict` hash -> doc): O(1) lookup without
;; linear `filter` cloning every analysis dict on every access.
(def analysis-cache (dict))

(def song-doc (hash)
  (let ((hit (get analysis-cache hash)))
    (if hit
      hit
      (let ((doc (song-analysis hash)))
        (do (when doc (set! analysis-cache (merge analysis-cache hash doc)))
            doc)))))

;; A song from the library: (dict :hash :title :bpm :native-bpm :key :stems).
;; nil when it has no stems.
(def load-song (hash title)
  (let ((stems (song-stems hash))
        (doc (song-doc hash))
        (bpm (ss/effective-bpm doc))
        (key (if doc (get (get doc :key) :value) nil)))
    (if (empty? stems)
      nil
      (dict :hash hash :title (if title title "") :stems stems
            :native-bpm bpm :bpm bpm
            :key (if (string? key) key "")))))

;; ── Session shape ─────────────────────────────────────────────────────────

;; Per-stem (card) warp algorithm: `:complex` (default), `:complex-pro`
;; (formant-preserving), or `:beats` (Beats mode with preserve = 6 = Transients).
(def preserve-transients 6)

(def normalize-warp-mode (mode)
  (cond
    ((or (= mode :beats) (= mode "beats")) :beats)
    ((or (= mode :complex-pro) (= mode "complex-pro") (= mode :pro) (= mode "pro")) :complex-pro)
    (else :complex)))

(def card-warp-mode (c)
  (normalize-warp-mode (if (map? c) (get c :warp-mode) nil)))

(def new-card (card)
  (dict :card card :options (list nil nil nil nil) :base-slot -1 :alt -1 :active :base :xfade 0
        :base-sec -1 :alt-sec -1 :base-loop nil :alt-loop nil
        :orig-songs (list)
        :warp-mode :complex
        :transpose 0 :gain 1 :quantize true :mute false))

(def empty-session ()
  (dict :songs (list) :base 0 :cards (map new-card ss/cards) :clips (list) :repitch false))

;; Per-slice reactive projection of `self.session`: view subtrees read only the
;; slice they render (e.g. picking a Vocals option dirties `spores-ui.vocals`
;; alone — never Rhythm, Synths, the header, or the library sidebar).
(def-kind spores-ui
  :key ()
  :state ((songs :any :default (list))
          (base 0)
          (repitch false)
          (rhythm :any :default nil)
          (vocals :any :default nil)
          (synths :any :default nil)
          (wave-rev 0)))

;; Whether the session moved since `sync-hits!` last projected the cards in
;; Hit mode into the instance's document.
(def hits-dirty true)

;; Non-reactive mirrors of `self.session :clips` as O(1) hash maps so hot
;; 60 Hz ticks (`tick-positions!`, `tick-sections!`) and read-only view helpers
;; never scan lists or subscribe subtrees to `self.session`.
(def clip-id-cache (list))
(def clip-id-by-key (dict))
(def clip-key-by-id (dict))
(def clip-sec-memo (dict))
(def warp-cache (dict))
;; Per-(card, slot) 6-entry O(1) tick cache:
;; `slot-idx = card-index*2 + (0 for :base, 1 for :alt)` ->
;; `(list clip-id sec warp song-bpm secs-len)` so 60 Hz ticks do a single
;; `nth` check with zero list/dict/DB work while the playing clip is unchanged.
(def slot-tick-memo (list nil nil nil nil nil nil))

(def slot-memo-idx (card slot)
  (+ (* (card-index card) 2) (if (= slot :base) 0 1)))

(def clear-slot-tick-memo! ()
  (set! slot-tick-memo (list nil nil nil nil nil nil)))

(def clear-slot-memo-one! (card slot)
  (set! slot-tick-memo (set-nth slot-tick-memo (slot-memo-idx card slot) nil)))

;; Cache of `(role-idx hash orig)` track-slots already populated during this
;; session so switching quadrants never rescans `(audio-clips ti)` per segment.
(def populated-slots (list))

(def rebuild-clip-indexes! (clips)
  (let ((res (reduce |acc p|
               (if (and (list? p) (>= (len p) 2))
                 (let ((k (nth p 0)) (id (nth p 1)))
                   (list (merge (nth acc 0) k id)
                         (merge (nth acc 1) (str id) k)))
                 acc)
               (list (dict) (dict))
               clips)))
    (do (set! clip-id-cache clips)
        (set! clip-id-by-key (nth res 0))
        (set! clip-key-by-id (nth res 1))
        (set! clip-sec-memo (dict))
        (clear-slot-tick-memo!))))

(def sync-ui-session! (s)
  (let ((sess (if (map? s) s (empty-session)))
        (songs (let ((xs (get sess :songs))) (if (list? xs) xs (list))))
        (base (ss/num-or (get sess :base) 0))
        (rep (= (get sess :repitch) true))
        (cards (let ((cs (get sess :cards))) (if (list? cs) cs (list))))
        (clips (let ((cs (get sess :clips))) (if (list? cs) cs (list))))
        (r (or (first (filter |c| (= c.card :rhythm) cards)) (new-card :rhythm)))
        (v (or (first (filter |c| (= c.card :vocals) cards)) (new-card :vocals)))
        (sy (or (first (filter |c| (= c.card :synths) cards)) (new-card :synths))))
    (do (when (not (= clips clip-id-cache))
          (rebuild-clip-indexes! clips))
        (when (not (map? s))
          (do (set! populated-slots (list))
              (set! warp-cache (dict))
              (clear-slot-tick-memo!)))
        (when (not (= spores-ui.songs songs))
          (do (set! spores-ui.songs songs)
              (set! warp-cache (dict))
              (clear-slot-tick-memo!)))
        (when (not (= spores-ui.base base))
          (do (set! spores-ui.base base)
              (set! warp-cache (dict))
              (clear-slot-tick-memo!)))
        (when (not (= spores-ui.repitch rep)) (set! spores-ui.repitch rep))
        (when (not (= spores-ui.rhythm r)) (set! spores-ui.rhythm r))
        (when (not (= spores-ui.vocals v)) (set! spores-ui.vocals v))
        (when (not (= spores-ui.synths sy)) (set! spores-ui.synths sy)))))

;; Whether the instance's Hit projection (`self.hits`) can be stale after a
;; session edit: a card is in Hit mode, or one still is in the projection.
(def hits-in-play? (self s)
  (or (not (empty? self.hits))
      (and (map? s) (list? (get s :cards))
           (not (empty? (filter |c| (and (map? c) (map? (get c :hit)) (= (get (get c :hit) :on) true))
                                (get s :cards)))))))

;; The tick re-projects the hits (sync-hits!), and it sleeps while nothing
;; moves: an edit made while stopped wakes it, so Play never starts on the
;; section or transpose from before the edit.
(def set-session! (self s)
  (do (set! self.session s)
      (set! hits-dirty true)
      (when (hits-in-play? self s) (instance-tick-wake self))
      (sync-ui-session! s)))

(def bump-wave-rev! ()
  (set! spores-ui.wave-rev (+ spores-ui.wave-rev 1)))

(def ui-songs () spores-ui.songs)
(def ui-base () spores-ui.base)
(def ui-repitch? () spores-ui.repitch)
(def ui-wave-rev () spores-ui.wave-rev)

(def ui-song-of (i)
  (let ((songs spores-ui.songs))
    (if (and (>= i 0) (< i (len songs))) (nth songs i) nil)))

(def ui-base-song ()
  (ui-song-of spores-ui.base))

(def ui-card-of (card)
  (cond ((= card :rhythm) (or spores-ui.rhythm (new-card :rhythm)))
        ((= card :vocals) (or spores-ui.vocals (new-card :vocals)))
        (else (or spores-ui.synths (new-card :synths)))))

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
    (set-session! self (merge s :cards (set-nth s.cards (card-index c.card) c)))))

;; Saved per-segment clip ids: ((key clip-id) …) where key is "role:hash:seg".
(def session-clips (self)
  (let ((cs (get (session-of self) :clips)))
    (if (list? cs) cs (list))))

(def lookup-cached-clip-id (key)
  (get clip-id-by-key key))

(def lookup-clip-id (self key)
  (let ((cached (get clip-id-by-key key)))
    (if (number? cached)
      cached
      (let ((clips (session-clips self)))
        (if (= clips clip-id-cache)
          nil
          (do (rebuild-clip-indexes! clips)
              (get clip-id-by-key key)))))))

(def put-clip-id! (self key id)
  (let ((s (session-of self))
        (others (filter |p| (and (list? p) (not (= (first p) key))) (session-clips self)))
        (next (cons (list key id) others)))
    (do (set! clip-id-cache next)
        (set! clip-id-by-key (merge clip-id-by-key key id))
        (set! clip-key-by-id (merge clip-key-by-id (str id) key))
        (set! clip-sec-memo (dict))
        (set! self.session (merge s :clips next)))))

(def put-clip-ids! (self pairs)
  (when (not (empty? pairs))
    (let ((s (session-of self))
          (keys (map first pairs))
          (others (filter |p| (and (list? p) (empty? (filter |k| (= k (first p)) keys))) (session-clips self)))
          (next (append pairs others))
          (idx (reduce |acc p|
                 (list (merge (nth acc 0) (nth p 0) (nth p 1))
                       (merge (nth acc 1) (str (nth p 1)) (nth p 0)))
                 (list clip-id-by-key clip-key-by-id)
                 pairs)))
      (do (set! clip-id-cache next)
          (set! clip-id-by-key (nth idx 0))
          (set! clip-key-by-id (nth idx 1))
          (set! clip-sec-memo (dict))
          (set! self.session (merge s :clips next))))))

;; ── Slots ─────────────────────────────────────────────────────────────────

(def normalize-options-4 (opts)
  (let ((xs (if (list? opts) opts (list))))
    (map |i| (if (< i (len xs)) (nth xs i) nil) (range 4))))

(def card-slot (c i)
  (if (and (map? c) (list? c.options) (>= i 0) (< i (len c.options)))
    (nth c.options i)
    nil))

(def card-base-slot (c)
  (let ((b (if (map? c) (get c :base-slot) nil)))
    (if (number? b) b 0)))

(def slot-active? (c i)
  (let ((o (card-slot c i)))
    (and (not (= o nil))
         (if (= c.active :base)
           (= i (card-base-slot c))
           (= i c.alt)))))

(def occupied-slots (c)
  (filter |i| (not (= (card-slot c i) nil)) (range 4)))

(def next-empty-slot (c)
  (first (filter |i| (= (card-slot c i) nil) (range 4))))

(def first-other-slot (c exclude-i)
  (first (filter |i| (and (not (= i exclude-i)) (not (= (card-slot c i) nil))) (range 4))))

(def song-index-by-hash (songs hash)
  (if (not (string? hash))
    -1
    (let ((hit (first (filter |i| (= (get (nth songs i) :hash) hash) (range (len songs))))))
      (if (= hit nil) -1 hit))))

(def song-by-hash (songs hash)
  (let ((idx (song-index-by-hash songs hash)))
    (if (>= idx 0) (nth songs idx) nil)))

;; Resolve an option's song metadata by stable `:song-hash` first, falling back
;; to `:song` index for legacy sessions saved before `:song-hash`.
(def option-song (self o)
  (if (not (map? o))
    nil
    (let ((songs (get (session-of self) :songs))
          (h (get o :song-hash)))
      (or (song-by-hash songs h)
          (let ((idx (get o :song)))
            (if (number? idx) (song-of self idx) nil))))))

(def ui-option-song (o)
  (if (not (map? o))
    nil
    (let ((songs spores-ui.songs)
          (h (get o :song-hash)))
      (or (song-by-hash songs h)
          (let ((idx (get o :song)))
            (if (number? idx) (ui-song-of idx) nil))))))

;; The option deck `slot` (:base or :alt) of card c plays, or nil.
(def slot-option (c slot)
  (let ((i (if (= slot :base) (card-base-slot c) c.alt)))
    (card-slot c i)))

(def slot-song (self c slot)
  (option-song self (slot-option c slot)))

;; UI-sliced slot readers: subscribe only to `spores-ui.songs` (never `self.session`).
(def ui-slot-song (c slot)
  (ui-option-song (slot-option c slot)))

(def ui-slot-original? (c slot)
  (let ((song (ui-slot-song c slot)))
    (and song (card-song-original? c song.hash))))

(def ui-slot-stems (c slot)
  (let ((o (slot-option c slot))
        (song (ui-slot-song c slot)))
    (cond ((or (= o nil) (= song nil)) (list))
          ((card-song-original? c song.hash) (list song.hash))
          (else o.stems))))

(def ui-slot-roles (c slot)
  (let ((o (slot-option c slot))
        (song (ui-slot-song c slot)))
    (cond ((or (= o nil) (= song nil)) (list))
          ((card-song-original? c song.hash) (list "mix"))
          (else o.roles))))

(def ui-slot-sections (c slot)
  (let ((o (slot-option c slot))
        (song (ui-slot-song c slot)))
    (if (and o song) (cached-sections song.hash (ui-slot-roles c slot)) (list))))

(def ui-slot-section (c slot)
  (let ((n (get c (slot-sec-key slot)))
        (secs (ui-slot-sections c slot)))
    (if (and (>= n 0) (< n (len secs))) (nth secs n) nil)))

(def ui-slot-semitones (c slot)
  (let ((song (ui-slot-song c slot))
        (base (ui-base-song))
        (auto (if (and song base (not (= song.hash base.hash))) (ss/transpose-diff base.key song.key) 0)))
    (+ c.transpose auto)))

;; Per-(card, song-hash) original-track overrides: when a song's hash is
;; present in `c.orig-songs`, that card plays the song's full original mix
;; on track offset 0 instead of its separated stem(s).
(def card-orig-songs (c)
  (let ((xs (get c :orig-songs)))
    (if (list? xs) xs (list))))

(def card-song-original? (c hash)
  (and (string? hash)
       (> (len (filter |h| (= h hash) (card-orig-songs c))) 0)))

(def slot-original? (self c slot)
  (let ((song (slot-song self c slot)))
    (and song (card-song-original? c song.hash))))

;; The sample hash(es) a slot plays: the song's own original audio hash (on
;; track offset 0 alone) when toggled to full/original for this song on this
;; card, else the option's separated stem hash(es).
(def slot-stems (self c slot)
  (let ((o (slot-option c slot))
        (song (slot-song self c slot)))
    (cond ((or (= o nil) (= song nil)) (list))
          ((card-song-original? c song.hash) (list song.hash))
          (else o.stems))))

(def slot-roles (self c slot)
  (let ((o (slot-option c slot))
        (song (slot-song self c slot)))
    (cond ((or (= o nil) (= song nil)) (list))
          ((card-song-original? c song.hash) (list "mix"))
          (else o.roles))))

;; Cached playable sections by `"<hash>:<roles>"` (`dict` for O(1) lookup with
;; zero deep-cloning of section dicts on 60 Hz ticks).
(def sections-cache (dict))

(def cached-sections (hash roles)
  (let ((key (str hash ":" roles))
        (hit (get sections-cache key)))
    (if hit
      hit
      (let ((secs (ss/sections (song-doc hash) roles)))
        (do (set! sections-cache (merge sections-cache key secs)) secs)))))

(def slot-sections (self c slot)
  (let ((o (slot-option c slot)) (song (slot-song self c slot)))
    (if (and o song) (cached-sections song.hash (slot-roles self c slot)) (list))))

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
        (let ((bsong (option-song self base))
              (bdoc (if bsong (song-doc bsong.hash) nil))
              (broles (slot-roles self c :base))
              (aroles (slot-roles self c :alt))
              (blufs (ss/list-max (map |r| (ss/stem-loudness bdoc r) broles) -70)))
          (ss/lufs-trim blufs sec.lufs (first aroles)))))))

;; ── Per-segment clip management ───────────────────────────────────────────

(def sr-of (doc) (let ((sr (if doc (get doc :sample-rate) nil))) (if (number? sr) sr 44100)))

;; Sample rate of a sample file by hash (original tracks may differ in rate
;; from separated stems, e.g. 48 kHz original vs 44.1 kHz Demucs stems).
(def sr-cache (dict))

(def sample-rate-of (doc hash orig)
  (if (string? hash)
    (let ((hit (get sr-cache hash)))
      (if (number? hit)
        hit
        (let ((buf (if orig
                     (seq-sample-waveform (str "samples/" hash ".wav"))
                     (seq-sample-waveform (str "samples/" hash ".wav") :async true)))
              (bsr (if (map? buf) (get buf :sample-rate) nil))
              (sr (if (and (number? bsr) (> bsr 0)) bsr (sr-of doc))))
          (do (when (and (number? bsr) (> bsr 0))
                (set! sr-cache (merge sr-cache hash sr)))
              sr))))
    (sr-of doc)))

;; The song's playable span from its first downbeat to its last, seconds.
(def song-span (doc)
  (let ((downs (if doc (filter number? (get doc :downbeats)) (list))))
    (if (< (len downs) 2)
      (list 0 (if doc (/ (ss/num-or (get doc :duration-frames) 0) (sr-of doc)) 0))
      (list (first downs) (nth downs (- (len downs) 1))))))

(def clip-key (role-idx hash sec)
  (str role-idx ":" hash ":" (if sec sec.seg -1)))

;; Concise mixer/Clip-View label: "<Song> · <n> <section>" (with "(orig)"
;; when playing the full original mix instead of a separated stem).
(def segment-clip-name (song sec &optional (orig false))
  (let ((base-title (ss/song-label song))
        (title (if orig (str base-title " (orig)") base-title)))
    (if sec
      (let ((lbl (if (and (string? sec.label) (> (len sec.label) 0)) sec.label "seg")))
        (str title " · " (+ sec.n 1) " " lbl))
      title)))

;; Smallest non-negative slot row unoccupied on track `ti`.
(def next-free-slot (ti)
  (let ((used (filter number? (map |x| (get x :scene) (audio-clips ti)))))
    (reduce |cand _| (if (not (empty? (filter |u| (= u cand) used))) (+ cand 1) cand)
            0 (range (+ (len used) 1)))))

;; Bar-aligned clip geometry (start, loop, anchor, sample-bpm, warp markers)
;; for one segment, or the full song span when no sections were detected.
(def segment-clip-spec (doc song sec &optional (sr-override nil))
  (if sec
    (ss/segment-warp-spec doc sec song.native-bpm song.bpm sr-override)
    (let ((sr (if (and (number? sr-override) (> sr-override 0)) sr-override (sr-of doc)))
          (span (song-span doc))
          (lo (round (* (nth span 0) sr)))
          (hi (round (* (nth span 1) sr))))
      (dict :start lo :loop-start lo :loop-end hi :anchor lo
            :sample-bpm (max 20 (min 400 song.bpm))
            :markers (list)
            :beats 4))))

;; Locate an existing clip inside a pre-fetched `clips` list matching `saved-id`
;; or `(hash name)`. Places an unslotted clip into `next-slot`.
(def find-in-clips (ti clips saved-id hash name next-slot)
  (let ((by-id (if (number? saved-id)
                 (first (filter |x| (and (= x.id saved-id) (= x.source hash)) clips))
                 nil))
        (hit (if by-id by-id (first (filter |x| (and (= x.source hash) (= x.name name)) clips)))))
    (if hit
      (do (when (= (get hit :scene) nil)
            (audio-clip-set! ti hit.id :scene next-slot))
          hit.id)
      nil)))

;; Locate an existing clip on track `ti` matching saved `id` or `(hash name)`.
;; Places an unslotted clip (e.g. from an older project) into the next free slot.
(def find-existing-clip (ti saved-id hash name)
  (let ((clips (audio-clips ti))
        (by-id (if (number? saved-id)
                 (first (filter |x| (and (= x.id saved-id) (= x.source hash)) clips))
                 nil))
        (hit (if by-id by-id (first (filter |x| (and (= x.source hash) (= x.name name)) clips)))))
    (if hit
      (do (when (= (get hit :scene) nil)
            (audio-clip-set! ti hit.id :scene (next-free-slot ti)))
          hit.id)
      nil)))

(def apply-clip-warp-mode! (ti cid mode)
  (let ((wm (normalize-warp-mode mode)))
    (if (= wm :beats)
      (audio-clip-set! ti cid :warp :beats :preserve preserve-transients)
      (audio-clip-set! ti cid :warp wm))))

(def create-segment-clip! (ti song hash doc sec orig warp-mode slot-row name)
  (let ((sr (sample-rate-of doc hash orig))
        (spec (segment-clip-spec doc song sec sr))
        (wm (normalize-warp-mode warp-mode))
        (id (audio-clip-create ti hash :name name :scene slot-row)))
    (do (if (= wm :beats)
          (audio-clip-set! ti id
            :start spec.start
            :loop (list spec.loop-start spec.loop-end)
            :looping false
            :warp :beats
            :preserve preserve-transients
            :anchor spec.anchor
            :sample-bpm spec.sample-bpm
            :warp-marker-frames spec.markers)
          (audio-clip-set! ti id
            :start spec.start
            :loop (list spec.loop-start spec.loop-end)
            :looping false
            :warp wm
            :anchor spec.anchor
            :sample-bpm spec.sample-bpm
            :warp-marker-frames spec.markers))
        id)))

;; Ensure one bar-locked looped clip exists in a real slot on track `ti` for
;; `(song, hash, sec)`. Existing clips are reused untouched so Clip View
;; edits (loop brace, warp markers, sculpts, BPM) persist.
(def ensure-segment-clip! (self role-idx ti song hash doc sec &optional (orig false) (warp-mode :complex))
  (let ((key (clip-key role-idx hash sec))
        (name (segment-clip-name song sec orig))
        (existing (find-existing-clip ti (lookup-clip-id self key) hash name)))
    (if existing
      (do (when (not (= (lookup-clip-id self key) existing))
            (put-clip-id! self key existing))
          existing)
      (let ((id (create-segment-clip! ti song hash doc sec orig warp-mode (next-free-slot ti) name)))
        (do (put-clip-id! self key id)
            id)))))

(def slot-track-offsets (card)
  (if (= card :rhythm) (list 0 1) (list 0)))

(def slot-populated? (self role-idx hash orig first-sec)
  (let ((tag (list role-idx hash orig)))
    (and (not (empty? (filter |p| (= p tag) populated-slots)))
         (number? (lookup-clip-id self (clip-key role-idx hash first-sec))))))

(def mark-slot-populated! (role-idx hash orig)
  (let ((tag (list role-idx hash orig)))
    (when (empty? (filter |p| (= p tag) populated-slots))
      (set! populated-slots (cons tag populated-slots)))))

(def next-free-in (used start)
  (reduce |cand _| (if (not (empty? (filter |u| (= u cand) used))) (+ cand 1) cand)
          start (range (+ (len used) 1))))

;; Populate every playable segment clip of one rig track in a single
;; `(audio-clips ti)` pass and one batched `put-clip-ids!` session update,
;; wiring each segment clip's engine-level `:follow` to the next segment
;; (wrapping the last segment back to the first).
(def populate-track-clips! (self role-idx ti song hash doc secs orig wm)
  (let ((items (if (empty? secs) (list nil) secs))
        (first-sec (first items)))
    (when (not (slot-populated? self role-idx hash orig first-sec))
      (let ((clips (audio-clips ti))
            (used0 (filter number? (map |x| (get x :scene) clips)))
            (res (reduce |acc sec|
                   (let ((used (nth acc 0))
                         (added (nth acc 1))
                         (ids (nth acc 2))
                         (key (clip-key role-idx hash sec))
                         (name (segment-clip-name song sec orig))
                         (saved (lookup-clip-id self key))
                         (slot-row (next-free-in used 0))
                         (existing (find-in-clips ti clips saved hash name slot-row)))
                     (if existing
                       (list used
                             (if (= saved existing) added (cons (list key existing) added))
                             (append ids (list (list existing false))))
                       (let ((id (create-segment-clip! ti song hash doc sec orig wm slot-row name)))
                         (list (cons slot-row used)
                               (cons (list key id) added)
                               (append ids (list (list id true)))))))
                   (list used0 (list) (list))
                   items))
            (entries (nth res 2))
            (n (len entries)))
        (do (put-clip-ids! self (nth res 1))
            (for-each |i|
              (let ((cur-id (nth (nth entries i) 0))
                    (created (nth (nth entries i) 1))
                    (next-id (nth (nth entries (mod (+ i 1) n)) 0)))
                (if created
                  (audio-clip-set! ti cur-id :follow next-id)
                  ;; Upgrade legacy clips saved before engine follow actions.
                  (let ((clip (first (filter |x| (= x.id cur-id) clips))))
                    (when (and clip (= (get clip :follow) nil))
                      (audio-clip-set! ti cur-id :follow next-id :looping false)))))
              (range n))
            (mark-slot-populated! role-idx hash orig))))))

;; Eagerly populate every playable segment clip of `(c, slot)`'s current
;; song into consecutive free slots on its rig track(s).
(def populate-slot-clips! (self c slot)
  (let ((o (slot-option c slot))
        (song (slot-song self c slot))
        (doc (if song (song-doc song.hash) nil))
        (secs (slot-sections self c slot))
        (stems (slot-stems self c slot))
        (orig (slot-original? self c slot))
        (wm (card-warp-mode c)))
    (when (and o song)
      (for-each |k| (let ((role-idx (rig/slot-track c.card slot k))
                          (t (rig/rig-track self role-idx))
                          (hash (if (< k (len stems)) (nth stems k) nil)))
                      (when (and t hash)
                        (populate-track-clips! self role-idx t.index song hash doc secs orig wm)))
                (slot-track-offsets c.card)))))

;; ── Hit mode ──────────────────────────────────────────────────────────────

;; A card in Hit mode stops looping its section and steps through a sequence
;; of chops cut from that section:
;;   :rate        sixteenths per brick (1 = 1/16, 2 = 1/8, 4 = 1/4)
;;   :len         pattern length in bricks (4, 6, 8, 12, 16)
;;   :chops       chop bank size (8 or 16)
;;   :slice-mode  "grid" (equal cuts) or "onsets" (detected transients)
;;   :swing       50..66 percent (50 = straight)
;;   :steps       list of brick dicts (:type "chop"|"rest"|"tie", :pad, :rev, :stutter, :pitch)
(def hit-rates (list 1 2 4))
(def hit-lens (list 4 6 8 12 16))
(def hit-chop-modes
  (list (list 8 "grid") (list 16 "grid") (list 8 "onsets") (list 16 "onsets")))

(def hit-step-brick (pad)
  (dict :type "chop" :pad pad :rev false :stutter false :pitch 0))

(def normalize-hit-step (b chops)
  (if (not (map? b))
    (hit-step-brick 0)
    (let ((t (get b :type))
          (kind (cond ((= t "rest") "rest") ((= t "tie") "tie") (else "chop")))
          (p (ss/num-or (get b :pad) 0)))
      (dict :type kind
            :pad (chop/chop-wrap p (max 1 chops))
            :rev (= (get b :rev) true)
            :stutter (= (get b :stutter) true)
            :pitch (clamp (round (ss/num-or (get b :pitch) 0)) -12 12)))))

(def default-hit-steps (n chops)
  (map |i| (hit-step-brick (mod i (max 1 chops))) (range 0 (max 1 n))))

(def pad-hit-steps (steps target chops)
  (let ((norm (if (list? steps) (map |b| (normalize-hit-step b chops) steps) (list)))
        (have (len norm)))
    (if (>= have target)
      norm
      (append norm (map |i| (hit-step-brick (mod i (max 1 chops))) (range have target))))))

(def hit-of (c)
  (let ((h (if (map? c) (get c :hit) nil))
        (g |k d| (let ((v (if (map? h) (get h k) nil))) (if (= v nil) d v)))
        (rate (let ((r (round (ss/num-or (g :rate 2) 2)))) (if (or (= r 1) (= r 2) (= r 4)) r 2)))
        (n (let ((l (round (ss/num-or (g :len 8) 8)))) (if (or (= l 4) (= l 6) (= l 8) (= l 12) (= l 16)) l 8)))
        (chops (if (= (round (ss/num-or (g :chops 8) 8)) 16) 16 8))
        (mode (if (= (g :slice-mode "grid") "onsets") "onsets" "grid"))
        (swing (clamp (round (ss/num-or (g :swing 57) 57)) 50 66))
        (raw-steps (g :steps nil))
        (steps (if (and (list? raw-steps) (not (empty? raw-steps)))
                 (pad-hit-steps raw-steps (max 16 n) chops)
                 (default-hit-steps 16 chops))))
    (dict :on (= (g :on false) true)
          :rate rate :len n :chops chops :slice-mode mode :swing swing
          :steps steps)))

(def hit-on? (c) (get (hit-of c) :on))

(def hits-dirty? () hits-dirty)

(def hit-label (key v)
  (cond ((= key :rate) (cond ((= v 1) "1/16") ((= v 2) "1/8") (else "1/4")))
        ((= key :len) (str v " steps"))
        ((= key :swing) (str (round v) "%"))
        (else (str v))))

(def hit-chop-label (h)
  (str h.chops " " h.slice-mode))

(def hit-rate-options (map |v| (hit-label :rate v) hit-rates))
(def hit-len-options (map |v| (hit-label :len v) hit-lens))
(def hit-chop-options (map |m| (str (nth m 0) " " (nth m 1)) hit-chop-modes))

(def set-hit-rate-label! (self card lbl)
  (let ((hit (first (filter |v| (= (hit-label :rate v) lbl) hit-rates))))
    (when hit (set-hit! self card :rate hit))))

(def set-hit-len-label! (self card lbl)
  (let ((hit (first (filter |v| (= (hit-label :len v) lbl) hit-lens))))
    (when hit (set-hit! self card :len hit))))

(def set-hit-chop-label! (self card lbl)
  (let ((hit (first (filter |m| (= (str (nth m 0) " " (nth m 1)) lbl) hit-chop-modes))))
    (when hit
      (let ((c (card-of self card))
            (h (hit-of c))
            (c2 (merge c :hit (hit-of (dict :hit (merge h :chops (nth hit 0) :slice-mode (nth hit 1)))))))
        (do (put-card! self c2)
            (sync-hits! self))))))

;; Deterministic-friendly LCG seeded from wall-clock ms for Deal / Mutate.
(def hit-rng-seed 1337)

(def hit-rand-int (bound)
  (let ((seed (mod (+ (* (+ hit-rng-seed (mod (round (now-ms)) 65521)) 1103515245) 12345) 2147483647)))
    (do (set! hit-rng-seed seed)
        (if (<= bound 1) 0 (mod (floor (/ seed 65536)) bound)))))

;; Update one field of a card's Hit config; toggling :on stops/relaunches loops.
(def set-hit! (self card key value)
  (let ((c (card-of self card))
        (h (hit-of c))
        (h2 (merge h key value))
        (c2 (merge c :hit (hit-of (dict :hit h2)))))
    (do (if (= key :on) (refresh-card! self c2 nil) (put-card! self c2))
        (sync-hits! self))))

(def toggle-hit! (self card)
  (set-hit! self card :on (not (hit-on? (card-of self card)))))

(def cycle-in (choices cur)
  (let ((at (reduce |acc i| (if (= (nth choices i) cur) i acc) -1 (range 0 (len choices)))))
    (nth choices (mod (+ at 1) (len choices)))))

(def cycle-hit-rate! (self card)
  (set-hit! self card :rate (cycle-in hit-rates (get (hit-of (card-of self card)) :rate))))

(def cycle-hit-len! (self card)
  (set-hit! self card :len (cycle-in hit-lens (get (hit-of (card-of self card)) :len))))

(def cycle-hit-chops! (self card)
  (let ((c (card-of self card))
        (h (hit-of c))
        (next (cycle-in hit-chop-modes (list h.chops h.slice-mode)))
        (c2 (merge c :hit (hit-of (dict :hit (merge h :chops (nth next 0) :slice-mode (nth next 1)))))))
    (do (put-card! self c2)
        (sync-hits! self))))

(def set-hit-swing! (self card pct)
  (set-hit! self card :swing (clamp (round pct) 50 66)))

;; Update brick `slot` inside a card's Hit sequence.
(def update-hit-steps! (self card f)
  (let ((c (card-of self card))
        (h (hit-of c))
        (next-steps (f h)))
    (set-hit! self card :steps next-steps)))

(def stamp-hit-pad! (self card slot pad-idx)
  (update-hit-steps! self card |h|
    (let ((idx (chop/chop-wrap slot h.len)))
      (set-nth h.steps idx (hit-step-brick (chop/chop-wrap pad-idx h.chops))))))

(def clear-hit-step! (self card slot)
  (update-hit-steps! self card |h|
    (let ((idx (chop/chop-wrap slot h.len)))
      (set-nth h.steps idx (dict :type "rest" :pad 0 :rev false :stutter false :pitch 0)))))

(def toggle-hit-step-type! (self card slot target)
  (update-hit-steps! self card |h|
    (let ((idx (chop/chop-wrap slot h.len))
          (cur (nth h.steps idx))
          (next-type (if (= cur.type target) "chop" target)))
      (set-nth h.steps idx (merge cur :type next-type)))))

(def toggle-hit-step-flag! (self card slot key)
  (update-hit-steps! self card |h|
    (let ((idx (chop/chop-wrap slot h.len))
          (cur (nth h.steps idx)))
      (set-nth h.steps idx (merge cur :type "chop" key (not (= (get cur key) true)))))))

(def nudge-hit-step-pitch! (self card slot delta)
  (update-hit-steps! self card |h|
    (let ((idx (chop/chop-wrap slot h.len))
          (cur (nth h.steps idx))
          (next (clamp (+ cur.pitch delta) -12 12)))
      (set-nth h.steps idx (merge cur :type "chop" :pitch next)))))

;; Deal a musical groove biased toward 3-4 hero chops with repeats, ties & rests.
(def deal-hit-groove! (self card)
  (update-hit-steps! self card |h|
    (let ((n h.len)
          (ch h.chops)
          (pool (list 0
                      (hit-rand-int ch)
                      (hit-rand-int ch)
                      (hit-rand-int ch)))
          (built (reduce |acc i|
                   (let ((prev (if (empty? acc) nil (nth acc (- i 1))))
                         (r (hit-rand-int 100))
                         (brick
                           (cond
                             ((= i 0) (hit-step-brick (first pool)))
                             ((< r 14) (dict :type "rest" :pad 0 :rev false :stutter false :pitch 0))
                             ((and (< r 24) prev (= prev.type "chop"))
                              (dict :type "tie" :pad 0 :rev false :stutter false :pitch 0))
                             (else
                               (let ((pad (if (and prev (= prev.type "chop") (< (hit-rand-int 100) 25))
                                            prev.pad
                                            (nth pool (hit-rand-int (len pool)))))
                                     (rev (and (= i (- n 1)) (< (hit-rand-int 100) 45)))
                                     (stut (< (hit-rand-int 100) 12)))
                                 (dict :type "chop" :pad pad :rev rev :stutter stut :pitch 0))))))
                     (append acc (list brick)))
                   (list) (range 0 n))))
      (pad-hit-steps built 16 ch))))

;; Nudge one brick so a phrase evolves while keeping its hook.
(def mutate-hit-steps! (self card)
  (update-hit-steps! self card |h|
    (let ((idx (hit-rand-int h.len))
          (cur (nth h.steps idx))
          (r (hit-rand-int 100))
          (next (cond
                  ((< r 50)
                   (let ((d (if (= (hit-rand-int 2) 0) 1 -1)))
                     (merge cur :type "chop" :pad (chop/chop-wrap (+ cur.pad d) h.chops))))
                  ((< r 72)
                   (merge cur :type (if (= cur.type "rest") "chop" "rest")))
                  ((< r 88)
                   (merge cur :type "chop" :rev (not cur.rev)))
                  (else
                   (merge cur :type "chop" :stutter (not cur.stutter))))))
      (set-nth h.steps idx next))))

(def rotate-hit-steps! (self card dir)
  (update-hit-steps! self card |h|
    (let ((n h.len)
          (rot (map |i| (nth h.steps (chop/chop-wrap (+ i dir) n)) (range 0 n)))
          (tail (map |i| (nth h.steps i) (range n (len h.steps)))))
      (append rot tail))))

(def flip-hit-steps! (self card)
  (update-hit-steps! self card |h|
    (let ((n h.len)
          (rev (map |i| (nth h.steps (- (- n 1) i)) (range 0 n)))
          (tail (map |i| (nth h.steps i) (range n (len h.steps)))))
      (append rev tail))))

(def clear-hit-steps! (self card)
  (update-hit-steps! self card |h|
    (let ((rest (dict :type "rest" :pad 0 :rev false :stutter false :pitch 0)))
      (append (map |_| rest (range 0 h.len))
              (map |i| (nth h.steps i) (range h.len (len h.steps)))))))

;; Pick `count - 1` evenly spaced interior onset frames from `onsets`,
;; or nil when too few onsets exist in the chop.
(def pick-onset-cuts (onsets count)
  (let ((m (len onsets))
        (need (- count 1)))
    (if (or (< need 1) (< m need))
      nil
      (map |k| (nth onsets (min (- m 1) (floor (/ (* (+ k 1) m) count)))) (range 0 need)))))

;; Build a chop bank of `count` pads for one stem's section chop (`full`).
(def chop-bank-for (full count mode)
  (if (= mode "onsets")
    (let ((cuts (pick-onset-cuts (audio-clip-onsets full.track full.clip) count)))
      (if cuts (chop/chop-cuts full cuts) (chop/chop-split full count)))
    (chop/chop-split full count)))

;; The currently sounding brick index while transport plays (else -1).
(def hit-play-slot (c)
  (let ((b (audio-clip-clock-beat))
        (h (hit-of c)))
    (if (and h.on (number? b))
      (chop/chop-wrap (floor (/ (* 4 b) (max 1 h.rate))) h.len)
      -1)))

;; The nearest quantized brick index right now (for live Punch-In recording).
(def hit-quantized-slot (self card)
  (let ((b (audio-clip-clock-beat))
        (h (hit-of (card-of self card))))
    (if (number? b)
      (chop/chop-wrap (round (/ (* 4 b) (max 1 h.rate))) h.len)
      0)))

;; Zoomed segment waveform chop times: `(sel-start sel-end (t0 t1 ...))` in seconds.
(def hit-slice-times (self c sel-start sel-end)
  (let ((h (hit-of c))
        (n h.chops)
        (span (max 0.05 (- sel-end sel-start)))
        (grid (map |i| (+ sel-start (* (/ i n) span)) (range 0 n))))
    (if (not (= h.slice-mode "onsets"))
      (list sel-start sel-end grid)
      (let ((song (ui-slot-song c c.active))
            (sec (ui-slot-section c c.active))
            (stems (ui-slot-stems c c.active))
            (role-idx (rig/slot-track c.card c.active 0))
            (ti (rig/rig-track-index self role-idx))
            (hash (if (> (len stems) 0) (first stems) nil))
            (cid (if hash (lookup-cached-clip-id (clip-key role-idx hash sec)) nil))
            (clips (if (and (>= ti 0) (number? cid)) (audio-clips ti) (list)))
            (clip (first (filter |x| (= x.id cid) clips)))
            (sr (if (and clip (number? (get clip :sample-rate)) (> (get clip :sample-rate) 0))
                  (get clip :sample-rate)
                  (if song (sample-rate-of (song-doc song.hash) hash (ui-slot-original? c c.active)) 44100)))
            (onsets (if (and (>= ti 0) (number? cid)) (audio-clip-onsets ti cid) (list)))
            (cuts (pick-onset-cuts onsets n)))
        (if (and clip cuts)
          (list sel-start sel-end
                (cons sel-start (map |f| (/ (+ clip.start f) sr) cuts)))
          (list sel-start sel-end grid))))))

;; Immediately audition pad `pad-idx` of `card` across its active stem tracks.
(def audition-hit-pad! (self card pad-idx &key (rev false) (pitch 0))
  (let ((c (card-of self card))
        (h (hit-of c))
        (bpm (max 20 (ss/num-or transport.bpm 120)))
        (dur-sec (* (/ 60 bpm) (* h.rate 0.25) 0.95))
        (st (+ (slot-semitones self c c.active) pitch))
        (pairs (slot-clips self c c.active)))
    (for-each |p|
      (let ((full (chop/clip-chop (nth p 0) (nth p 1))))
        (when full
          (let ((pads (chop-bank-for full h.chops h.slice-mode))
                (pad (chop/chop-nth pads pad-idx)))
            (when pad
              (let ((span (if rev pad (chop/chop-sub full (- pad.offset full.offset) (- full.len (- pad.offset full.offset))))))
                (audio-clip-audition-slice span.track span.clip
                  :offset span.offset :len span.len :dur-sec dur-sec
                  :rate (if rev -1 1) :pitch st))))))
      pairs)))

;; Transient live orb scrub pad per card (`dict` card -> pad-idx-or-nil).
;; Kept out of `self.session` so gliding the orb never rebuilds the UI tree
;; or dirties saved session state; only discrete chop crossings call `sync-hits!`.
(def hit-scrub (dict))

(def hit-scrub-of (card)
  (let ((v (get hit-scrub card)))
    (if (number? v) v nil)))

(def set-hit-scrub! (self card pad)
  (let ((cur (hit-scrub-of card))
        (next (if (number? pad) (round pad) nil)))
    (when (not (= cur next))
      (do (set! hit-scrub (merge hit-scrub card next))
          (sync-hits! self)))))

;; The chop pad currently highlighted on `card`'s zoomed waveform: the orb's
;; scrub pad while held, else the playing brick's pad while transport plays,
;; else -1.
(def hit-active-pad (c)
  (let ((scrub (hit-scrub-of c.card)))
    (if (number? scrub)
      scrub
      (let ((slot (hit-play-slot c)))
        (if (< slot 0)
          -1
          (let ((h (hit-of c))
                (b (nth h.steps slot)))
            (if (and (map? b) (= b.type "chop"))
              b.pad
              ;; If this slot is a tie, walk backwards to the chop that owns it.
              (if (and (map? b) (= b.type "tie"))
                (reduce |acc k|
                  (if (>= acc 0)
                    acc
                    (let ((prev (nth h.steps (chop/chop-wrap (- slot k) h.len))))
                      (if (and (map? prev) (= prev.type "chop")) prev.pad -1)))
                  -1 (range 1 h.len))
                -1))))))))

;; What the generator needs to fire a card's hits (alez.spores.hits): its
;; settings, its steps, and one chop bank per stem track.
(def hit-entry (self c)
  (let ((h (hit-of c))
        (scrub (hit-scrub-of c.card))
        (banks (filter |x| (not (= x nil))
                 (map |p|
                   (let ((full (chop/clip-chop (nth p 0) (nth p 1))))
                     (if full
                       (dict :full full :pads (chop-bank-for full h.chops h.slice-mode))
                       nil))
                   (slot-clips self c c.active)))))
    (dict :on h.on
          :rate h.rate
          :len h.len
          :swing h.swing
          :pitch (slot-semitones self c c.active)
          :scrub scrub
          :steps (map |i| (nth h.steps i) (range 0 h.len))
          :banks banks)))

;; Project the cards in Hit mode into the instance's document (`self.hits`),
;; which its generator reads. Written only when it changed: a document edit
;; is a project edit.
;; Waits for the rig's tracks to be in place: a hit names the track it plays
;; on. (Not for the whole rig: the tracks' effects and the orb's mapping
;; come later and move no track.)
(def sync-hits! (self)
  (when (rig/rig-tracks-ready? self)
    (let ((want (map |card| (hit-entry self (card-of self card))
                     (filter |card| (hit-on? (card-of self card)) ss/cards))))
      (do (set! hits-dirty false)
          (when (not (= self.hits want)) (set! self.hits want))))))

;; Load the audio of a slot's section clips (a launch would; a hit does not).
(def preload-slot-clips! (self c slot)
  (for-each |p| (let ((hit (first (filter |x| (= x.id (nth p 1)) (audio-clips (nth p 0))))))
                  (when (and hit (string? hit.source)) (audio-clip-preload hit.source)))
            (slot-clips self c slot)))

;; ── Launching ─────────────────────────────────────────────────────────────

;; What each track was last launched with, ((track-index clip-id token) …): a
;; launch identical to the track's latest is skipped (a relaunch would
;; restart it). Anything launched on the track since (a mixer stop, a
;; mixer clip click, a deleted clip, a project load) moves its :requested
;; token, so the memo only holds while its own launch is the track's latest.
(def launched (list))

(def launch-current? (ti clip-id)
  (let ((hit (first (filter |p| (= (first p) ti) launched)))
        (st (audio-clip-status ti)))
    (and hit (= (nth hit 1) clip-id) (= (nth hit 2) st.requested))))

(def remember-launch! (ti clip-id token)
  (set! launched (cons (list ti clip-id token) (filter |p| (not (= (first p) ti)) launched))))

(def forget-launch! (ti)
  (set! launched (filter |p| (not (= (first p) ti)) launched)))

(def reset-launch-memo! ()
  (do (set! launched (list))
      (set! populated-slots (list))
      (set! warp-cache (dict))
      (set! clip-sec-memo (dict))
      (clear-slot-tick-memo!)))

(def invalidate-warp-cache! (card slot)
  (do (set! warp-cache (merge warp-cache (str card ":" slot) nil))
      (clear-slot-memo-one! card slot)))

;; Whether slot `slot` (:base or :alt) of card `c` is currently audible in the
;; crossfade (parking at xfade=0 stops :alt; parking at xfade=1 stops :base so
;; silent Complex phase vocoders do not burn audio CPU).
(def slot-audible? (c slot)
  (if (= slot :base)
    (and (not (= (slot-option c :base) nil)) (< c.xfade 0.999))
    (and (not (= (slot-option c :alt) nil)) (> c.xfade 0.001))))

(def stop-slot! (self c slot &optional (q :now))
  (for-each |k|
    (let ((ti (rig/rig-track-index self (rig/slot-track c.card slot k))))
      (when (>= ti 0)
        (let ((st (audio-clip-status ti)))
          (when (or st.clip st.armed-clip st.pending)
            (do (audio-clip-stop ti :quantize q)
                (forget-launch! ti))))))
    (slot-track-offsets c.card)))

(def slot-running? (self c slot)
  (let ((ti (rig/rig-track-index self (rig/slot-track c.card slot 0))))
    (if (>= ti 0)
      (let ((st (audio-clip-status ti)))
        (or (number? st.clip) (number? st.armed-clip) st.pending))
      false)))

;; The transport's launch quantize (the same one scene and clip launches
;; use): "off" switches at once.
(def launch-quantize ()
  (let ((lq transport.launch-quantize)) (if (and (string? lq) (not (= lq ""))) lq "1 bar")))

;; Whether a launch waits for the bar: the transport's launch quantize is a
;; bar (the card's Quantize on). Anything finer switches at once, in phase.
(def waits-for-bar? (c)
  (and c.quantize (= (launch-quantize) "1 bar")))

(def launch-clip! (ti clip quant in-phase beat)
  (if (number? beat)
    (audio-clip-launch ti clip :quantize quant :in-phase in-phase :from-beat beat)
    (audio-clip-launch ti clip :quantize quant :in-phase in-phase)))

;; Ensure all segment clips for `(c, slot)`'s current song exist in slots,
;; then launch the active segment's clip without timing overrides (its own
;; start, bar-aligned loop, anchor, sample BPM and warp markers drive it).
(def play-slot! (self c slot q &optional (from-beat nil) (force-in-phase false))
  (let ((o (slot-option c slot))
        (song (slot-song self c slot))
        (sec (slot-section self c slot))
        (doc (if song (song-doc song.hash) nil))
        (stems (slot-stems self c slot))
        (orig (slot-original? self c slot))
        (wm (card-warp-mode c))
        (quant (if q q :bar))
        (in-phase (or force-in-phase (and (= q nil) (not (waits-for-bar? c))))))
    (when (and o song)
      (if (hit-on? c)
        ;; Hit mode: the section's clips stay in their slots for the
        ;; generator to cut from, and nothing loops. No launch decodes the
        ;; stems, so they are loaded here: the first hit sounds.
        (do (populate-slot-clips! self c slot)
            (preload-slot-clips! self c slot)
            (stop-slot! self c slot :now))
      (do
        (populate-slot-clips! self c slot)
        (let ((beat (if (number? from-beat) from-beat (audio-clip-clock-beat))))
          (for-each |k| (let ((role-idx (rig/slot-track c.card slot k))
                              (t (rig/rig-track self role-idx))
                              (hash (if (< k (len stems)) (nth stems k) nil)))
                          (cond
                            ((and t hash)
                             (let ((cached (lookup-clip-id self (clip-key role-idx hash sec)))
                                   (clip (if (number? cached)
                                           cached
                                           (ensure-segment-clip! self role-idx t.index song hash doc sec orig wm))))
                               (when (not (launch-current? t.index clip))
                                 (remember-launch! t.index clip
                                   (launch-clip! t.index clip quant in-phase beat)))))
                            (t
                             (let ((st (audio-clip-status t.index)))
                               (when (or st.clip st.armed-clip st.pending)
                                 (do (audio-clip-stop t.index :quantize quant)
                                     (forget-launch! t.index)))))))
                    (slot-track-offsets c.card))))))))

;; The speed (pitch) each slot's tracks play at: the card's transpose plus,
;; for a song other than the base, the key match (getTransposeDiff).
(def slot-semitones (self c slot)
  (let ((song (slot-song self c slot))
        (base (song-of self (get (session-of self) :base)))
        (auto (if (and song base (not (= song.hash base.hash))) (ss/transpose-diff base.key song.key) 0)))
    (+ c.transpose auto)))

(def tape-of (self)
  (let ((ts self.tape-speed))
    (if (number? ts) (- 1 ts) 0)))

;; Whether changing BPM pitches every stem proportionally like tape / vinyl
;; varispeed (12·log2(bpm / base.native-bpm)), rather than time-stretching at
;; fixed pitch.
(def repitch? (self)
  (= (get (session-of self) :repitch) true))

(def varispeed-semitones (self &optional (bpm nil))
  (let ((base (song-of self (get (session-of self) :base)))
        (cur (if (number? bpm) bpm transport.bpm)))
    (if (and (repitch? self) base (number? base.native-bpm) (> base.native-bpm 0)
             (number? cur) (> cur 0))
      (* 12 (/ (log (/ cur base.native-bpm)) (log 2)))
      0)))

(def apply-pitch! (self c &optional (tape nil) (bpm nil))
  (let ((detune (if (number? tape)
                  (/ (ss/tape-speed-detune tape) 100)
                  (varispeed-semitones self bpm))))
    (for-each |slot| (let ((st (+ (slot-semitones self c slot) detune)))
                       (for-each |k| (let ((t (rig/rig-track self (rig/slot-track c.card slot k))))
                                       (when t (audio-track-pitch! t.index st)))
                                 (slot-track-offsets c.card)))
              (list :base :alt))))

(def last-repitch-bpm nil)

(def set-bpm! (self raw-bpm)
  (let ((bpm (max 20 (min 300 (round raw-bpm)))))
    (do (when (not (= bpm transport.bpm))
          (host-command "set-live-bpm" bpm))
        (when (repitch? self)
          (do (set! last-repitch-bpm bpm)
              (for-each |card| (apply-pitch! self (card-of self card) nil bpm) ss/cards))))))

(def toggle-repitch! (self)
  (let ((s (session-of self))
        (next (not (repitch? self))))
    (do (set-session! self (merge s :repitch next))
        (set! last-repitch-bpm (if next transport.bpm nil))
        (for-each |card| (apply-pitch! self (card-of self card)) ss/cards)
        next)))

(def sync-repitch-bpm! (self)
  (if (repitch? self)
    (let ((bpm transport.bpm))
      (when (and (number? bpm) (not (= bpm last-repitch-bpm)))
        (do (set! last-repitch-bpm bpm)
            (for-each |card| (apply-pitch! self (card-of self card) nil bpm) ss/cards))))
    (when (not (= last-repitch-bpm nil))
      (set! last-repitch-bpm nil))))

;; Each track's gain: crossfade side × LUFS trim, 0 where the slot's option
;; has no stem for the track (a borrowed stem plays on the drums track alone)
;; or the card is muted. Card volume lives on the card's group bus fader
;; (`b.volume`), shared with the mixer.
(def apply-gains! (self c)
  (let ((sides (ss/xfade-gains c.card c.xfade))
        (fader (if c.mute 0 1)))
    (for-each |slot| (let ((stems (slot-stems self c slot))
                           (side (if (= slot :base) (nth sides 0) (nth sides 1)))
                           (trim (slot-trim self c slot)))
                       (for-each |k| (let ((ti (rig/slot-track c.card slot k))
                                           (present (and (< k (len stems)) (nth stems k))))
                                       (rig/set-gain! self ti (if present (* fader side trim) 0)))
                                 (slot-track-offsets c.card)))
             (list :base :alt))))

(def refresh-card! (self c q &optional (from-beat nil))
  (let ((beat (if (number? from-beat) from-beat (audio-clip-clock-beat))))
    (do (put-card! self c)
        (invalidate-warp-cache! c.card :base)
        (invalidate-warp-cache! c.card :alt)
        (apply-gains! self c)
        (apply-pitch! self c)
        (if (slot-audible? c :base) (play-slot! self c :base q beat) (stop-slot! self c :base :now))
        (if (slot-audible? c :alt) (play-slot! self c :alt q beat) (stop-slot! self c :alt :now)))))

;; Every slot's gains, pitch and launch (an unchanged launch is kept: Play
;; starts each track's current clip from the top by itself).
(def start-all! (self)
  (let ((beat (audio-clip-clock-beat)))
    (for-each |card| (let ((c (card-of self card)))
                       (do (apply-gains! self c)
                           (apply-pitch! self c)
                           (if (slot-audible? c :base) (play-slot! self c :base nil beat) (stop-slot! self c :base :now))
                           (if (slot-audible? c :alt) (play-slot! self c :alt nil beat) (stop-slot! self c :alt :now))))
              ss/cards)))

;; ── Songs & per-card slots ────────────────────────────────────────────────

;; A slot's section index: `n` while valid; the base starts on its first
;; playable section (0), an alt slot on its loudest section.
(def default-sec (self c slot n)
  (let ((secs (slot-sections self c slot)))
    (cond ((and (>= n 0) (< n (len secs))) n)
          ((empty? secs) -1)
          ((= slot :base) 0)
          (else (let ((d (ss/default-section secs))) (if d d.n -1))))))

(def set-project-bpm! (bpm)
  (when (number? bpm) (set! transport.bpm (max 20 (min 300 (round bpm))))))

;; Ensure song `hash` lives in `s.songs` (loading and BPM-folding it if new).
;; Returns `(idx song is-first)` or nil when the sample has no stems.
(def ensure-song-in-session! (self hash title)
  (let ((s (session-of self))
        (existing-idx (song-index-by-hash s.songs hash)))
    (if (>= existing-idx 0)
      (list existing-idx (nth s.songs existing-idx) false)
      (let ((song (load-song hash title)))
        (if (= song nil)
          (do (status "Spores: that sample has no stems yet") nil)
          (let ((was-empty (empty? s.songs))
                (base (if was-empty nil (nth s.songs s.base)))
                (song2 (if base (merge song :bpm (ss/fold-bpm song.native-bpm base.native-bpm)) song))
                (idx (len s.songs)))
            (do (set-session! self (merge s :songs (append s.songs (list song2))))
                (when was-empty (set-project-bpm! song2.native-bpm))
                ;; Pre-warm stem waveforms off the UI thread so pointing at any
                ;; quadrant while holding z/x/c displays its waveform instantly.
                (for-each |p|
                  (when (and (list? p) (string? (nth p 1)))
                    (seq-sample-waveform (str "samples/" (nth p 1) ".wav") :async true))
                  song2.stems)
                (list idx song2 was-empty))))))))

(def find-matching-slot (c opt)
  (let ((hit (first (filter |i| (let ((o (card-slot c i)))
                                  (and o (= o.stems opt.stems)))
                            (range 4)))))
    (if (= hit nil) -1 hit)))

(def slot-audible-index? (c i)
  (or (and (= i (card-base-slot c)) (slot-audible? c :base))
      (and (= i c.alt) (slot-audible? c :alt))))

;; Place option `opt` into slot `idx` (0..3) of `card`.
;; - If the card had nothing playing, starts playing `idx` on `:base`.
;; - If `activate?` is true, cuts the card to `idx`.
;; - Otherwise preserves whatever is currently playing unless `idx` itself was
;;   an audible playing slot (in which case that playing deck refreshes to `opt`).
(def place-option-in-card! (self card opt idx activate? beat)
  (let ((c (card-of self card))
        (opts2 (set-nth (normalize-options-4 c.options) idx opt))
        (b0 (card-base-slot c))
        (was-empty (and (= (slot-option c :base) nil) (= (slot-option c :alt) nil)))
        (replaces-base (= idx b0))
        (replaces-alt (= idx c.alt)))
    (cond
      (was-empty
       (let ((c1 (merge c :options opts2 :base-slot idx :alt -1 :active :base :xfade 0
                          :base-loop nil :alt-loop nil :base-sec -1 :alt-sec -1))
             (c2 (merge c1 :base-sec (default-sec self c1 :base -1))))
         (refresh-card! self c2 nil beat)))
      (activate?
       (cond
         (replaces-base
          (let ((c1 (merge c :options opts2 :active :base :xfade 0 :base-loop nil :base-sec -1))
                (c2 (merge c1 :base-sec (default-sec self c1 :base -1))))
            (do (restore-slot-loop! self c :base)
                (refresh-card! self c2 nil beat))))
         (replaces-alt
          (let ((c1 (merge c :options opts2 :active :alt :xfade 1 :alt-loop nil :alt-sec -1))
                (c2 (merge c1 :alt-sec (default-sec self c1 :alt -1))))
            (do (restore-slot-loop! self c :alt)
                (refresh-card! self c2 nil beat))))
         (else
          (do (put-card! self (merge c :options opts2))
              (choose-option! self card idx)))))
      (replaces-base
       (let ((c1 (merge c :options opts2 :base-loop nil :base-sec -1))
             (c2 (merge c1 :base-sec (default-sec self c1 :base -1))))
         (do (restore-slot-loop! self c :base)
             (if (slot-audible? c2 :base)
               (refresh-card! self c2 nil beat)
               (put-card! self c2)))))
      (replaces-alt
       (let ((c1 (merge c :options opts2 :alt-loop nil :alt-sec -1))
             (c2 (merge c1 :alt-sec (default-sec self c1 :alt -1))))
         (do (restore-slot-loop! self c :alt)
             (if (slot-audible? c2 :alt)
               (refresh-card! self c2 nil beat)
               (put-card! self c2)))))
      (else
       (put-card! self (merge c :options opts2))))))

;; Clear slot `i` of `card`. Preserves playback with zero interruption unless
;; slot `i` was literally audible/playing on `card`. When it was the only
;; playing slot and `fallback?` is true, falls back to the first remaining
;; occupied slot (or stops cleanly if empty).
(def clear-card-slot! (self card i fallback?)
  (let ((c (card-of self card)))
    (if (= (card-slot c i) nil)
      false
      (let ((opts2 (set-nth (normalize-options-4 c.options) i nil))
            (b0 (card-base-slot c))
            (hit-base (= i b0))
            (hit-alt (= i c.alt))
            (base-was-audible (and hit-base (slot-audible? c :base)))
            (alt-was-audible (and hit-alt (slot-audible? c :alt)))
            (c1 (merge c
                  :options opts2
                  :base-slot (if hit-base -1 b0)
                  :base-sec (if hit-base -1 c.base-sec)
                  :base-loop (if hit-base nil c.base-loop)
                  :alt (if hit-alt -1 c.alt)
                  :alt-sec (if hit-alt -1 c.alt-sec)
                  :alt-loop (if hit-alt nil c.alt-loop))))
        (do (when hit-base (restore-slot-loop! self c :base))
            (when hit-alt (restore-slot-loop! self c :alt))
            (cond
              ((and (not base-was-audible) (not alt-was-audible))
           (do (put-card! self c1)
               (when hit-base (stop-slot! self c1 :base :now))
               (when hit-alt (stop-slot! self c1 :alt :now))
               true))
          ((and base-was-audible (not (= (slot-option c1 :alt) nil)) (slot-audible? c1 :alt))
           (let ((c2 (merge c1 :active :alt :xfade 1)))
             (do (put-card! self c2)
                 (apply-gains! self c2)
                 (stop-slot! self c2 :base :now)
                 true)))
          ((and alt-was-audible (not (= (slot-option c1 :base) nil)) (slot-audible? c1 :base))
           (let ((c2 (merge c1 :active :base :xfade 0)))
             (do (put-card! self c2)
                 (apply-gains! self c2)
                 (stop-slot! self c2 :alt :now)
                 true)))
          (else
            (let ((surviving (if fallback? (first (occupied-slots c1)) nil))
                  (beat (audio-clip-clock-beat)))
              (cond
                ((and (not (= surviving nil)) (= surviving c1.alt))
                 (do (refresh-card! self (merge c1 :active :alt :xfade 1) nil beat) true))
                ((and (not (= surviving nil)) (= surviving (card-base-slot c1)))
                 (do (refresh-card! self (merge c1 :active :base :xfade 0) nil beat) true))
                ((not (= surviving nil))
                 (let ((c2 (merge c1 :base-slot surviving :active :base :xfade 0 :base-loop nil :base-sec -1))
                       (c3 (merge c2 :base-sec (default-sec self c2 :base -1))))
                   (do (refresh-card! self c3 nil beat) true)))
                (else
                 (let ((c2 (merge c1 :active :base :xfade 0)))
                   (do (put-card! self c2)
                       (apply-gains! self c2)
                       (stop-slot! self c2 :base :now)
                       (stop-slot! self c2 :alt :now)
                       true))))))))))))

(def song-referenced? (cards hash)
  (not (empty?
         (filter |c|
           (not (empty?
                  (filter |o| (and (map? o) (= (get o :song-hash) hash))
                          (normalize-options-4 c.options))))
           cards))))

(def reindex-card-options (c songs)
  (merge c :options
    (map |o| (if (map? o)
               (let ((idx (song-index-by-hash songs (get o :song-hash))))
                 (if (>= idx 0) (merge o :song idx) o))
               nil)
         (normalize-options-4 c.options))))

;; Drop any song from `s.songs` that no card slot references anymore, keeping
;; the base song and remaining indices coherent without restarting playback.
(def prune-unused-songs! (self)
  (let ((s (session-of self))
        (kept (filter |x| (song-referenced? s.cards x.hash) s.songs)))
    (when (< (len kept) (len s.songs))
      (let ((old-base (if (and (>= s.base 0) (< s.base (len s.songs))) (nth s.songs s.base) nil))
            (new-base-idx (if old-base (song-index-by-hash kept old-base.hash) -1))
            (base2 (if (>= new-base-idx 0) new-base-idx 0))
            (base-changed (or (= old-base nil) (< new-base-idx 0)))
            (cards2 (map |c| (reindex-card-options
                               (merge c :orig-songs
                                 (filter |h| (>= (song-index-by-hash kept h) 0) (card-orig-songs c)))
                               kept)
                         s.cards)))
        (do (set-session! self (merge s :songs kept :base base2 :cards cards2))
            (when base-changed
              (for-each |card| (apply-pitch! self (card-of self card)) ss/cards)))))))

;; Every sample hash a card slot can still play: each option's stems and its
;; song's own audio (the slot toggled to the original mix).
(def live-clip-sources (self)
  (reduce |acc c|
    (reduce |a o|
      (if (map? o)
        (let ((song (option-song self o))
              (stems (let ((st (get o :stems))) (if (list? st) st (list)))))
          (append a (if song (cons song.hash stems) stems)))
        a)
      acc
      (normalize-options-4 c.options))
    (list)
    (get (session-of self) :cards)))

;; Delete the rig clips of stems no card slot holds any more, and forget
;; their ids. A clip keeps its decoded stem in memory for as long as it
;; exists (the host frees a source when its last clip goes), so without
;; this every song ever dragged in stays resident after it is swapped out.
;; Only clips Spores made (the session's :clips) are touched; a stem put
;; back later gets fresh clips from `populate-slot-clips!`. Returns how
;; many clips were deleted.
(def release-orphan-clips! (self)
  (if (not (rig/rig-tracks-ready? self))
    0
    (let ((live (live-clip-sources self))
          (found (reduce |acc t|
                   (reduce |a x| (merge a (str x.id) (list t.index x.source)) acc (audio-clips t.index))
                   (dict)
                   (rig/rig-tracks self)))
          (orphan? (lambda (p)
                     (let ((hit (get found (str (nth p 1)))))
                       (and hit (empty? (filter |h| (= h (nth hit 1)) live))))))
          (entries (filter |p| (and (list? p) (>= (len p) 2)) (session-clips self)))
          (gone (filter orphan? entries)))
      (if (empty? gone)
        0
        (let ((kept (filter |p| (not (orphan? p)) entries)))
          (do (for-each |p| (audio-clip-delete! (nth (get found (str (nth p 1))) 0) (nth p 1)) gone)
              (set! populated-slots (list))
              (set! warp-cache (dict))
              (rebuild-clip-indexes! kept)
              (set! self.session (merge (session-of self) :clips kept))
              (len gone)))))))

;; Add a song (hash) to the session and place its stem into ALL three cards
;; (used when dropping a song onto the Spore orb or activating from the sidebar).
;; Places into each card's next empty slot (or replaces slot 3 when full),
;; skipping cards that already hold that stem.
(def add-song! (self hash title)
  (let ((ensured (ensure-song-in-session! self hash title)))
    (if (= ensured nil)
      false
      (let ((idx (nth ensured 0))
            (songs (analysed-songs self))
            (beat (audio-clip-clock-beat))
            (added (reduce |any card|
                     (let ((c (card-of self card))
                           (opt (ss/option-for-song songs idx card)))
                       (if (and opt (< (find-matching-slot c opt) 0))
                         (let ((empty (next-empty-slot c))
                               (target (if (= empty nil) 3 empty)))
                           (do (place-option-in-card! self card opt target false beat)
                               true))
                         any))
                     false
                     ss/cards)))
        (do (when added (release-orphan-clips! self))
            added)))))

;; Add a song's stem ONLY to `card`:
;; - When `target-slot` is 0..3: place directly in that exact slot (replaces it
;;   if occupied; plays immediately only if `card` was empty or `target-slot`
;;   was already playing).
;; - When `target-slot` is nil (dropped on card body): if that stem is already
;;   in `card`, cut to it; otherwise place in `card`'s next empty slot (or
;;   replace slot 3 if full) and cut to it.
(def add-song-to-card! (self card hash title &optional (target-slot nil))
  (let ((ensured (ensure-song-in-session! self hash title)))
    (if (= ensured nil)
      false
      (let ((idx (nth ensured 0))
            (songs (analysed-songs self))
            (c (card-of self card))
            (opt (ss/option-for-song songs idx card))
            (beat (audio-clip-clock-beat)))
        (if (= opt nil)
          (do (status "Spores: that song has no usable stem") false)
          (if (and (number? target-slot) (>= target-slot 0) (< target-slot 4))
            (do (place-option-in-card! self card opt target-slot false beat)
                (release-orphan-clips! self)
                true)
            (let ((existing (find-matching-slot c opt)))
              (if (>= existing 0)
                (do (choose-option! self card existing) true)
                (let ((empty (next-empty-slot c))
                      (slot-idx (if (= empty nil) 3 empty)))
                  (do (place-option-in-card! self card opt slot-idx true beat)
                      (release-orphan-clips! self)
                      true))))))))))

(def remap-swap (idx a b)
  (cond ((= idx a) b) ((= idx b) a) (else idx)))

;; Drag a clip slot from `(src-card, src-slot)` to `(dst-card, dst-slot)`:
;; - Same card: swaps `src-slot` and `dst-slot` while updating `base-slot`/`alt`
;;   to follow the moved clips with zero audio interruption.
;; - Different card: moves the clip (preserving its stem audio and type; or
;;   primary stem if dragging 2-stem Rhythm into 1-track Vocals/Synths) into
;;   `dst-slot` (or `dst-card`'s next empty slot / slot 3 if `dst-slot` is nil).
(def move-slot! (self src-card src-slot dst-card &optional (dst-slot nil))
  (let ((sc (card-of self src-card))
        (opt (card-slot sc src-slot)))
    (cond
      ((= opt nil) false)
      ((= src-card dst-card)
       (if (or (not (number? dst-slot)) (< dst-slot 0) (>= dst-slot 4) (= src-slot dst-slot))
         false
         (let ((opts0 (normalize-options-4 sc.options))
               (dst-opt (nth opts0 dst-slot))
               (opts1 (set-nth (set-nth opts0 src-slot dst-opt) dst-slot opt))
               (b0 (card-base-slot sc))
               (b1 (remap-swap b0 src-slot dst-slot))
               (a1 (remap-swap sc.alt src-slot dst-slot)))
           (do (put-card! self (merge sc :options opts1 :base-slot b1 :alt a1))
               true))))
      (else
        (let ((dc (card-of self dst-card))
              (adapted (ss/adapt-option-for-card opt dst-card))
              (target (if (and (number? dst-slot) (>= dst-slot 0) (< dst-slot 4))
                        dst-slot
                        (let ((empty (next-empty-slot dc)))
                          (if (= empty nil) 3 empty))))
              (was-playing (slot-audible-index? sc src-slot))
              (beat (audio-clip-clock-beat)))
          (do (clear-card-slot! self src-card src-slot false)
              (place-option-in-card! self dst-card adapted target was-playing beat)
              (prune-unused-songs! self)
              (release-orphan-clips! self)
              true))))))

;; Delete one slot from `card` (right-click -> Remove Stem), preserving
;; playback unless that exact slot is playing. Prunes the song from `s.songs`
;; if no card references it anymore.
(def remove-card-slot! (self card i)
  (let ((ok (clear-card-slot! self card i true)))
    (do (when ok (do (prune-unused-songs! self) (release-orphan-clips! self)))
        ok)))

;; Make song i the base: its tempo and key lead, the others refold.
(def refold (x base)
  (merge x :bpm (if (= x.hash base.hash) x.native-bpm (ss/fold-bpm x.native-bpm base.native-bpm))))

;; After refolding tempos (set-base!), update any already-created segment
;; clips whose song's fold changed so their sample-bpm, warp markers and
;; segment bounds match the new fold without altering their `:looping` state.
(def refold-track-clips! (self role-idx ti doc song hash secs orig)
  (let ((sr (sample-rate-of doc hash orig))
        (clips (audio-clips ti)))
    (for-each |sec|
      (let ((cid (lookup-clip-id self (clip-key role-idx hash sec)))
            (hit (if (number? cid) (first (filter |x| (= x.id cid) clips)) nil)))
        (when hit
          (let ((spec (segment-clip-spec doc song sec sr)))
            (audio-clip-set! ti cid
              :loop (list spec.loop-start spec.loop-end)
              :looping (= (get hit :looping) true)
              :sample-bpm spec.sample-bpm
              :warp-marker-frames spec.markers))))
      secs)))

(def refold-existing-clips! (self)
  (let ((songs (get (session-of self) :songs)))
    (for-each |song|
      (let ((doc (song-doc song.hash)))
        (for-each |card|
          (for-each |slot|
            (for-each |k|
              (let ((role-idx (rig/slot-track card slot k))
                    (t (rig/rig-track self role-idx)))
                (when t
                  (do (for-each |r|
                        (let ((hash (ss/song-stem song r)))
                          (when hash
                            (refold-track-clips! self role-idx t.index doc song hash
                              (cached-sections song.hash (list r)) false)))
                        (list "drums" "bass" "vocals" "other"))
                      (when (= k 0)
                        (refold-track-clips! self role-idx t.index doc song song.hash
                          (cached-sections song.hash (list "mix")) true)))))
              (slot-track-offsets card))
            (list :base :alt))
          ss/cards))
      songs)))

;; Set song `i` as the session base (tempo and key reference) while preserving
;; every card's custom slots and cross-card stems.
(def set-base! (self i)
  (let ((s (session-of self)) (base (song-of self i)))
    (when base
      (let ((songs (map |x| (refold x base) s.songs)))
        (do (set-session! self (merge s :base i :songs songs))
            (set-project-bpm! base.native-bpm)
            (refold-existing-clips! self)
            (for-each |card| (apply-pitch! self (card-of self card)) ss/cards))))))

;; Remove song `i` from the session. Clears its slots from every card without
;; switching or interrupting playback on any card that is playing a different
;; song; only cards literally playing the removed song fall back to another slot.
(def remove-song! (self i)
  (let ((s (session-of self)))
    (when (and (>= i 0) (< i (len s.songs)))
      (let ((removed (nth s.songs i))
            (base-changed (= s.base i)))
        (do
          (for-each |card|
            (let ((c (card-of self card)))
              (for-each |k|
                (let ((o (card-slot c k)))
                  (when (and o (or (= (get o :song-hash) removed.hash) (= (get o :song) i)))
                    (clear-card-slot! self card k true)))
                (range 4)))
            ss/cards)
          (let ((s2 (session-of self))
                (songs2 (filter |x| (not (= x.hash removed.hash)) s2.songs))
                (base2 (if (empty? songs2)
                         0
                         (if (> s2.base i) (- s2.base 1) (if (= s2.base i) 0 s2.base))))
                (cards2 (map |c| (reindex-card-options
                                   (merge c :orig-songs (filter |h| (not (= h removed.hash)) (card-orig-songs c)))
                                   songs2)
                             s2.cards)))
            (do (set-session! self (merge s2 :songs songs2 :base base2 :cards cards2))
                (when base-changed
                  (for-each |card| (apply-pitch! self (card-of self card)) ss/cards))
                (release-orphan-clips! self))))))))

;; ── Cards ─────────────────────────────────────────────────────────────────

;; Option i on a card (a click on its chip, or the orb in card mode, spec
;; §2.6): cuts cleanly to slot `i` (using `:base` if `i` is `base-slot` or
;; `:base` is empty, otherwise loading into `:alt` on its loudest section).
;; Choosing what already plays does nothing.
(def choose-option! (self card i)
  (let ((c (card-of self card))
        (opt (card-slot c i))
        (b0 (card-base-slot c)))
    (cond
      ((= opt nil) false)
      ((= i b0)
       (if (and (= c.active :base) (= c.xfade 0))
         false
         (let ((c2 (merge c :active :base :xfade 0)))
           (do (put-card! self c2)
               (invalidate-warp-cache! card :base)
               (apply-gains! self c2)
               (apply-pitch! self c2)
               (play-slot! self c2 :base nil)
               (stop-slot! self c2 :alt :now)
               true))))
      ((= i c.alt)
       (if (and (= c.active :alt) (= c.xfade 1))
         false
         (let ((c2 (merge c :active :alt :xfade 1)))
           (do (put-card! self c2)
               (invalidate-warp-cache! card :alt)
               (apply-gains! self c2)
               (apply-pitch! self c2)
               (play-slot! self c2 :alt nil)
               (stop-slot! self c2 :base :now)
               true))))
      ((= (slot-option c :base) nil)
       (let ((c2 (merge c :base-slot i :active :base :xfade 0 :base-loop nil :base-sec -1))
             (c3 (merge c2 :base-sec (default-sec self c2 :base -1))))
         (do (restore-slot-loop! self c :base)
             (put-card! self c3)
             (invalidate-warp-cache! card :base)
             (apply-gains! self c3)
             (apply-pitch! self c3)
             (play-slot! self c3 :base nil)
             (stop-slot! self c3 :alt :now)
             true)))
      (else
        (let ((c2 (merge c :alt i :active :alt :xfade 1 :alt-loop nil :alt-sec -1))
              (c3 (merge c2 :alt-sec (default-sec self c2 :alt -1))))
          (do (restore-slot-loop! self c :alt)
              (put-card! self c3)
              (invalidate-warp-cache! card :alt)
              (apply-gains! self c3)
              (apply-pitch! self c3)
              (play-slot! self c3 :alt nil)
              (stop-slot! self c3 :base :now)
              true))))))

;; a/s/d: the card's next occupied option, keeping the section label where the
;; next song has one (useShuffleSwap).
(def shuffle! (self card)
  (let ((c (card-of self card))
        (occ (occupied-slots c)))
    (when (> (len occ) 1)
      (let ((cur (if (= c.active :base) (card-base-slot c) c.alt))
            (pos-hit (first (filter |k| (= (nth occ k) cur) (range (len occ)))))
            (pos (if (= pos-hit nil) 0 pos-hit))
            (next (nth occ (mod (+ pos 1) (len occ))))
            (label (let ((sec (or (playing-section self c c.active) (slot-section self c c.active))))
                     (if sec sec.label ""))))
        (if (= next (card-base-slot c))
          (choose-option! self card next)
          (let ((c2 (merge c :alt next :active :alt :xfade 1 :alt-loop nil :alt-sec -1))
                (secs (slot-sections self c2 :alt))
                (same (first (filter |s| (= s.label label) secs)))
                (n (if same same.n (default-sec self c2 :alt -1))))
            (do (restore-slot-loop! self c :alt)
                (refresh-card! self (merge c2 :alt-sec n) nil))))))))

;; Restore `(c, slot)`'s looped segment clip back to its full segment bounds
;; with `:looping false` so engine follow actions resume whenever Loop is
;; cleared or the user navigates away from a looped segment.
(def restore-slot-loop! (self c slot)
  (when (not (= (get c (slot-loop-key slot)) nil))
    (let ((song (slot-song self c slot))
          (doc (if song (song-doc song.hash) nil))
          (orig (slot-original? self c slot))
          (sr (sample-rate-of doc (if song song.hash nil) orig))
          (sec (or (playing-section self c slot) (slot-section self c slot))))
      (when (and song sec)
        (let ((spec (segment-clip-spec doc song sec sr))
              (c-sec (merge c (slot-sec-key slot) sec.n)))
          (for-each |p| (audio-clip-set! (nth p 0) (nth p 1)
                          :start spec.start
                          :loop (list spec.loop-start spec.loop-end)
                          :looping false)
                    (slot-clips self c-sec slot)))))))

;; Jump the selected slot to section n (q/w/e + digit, or a click on the
;; waveform). Clicking the section that plays again toggles a tight 4-bar loop.
(def set-section! (self card n)
  (let ((c (card-of self card))
        (slot c.active)
        (secs (slot-sections self c slot))
        (cur (or (playing-section self c slot) (slot-section self c slot)))
        (cur-n (if cur cur.n (get c (slot-sec-key slot)))))
    (when (and (>= n 0) (< n (len secs)))
      (if (and (= n cur-n) (= (get c (slot-loop-key slot)) nil))
        (toggle-loop! self card)
        (do (restore-slot-loop! self c slot)
            (refresh-slot! self (merge c (slot-sec-key slot) n (slot-loop-key slot) nil) slot))))))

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

;; Arrows step the active section (wrapping).
(def step-section! (self card d)
  (let ((c (card-of self card)) (slot c.active)
        (secs (slot-sections self c slot))
        (cur (or (playing-section self c slot) (slot-section self c slot)))
        (n (if cur cur.n (get c (slot-sec-key slot)))))
    (when (> (len secs) 0)
      (let ((m (mod (+ (max n 0) d (len secs)) (len secs))))
        (do (restore-slot-loop! self c slot)
            (refresh-slot! self
              (merge c (slot-sec-key slot) m (slot-loop-key slot) nil)
              slot))))))

;; A bar-aligned loop of `bars` transport bars inside `sec`, using the clip's
;; live warp markers (so ÷2 / ×2 and user marker edits stay bar-accurate).
(def clip-markers (ti clip)
  (let ((hit (first (filter |x| (= x.id clip) (audio-clips ti))))
        (ms (if hit (get hit :warp-marker-frames) nil)))
    (if (list? ms) ms (list))))

(def section-loop-frames (doc song sec bars markers &optional (sr-override nil))
  (let ((spec (segment-clip-spec doc song sec sr-override))
        (ms (if (and (list? markers) (>= (len markers) 2)) markers spec.markers))
        (target-beats (* bars 4))
        (exact (first (filter |m| (>= (nth m 1) (- target-beats 0.01)) ms))))
    (if (and exact (> (nth exact 0) spec.loop-start))
      (list spec.loop-start (min (nth exact 0) spec.loop-end))
      (let ((sr (if (and (number? sr-override) (> sr-override 0)) sr-override (sr-of doc)))
            (len-s (* bars 4 (/ 60 (max 20 song.bpm))))
            (hi (min spec.loop-end (round (* (+ sec.downbeat len-s) sr)))))
        (list spec.loop-start (max (+ spec.loop-start 1) hi))))))

;; Narrow the active segment clip to a 4-bar loop (updating the clip itself,
;; so Clip View's loop brace moves live), or restore its full unlooped
;; segment so engine follow actions resume.
(def toggle-loop! (self card)
  (let ((c (card-of self card)) (slot c.active)
        (lp (get c (slot-loop-key slot)))
        (song (slot-song self c slot))
        (doc (if song (song-doc song.hash) nil))
        (orig (slot-original? self c slot))
        (sr (sample-rate-of doc (if song song.hash nil) orig))
        (sec (or (playing-section self c slot) (slot-section self c slot))))
    (when (and song sec)
      (if lp
        (let ((spec (segment-clip-spec doc song sec sr))
              (c2 (merge c (slot-sec-key slot) sec.n (slot-loop-key slot) nil)))
          (do (put-card! self c2)
              (for-each |p| (audio-clip-set! (nth p 0) (nth p 1)
                              :start spec.start
                              :loop (list spec.loop-start spec.loop-end)
                              :looping false)
                        (slot-clips self c2 slot))))
        (let ((c-sec (merge c (slot-sec-key slot) sec.n))
              (active-clips (slot-clips self c-sec slot))
              (first-pair (first active-clips))
              (ms (if first-pair (clip-markers (nth first-pair 0) (nth first-pair 1)) (list)))
              (frames (section-loop-frames doc song sec 4 ms sr))
              (lo (nth frames 0))
              (hi (nth frames 1))
              (c2 (merge c-sec (slot-loop-key slot) (list (/ lo sr) (/ (- hi lo) sr)))))
          (do (put-card! self c2)
              (for-each |p| (audio-clip-set! (nth p 0) (nth p 1)
                              :start lo
                              :loop (list lo hi)
                              :looping true)
                        active-clips)))))))

;; A custom loop on the active segment clip: start and length in seconds.
(def set-loop! (self card start len)
  (let ((c (card-of self card)) (slot c.active)
        (song (slot-song self c slot))
        (doc (if song (song-doc song.hash) nil))
        (orig (slot-original? self c slot))
        (sr (sample-rate-of doc (if song song.hash nil) orig))
        (sec (or (playing-section self c slot) (slot-section self c slot)))
        (dur (max 0.25 len))
        (lo (round (* (max 0 start) sr)))
        (hi (round (* (+ (max 0 start) dur) sr)))
        (c2 (merge c
              (slot-sec-key slot) (if sec sec.n (get c (slot-sec-key slot)))
              (slot-loop-key slot) (list (max 0 start) dur))))
    (when song
      (do (put-card! self c2)
          (for-each |p| (audio-clip-set! (nth p 0) (nth p 1)
                          :start lo
                          :loop (list lo hi)
                          :looping true)
                    (slot-clips self c2 slot))))))

;; ── Loop at the playhead (the card's loop button) ─────────────────────────
;;
;; Like the transport's loop button: engaging it loops the active stem
;; around where it plays NOW (60% into a segment loops from there), on a
;; grid of the chosen length counted from the segment's downbeat in the
;; clip's own (warped) beats. The clip is relaunched legato, so the stem
;; keeps playing through the switch. Changing the length while looping
;; re-places the loop around the playhead, as the transport does.

;; Loop lengths in transport beats (4/4: a bar is 4).
(def card-loop-lengths
  (list (dict :label "1/4" :beats 1) (dict :label "1/2" :beats 2)
        (dict :label "1bar" :beats 4) (dict :label "2bar" :beats 8)
        (dict :label "4bar" :beats 16) (dict :label "8bar" :beats 32)))

(def card-loop-index (c)
  (let ((i (get c :loop-len)))
    (if (number? i) (clamp (round i) 0 (- (len card-loop-lengths) 1)) 4)))

(def card-loop-label (c) (get (nth card-loop-lengths (card-loop-index c)) :label))
(def card-loop-beats (c) (get (nth card-loop-lengths (card-loop-index c)) :beats))

;; Piecewise-linear y at x through `pairs` (sorted on column xi), extending
;; the end segments past either end. nil with fewer than two pairs.
(def pairs-interp (pairs x xi yi)
  (let ((n (len pairs)))
    (if (< n 2)
      nil
      (let ((i (reduce |acc k| (if (<= (nth (nth pairs k) xi) x) k acc) 0 (range (- n 1))))
            (a (nth pairs i))
            (b (nth pairs (+ i 1)))
            (span (- (nth b xi) (nth a xi))))
        (if (<= (abs span) 0.000001)
          (nth a yi)
          (+ (nth a yi) (* (- x (nth a xi)) (/ (- (nth b yi) (nth a yi)) span))))))))

;; The [lo hi) source frames of a `beats`-long loop holding `pos-frame`,
;; on the segment's beat grid (its warp markers; the song tempo without).
(def playhead-loop-frames (spec markers pos-frame beats sr bpm)
  (let ((ms (if (and (list? markers) (>= (len markers) 2)) markers spec.markers))
        (fpb (/ (* sr 60) (max 20 bpm)))
        (origin spec.loop-start)
        (to-beat |f| (let ((b (pairs-interp ms f 0 1))) (if (number? b) b (/ (- f origin) fpb))))
        (to-frame |b| (let ((f (pairs-interp ms b 1 0))) (if (number? f) f (+ origin (* b fpb)))))
        (b0 (to-beat origin))
        (pb (to-beat pos-frame))
        (start-b (+ b0 (* beats (floor (/ (- pb b0) beats)))))
        (lo (max spec.loop-start (round (to-frame start-b))))
        (hi (min spec.loop-end (round (to-frame (+ start-b beats))))))
    (list lo (max (+ lo 1) hi))))

(def loop-at-playhead! (self card)
  (let ((c (card-of self card)) (slot c.active)
        (song (slot-song self c slot))
        (doc (if song (song-doc song.hash) nil))
        (orig (slot-original? self c slot))
        (sr (sample-rate-of doc (if song song.hash nil) orig))
        (sec (or (playing-section self c slot) (slot-section self c slot)))
        (pos (slot-position self c slot)))
    (when (and song sec)
      (let ((c-sec (merge c (slot-sec-key slot) sec.n))
            (spec (segment-clip-spec doc song sec sr))
            (clips (slot-clips self c-sec slot))
            (first-pair (first clips))
            (ms (if first-pair (clip-markers (nth first-pair 0) (nth first-pair 1)) (list)))
            (raw (if (number? pos) (round (* pos sr)) spec.loop-start))
            (pf (if (and (>= raw spec.loop-start) (< raw spec.loop-end)) raw spec.loop-start))
            (frames (playhead-loop-frames spec ms pf (card-loop-beats c) sr song.bpm))
            (lo (nth frames 0))
            (hi (nth frames 1))
            (c2 (merge c-sec (slot-loop-key slot) (list (/ lo sr) (/ (- hi lo) sr)))))
        (do (put-card! self c2)
            (for-each |p| (audio-clip-set! (nth p 0) (nth p 1)
                            :start lo
                            :loop (list lo hi)
                            :looping true)
                      clips))))))

;; The loop button: off restores the segment's full loop (toggle-loop!).
(def toggle-playhead-loop! (self card)
  (let ((c (card-of self card)))
    (if (get c (slot-loop-key c.active))
      (toggle-loop! self card)
      (loop-at-playhead! self card))))

(def set-card-loop-length! (self card idx)
  (let ((c (card-of self card))
        (i (clamp (round idx) 0 (- (len card-loop-lengths) 1))))
    (unless (= i (card-loop-index c))
      (do (put-card! self (merge c :loop-len i))
          (when (get c (slot-loop-key c.active))
            (loop-at-playhead! self card))))))

;; ── Starred segments ──────────────────────────────────────────────────────
;;
;; A segment of a stem worth coming back to: the card's song, the section
;; and, when starred while looping, the loop inside it. Stars live in the
;; app's preferences (song-stars / song-star-toggle!), so every later
;; session sees them; the sidebar's ★ filter lists them for recall.

(def stars-cache nil)

(def stars ()
  (do (when (= stars-cache nil) (set! stars-cache (song-stars)))
      stars-cache))

(def refresh-stars! () (set! stars-cache (song-stars)))

(def star-card (name)
  (cond ((or (= name "rhythm") (= name :rhythm)) :rhythm)
        ((or (= name "vocals") (= name :vocals)) :vocals)
        ((or (= name "synths") (= name :synths)) :synths)
        (else nil)))

(def card-name (card)
  (cond ((= card :rhythm) "rhythm") ((= card :vocals) "vocals") (else "synths")))

;; The star for `card` playing `song`'s section `sec` (loop `lp`: start and
;; length in seconds, or nil). nil without a song or section.
(def star-record (song card sec lp)
  (if (and song sec)
    (let ((rec (dict :song song.hash :title (ss/song-label song) :card (card-name card)
                     :label sec.label :start sec.downbeat :end sec.loop-end)))
      (if lp (merge rec :loop-start (nth lp 0) :loop-len (nth lp 1)) rec))
    nil))

(def same-time? (a b)
  (if (and (number? a) (number? b)) (< (abs (- a b)) 0.0005) (and (= a nil) (= b nil))))

(def starred? (rec)
  (and rec
       (not (empty? (filter |x| (and (= x.song rec.song) (= x.card rec.card)
                                     (same-time? x.start rec.start)
                                     (same-time? (get x :loop-start) (get rec :loop-start)))
                            (stars))))))

;; Star (or un-star) what `card` plays now. Returns whether it is starred.
(def toggle-star! (self card)
  (let ((c (card-of self card)) (slot c.active)
        (song (slot-song self c slot))
        (sec (or (playing-section self c slot) (slot-section self c slot)))
        (rec (star-record song card sec (get c (slot-loop-key slot)))))
    (if rec
      (let ((on (song-star-toggle! rec)))
        (do (refresh-stars!) on))
      false)))

;; Bring a star back: its song onto its card (added to the session when it
;; is not there yet), its section, and its loop.
(def recall-star! (self rec)
  (let ((card (star-card rec.card)))
    (when (and card (add-song-to-card! self card rec.song rec.title))
      (let ((c (card-of self card)) (slot c.active)
            (secs (slot-sections self c slot))
            (hit (first (filter |sec| (< (abs (- sec.downbeat rec.start)) 0.05) secs))))
        (do (when hit
              (do (restore-slot-loop! self c slot)
                  (refresh-slot! self (merge c (slot-sec-key slot) hit.n (slot-loop-key slot) nil) slot)))
            (when (and hit (number? (get rec :loop-start)) (number? (get rec :loop-len)))
              (set-loop! self card (get rec :loop-start) (get rec :loop-len)))
            (if hit true false))))))

;; ── Each stem's tempo lives on its clips ──────────────────────────────────
;;
;; A stem's sample BPM (and proportional warp markers) lives directly on its
;; segment clips via `audio-clip-set! :sample-bpm`. Editing `:sample-bpm` on
;; a clip with warp markers rescales the markers around beat 0 in the host,
;; so ÷2 / ×2 / the warp ladder keep every downbeat locked at the new speed
;; and take effect live on the playing clip.

(def clip-sample-bpm (ti clip)
  (let ((hit (first (filter |x| (= x.id clip) (audio-clips ti))))
        (b (if hit (get hit :sample-bpm) nil)))
    (if (number? b) b nil)))

;; The tracks (index clip) slot plays its active segment on.
(def slot-clips (self c slot)
  (let ((o (slot-option c slot))
        (song (slot-song self c slot))
        (doc (if song (song-doc song.hash) nil))
        (sec (slot-section self c slot))
        (stems (slot-stems self c slot))
        (orig (slot-original? self c slot))
        (wm (card-warp-mode c)))
    (if (or (= o nil) (= song nil))
      (list)
      (filter |p| (not (= p nil))
        (map |k| (let ((role-idx (rig/slot-track c.card slot k))
                       (t (rig/rig-track self role-idx))
                       (hash (if (< k (len stems)) (nth stems k) nil)))
                   (if (and t hash)
                     (list t.index (ensure-segment-clip! self role-idx t.index song hash doc sec orig wm))
                     nil))
             (slot-track-offsets c.card))))))

;; Every (track-index clip-id sec) of `(c, slot)`'s current song across its
;; rig tracks (used by set-warp! so ÷2 / ×2 applies to all segments of a stem).
(def slot-song-clips (self c slot)
  (let ((o (slot-option c slot))
        (song (slot-song self c slot))
        (doc (if song (song-doc song.hash) nil))
        (secs (slot-sections self c slot))
        (stems (slot-stems self c slot))
        (orig (slot-original? self c slot))
        (wm (card-warp-mode c)))
    (if (or (= o nil) (= song nil))
      (list)
      (reduce |acc k|
        (let ((role-idx (rig/slot-track c.card slot k))
              (t (rig/rig-track self role-idx))
              (hash (if (< k (len stems)) (nth stems k) nil)))
          (if (and t hash)
            (if (empty? secs)
              (append acc (list (list t.index (ensure-segment-clip! self role-idx t.index song hash doc nil orig wm) nil)))
              (append acc (map |sec| (list t.index (ensure-segment-clip! self role-idx t.index song hash doc sec orig wm) sec) secs)))
            acc))
        (list)
        (slot-track-offsets c.card)))))

(def snap-warp-step (raw)
  (let ((hit (first (filter |w| (< (abs (- raw w)) (* 0.05 w)) ss/warp-ladder))))
    (if hit hit (/ (round (* 100 raw)) 100))))

;; The slot's warp step (spec §1.3, inverse: 2 is 1x, 4 half speed, 1
;; double): its active segment clip's BPM against that segment's 1x BPM.
(def slot-warp (self c slot)
  (let ((song (slot-song self c slot))
        (doc (if song (song-doc song.hash) nil))
        (sec (slot-section self c slot))
        (orig (slot-original? self c slot))
        (sr (sample-rate-of doc (if song song.hash nil) orig))
        (p (first (slot-clips self c slot)))
        (b (if p (clip-sample-bpm (nth p 0) (nth p 1)) nil))
        (base (if song (get (segment-clip-spec doc song sec sr) :sample-bpm) nil)))
    (if (and base (> base 0) (number? b))
      (snap-warp-step (* 2 (/ b base)))
      2)))

;; Read-only UI warp reader: never creates clips or reads `self.session`.
(def ui-slot-warp (self c slot)
  (let ((song (ui-slot-song c slot))
        (doc (if song (song-doc song.hash) nil))
        (sec (ui-slot-section c slot))
        (stems (ui-slot-stems c slot))
        (orig (ui-slot-original? c slot))
        (role-idx (rig/slot-track c.card slot 0))
        (ti (rig/rig-track-index self role-idx))
        (hash (if (> (len stems) 0) (first stems) nil))
        (cid (if hash (lookup-cached-clip-id (clip-key role-idx hash sec)) nil))
        (b (if (and (>= ti 0) (number? cid)) (clip-sample-bpm ti cid) nil))
        (sr (if (and song (number? b)) (sample-rate-of doc song.hash orig) 44100))
        (base (if (and song (number? b)) (get (segment-clip-spec doc song sec sr) :sample-bpm) nil)))
    (if (and base (> base 0) (number? b))
      (snap-warp-step (* 2 (/ b base)))
      2)))

(def apply-slot-warp! (self c slot w)
  (let ((song (slot-song self c slot))
        (doc (if song (song-doc song.hash) nil))
        (orig (slot-original? self c slot))
        (sr (sample-rate-of doc (if song song.hash nil) orig)))
    (when song
      (do (set! warp-cache (merge warp-cache (str c.card ":" slot) w))
          (clear-slot-memo-one! c.card slot)
          (for-each |entry|
            (let ((ti (nth entry 0))
                  (cid (nth entry 1))
                  (sec (nth entry 2))
                  (base (get (segment-clip-spec doc song sec sr) :sample-bpm)))
              (audio-clip-set! ti cid :sample-bpm (* base (ss/warp-ratio w))))
            (slot-song-clips self c slot))))))

(def cached-slot-warp (self c slot)
  (let ((k (str c.card ":" slot))
        (hit (get warp-cache k)))
    (if (number? hit)
      hit
      (let ((w (ui-slot-warp self c slot)))
        (do (set! warp-cache (merge warp-cache k w))
            w)))))

;; 1x / ÷2 / ×2 and the ¼x … 4x ladder on the selected slot's stems: each
;; segment clip's sample BPM becomes its 1x segment tempo × the step (and
;; the host rescales its warp markers proportionally), taking effect at once.
(def set-warp! (self card w)
  (let ((c (card-of self card)) (slot c.active)
        (song (slot-song self c slot)))
    (when (and song (not (= (slot-warp self c slot) w)))
      (do (apply-slot-warp! self c slot w)
          ;; The clips are not reactive state: a new card revision redraws
          ;; the card's pills and BPM.
          (put-card! self (merge c :warp-rev (+ 1 (ss/num-or (get c :warp-rev) 0))))))))

;; Apply `card`'s warp mode (`:complex` or `:beats` with Preserve=Transients)
;; to every clip across all of `card`'s rig tracks (base and alt slots).
(def apply-card-warp-mode! (self card mode)
  (let ((wm (normalize-warp-mode mode)))
    (for-each |slot|
      (for-each |k|
        (let ((t (rig/rig-track self (rig/slot-track card slot k))))
          (when t
            (for-each |clip| (apply-clip-warp-mode! t.index clip.id wm)
                      (audio-clips t.index))))
        (slot-track-offsets card))
      (list :base :alt))))

(def set-warp-mode! (self card mode)
  (let ((c (card-of self card))
        (wm (normalize-warp-mode mode)))
    (when (not (= (card-warp-mode c) wm))
      (do (put-card! self (merge c :warp-mode wm))
          (apply-card-warp-mode! self card wm)))))

;; Toggle between separated stem(s) and the song's full original track for
;; the song currently active on `card` (stored per song hash on the card so
;; switching songs on the same card remembers each song's choice independently).
;; Switches immediately in sample-accurate phase lock while preserving warp
;; and custom loop state.
(def toggle-original! (self card)
  (let ((c (card-of self card))
        (slot c.active)
        (song (slot-song self c slot)))
    (if (= song nil)
      false
      (let ((was-orig (card-song-original? c song.hash))
            (now-orig (not was-orig))
            (prev-w (slot-warp self c slot))
            (ti0 (rig/rig-track-index self (rig/slot-track c.card slot 0)))
            (st0 (if (>= ti0 0) (audio-clip-status ti0) nil))
            (live-anchor (if (and transport.playing st0 st0.clip (number? st0.anchor-beat))
                           st0.anchor-beat
                           nil))
            (origs (if now-orig
                     (cons song.hash (card-orig-songs c))
                     (filter |h| (not (= h song.hash)) (card-orig-songs c))))
            (cur-sec (or (playing-section self c slot) (slot-section self c slot)))
            (c2 (merge c
                  :orig-songs origs
                  (slot-sec-key slot) (if cur-sec cur-sec.n (get c (slot-sec-key slot)))))
            (lp (get c2 (slot-loop-key slot))))
        (do (restore-slot-loop! self c slot)
            (put-card! self c2)
            (populate-slot-clips! self c2 slot)
            (when (not (= (slot-warp self c2 slot) prev-w))
              (apply-slot-warp! self c2 slot prev-w))
            (when (and (list? lp) (= (len lp) 2))
              (let ((doc (song-doc song.hash))
                    (sr (sample-rate-of doc song.hash now-orig))
                    (lo (round (* (nth lp 0) sr)))
                    (hi (round (* (+ (nth lp 0) (nth lp 1)) sr))))
                (for-each |p| (audio-clip-set! (nth p 0) (nth p 1)
                                :start lo
                                :loop (list lo hi)
                                :looping true)
                          (slot-clips self c2 slot))))
            (apply-gains! self c2)
            (play-slot! self c2 slot (if (number? live-anchor) :now nil) live-anchor)
            now-orig)))))

;; Toggle between separated stem(s) and full original track for a specific
;; slot `slot-idx` of `card` (used by the slot context menu).
(def toggle-slot-original! (self card slot-idx)
  (let ((c (card-of self card))
        (o (card-slot c slot-idx))
        (song (option-song self o)))
    (if (= song nil)
      false
      (let ((active-idx (if (= c.active :base) (card-base-slot c) c.alt)))
        (if (= slot-idx active-idx)
          (toggle-original! self card)
          (let ((was-orig (card-song-original? c song.hash))
                (now-orig (not was-orig))
                (origs (if now-orig
                         (cons song.hash (card-orig-songs c))
                         (filter |h| (not (= h song.hash)) (card-orig-songs c)))))
            (do (put-card! self (merge c :orig-songs origs))
                now-orig)))))))

(def set-transpose! (self card st)
  (let ((c (card-of self card)) (v (max -48 (min 48 (round st)))))
    (when (not (= c.transpose v))
      (let ((c2 (merge c :transpose v)))
        (do (put-card! self c2) (apply-pitch! self c2))))))

;; Card fader: writes the card's group bus volume (0..1, matching the mixer).
(def set-fader! (self card v)
  (let ((b (rig/rig-bus self card)))
    (when b (set! b.volume (clamp v 0 1)))))

(def toggle-mute! (self card)
  (let ((c (card-of self card)))
    (let ((c2 (merge c :mute (not c.mute))))
      (do (put-card! self c2) (apply-gains! self c2)))))

;; Crossfade c (0 base … 1 alt). The selected slot flips past 0.48/0.52
;; (CrossFadeMenu hysteresis); an empty alt deck picks the first other occupied
;; slot on the card. Inactive parked slots (xfade=0 or 1) stop their audio
;; clips to save Complex phase-vocoder CPU and wake immediately in bar-phase
;; lock when faded back in.
(def set-xfade! (self card x)
  (let ((c (card-of self card))
        (v (max 0 (min 1 x)))
        (active (cond ((< v 0.48) :base) ((> v 0.52) :alt) (else c.active)))
        (alt-cand (if (= (slot-option c :alt) nil)
                    (first-other-slot c (card-base-slot c))
                    nil))
        (base-cand (if (= (slot-option c :base) nil)
                     (first-other-slot c c.alt)
                     nil)))
    (cond
      ((not (= alt-cand nil))
       (let ((c2 (merge c :alt alt-cand :alt-sec -1))
             (c3 (merge c2 :alt-sec (default-sec self c2 :alt -1) :xfade v :active active)))
         (do (put-card! self c3)
             (invalidate-warp-cache! card :alt)
             (apply-gains! self c3)
             (apply-pitch! self c3)
             (if (slot-audible? c3 :base)
               (when (not (slot-running? self c3 :base)) (play-slot! self c3 :base nil nil true))
               (stop-slot! self c3 :base :now))
             (if (slot-audible? c3 :alt)
               (when (not (slot-running? self c3 :alt)) (play-slot! self c3 :alt nil nil true))
               (stop-slot! self c3 :alt :now)))))
      ((not (= base-cand nil))
       (let ((c2 (merge c :base-slot base-cand :base-sec -1))
             (c3 (merge c2 :base-sec (default-sec self c2 :base -1) :xfade v :active active)))
         (do (put-card! self c3)
             (invalidate-warp-cache! card :base)
             (apply-gains! self c3)
             (apply-pitch! self c3)
             (if (slot-audible? c3 :base)
               (when (not (slot-running? self c3 :base)) (play-slot! self c3 :base nil nil true))
               (stop-slot! self c3 :base :now))
             (if (slot-audible? c3 :alt)
               (when (not (slot-running? self c3 :alt)) (play-slot! self c3 :alt nil nil true))
               (stop-slot! self c3 :alt :now)))))
      (else
       (let ((c2 (merge c :xfade v :active active)))
         (do (put-card! self c2)
             (apply-gains! self c2)
             (if (slot-audible? c2 :base)
               (when (not (slot-running? self c2 :base)) (play-slot! self c2 :base nil nil true))
               (stop-slot! self c2 :base :now))
             (if (slot-audible? c2 :alt)
               (when (not (slot-running? self c2 :alt)) (play-slot! self c2 :alt nil nil true))
               (stop-slot! self c2 :alt :now))))))))

;; Tape speed s (0 normal … 1 full slow-down, spec §1.3): the project
;; tempo drops to bpm/3 + (2/3)·bpm·(1−s) and every stem detunes −2000·s
;; cents, like a tape machine winding down. Kept in `self.tape-speed`
;; (reactive binding, never rewriting `self.session`) so dragging the slider
;; never rebuilds the Spores view.
(def set-tape-speed! (self s)
  (let ((v (clamp s 0 1))
        (base (song-of self (get (session-of self) :base))))
    (do (set! self.tape-speed (- 1 v))
        (when base
          (let ((bpm (max 20 (min 300 (round (ss/tape-speed-bpm base.native-bpm v))))))
            (when (not (= bpm transport.bpm))
              (host-command "set-live-bpm" bpm))))
        (for-each |card| (apply-pitch! self (card-of self card) v) ss/cards))))

(def set-quantize! (self card on)
  (put-card! self (merge (card-of self card) :quantize on)))

;; ── Where each slot is ────────────────────────────────────────────────────

;; Seconds into the slot's song now: the source frame its track's clip
;; plays (audio-clip-status :position), nil while it plays nothing. Display
;; only: the audio thread owns the real position.
(def slot-position (self c slot)
  (let ((song (slot-song self c slot))
        (ti (rig/rig-track-index self (rig/slot-track c.card slot 0)))
        (st (if (>= ti 0) (audio-clip-status ti) nil)))
    (if (or (= song nil) (= st nil) (= st.clip nil) (<= st.sample-rate 0))
      nil
      (/ st.position st.sample-rate))))

;; Whether the slot's launch is still waiting for its boundary (or its
;; buffer): what it will play is not what plays yet.
(def slot-pending? (self c slot)
  (let ((ti (rig/rig-track-index self (rig/slot-track c.card slot 0)))
        (st (if (>= ti 0) (audio-clip-status ti) nil)))
    (and st st.pending)))

;; O(1) lookup of the section matching `clip-id` via `clip-sec-memo` +
;; `clip-key-by-id` (replaces the old O(sections × clips) nested filter).
(def section-for-clip-id (role-idx hash secs clip-id)
  (if (or (not (number? clip-id)) (= hash nil) (empty? secs))
    nil
    (let ((mk (str role-idx ":" hash ":" clip-id))
          (hit (get clip-sec-memo mk)))
      (if hit
        (if (= hit :none) nil hit)
        (let ((key (get clip-key-by-id (str clip-id)))
              (found (if (string? key)
                       (first (filter |sec| (= (clip-key role-idx hash sec) key) secs))
                       nil)))
          (do (set! clip-sec-memo (merge clip-sec-memo mk (if found found :none)))
              found))))))

;; The section a card shows: a picked one at once, until its launch lands;
;; then the one the playhead is in.
(def ui-shown-section (self c slot)
  (let ((song (ui-slot-song c slot))
        (secs (ui-slot-sections c slot))
        (ti (rig/rig-track-index self (rig/slot-track c.card slot 0)))
        (st (if (and song (>= ti 0)) (audio-clip-status ti) nil)))
    (cond
      ((and st st.pending) (or (ui-slot-section c slot) (first secs)))
      ((and st st.clip)
       (let ((stems (ui-slot-stems c slot))
             (role-idx (rig/slot-track c.card slot 0))
             (hash (if (> (len stems) 0) (first stems) nil))
             (by-clip (section-for-clip-id role-idx hash secs st.clip)))
         (if by-clip
           by-clip
           (if (> st.sample-rate 0)
             (ss/section-at secs (/ st.position st.sample-rate))
             (ui-slot-section c slot)))))
      (else (ui-slot-section c slot)))))

(def shown-section (self c slot)
  (if (slot-pending? self c slot)
    (or (slot-section self c slot) (playing-section self c slot))
    (playing-section self c slot)))

;; If the track's currently playing clip id is one of this slot's segment
;; clips (including one launched directly from the mixer), return that section.
(def section-for-playing-clip (self c slot clip-id)
  (let ((stems (slot-stems self c slot))
        (role-idx (rig/slot-track c.card slot 0))
        (hash (if (> (len stems) 0) (first stems) nil)))
    (section-for-clip-id role-idx hash (slot-sections self c slot) clip-id)))

;; Resolve & cache `(clip-id sec warp song-bpm secs-len)` for `(c, slot)` so
;; both `card-tick-state` and `advance-slot-if-ending!` run in O(1) at 60 Hz.
(def slot-tick-entry (self c slot role-idx song clip-id)
  (let ((idx (slot-memo-idx c.card slot))
        (hit (nth slot-tick-memo idx)))
    (if (and (list? hit) (= (nth hit 0) clip-id))
      hit
      (let ((secs (slot-sections self c slot))
            (stems (slot-stems self c slot))
            (hash (if (> (len stems) 0) (first stems) nil))
            (sec (section-for-clip-id role-idx hash secs clip-id))
            (w (cached-slot-warp self c slot))
            (entry (list clip-id sec w song.bpm (len secs))))
        (do (set! slot-tick-memo (set-nth slot-tick-memo idx entry))
            entry)))))

;; Single-status-read 60 Hz tick readout for one card: returns `(pos sec-n)`
;; using the O(1) 6-slot memo while the playing clip is unchanged.
(def card-tick-state (self c)
  (let ((slot c.active)
        (song (slot-song self c slot))
        (role-idx (rig/slot-track c.card slot 0))
        (ti (rig/rig-track-index self role-idx))
        (st (if (and song (>= ti 0)) (audio-clip-status ti) nil)))
    (if (or (= song nil) (= st nil))
      (let ((sec (slot-section self c slot)))
        (list -1 (if sec sec.n -1)))
      (let ((pos (if (and (number? st.clip) (> st.sample-rate 0))
                   (/ st.position st.sample-rate)
                   -1)))
        (cond
          (st.pending
           (let ((sec (or (slot-section self c slot) (first (slot-sections self c slot)))))
             (list pos (if sec sec.n -1))))
          ((number? st.clip)
           (let ((entry (slot-tick-entry self c slot role-idx song st.clip))
                 (by-clip (nth entry 1)))
             (if by-clip
               (list pos by-clip.n)
               (let ((sec (if (>= pos 0)
                            (ss/section-at (slot-sections self c slot) pos)
                            (slot-section self c slot))))
                 (list pos (if sec sec.n -1))))))
          (else
            (let ((sec (slot-section self c slot)))
              (list pos (if sec sec.n -1)))))))))

(def playing-section (self c slot)
  (let ((ti (rig/rig-track-index self (rig/slot-track c.card slot 0)))
        (st (if (>= ti 0) (audio-clip-status ti) nil))
        (by-clip (if (and st st.clip) (section-for-playing-clip self c slot st.clip) nil)))
    (if by-clip
      by-clip
      (let ((pos (slot-position self c slot)))
        (if (= pos nil) (slot-section self c slot) (ss/section-at (slot-sections self c slot) pos))))))

;; Transport edges: Play starts every track's current clip from the top on
;; its own; the edge only brings gains and pitch up to date.
(def on-play-edge! (self playing)
  (do (set! hits-dirty true)
  (when playing
    (for-each |card| (let ((c (card-of self card)))
                       (do (apply-gains! self c) (apply-pitch! self c)))
              ss/cards))))

;; Mirror audio-thread follow transitions back into the card's section index
;; and launch memo (O(1) per slot while the playing clip is unchanged).
;; The audio engine itself drives all segment-to-segment follow transitions.
(def sync-followed-slot! (self c slot)
  (when (slot-audible? c slot)
    (let ((song (slot-song self c slot))
          (role-idx (rig/slot-track c.card slot 0))
          (ti (rig/rig-track-index self role-idx))
          (st (if (and song (>= ti 0)) (audio-clip-status ti) nil)))
      (when (and st (not st.pending) (number? st.clip))
        (let ((entry (slot-tick-entry self c slot role-idx song st.clip))
              (cur (nth entry 1)))
          (when (and cur (not (= cur.n (get c (slot-sec-key slot)))))
            (let ((c2 (merge c (slot-sec-key slot) cur.n)))
              (do (put-card! self c2)
                  (for-each |k|
                    (let ((tk (rig/rig-track-index self (rig/slot-track c.card slot k))))
                      (when (>= tk 0)
                        (let ((stk (audio-clip-status tk)))
                          (when (number? stk.clip)
                            (remember-launch! tk stk.clip stk.requested)))))
                    (slot-track-offsets c.card))))))))))

(def tick-sections! (self)
  (for-each |card| (let ((c (card-of self card)))
                     (do (sync-followed-slot! self c :base)
                         (sync-followed-slot! self c :alt)))
            ss/cards))

;; ── Project persistence (eseq.views/def-saved-state) ──────────────────────
;;
;; Project views state is printed with `format_lisp_value` and read back as a
;; quoted literal `'(...)`: raw maps (`dict`) print as `{:k v}` which the
;; parser reads as plain symbols, and `true`/`false`/`nil` read back as
;; symbols. Sessions therefore encode as plain tagged lists of numbers,
;; strings, keywords and 1/0 flags, while `decode-saved-row` also recovers
;; projects saved under the earlier raw-dict format.

(def decode-bool (v default)
  (cond ((= v true) true)
        ((= v false) false)
        ((= v 1) true)
        ((= v 0) false)
        ((= (str v) "'true") true)
        ((= (str v) "'false") false)
        (else default)))

(def decode-list (v)
  (if (list? v) v (list)))

(def decode-loop (v)
  (if (and (list? v) (= (len v) 2) (number? (nth v 0)) (number? (nth v 1))) v nil))

(def encode-option (o)
  (if (not (map? o))
    0
    (list (ss/num-or (get o :song) 0)
          (decode-list (get o :roles))
          (decode-list (get o :stems))
          (if (string? (get o :type)) (get o :type) "")
          (if (decode-bool (get o :borrowed) false) 1 0)
          (if (string? (get o :song-hash)) (get o :song-hash) "")
          (if (get o :source-card) (get o :source-card) (ss/type-card (get o :type))))))

;; A card's Hit mode as a saved row: (:hit2 on rate len chops slice-mode swing steps).
(def encode-hit-step (b)
  (list (if (string? b.type) b.type "chop")
        (ss/num-or b.pad 0)
        (if b.rev 1 0)
        (if b.stutter 1 0)
        (ss/num-or b.pitch 0)))

(def decode-hit-step (row chops)
  (if (and (list? row) (>= (len row) 5))
    (normalize-hit-step
      (dict :type (if (string? (nth row 0)) (nth row 0) "chop")
            :pad (ss/num-or (nth row 1) 0)
            :rev (decode-bool (nth row 2) false)
            :stutter (decode-bool (nth row 3) false)
            :pitch (ss/num-or (nth row 4) 0))
      chops)
    (hit-step-brick 0)))

(def encode-hit (c)
  (let ((h (hit-of c)))
    (list :hit2 (if h.on 1 0) h.rate h.len h.chops h.slice-mode h.swing
          (map encode-hit-step h.steps))))

(def decode-hit (row)
  (cond
    ((and (list? row) (>= (len row) 8) (= (nth row 0) :hit2))
     (let ((chops (if (= (ss/num-or (nth row 4) 8) 16) 16 8)))
       (hit-of (dict :hit (dict :on (decode-bool (nth row 1) false)
                                :rate (ss/num-or (nth row 2) 2)
                                :len (ss/num-or (nth row 3) 8)
                                :chops chops
                                :slice-mode (if (string? (nth row 5)) (nth row 5) "grid")
                                :swing (ss/num-or (nth row 6) 57)
                                :steps (map |s| (decode-hit-step s chops) (decode-list (nth row 7))))))))
    ((and (list? row) (>= (len row) 1))
     (hit-of (dict :hit (dict :on (decode-bool (nth row 0) false)))))
    (else (hit-of nil))))

(def encode-card (c)
  (list (get c :card)
        (map encode-option (normalize-options-4 (get c :options)))
        (ss/num-or (get c :alt) -1)
        (if (= (get c :active) :alt) :alt :base)
        (ss/num-or (get c :xfade) 0)
        (ss/num-or (get c :base-sec) -1)
        (ss/num-or (get c :alt-sec) -1)
        (if (decode-loop (get c :base-loop)) (get c :base-loop) 0)
        (if (decode-loop (get c :alt-loop)) (get c :alt-loop) 0)
        (card-orig-songs c)
        (ss/num-or (get c :transpose) 0)
        (ss/num-or (get c :gain) 1)
        (if (decode-bool (get c :quantize) true) 1 0)
        (if (decode-bool (get c :mute) false) 1 0)
        (card-warp-mode c)
        (card-base-slot c)
        (encode-hit c)))

(def encode-song (s)
  (list (if (string? (get s :hash)) (get s :hash) "")
        (if (string? (get s :title)) (get s :title) "")
        (decode-list (get s :stems))
        (ss/num-or (get s :native-bpm) 120)
        (ss/num-or (get s :bpm) 120)
        (if (string? (get s :key)) (get s :key) "")))

(def encode-session (s)
  (if (not (map? s))
    nil
    (list :spores-session 1
          (ss/num-or (get s :base) 0)
          (map encode-song (decode-list (get s :songs)))
          (map encode-card (decode-list (get s :cards)))
          (decode-list (get s :clips))
          (if (decode-bool (get s :repitch) false) 1 0))))

(def decode-v1-option (row)
  (if (not (list? row))
    nil
    (let ((type-str (if (string? (nth row 3)) (nth row 3) "")))
      (dict :song (ss/num-or (nth row 0) 0)
            :roles (decode-list (nth row 1))
            :stems (decode-list (nth row 2))
            :type type-str
            :borrowed (decode-bool (nth row 4) false)
            :song-hash (if (and (>= (len row) 6) (string? (nth row 5)) (> (len (nth row 5)) 0))
                         (nth row 5)
                         nil)
            :source-card (if (>= (len row) 7) (nth row 6) (ss/type-card type-str))))))

(def decode-v1-card (row)
  (dict :card (nth row 0)
        :options (normalize-options-4 (map decode-v1-option (decode-list (nth row 1))))
        :alt (ss/num-or (nth row 2) -1)
        :active (if (= (nth row 3) :alt) :alt :base)
        :xfade (ss/num-or (nth row 4) 0)
        :base-sec (ss/num-or (nth row 5) -1)
        :alt-sec (ss/num-or (nth row 6) -1)
        :base-loop (decode-loop (nth row 7))
        :alt-loop (decode-loop (nth row 8))
        :orig-songs (decode-list (nth row 9))
        :transpose (ss/num-or (nth row 10) 0)
        :gain (ss/num-or (nth row 11) 1)
        :quantize (decode-bool (nth row 12) true)
        :mute (decode-bool (nth row 13) false)
        :warp-mode (if (>= (len row) 15) (normalize-warp-mode (nth row 14)) :complex)
        :base-slot (if (>= (len row) 16) (ss/num-or (nth row 15) 0) 0)
        :hit (decode-hit (if (>= (len row) 17) (nth row 16) nil))))

(def decode-v1-song (row)
  (dict :hash (if (string? (nth row 0)) (nth row 0) "")
        :title (if (string? (nth row 1)) (nth row 1) "")
        :stems (decode-list (nth row 2))
        :native-bpm (ss/num-or (nth row 3) 120)
        :bpm (ss/num-or (nth row 4) 120)
        :key (if (string? (nth row 5)) (nth row 5) "")))

(def normalize-option (o songs card)
  (if (map? o)
    (let ((song-idx (ss/num-or (get o :song) 0))
          (raw-h (get o :song-hash))
          (fallback-h (if (and (>= song-idx 0) (< song-idx (len songs)))
                        (get (nth songs song-idx) :hash)
                        nil))
          (h (if (and (string? raw-h) (> (len raw-h) 0)) raw-h fallback-h))
          (type-str (if (string? (get o :type)) (get o :type) ""))
          (src (or (get o :source-card) (if (> (len type-str) 0) (ss/type-card type-str) card))))
      (dict :song (let ((by-h (if h (song-index-by-hash songs h) -1)))
                    (if (>= by-h 0) by-h song-idx))
            :song-hash h
            :roles (decode-list (get o :roles))
            :stems (decode-list (get o :stems))
            :type type-str
            :source-card src
            :borrowed (decode-bool (get o :borrowed) false)))
    nil))

(def normalize-card (card raw songs)
  (if (not (map? raw))
    (new-card card)
    (let ((opts (normalize-options-4
                  (map |o| (normalize-option o songs card) (decode-list (get raw :options)))))
          (raw-base (let ((b (get raw :base-slot))) (if (number? b) b 0)))
          (base-slot (if (and (>= raw-base 0) (< raw-base 4) (not (= (nth opts raw-base) nil)))
                       raw-base
                       -1))
          (raw-alt (ss/num-or (get raw :alt) -1))
          (alt (if (and (>= raw-alt 0) (< raw-alt 4) (not (= (nth opts raw-alt) nil)))
                 raw-alt
                 -1)))
      (dict :card card
            :options opts
            :base-slot base-slot
            :alt alt
            :active (if (= (get raw :active) :alt) :alt :base)
            :xfade (ss/num-or (get raw :xfade) 0)
            :base-sec (ss/num-or (get raw :base-sec) -1)
            :alt-sec (ss/num-or (get raw :alt-sec) -1)
            :base-loop (decode-loop (get raw :base-loop))
            :alt-loop (decode-loop (get raw :alt-loop))
            :orig-songs (decode-list (get raw :orig-songs))
            :transpose (ss/num-or (get raw :transpose) 0)
            :gain (ss/num-or (get raw :gain) 1)
            :quantize (decode-bool (get raw :quantize) true)
            :mute (decode-bool (get raw :mute) false)
            :warp-mode (normalize-warp-mode (get raw :warp-mode))
            :hit (hit-of raw)))))

(def normalize-song (s)
  (if (map? s)
    (dict :hash (if (string? (get s :hash)) (get s :hash) "")
          :title (if (string? (get s :title)) (get s :title) "")
          :stems (decode-list (get s :stems))
          :native-bpm (ss/num-or (get s :native-bpm) 120)
          :bpm (ss/num-or (get s :bpm) 120)
          :key (if (string? (get s :key)) (get s :key) ""))
    nil))

(def normalize-session (s)
  (if (not (map? s))
    nil
    (let ((songs (filter |x| (not (= x nil)) (map normalize-song (decode-list (get s :songs)))))
          (raw-cards (decode-list (get s :cards)))
          (cards (map |card| (normalize-card card
                               (first (filter |c| (and (map? c) (= (get c :card) card)) raw-cards))
                               songs)
                      ss/cards)))
      (dict :songs songs
            :base (ss/num-or (get s :base) 0)
            :cards cards
            :clips (filter |p| (and (list? p) (= (len p) 2)) (decode-list (get s :clips)))
            :repitch (decode-bool (get s :repitch) false)))))

;; Legacy recovery: parse quoted `{:k v ...}` token streams saved before v1.
(def legacy-key-by-name (name)
  (cond ((= name "base") :base) ((= name "cards") :cards) ((= name "clips") :clips) ((= name "songs") :songs)
        ((= name "active") :active) ((= name "alt") :alt) ((= name "alt-loop") :alt-loop) ((= name "alt-sec") :alt-sec)
        ((= name "base-loop") :base-loop) ((= name "base-sec") :base-sec) ((= name "card") :card)
        ((= name "gain") :gain) ((= name "mute") :mute) ((= name "options") :options)
        ((= name "orig-songs") :orig-songs) ((= name "quantize") :quantize)
        ((= name "transpose") :transpose) ((= name "warp-mode") :warp-mode) ((= name "warp-rev") :warp-rev) ((= name "xfade") :xfade)
        ((= name "borrowed") :borrowed) ((= name "roles") :roles) ((= name "song") :song)
        ((= name "stems") :stems) ((= name "type") :type)
        ((= name "bpm") :bpm) ((= name "hash") :hash) ((= name "key") :key)
        ((= name "native-bpm") :native-bpm) ((= name "title") :title)
        (else nil)))

(def legacy-open-key (tok)
  (if (or (string? tok) (number? tok) (list? tok) (map? tok) (= tok nil))
    nil
    (let ((s (str tok)))
      (if (string-starts-with? s "'{:")
        (substring s 3 (len s))
        nil))))

(def legacy-close? (tok)
  (and (not (string? tok)) (not (number? tok)) (not (list? tok)) (not (map? tok))
       (= (str tok) "'}")))

(def legacy-ends-close? (tok)
  (and (not (string? tok)) (not (number? tok)) (not (list? tok)) (not (map? tok))
       (let ((s (str tok)))
         (and (> (len s) 2) (= (substring s (- (len s) 1) (len s)) "}")))))

(def legacy-scalar (tok)
  (cond ((or (string? tok) (number? tok) (map? tok) (= tok true) (= tok false) (= tok nil)) tok)
        ((list? tok) (legacy-list tok))
        (else
          (let ((s (str tok)))
            (cond ((= s "'true") true)
                  ((= s "'false") false)
                  ((= s "'nil") nil)
                  ((legacy-ends-close? tok)
                   (let ((stem (substring s 0 (- (len s) 1))))
                     (cond ((= stem "'true") true)
                           ((= stem "'false") false)
                           ((= stem "'nil") nil)
                           ((= stem ":base") :base)
                           ((= stem ":alt") :alt)
                           ((= stem ":rhythm") :rhythm)
                           ((= stem ":vocals") :vocals)
                           ((= stem ":synths") :synths)
                           (else tok))))
                  (else tok))))))

(def legacy-keyword? (tok)
  (and (not (string? tok)) (not (number? tok)) (not (list? tok)) (not (map? tok)) (not (= tok nil))
       (string-starts-with? (str tok) ":")))

(def legacy-key (tok)
  (cond ((legacy-keyword? tok)
         (let ((s (str tok)))
           (if (string-starts-with? s ":__source-") nil tok)))
        (else
          (let ((open (legacy-open-key tok)))
            (if open (legacy-key-by-name open) nil)))))

;; Parse one legacy `{:k v ...}` map starting at `idx` in `tokens`, returning `(map next-idx)`.
(def legacy-parse-map-at (tokens idx acc)
  (if (>= idx (len tokens))
    (list acc idx)
    (let ((tok (nth tokens idx)))
      (cond
        ((legacy-close? tok) (list acc (+ idx 1)))
        ((>= (+ idx 1) (len tokens)) (list acc (+ idx 1)))
        (else
          (let ((k (legacy-key tok))
                (raw-v (nth tokens (+ idx 1)))
                (v (legacy-scalar raw-v))
                (next-acc (if k (merge acc k v) acc)))
            (if (legacy-ends-close? raw-v)
              (list next-acc (+ idx 2))
              (legacy-parse-map-at tokens (+ idx 2) next-acc))))))))

(def legacy-parse-maps (tokens idx acc)
  (if (>= idx (len tokens))
    acc
    (let ((tok (nth tokens idx)))
      (cond
        ((and (not (string? tok)) (= (str tok) "'{}"))
         (legacy-parse-maps tokens (+ idx 1) (append acc (list (dict)))))
        ((legacy-open-key tok)
         (let ((res (legacy-parse-map-at tokens idx (dict))))
           (legacy-parse-maps tokens (nth res 1) (append acc (list (nth res 0))))))
        (else (legacy-parse-maps tokens (+ idx 1) acc))))))

(def legacy-list (xs)
  (cond ((empty? xs) (list))
        ((or (legacy-open-key (first xs))
             (and (not (string? (first xs))) (= (str (first xs)) "'{}")))
         (legacy-parse-maps xs 0 (list)))
        (else (map legacy-scalar xs))))

;; Decode one saved `(id payload ...)` row into `(id session-dict)` or nil.
(def decode-saved-row (row)
  (if (or (not (list? row)) (< (len row) 2) (not (number? (first row))))
    nil
    (let ((id (first row))
          (payload (nth row 1)))
      (cond
        ;; Clean v1 tagged list: (id (:spores-session 1 base songs cards clips))
        ((and (list? payload) (>= (len payload) 6) (= (first payload) :spores-session))
         (let ((s (dict :base (ss/num-or (nth payload 2) 0)
                        :songs (map decode-v1-song (decode-list (nth payload 3)))
                        :cards (map decode-v1-card (decode-list (nth payload 4)))
                        :clips (decode-list (nth payload 5))
                        :repitch (if (>= (len payload) 7) (decode-bool (nth payload 6) false) false))))
           (list id (normalize-session s))))
        ;; Already a live dict (e.g. in-memory restore without printing)
        ((map? payload)
         (let ((s (normalize-session payload)))
           (if s (list id s) nil)))
        ;; Legacy raw-dict row: (id '{:base 0 :cards (...) :clips (...) :songs (...) '})
        ((legacy-open-key payload)
         (let ((parsed (first (legacy-parse-map-at row 1 (dict))))
               (s (normalize-session parsed)))
           (if s (list id s) nil)))
        (else nil)))))
