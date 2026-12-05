;; alez.spores.session — the Spores session rules, as pure functions of the
;; songs' analysis documents (docs/spores-spec.md §1.2-1.3, ported from
;; spores-next and zp-shield; research notes in .local/spores-research/).
;;
;; Nothing here touches tracks or the host: the kind (alez.spores.kind) asks
;; these what to play and then plays it. A song here is a map
;;   (dict :hash h :title t :bpm b :key k :stems (role hash …) :analysis doc)
;; with :analysis the `song-analysis` document (nil while unanalysed) and
;; :stems the `song-stems` pairs.

(module alez.spores.session)

(export cards card-roles card-label card-names silent-lufs
        fold12 parse-key transpose-diff fold-bpm lufs-trim
        role-loudness stem-loudness song-stem
        sections default-section section-at next-section
        card-options option-for-song
        warp-ladder warp-for-y warp-label warp-ratio
        xfade-gains tape-speed-bpm tape-speed-detune
        quadrant-amounts fx-curves curved-amount
        song-label role-label key-label list-max num-or)

;; ── Cards ─────────────────────────────────────────────────────────────────

;; The three cards, in dock order: Rhythm (drums + bass on two tracks that
;; switch together), Vocals, Synths (the separator's `other`).
(def cards (list :rhythm :vocals :synths))

(def card-roles (card)
  (cond ((= card :rhythm) (list "drums" "bass"))
        ((= card :vocals) (list "vocals"))
        (else (list "other"))))

(def card-label (card)
  (cond ((= card :rhythm) "Rhythm")
        ((= card :vocals) "Vocals")
        (else "Synths")))

(def card-names (list "Rhythm" "Vocals" "Synths"))

;; A stem quieter than this (LUFS) counts as silent (spec §1.2).
(def silent-lufs -40)

;; ── Key and tempo ─────────────────────────────────────────────────────────

;; n folded into -6..+6 (pitch-class distance, nearest direction).
(def fold12 (n)
  (let ((m (mod (+ (mod (round n) 12) 12) 12)))
    (if (> m 6) (- m 12) m)))

(def note-names (list "C" "C#" "D" "D#" "E" "F" "F#" "G" "G#" "A" "A#" "B"))

(def letter-pc (c)
  (cond ((= c "C") 0) ((= c "D") 2) ((= c "E") 4) ((= c "F") 5)
        ((= c "G") 7) ((= c "A") 9) ((= c "B") 11) (else nil)))

;; "Am", "F#", "Bb minor", "C# Minor", "Eb maj" -> (dict :root pc :minor bool);
;; nil for anything else.
(def parse-key (k)
  (if (not (string? k))
    nil
    (let ((s (string-trim k))
          (root (if (> (len s) 0) (letter-pc (string-upcase-1 (substring s 0 1))) nil)))
      (if (= root nil)
        nil
        (let ((acc (if (> (len s) 1) (substring s 1 2) ""))
              (shift (cond ((= acc "#") 1) ((= acc "b") -1) (else 0)))
              (tail (string-downcase (substring s (if (= shift 0) 1 2) (len s))))
              (minor (or (string-starts-with? (string-trim tail) "m")
                         (str-contains? tail "min"))))
          (dict :root (mod (+ root shift 12) 12)
                :minor (and minor (not (str-contains? tail "maj")))))))))

;; A single letter, upper-cased (no string-upcase builtin is assumed).
(def string-upcase-1 (c)
  (let ((lower (list "a" "b" "c" "d" "e" "f" "g"))
        (upper (list "A" "B" "C" "D" "E" "F" "G"))
        (i (index-in lower c)))
    (if (>= i 0) (nth upper i) c)))

(def index-in (xs x)
  (index-from xs x 0))

(def index-from (xs x i)
  (cond ((empty? xs) -1)
        ((= (first xs) x) i)
        (else (index-from (rest xs) x (+ i 1)))))

(def key-label (k)
  (let ((p (parse-key k)))
    (if p (str (nth note-names (round p.root)) (if p.minor "m" "")) "")))

;; How far to transpose a stem in key `stem-key` to sit in `song-key`
;; (zequencer getTransposeDiff, lazyLoading.js:367): roots folded to ±6,
;; their difference, 3 semitones for a major/minor mismatch so a relative
;; key needs none, folded again. 0 when either key is unknown.
(def transpose-diff (song-key stem-key)
  (let ((a (parse-key song-key)) (b (parse-key stem-key)))
    (if (or (= a nil) (= b nil))
      0
      (let ((d (- (fold12 a.root) (fold12 b.root)))
            (rel (cond ((and (not a.minor) b.minor) -3)
                       ((and a.minor (not b.minor)) 3)
                       (else 0))))
        (fold12 (+ d rel))))))

;; A secondary song's tempo folded toward the base's: halved or doubled
;; until it is the nearest such fold to the base (within a factor √2 of
;; it), so a stem is stretched as little as it can be. (The original's
;; [base/1.5, base·1.75] window kept a 100 BPM song at 100 under a 140
;; base, a 1.4× stretch, where ×2 is 0.7×: as far off, the other way, but
;; this picks whichever is nearer.)
(def fold-bpm (bpm base)
  (if (or (not (number? bpm)) (<= bpm 0) (not (number? base)) (<= base 0))
    bpm
    (fold-bpm-down (fold-bpm-up bpm base) base)))

(def fold-bpm-up (b base)
  (if (< (* b (sqrt 2)) base) (fold-bpm-up (* b 2) base) b))

(def fold-bpm-down (b base)
  (if (> b (* (sqrt 2) base)) (fold-bpm-down (/ b 2) base) b))

;; ── Loudness ──────────────────────────────────────────────────────────────

(def num-or (v d) (if (number? v) v d))

;; The LUFS of `role` per segment of a song's analysis, -70 where unknown.
(def role-loudness (doc role)
  (let ((table (if doc (get doc :loudness) nil))
        (row (if table (get table (keyword-of role)) nil)))
    (if (list? row) (map |v| (num-or v -70) row) (list))))

(def keyword-of (role)
  (cond ((= role "vocals") :vocals) ((= role "drums") :drums)
        ((= role "bass") :bass) ((= role "other") :other)
        ((= role "mix") :mix) (else role)))

(def list-max (xs d)
  (reduce |a x| (if (> x a) x a) d xs))

;; How loud a stem is overall: its loudest section (-70 with no analysis).
(def stem-loudness (doc role)
  (list-max (role-loudness doc role) -70))

;; LUFS match of an alt stem's section to the base (zp-shield
;; loadSegmentSlice): 10^((base - seg) / 19.5) clamped to 0.2..2, x0.9 for
;; vocals. A missing reading leaves the stem at unity.
(def lufs-trim (base-lufs seg-lufs role)
  (if (or (not (number? base-lufs)) (not (number? seg-lufs))
          (<= base-lufs -69) (<= seg-lufs -69))
    1
    (let ((g (min 2 (max 0.2 (pow 10 (/ (- base-lufs seg-lufs) 19.5))))))
      (if (= role "vocals") (* g 0.9) g))))

