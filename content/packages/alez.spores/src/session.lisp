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

(export cards card-roles card-label card-names role-card type-card silent-lufs
        fold12 parse-key transpose-diff fold-bpm effective-bpm lufs-trim
        role-loudness stem-loudness song-stem
        sections default-section section-at next-section
        segment-downbeats segment-warp-spec
        card-options option-for-song adapt-option-for-card option-badge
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

(def role-card (role)
  (cond ((or (= role "drums") (= role "bass")) :rhythm)
        ((= role "vocals") :vocals)
        (else :synths)))

(def type-card (t)
  (cond ((or (= t "Rhythm") (= t "Drums") (= t "Bass")) :rhythm)
        ((= t "Vocals") :vocals)
        (else :synths)))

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

;; A song's unrounded native tempo from its analysed beats when available
;; (allin1's top-level :bpm is often integer-rounded; averaging inlier
;; beat intervals recovers sub-BPM precision without recursion). Falls back
;; to doc.bpm or 120.
(def mean-of (xs)
  (if (empty? xs) 0 (/ (reduce |a x| (+ a x) 0 xs) (len xs))))

(def effective-bpm (doc)
  (let ((raw (if doc (get doc :bpm) nil))
        (has-raw (and (number? raw) (> raw 0)))
        (beats (num-list (if doc (get doc :beats) (list)))))
    (if (< (len beats) 5)
      (if has-raw raw 120)
      (let ((dts (filter |d| (and (> d 0.2) (< d 2.0))
                   (map |i| (- (nth beats (+ i 1)) (nth beats i))
                        (range (- (len beats) 1))))))
        (if (< (len dts) 4)
          (if has-raw raw 120)
          (let ((ref (if has-raw (/ 60 raw) (mean-of dts)))
                (inliers (filter |d| (<= (abs (- d ref)) (* 0.15 ref)) dts)))
            (if (>= (len inliers) 4)
              (/ 60 (mean-of inliers))
              (if has-raw raw (/ 60 (mean-of dts))))))))))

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

;; Quarter-beat tolerance (max 250 ms) for snapping allin1 segment edges to
;; their nearest downbeat so tiny boundary jitter never skips or doubles a bar.
(def bar-snap-tol (doc)
  (let ((bpm (effective-bpm doc)))
    (min 0.25 (* 0.25 (/ 60 (max 20 bpm))))))

;; The first downbeat inside [start - tol, end - tol), or nil.
(def downbeat-in (downbeats start end tol)
  (first (filter |d| (and (>= d (- start tol)) (< d (- end tol))) downbeats)))

;; Bar-aligned loop end for a segment starting at `down` with raw end `end`:
;; the last downbeat in (down, end + tol], else the next downbeat after
;; `down`, else `end`.
(def loop-end-for (downbeats down end tol)
  (let ((within (filter |d| (and (> d (+ down 0.01)) (<= d (+ end tol))) downbeats)))
    (if (not (empty? within))
      (nth within (- (len within) 1))
      (let ((after (first (filter |d| (> d (+ down 0.01)) downbeats))))
        (if after after end)))))

;; A song's playable sections for a card: every contiguous segment (at least
;; 2 s) that contains a downbeat, keeping all segments so the waveform has no
;; unclickable dead gaps. Loudness is still kept on each section so
;; `default-section` opens on the loudest part and `option-for-song` still
;; applies the silence rule when an entire stem is silent. Each is
;;   (dict :n i :seg segment-index :start s :end e :downbeat d :loop-end le :label l :lufs x)
;; with times in seconds, :downbeat the bar start, and :loop-end the
;; bar-aligned end of the segment.
(def sections (doc roles)
  (if (= doc nil)
    (list)
    (let ((segs (get doc :segments))
          (downs (num-list (get doc :downbeats)))
          (tol (bar-snap-tol doc))
          (count (len segs))
          (louds (map |r| (role-loudness doc r) roles))
          (all (filter |s| (not (= s nil))
                 (map |i| (section-of doc segs downs tol louds i count) (range count)))))
      (map |i| (merge (nth all i) :n i) (range (len all))))))

(def num-list (xs) (if (list? xs) (filter number? xs) (list)))

(def section-of (doc segs downs tol louds i count)
  (let ((seg (nth segs i))
        (start (num-or (get seg :start) 0))
        (end (if (< (+ i 1) count) (num-or (get (nth segs (+ i 1)) :start) start) (num-or (get seg :end) start)))
        (down (downbeat-in downs start end tol))
        (lufs (list-max (map |row| (if (< i (len row)) (nth row i) -70) louds) -70)))
    (if (or (< (- end start) 2) (= down nil))
      nil
      (dict :seg i :start start :end end :downbeat down
            :loop-end (loop-end-for downs down end tol)
            :label (let ((l (get seg :label))) (if (string? l) l ""))
            :lufs lufs))))