;; ── Stems ─────────────────────────────────────────────────────────────────

;; The hash of `role`'s stem in a song's (role hash) pairs, or nil.
(def song-stem (song role)
  (let ((hit (first (filter |p| (= (first p) role) (if song (get song :stems) (list))))))
    (if hit (nth hit 1) nil)))

;; ── Sections ──────────────────────────────────────────────────────────────

;; The first downbeat in [start, end), or nil.
(def downbeat-in (downbeats start end)
  (first (filter |d| (and (>= d start) (< d end)) downbeats)))

;; A song's playable sections for a card (spec §1.2; useSporeLoader.ts:74-99,
;; useSegments.ts:55-72): segments made contiguous, shorter than 4 s or
;; without a downbeat dropped, then only those louder than -40 LUFS in the
;; card's stems, subsampled to at most 10. Each is
;;   (dict :n i :seg segment-index :start s :end e :downbeat d :label l :lufs x)
;; with times in seconds and :downbeat the first downbeat inside it (where
;; playback starts, on the bar).
(def sections (doc roles)
  (if (= doc nil)
    (list)
    (let ((segs (get doc :segments))
          (downs (num-list (get doc :downbeats)))
          (count (len segs))
          (louds (map |r| (role-loudness doc r) roles))
          (all (filter |s| (not (= s nil))
                 (map |i| (section-of doc segs downs louds i count) (range count))))
          (loud (filter |s| (> s.lufs silent-lufs) all))
          (picked (subsample (if (empty? loud) all loud) 10)))
      (map |s| (merge s :n (index-in picked s)) picked))))

(def num-list (xs) (if (list? xs) (filter number? xs) (list)))

(def section-of (doc segs downs louds i count)
  (let ((seg (nth segs i))
        (start (num-or (get seg :start) 0))
        (end (if (< (+ i 1) count) (num-or (get (nth segs (+ i 1)) :start) start) (num-or (get seg :end) start)))
        (down (downbeat-in downs start end))
        (lufs (list-max (map |row| (if (< i (len row)) (nth row i) -70) louds) -70)))
    (if (or (< (- end start) 4) (= down nil))
      nil
      (dict :seg i :start start :end end :downbeat down
            :label (let ((l (get seg :label))) (if (string? l) l ""))
            :lufs lufs))))

;; At most n items of xs, evenly spread, in order.
(def subsample (xs n)
  (let ((count (len xs)))
    (if (<= count n)
      xs
      (map |k| (nth xs (floor (/ (* k count) n))) (range n)))))

;; The loudest section (spec §1.2: a swap lands on the loudest one); nil
;; when there are none.
(def default-section (secs)
  (reduce |best s| (if (or (= best nil) (> s.lufs best.lufs)) s best) nil secs))

;; The section playing at `t` seconds into the stem, or nil.
(def section-at (secs t)
  (first (filter |s| (and (>= t s.start) (< t s.end)) secs)))

;; The section after `s` (wrapping to the first).
(def next-section (secs s)
  (let ((i (if s (index-in secs s) -1)))
    (if (empty? secs) nil (nth secs (mod (+ i 1) (len secs))))))

;; ── Options ───────────────────────────────────────────────────────────────

;; Song `i`'s option for a card: its stems of the card's roles, or (silence
;; rule, spec §1.2) when those are quieter than -40 LUFS, its loudest other
;; stem, borrowed into this card (`:borrowed`, `:type` names the true role).
;; nil when the song has no usable stem.
(def option-for-song (songs i card)
  (let ((song (nth songs i))
        (doc (get song :analysis))
        (roles (card-roles card))
        (present (filter |r| (not (= (song-stem song r) nil)) roles))
        (loud (list-max (map |r| (stem-loudness doc r) present) -70))
        (quiet (and doc (<= loud silent-lufs))))
    (if (and (not (empty? present)) (not quiet))
      (dict :song i :roles roles :stems (map |r| (song-stem song r) roles)
            :type (card-label card) :borrowed false)
      (let ((others (filter |r| (and (not (= (song-stem song r) nil))
                                     (not (str-contains? (str roles) r))
                                     (> (stem-loudness doc r) silent-lufs))
                            (list "other" "vocals" "drums" "bass")))
            (best (reduce |b r| (if (or (= b nil) (> (stem-loudness doc r) (stem-loudness doc b))) r b)
                          nil others)))
        (if (= best nil)
          (if (empty? present)
            nil
            (dict :song i :roles roles :stems (map |r| (song-stem song r) roles)
                  :type (card-label card) :borrowed false))
          (dict :song i :roles (list best) :stems (list (song-stem song best))
                :type (role-label best) :borrowed true))))))

(def role-label (role)
  (cond ((= role "vocals") "Vocals") ((= role "other") "Synths")
        ((= role "drums") "Drums") ((= role "bass") "Bass") (else role)))