;; Downbeats spanning segment `sec` from `sec.downbeat` through `sec.loop-end`.
(def segment-downbeats (doc sec)
  (let ((downs (num-list (if doc (get doc :downbeats) (list))))
        (d0 sec.downbeat)
        (d1 sec.loop-end)
        (inside (filter |d| (and (>= d (- d0 0.001)) (<= d (+ d1 0.001))) downs))
        (with-start (if (or (empty? inside) (> (abs (- (first inside) d0)) 0.005))
                      (cons d0 inside)
                      inside))
        (last-d (nth with-start (- (len with-start) 1))))
    (if (> d1 (+ last-d 0.005))
      (append with-start (list d1))
      with-start)))

;; Native beats in one bar [a, b): counted from analysed `beats` when
;; consistent with the song's tempo (handling 2-beat turnarounds, 3/4 bars,
;; and skipped downbeats without stretching them to double/half speed),
;; otherwise rounded from `(b - a) * native-bpm / 60`.
(def bar-beats (beats a b native-bpm)
  (let ((dt (- b a))
        (expected (if (> native-bpm 0) (* dt (/ native-bpm 60)) 4))
        (tol (min 0.06 (* 0.25 (if (> native-bpm 0) (/ 60 native-bpm) 0.5))))
        (in-bar (if (empty? beats)
                  0
                  (len (filter |t| (and (>= t (- a tol)) (< t (- b tol))) beats)))))
    (if (and (> in-bar 0) (<= (abs (- in-bar expected)) (max 0.6 (* 0.35 expected))))
      in-bar
      (max 1 (round expected)))))

(def whole-bar? (beat)
  (and (> beat 0.5) (< (abs (- beat (* 4 (round (/ beat 4))))) 0.01)))

;; Warp markers ((frame beat) ...) and bar-aligned loop bounds for one
;; segment clip. Beat 0 (1.1.1) sits at `sec.downbeat`, and every downbeat
;; in the segment pins its exact source frame to its cumulative clip beat
;; (scaled by `folded-bpm / native-bpm`), eliminating bar-to-bar drift.
;; When a segment spans >= 1 bar and ends off a 4/4 bar boundary, the loop
;; end snaps to the last whole-bar marker so looping never wraps half a bar
;; out of phase while keeping all segment markers on the clip.
(def segment-warp-spec (doc sec native-bpm folded-bpm &optional (sr-override nil))
  (let ((sr (if (and (number? sr-override) (> sr-override 0))
              sr-override
              (let ((r (if doc (get doc :sample-rate) nil))) (if (number? r) r 44100))))
        (beats (num-list (if doc (get doc :beats) (list))))
        (downs (segment-downbeats doc sec))
        (fold (if (and (number? native-bpm) (> native-bpm 0) (number? folded-bpm) (> folded-bpm 0))
                (/ folded-bpm native-bpm)
                1))
        (start-frame (round (* sec.downbeat sr))))
    (if (< (len downs) 2)
      (let ((end-s (max (+ sec.downbeat 0.25) sec.loop-end)))
        (dict :start start-frame
              :loop-start start-frame
              :loop-end (round (* end-s sr))
              :anchor start-frame
              :sample-bpm (max 20 (min 400 (if (and (number? folded-bpm) (> folded-bpm 0)) folded-bpm 120)))
              :markers (list)
              :beats 4))
      (let ((acc (reduce |st i|
                   (let ((a (nth downs i))
                         (b (nth downs (+ i 1)))
                         (prev-beat (nth st 0))
                         (ms (nth st 1))
                         (step (* (bar-beats beats a b native-bpm) fold))
                         (next-beat (+ prev-beat step)))
                     (list next-beat (append ms (list (list (round (* b sr)) next-beat)))))
                   (list 0 (list (list (round (* (first downs) sr)) 0)))
                   (range (- (len downs) 1))))
            (total-beats (nth acc 0))
            (markers (nth acc 1))
            (d0 (first downs))
            (d-last (nth downs (- (len downs) 1)))
            (whole-bars (filter |m| (whole-bar? (nth m 1)) markers))
            (loop-m (if (and (> total-beats 4) (not (empty? whole-bars)))
                      (nth whole-bars (- (len whole-bars) 1))
                      (nth markers (- (len markers) 1))))
            (seg-bpm (if (and (> (- d-last d0) 0.01) (> total-beats 0))
                       (max 20 (min 400 (/ (* 60 total-beats) (- d-last d0))))
                       (max 20 (min 400 (if (and (number? folded-bpm) (> folded-bpm 0)) folded-bpm 120))))))
        (dict :start (nth (first markers) 0)
              :loop-start (nth (first markers) 0)
              :loop-end (nth loop-m 0)
              :anchor (nth (first markers) 0)
              :sample-bpm seg-bpm
              :markers markers
              :beats (nth loop-m 1))))))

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