;; A card's four options: the base song's first, then the others in slot
;; order, one per song, duplicates (the same stems) dropped, first four.
(def card-options (songs base card)
  (let ((order (cons base (filter |i| (not (= i base)) (range (len songs)))))
        (all (filter |o| (not (= o nil)) (map |i| (option-for-song songs i card) order))))
    (take-unique all 4 (list))))

(def take-unique (xs n acc)
  (cond ((or (empty? xs) (>= (len acc) n)) acc)
        ((> (len (filter |o| (= o.stems (get (first xs) :stems)) acc)) 0) (take-unique (rest xs) n acc))
        (else (take-unique (rest xs) n (append acc (list (first xs)))))))

;; ── Warp ──────────────────────────────────────────────────────────────────

;; Warp is inverse (spec §1.3): 2 = 1x, 4 = ÷2, 1 = ×2. The hold-1/2/3
;; gesture's ladder: 2·2^round(-y·5), clamped to ¼x … 4x.
(def warp-ladder (list 8 4 2 1 0.5))

(def warp-for-y (y)
  (max 0.5 (min 8 (* 2 (pow 2 (round (* -5 y)))))))

(def warp-label (w)
  (cond ((>= w 8) "¼x") ((>= w 4) "½x") ((>= w 2) "1x") ((>= w 1) "2x") (else "4x")))

;; What the sampler's sample BPM is multiplied by: warp/2 (÷2 plays the
;; material at half speed, so its sample BPM reads twice as fast).
(def warp-ratio (w) (/ w 2))

;; ── Crossfade ─────────────────────────────────────────────────────────────

;; Base and alt gains for crossfade c (zp-shield §3.3, linear): base 1-c,
;; alt 1.02c (1.08c on the rhythm card).
(def xfade-gains (card c)
  (list (- 1 c) (* c (if (= card :rhythm) 1.08 1.02))))

;; ── Tape speed (spec §1.3) ────────────────────────────────────────────────

;; s in 0..1: 0 normal, 1 full slow-down.
(def tape-speed-bpm (bpm s) (+ (/ bpm 3) (* (/ (* 2 bpm) 3) (- 1 s))))
(def tape-speed-detune (s) (* -2000 s))

;; ── The orb's FX law (spec §1.4, zp-shield §3.7) ──────────────────────────

;; Orb position (spore units, ±0.26) to the four quadrant amounts, ordered
;; Q1 up-right (throw), Q2 down-right (filter / reverse), Q3 down-left
;; (halftime), Q4 up-left (gate / stutter): |x|·|y| of the position, only
;; the occupied quadrant non-zero. The original (×3.24 on a ±0.29 orb)
;; topped out at 0.44 on the diagonal; here each axis is scaled so full
;; reach on the diagonal is 1, since the macros map onto whole ranges.
(def orb-scale (/ (sqrt 2) 0.26))

(def quadrant-amounts (x y)
  (let ((ax (* (abs x) orb-scale)) (ay (* (abs y) orb-scale))
        (a (min 1 (* ax ay))))
    (cond ((< (sqrt (+ (* x x) (* y y))) 0.005) (list 0 0 0 0))
          ((and (> x 0) (>= y 0)) (list a 0 0 0))
          ((and (> x 0) (< y 0)) (list 0 a 0 0))
          ((and (<= x 0) (< y 0)) (list 0 0 a 0))
          (else (list 0 0 0 a)))))

;; The per-quadrant power curves (2, 0.125, 0.5, 0.08).
(def fx-curves (list 2 0.125 0.5 0.08))

(def curved-amount (q a)
  (if (<= a 0) 0 (pow a (nth fx-curves (- q 1)))))

;; ── Labels ────────────────────────────────────────────────────────────────

(def song-label (song)
  (let ((t (if song (get song :title) nil)))
    (if (and (string? t) (> (len t) 0)) t (if song (substring (str (get song :hash)) 0 8) ""))))