;; The section playing at `t` seconds into the stem, falling back to the
;; nearest section if `t` lands in a short lead-in or tail outside the bars.
(def section-at (secs t)
  (if (empty? secs)
    nil
    (or (first (filter |s| (and (>= t s.downbeat) (< t s.loop-end)) secs))
        (first (filter |s| (and (>= t s.start) (< t s.end)) secs))
        (let ((before (filter |s| (<= s.downbeat t) secs)))
          (if (not (empty? before))
            (nth before (- (len before) 1))
            (first secs))))))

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
        (hash (get song :hash))
        (doc (get song :analysis))
        (roles (card-roles card))
        (present (filter |r| (not (= (song-stem song r) nil)) roles))
        (loud (list-max (map |r| (stem-loudness doc r) present) -70))
        (quiet (and doc (<= loud silent-lufs))))
    (if (and (not (empty? present)) (not quiet))
      (dict :song i :song-hash hash :roles roles :stems (map |r| (song-stem song r) roles)
            :type (card-label card) :source-card card :borrowed false)
      (let ((others (filter |r| (and (not (= (song-stem song r) nil))
                                     (not (str-contains? (str roles) r))
                                     (> (stem-loudness doc r) silent-lufs))
                            (list "other" "vocals" "drums" "bass")))
            (best (reduce |b r| (if (or (= b nil) (> (stem-loudness doc r) (stem-loudness doc b))) r b)
                          nil others)))
        (if (= best nil)
          (if (empty? present)
            nil
            (dict :song i :song-hash hash :roles roles :stems (map |r| (song-stem song r) roles)
                  :type (card-label card) :source-card card :borrowed false))
          (dict :song i :song-hash hash :roles (list best) :stems (list (song-stem song best))
                :type (role-label best) :source-card (role-card best) :borrowed true))))))

;; Adapt an option moved into `target-card`: `:rhythm` has two tracks (drums +
;; bass) and handles both 1-stem and 2-stem options natively; `:vocals` and
;; `:synths` have one audio track per deck, so a 2-stem Rhythm option maps
;; honestly to its primary stem (e.g. "Drums") so audio, waveform, and badge
;; always match.
(def adapt-option-for-card (o target-card)
  (if (or (not (map? o)) (= target-card :rhythm) (<= (len (get o :stems)) 1))
    o
    (let ((roles (get o :roles))
          (stems (get o :stems))
          (idx (first (filter |k| (not (= (nth stems k) nil)) (range (len stems))))))
      (if (= idx nil)
        o
        (let ((r (if (< idx (len roles)) (nth roles idx) "drums"))
              (h (nth stems idx)))
          (merge o :roles (list r) :stems (list h)
                   :type (role-label r) :source-card (role-card r)))))))

;; Stem-type badge label for an option inside `card`: shown whenever the
;; option's stem type differs from `card`'s native stem type (e.g. Vocals
;; dragged into Synths, Synths dragged into Vocals, Drums in Synths, or a
;; silence-borrowed stem).
(def option-badge (o card)
  (let ((t (if (map? o) (get o :type) nil)))
    (if (and (string? t) (> (len t) 0) (not (= t (card-label card))))
      t
      nil)))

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

;; Per-quadrant power curves on `a = |ax|·|ay|` (along the 45° diagonal,
;; a = u² in radial reach u ∈ [0, 1], so power 0.5 is linear in reach and
;; power 1 is quadratic):
;;   Q1 throw:    1.0 (u² — gentle echo volume / intensity build; granular's log curve becomes linear in u)
;;   Q2 filter:   0.5 (u  — even octave sweep through Filter's log-domain cutoff and smooth Utility fade)
;;   Q3 halftime: 0.5 (u  — linear halftime wet and EQ8 tilt)
;;   Q4 gate:     0.5 (u  — linear sweep across every Spore Roll 0.2/0.6/0.85 and Spore Gate 0.7/0.95 stage)
(def fx-curves (list 1 0.5 0.5 0.5))

(def curved-amount (q a)
  (if (<= a 0) 0 (pow a (nth fx-curves (- q 1)))))

;; ── Labels ────────────────────────────────────────────────────────────────

(def song-label (song)
  (let ((t (if song (get song :title) nil)))
    (if (and (string? t) (> (len t) 0)) t (if song (substring (str (get song :hash)) 0 8) ""))))
