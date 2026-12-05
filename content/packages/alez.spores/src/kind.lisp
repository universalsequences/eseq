;; alez.spores.kind — Spores (`spores` instance kind, docs/spores-spec.md §8):
;; a stem-swapping performance surface.
;;
;; Up to four songs go into a session; the first is the base, whose tempo
;; and key the rest follow. Three cards — Rhythm, Vocals, Synths — each play
;; the base song's stem and can cut or crossfade to the same part of another
;; song, section by section, on the bar. The orb above them is the FX stick:
;; each quadrant drives one of four macros (throw, filter, halftime, gate).
;;
;; Everything plays through ordinary project tracks the instance builds and
;; owns (alez.spores.rig): open Main to see them grouped Rhythm / Vocals /
;; Instrumental, with their bus chains.
;;
;; Keys while the Spores tab has focus (spec §1.5):
;;   hold z / x / c + drag the orb   pick the rhythm / vocals / synths option
;;                                   by quadrant (NW NE SW SE = 1..4)
;;   hold v + z/x/c, drag sideways   that card's crossfade
;;   hold 1 / 2 / 3, drag up/down    that card's warp (¼x … 4x)
;;   q / w / e                       press a card: then 1-0 jump to sections,
;;                                   arrows step them while looping, u expands
;;   a / s / d                       shuffle the card's stem
;;   r                               reverse halftime
;;   Shift while dragging            lock the FX quadrant (stack two)

(module alez.spores.kind)

(import eseq.kinds :refer (transport project))
(import eseq.views :as views)
;; The orb widget comes in through alez.spore.kind's own import of
;; alez.spore.orb. Do not `(import alez.spore.orb :refer (spore-orb))` here:
;; once the widget is defined, a later :refer of its name expands it and
;; fails with ":refer expects symbols".
(import alez.spore.kind :as spore)
(import alez.spore.orb)
(import alez.spores.session :as ss)
(import alez.spores.rig :as rig)
(import alez.spores.play :as play)

(export spores-view spores-sidebar spores-tick spores-create spores-key drop-song!
        card-color active-spores shown-section)

;; ── Palette ───────────────────────────────────────────────────────────────

(def bg (rgba 0.043 0.043 0.051 1))
(def panel (rgba 0.078 0.078 0.090 1))
(def panel-hi (rgba 0.110 0.110 0.125 1))
(def ink (rgba 0.92 0.92 0.94 1))
(def ink-dim (rgba 0.55 0.55 0.60 1))
(def ink-faint (rgba 0.32 0.32 0.36 1))
(def orb-green (rgba 0.30 0.95 0.50 1))

;; Rhythm #035FFF, vocals #FF6C03, synths #FF0331.
(def card-color (card)
  (cond ((= card :rhythm) (rgba 0.012 0.373 1.0 1))
        ((= card :vocals) (rgba 1.0 0.424 0.012 1))
        (else (rgba 1.0 0.012 0.192 1))))

(def card-tint (card a)
  (cond ((= card :rhythm) (rgba 0.012 0.373 1.0 a))
        ((= card :vocals) (rgba 1.0 0.424 0.012 a))
        (else (rgba 1.0 0.012 0.192 a))))

;; ── The live instance ─────────────────────────────────────────────────────

;; The kind is a singleton: its keymap handler and saved state reach the
;; instance through this (set by the view and the tick).
(def active-spores nil)

;; Sessions saved with the project, as (id session) rows.
(def saved-rows (list))

(views/def-saved-state "alez.spores"
  (lambda () (if active-spores
               (cons (list active-spores.id active-spores.session)
                     (filter |r| (not (= (first r) active-spores.id)) saved-rows))
               saved-rows))
  (lambda (rows) (set! saved-rows (filter |r| (and (list? r) (= (len r) 2)) (if (list? rows) rows (list))))))

(def restore-session! (self)
  (let ((row (first (filter |r| (= (first r) self.id) saved-rows))))
    (set! self.session (if row (nth row 1) (play/empty-session)))))

;; ── Waveforms ─────────────────────────────────────────────────────────────

;; Waveform buffers by stem hash ((hash buffer) …): loading one decodes
;; the stem.
(def wave-cache (list))

(def wave-of (hash)
  (if (not (string? hash))
    false
    (let ((hit (first (filter |p| (= (first p) hash) wave-cache))))
      (if hit
        (nth hit 1)
        (let ((buf (seq-sample-waveform (str "samples/" hash ".wav"))))
          (do (set! wave-cache (cons (list hash buf) wave-cache)) buf))))))

;; ── Creating and ticking ──────────────────────────────────────────────────

(def spores-create (self)
  (do (set! active-spores self)
      (rig/start! self)))

;; Which held key steers the orb: (mode card), mode one of :fx :pick :fade
;; :warp.
(def held-card (a b c)
  (cond ((key-held? a) :rhythm) ((key-held? b) :vocals) ((key-held? c) :synths) (else nil)))

(def key-mode ()
  (let ((fade (key-held? "v"))
        (pick (held-card "z" "x" "c"))
        (warp (held-card "1" "2" "3")))
    (cond ((and fade pick) (list :fade pick))
          (pick (list :pick pick))
          (warp (list :warp warp))
          (else (list :fx nil)))))

;; Orb position in spore units → normalised (−1 … 1 at full reach).
(def orb-nx (self) (/ self.orb-x 0.26))
(def orb-ny (self) (/ self.orb-y 0.26))

;; Card mode: past the dead zone the orb's quadrant picks option NW NE SW SE
;; = 0..3, on entry.
(def quadrant-option (x y)
  (if (< (sqrt (+ (* x x) (* y y))) 0.08)
    -1
    (if (>= y 0) (if (< x 0) 0 1) (if (< x 0) 2 3))))

(def steer-pick! (self card)
  (let ((o (quadrant-option (orb-nx self) (orb-ny self))))
    (when (and (>= o 0) (not (= o self.last-pick)))
      (do (set! self.last-pick o)
          (play/choose-option! self card o)
          (overlay! self (str (ss/card-label card) " · option " (+ o 1)))))))

;; v + card: relative crossfade from where the gesture started.
(def steer-fade! (self card)
  (let ((c (play/card-of self card))
        (start (if (< self.fade-start 0) c.xfade self.fade-start))
        (x (orb-nx self))
        (v (+ start (- (* 2 (clamp (/ (+ (* x 0.3) 0.3) 0.6) 0 1)) 1))))
    (do (when (< self.fade-start 0) (set! self.fade-start c.xfade))
        (play/set-xfade! self card v)
        (overlay! self (str (ss/card-label card) " crossfade " (round (* 100 (clamp v 0 1))) "%")))))

(def steer-warp! (self card)
  (let ((w (ss/warp-for-y (orb-ny self))))
    (play/set-warp! self card w)
    (overlay! self (str (ss/card-label card) " warp " (ss/warp-label w)))))

;; The orb's FX: each quadrant's |x|·|y| amount through its curve while the
;; orb is held, the Shift pin holding its own quadrant on. Let go, they are
;; 0 at once, as a joystick springs back: the release spring's jiggle is
;; only for the eye (through the steep curves its overshoot would flash the
;; opposite quadrant, gate and roll at 90%).
(def fx-amounts (self)
  (let ((now (if (= self.press 1) (ss/quadrant-amounts self.orb-x self.orb-y) (list 0 0 0 0)))
        (pin (if (= self.pin 1) (ss/quadrant-amounts self.pin-x self.pin-y) (list 0 0 0 0))))
    (map |n| (ss/curved-amount n (max (nth now (- n 1)) (nth pin (- n 1)))) (list 1 2 3 4))))

(def drive-fx! (self)
  (let ((amounts (fx-amounts self)))
    (for-each |n| (rig/set-fx! self n (nth amounts (- n 1))) (list 1 2 3 4))))

(def overlay! (self text)
  (do (when (not (= self.overlay text)) (set! self.overlay text))
      (set! self.overlay-age 0)))

(def tick-keys! (self dt)
  (let ((mk (key-mode)) (mode (first mk)) (card (nth mk 1)))
    (do
      (cond
        ((= mode :pick)
         (do (set! self.release-guard 0.25)
             (when (= self.press 1) (steer-pick! self card))))
        ((= mode :fade) (when (= self.press 1) (steer-fade! self card)))
        ((= mode :warp) (when (= self.press 1) (steer-warp! self card)))
        (else
          (do (set! self.release-guard (max 0 (- self.release-guard dt)))
              (set! self.last-pick -1)
              (set! self.fade-start -1)
              (when (rig/rig-ready? self) (drive-fx! self)))))
      (when (not (= self.mode mode)) (set! self.mode mode))
      (when (not (= self.mode-card card)) (set! self.mode-card card)))))

;; Display positions (seconds into each card's playing song).
(def tick-positions! (self)
  (for-each |card| (let ((c (play/card-of self card))
                         (t (play/slot-position self c c.active))
                         (old (cond ((= card :rhythm) self.pos-rhythm) ((= card :vocals) self.pos-vocals) (else self.pos-synths)))
                         (v (if (= t nil) -1 t)))
                     (when (> (abs (- old v)) 0.04)
                       (cond ((= card :rhythm) (set! self.pos-rhythm v))
                             ((= card :vocals) (set! self.pos-vocals v))
                             (else (set! self.pos-synths v)))))
            ss/cards))

;; :on-tick — build the rig, follow the transport, steer by keys and orb,
;; spring the orb home. Awake while anything moves or a session can play.
(def spores-tick (self dt)
  (do
    (set! active-spores self)
    (when (= self.session nil) (restore-session! self))
    (let ((building (rig/advance! self))
          (springing (spore/spore-tick self dt))
          (playing transport.playing))
      (do
        (when (not (= playing self.was-playing))
          (do (set! self.was-playing playing)
              (play/on-play-edge! self playing)))
        (tick-keys! self dt)
        (when playing (tick-positions! self))
        (when (< self.overlay-age 3) (set! self.overlay-age (+ self.overlay-age dt)))
        (or building springing playing (= self.press 1)
            (not (empty? (keys-held)))
            (< self.overlay-age 3)
            (not (empty? (get self.session :songs))))))))

;; ── Keys ──────────────────────────────────────────────────────────────────

(def card-for-key (k a b c)
  (cond ((= k a) :rhythm) ((= k b) :vocals) ((= k c) :synths) (else nil)))

(def digit-section (k)
  (let ((ds (list "1" "2" "3" "4" "5" "6" "7" "8" "9" "0"))
        (hits (filter |i| (= (nth ds i) k) (range 10))))
    (if (empty? hits) -1 (first hits))))

;; The Spores tab's :on-key (spores-mode). Held keys (z x c v 1 2 3) are
;; read by the tick from (keys-held); here they are only consumed.
(def spores-key (key text)
  (let ((self active-spores))
    (if (= self nil)
      false
      (let ((pressed self.pressed-card)
            (shuffle (card-for-key key "a" "s" "d"))
            (press (card-for-key key "q" "w" "e")))
        (cond
          (press (do (set! self.pressed-card (if (= pressed press) nil press)) true))
          ((and pressed (>= (digit-section key) 0))
           (do (play/set-section! self pressed (digit-section key)) true))
          ((and pressed (or (= key "LEFT") (= key "UP")))
           (do (play/step-section! self pressed -1) true))
          ((and pressed (or (= key "RIGHT") (= key "DOWN")))
           (do (play/step-section! self pressed 1) true))
          ((and pressed (= key "u"))
           (do (set! self.expanded (if (= self.expanded pressed) nil pressed)) true))
          ((and pressed (= key "l")) (do (play/toggle-loop! self pressed) true))
          ((= key "ESC") (do (set! self.pressed-card nil) (set! self.expanded nil) true))
          (shuffle (do (play/shuffle! self shuffle) true))
          ((= key "r") (do (toggle-reverse! self) true))
          ((or (= key "z") (= key "x") (= key "c") (= key "v")
               (= key "1") (= key "2") (= key "3"))
           true)
          (else false))))))

(def toggle-reverse! (self)
  (let ((d (rig/bus-device (rig/rig-bus self :synths) "Spore Halftime"))
        (p (if d (first (filter |p| (= p.name "reverse") d.params)) nil)))
    (when p
      (do (set! p.base (if (> p.base 0.5) 0 1))
          (overlay! self (if (> p.base 0.5) "reverse off" "reverse halftime"))))))

(define-mode "alez.spores.kind/spores-mode" :read-only true :live-keys false
  :on-key "alez.spores.kind/spores-key")

;; ── Pieces ────────────────────────────────────────────────────────────────

(def text (s size color &key (width nil) (key nil))
  (label s :font-size size :color color :bg :transparent :width (if width width (* 0.62 (+ 1 (len (str s)))))))

(def pill (label-text on color on-click &key (width 3.2) (debug nil))
  (button label-text :debug-name debug
    :width width :height 1.25 :font-size 8.2 :corner-radius 6
    :active (if on 1 0)
    :background-color panel-hi :active-background-color color
    :border-color :transparent
    :color ink-dim :active-color ink
    :on-click on-click))

(def transpose-text (n)
  (cond ((> n 0) (str "+" n)) ((< n 0) (str n)) (else "±0")))

;; Card c's display position (seconds; -1 while nothing plays).
(def card-pos (self card)
  (cond ((= card :rhythm) self.pos-rhythm) ((= card :vocals) self.pos-vocals) (else self.pos-synths)))

;; The section a card shows (alez.spores.play/shown-section). Reading the
;; card's position makes what shows it re-run as the playhead moves on.
(def shown-section (self c)
  (do (card-pos self c.card)
      (play/shown-section self c c.active)))

(def card-wave (self c height &key (thumb false) (hash nil))
  (let ((o (play/slot-option c c.active))
        (h (if hash hash (if o (first o.stems) nil)))
        (buf (wave-of h))
        (dur (if buf (get buf :duration) 1)))
    (if buf
      ;; The playhead and section are read inside the subtree: a keyed
      ;; subtree re-runs only on what it reads itself.
      (subtree :key (str "spores-wave-" c.card "-" h "-" thumb)
        (let ((c (play/card-of self c.card))
              (sec (if thumb nil (shown-section self c)))
              (pos (card-pos self c.card)))
        (waveform :debug-name (if thumb "spores-thumb-wave" (str "spores-wave-" (ss/card-label c.card)))
          :width :fill :height height :header-height 0
          :bg :transparent :background-color :transparent
          :grid-major-color :transparent :grid-minor-color :transparent
          :waveform-color (card-color c.card)
          :inactive-waveform-color (if thumb (card-tint c.card 0.75) (rgba 0.26 0.26 0.30 1))
          :playhead-color (rgba 1 1 1 0.85)
          :view-start 0 :view-duration dur
          :selection-start (if sec sec.start 0)
          :selection-end (if sec sec.end (if thumb dur 0))
          :playhead-time (if thumb -1 pos)
          ;; A click picks the section under it; thumbs leave clicks to their chip.
          :on-action (if thumb nil
                       |e| (when (= e.type :set-cursor) (play/section-at-time! self c.card e.time)))
          :buffer buf)))
      (box :width :fill :height height :corner-radius 4 :background-color (rgba 1 1 1 0.03)
        :h-align :center :v-align :center
        (text (if thumb "" "drop a song") 7.5 ink-faint :width 8)))))

;; One of the card's four options: number, song, stem kind.
(def option-chip (self c i)
  (let ((o (if (< i (len c.options)) (nth c.options i) nil))
        (song (if o (play/song-of self o.song) nil))
        (on (and o (if (= i 0) (= c.active :base) (and (= c.active :alt) (= c.alt i))))))
    (box :key (str "spores-chip-" c.card "-" i)
      :debug-name (str "spores-chip-" (ss/card-label c.card) "-" i)
      :width :fill :height 1.2 :corner-radius 5 :padding 0.1
      :background-color (if on (card-tint c.card 0.28) (rgba 1 1 1 0.035))
      :border-width (if on 1 0) :border-color (card-color c.card)
      :on-click |x y r| (play/choose-option! self c.card i)
      (if o
        (h-stack :gap 0.25 :align :center :width :fill
          (box :width 2.6 :height 0.95 :corner-radius 3 :background-color (rgba 0 0 0 0.35)
            (card-wave self c 0.95 :thumb true :hash (first o.stems)))
          (text (let ((l (ss/song-label song))) (substring l 0 (min 22 (len l)))) 7.2
                (if on ink ink-dim) :width 12)
          (when (= o.borrowed true) (text "↺" 7 ink-faint :width 1)))
        (text (str (+ i 1)) 7 ink-faint :width 2)))))

;; Fader: cubic taper, unity at 0.63, max gain 4.
(def fader (self c height)
  (vslider :debug-name (str "spores-fader-" (ss/card-label c.card))
    :height height :width 1.3
    :value (pow (/ c.gain 4) (/ 1 3)) :min 0 :max 1
    :fill (card-color c.card) :dot-color ink
    :on-change |v| (play/set-fader! self c.card (* 4 v v v))))

(def warp-pills (self c)
  (let ((w (play/slot-warp self c c.active)))
  (h-stack :gap 0.2
    (pill "1x" (= w 2) (card-color c.card) |e| (play/set-warp! self c.card 2) :width 2.4
          :debug (str "spores-warp-1x-" (ss/card-label c.card)))
    ;; Warp is inverse (spec §1.3): 4 is half speed, 1 double.
    (pill "÷2" (= w 4) (card-color c.card) |e| (play/set-warp! self c.card 4) :width 2.4
          :debug (str "spores-warp-half-" (ss/card-label c.card)))
    (pill "×2" (= w 1) (card-color c.card) |e| (play/set-warp! self c.card 1) :width 2.4
          :debug (str "spores-warp-double-" (ss/card-label c.card))))))

;; What the card's selected slot plays at, in semitones: its transpose plus
;; the key match to the base song. Drag or type it; the octave buttons
;; move it by 12 (a stem that came in an octave off).
(def transpose-control (self c)
  (let ((st (play/slot-semitones self c c.active))
        (auto (- st c.transpose))
        (set-to |v| (play/set-transpose! self c.card (- v auto))))
    (h-stack :gap 0.1 :align :center
      (button "−12" :debug-name (str "spores-octave-down-" (ss/card-label c.card))
        :width 1.6 :height 1.1 :font-size 7 :corner-radius 4
        :background-color panel-hi :border-color :transparent :color ink-dim
        :on-click |e| (set-to (- st 12)))
      (number-picker :key (str "spores-transpose-" c.card)
        :debug-name (str "spores-transpose-" (ss/card-label c.card))
        :width 3 :height 1.1 :font-size 8.2
        :value st :min -48 :max 48 :decimals 0 :step 1
        :on-change |v| (set-to (round v)))
      (button "+12" :debug-name (str "spores-octave-up-" (ss/card-label c.card))
        :width 1.6 :height 1.1 :font-size 7 :corner-radius 4
        :background-color panel-hi :border-color :transparent :color ink-dim
        :on-click |e| (set-to (+ st 12))))))

(def card-title-row (self c)
  (let ((pressed (= self.pressed-card c.card)))
    (h-stack :gap 0.3 :align :center :width :fill :height 1.3
      (box :width 0.55 :height 0.55 :corner-radius 3 :background-color (card-color c.card))
      (text (ss/card-label c.card) 9 (if pressed (card-color c.card) ink) :width 6)
      (box :flex 1)
      (transpose-control self c)
      (button "…" :debug-name (str "spores-card-menu-" (ss/card-label c.card))
        :width 1.8 :height 1.15 :font-size 9 :corner-radius 5
        :background-color :transparent :border-color :transparent :color ink-dim
        :on-click |e| (set! self.expanded (if (= self.expanded c.card) nil c.card))))))

(def song-title-of (self c)
  (let ((song (play/slot-song self c c.active)))
    (if song (ss/song-label song) "no song")))

(def section-text (self c)
  (let ((sec (shown-section self c))
        (lp (get c (if (= c.active :base) :base-loop :alt-loop))))
    (str (if sec sec.label "—") (if lp " · loop" ""))))

;; A song dropped on a card (from the sidebar or the browser): it joins the
;; session and, unless it is the first, the card cuts to its option.
;; The browser's rows carry a path (samples/<hash>.wav) and a name, the
;; sidebar's a hash and a title: either way, the hash and the song's title.
(def path-hash (p)
  (let ((parts (string-split p "/")))
    (first (string-split (nth parts (- (len parts) 1)) "."))))

(def dropped-title (payload hash)
  (let ((t (or (get payload :title) (get payload :name) (get payload :label)))
        (hit (first (filter |s| (= s.hash hash) (songs-query "")))))
    (cond (hit hit.title) ((string? t) t) (else ""))))

(def drop-song! (self card event)
  (let ((payload (get event :payload))
        (raw (if (map? payload) (or (get payload :hash) (get payload :path)) nil))
        (hash (if (string? raw) (path-hash raw) nil))
        (title (if (string? hash) (dropped-title payload hash) nil)))
    (when (string? hash)
      (do (play/add-song! self hash (if (string? title) title ""))
          (let ((c (play/card-of self card))
                (i (first (filter |k| (let ((o (nth c.options k)) (song (play/song-of self o.song)))
                                        (and song (= song.hash hash)))
                                  (range (len c.options))))))
            (when (and i (> i 0)) (play/choose-option! self card i)))))))

(def stem-card (self card)
  (let ((c (play/card-of self card))
        (open (= self.expanded card))
        (pressed (= self.pressed-card card)))
    (box :key (str "spores-card-" card)
      :debug-name (str "spores-card-" (ss/card-label card))
      :width 25 :height 12.6 :padding 0.45 :corner-radius 12
      :background-color panel
      :border-width (if (or open pressed) 1 0)
      :border-color (if (or open pressed) (card-color card) :transparent)
      :drop-types (list "sample")
      :drop-hover-border-color (card-color card)
      :on-drop |event| (drop-song! self card event)
      (v-stack :gap 0.35 :width :fill :height :fill
        (card-title-row self c)
        (box :width :fill :height 2.6 :corner-radius 6 :background-color (rgba 0 0 0 0.35) :padding 0.1
          (card-wave self c 2.4))
        (h-stack :gap 0.3 :align :center :width :fill
          (warp-pills self c)
          (box :flex 1)
          (text (section-text self c) 7.5 (card-color card) :width 6.5))
        (h-stack :gap 0.4 :width :fill :flex 1
          (v-stack :gap 0.15 :flex 1 :width :fill
            (text (song-title-of self c) 8 ink :width 16)
            (option-chip self c 0) (option-chip self c 1)
            (option-chip self c 2) (option-chip self c 3))
          (fader self c 5.8))))))

;; ── The expanded card ─────────────────────────────────────────────────────

(def section-buttons (self c)
  (let ((secs (play/slot-sections self c c.active))
        (cur (shown-section self c)))
    (h-stack :gap 0.2 :width :fill
      (each secs
        |s| (pill (str (+ s.n 1) " " s.label) (and cur (= cur.n s.n)) (card-color c.card)
                  |e| (play/set-section! self c.card s.n) :width 6.2
                  :debug (str "spores-section-" s.n))))))

(def expanded-card (self card)
  (let ((c (play/card-of self card))
        (song (play/slot-song self c c.active))
        (secs (play/slot-sections self c c.active)))
    (box :key "spores-expanded" :debug-name "spores-expanded"
      :width :fill :height 15 :padding 0.6 :corner-radius 12 :background-color panel
      :border-width 1 :border-color (card-tint card 0.6)
      (h-stack :gap 0.6 :width :fill :height :fill
        (v-stack :gap 0.35 :flex 1 :width :fill :height :fill
          (h-stack :gap 0.4 :align :center :width :fill
            (box :width 0.6 :height 0.6 :corner-radius 3 :background-color (card-color card))
            (text (ss/card-label card) 10 ink :width 6)
            (text (song-title-of self c) 8.5 ink-dim :width 20)
            (box :flex 1)
            (text (section-text self c) 8.5 (card-color card) :width 9)
            (button "×" :debug-name "spores-expanded-close" :width 1.6 :height 1.2 :font-size 9
              :background-color :transparent :border-color :transparent :color ink-dim
              :on-click |e| (set! self.expanded nil)))
          (box :width :fill :height 6 :corner-radius 8 :background-color (rgba 0 0 0 0.4) :padding 0.15
            (card-wave self c 5.7))
          (section-buttons self c)
          (h-stack :gap 0.4 :align :center :width :fill
            (warp-pills self c)
            (pill (if c.quantize "☑ Quantize" "☐ Quantize") c.quantize (card-tint card 0.5)
                  |e| (play/set-quantize! self card (not c.quantize)) :width 6.4 :debug "spores-quantize")
            (pill "Loop" (not (= (get c (if (= c.active :base) :base-loop :alt-loop)) nil)) (card-color card)
                  |e| (play/toggle-loop! self card) :width 3.6 :debug "spores-loop")
            (pill "Mute" c.mute (rgba 0.6 0.6 0.6 1) |e| (play/toggle-mute! self card) :width 3.6)
            (box :flex 1)
            (text (str (if song (round (/ transport.bpm (ss/warp-ratio (play/slot-warp self c c.active)))) "—") " BPM") 8.5 ink-dim :width 7)
            (text (str (len secs) " sections") 8 ink-faint :width 7)))
        (v-stack :gap 0.22 :width 15
          (text "Options" 8 ink-dim :width 8)
          (option-chip self c 0) (option-chip self c 1)
          (option-chip self c 2) (option-chip self c 3))
        (fader self c 12)))))

;; ── The orb and its overlays ──────────────────────────────────────────────

(def quadrant-label (self n name)
  (let ((a (nth (fx-amounts self) (- n 1))))
    (v-stack :gap 0.05 :width 9 :height 2
      (text name 8.5 (if (> a 0.01) orb-green ink-faint) :width 9)
      (text (if (> a 0.01) (str (round (* 100 a)) "%") "") 7.5 ink-dim :width 6))))

(def mode-hint (self)
  (cond
    ((= self.mode :pick) (str "pick " (ss/card-label self.mode-card) " · NW NE SW SE"))
    ((= self.mode :fade) (str "crossfade " (ss/card-label self.mode-card) " · drag sideways"))
    ((= self.mode :warp) (str "warp " (ss/card-label self.mode-card) " · drag up / down  ¼x ½x 1x 2x 4x"))
    ((< self.overlay-age 2.5) self.overlay)
    ((= self.pin 1) "locked · release Shift to unlock")
    (else "drag the orb · Shift locks a quadrant")))

(def quadrant-column (self top top-name bottom bottom-name)
  (v-stack :width 9 :padding 0.4
    (quadrant-label self top top-name)
    (box :height 5)
    (quadrant-label self bottom bottom-name)))

(def orb-stage (self)
  (v-stack :key "spores-orb-stage" :width :fill :flex 1 :gap 0.1
    (h-stack :width :fill :flex 1 :v-align :center :align :center
      (quadrant-column self 4 "Gate" 3 "Halftime")
      (alez.spore.orb/spore-orb :key (str "spores-orb-" self.id) :debug-name "spores-orb"
        :width :fill :height 8 :flex 1
        :orb-x #'self.orb-x :orb-y #'self.orb-y
        :press-x #'self.press-x :press-y #'self.press-y :press #'self.press
        :pin-x #'self.pin-x :pin-y #'self.pin-y :pin #'self.pin
        :on-pointer |p| (spore/spore-pointer self p))
      (quadrant-column self 1 "Throw" 2 "Filter"))
    (h-stack :width :fill :height 1.1
      (box :flex 1)
      (text (mode-hint self) 8.5 ink-dim :width 34)
      (box :flex 1))))

;; ── Header ────────────────────────────────────────────────────────────────

(def base-song (self) (play/song-of self (get self.session :base)))

(def header (self)
  (let ((base (base-song self)))
    (h-stack :gap 0.6 :align :center :width :fill :height 1.8
      (box :width 0.9 :height 0.9 :corner-radius 8 :background-color orb-green)
      (text "Spores" 11 ink :width 5)
      (text (if base (ss/song-label base) "add songs from the sidebar") 8.5 ink-dim :width 22)
      (box :flex 1)
      (when base
        (h-stack :gap 0.3 :align :center
          (text "tape" 7.5 ink-faint :width 2.6)
          (hslider :debug-name "spores-tape-speed" :width 9 :height 1
            :value (- 1 (play/tape-of self)) :min 0 :max 1 :fill orb-green
            :on-change |v| (play/set-tape-speed! self (- 1 v)))))
      (when base (text (str transport.bpm " BPM") 8.5 ink :width 6))
      (when base (text (ss/key-label base.key) 8.5 ink-dim :width 4))
      (when (not (rig/rig-ready? self))
        (text (str "rig: " (rig/stage-label self)) 8 (rgba 1 0.75 0.3 1) :width 12))
      (button (if transport.playing "■ Stop" "▶ Play") :debug-name "spores-play"
        :width 5.4 :height 1.4 :font-size 8.5 :corner-radius 7
        :background-color (if transport.playing (rgba 0.30 0.95 0.50 0.25) panel-hi)
        :border-color :transparent :color ink
        :on-click |e| (seq-set-playing (not transport.playing))))))

(def spores-view (self)
  (do
    (set! active-spores self)
    (when (= self.session nil) (restore-session! self))
    (box :key (str "spores-" self.id) :debug-name "spores-view"
      :width :fill :height :fill :padding 0.7 :background-color bg
      (v-stack :gap 0.6 :width :fill :height :fill
        (header self)
        (orb-stage self)
        (h-stack :gap 0.8 :width :fill :h-align :center :height 12.6 :shrink 0
          (box :flex 1)
          (stem-card self :rhythm) (stem-card self :vocals) (stem-card self :synths)
          (box :flex 1))
        (when self.expanded (expanded-card self self.expanded))))))

;; ── Sidebar: the library ──────────────────────────────────────────────────

(def library (self)
  (if (and (list? self.lib) (= self.lib-query self.query))
    self.lib
    (let ((songs (songs-query self.query)))
      (do (set! self.lib songs) (set! self.lib-query self.query) songs))))

(def in-session? (self hash)
  (not (empty? (filter |s| (= s.hash hash) (get self.session :songs)))))

(def song-row (self s)
  (let ((here (in-session? self s.hash)))
    (box :key (str "spores-lib-" s.hash) :debug-name "spores-lib-song"
      :width :fill :height 2.2 :corner-radius 6 :padding 0.25
      :background-color (if here (rgba 0.30 0.95 0.50 0.10) (rgba 1 1 1 0.03))
      :drag-type "sample" :drag-payload (dict :path s.path :hash s.hash :title s.title)
      :on-double-click |e| (play/add-song! self s.hash s.title)
      (h-stack :gap 0.3 :align :center :width :fill
        (v-stack :gap 0.05 :flex 1 :width :fill
          (text (ss/song-label s) 8.2 (if here orb-green ink) :width 16)
          (text (str (if (number? s.bpm) (round s.bpm) "?") " BPM · " (ss/key-label s.key) " · "
                     (len s.roles) " stems") 7 ink-faint :width 16))
        (if here
          (text "in" 7.5 orb-green :width 1.5)
          (button "+" :debug-name "spores-lib-add" :width 1.8 :height 1.4 :font-size 9 :corner-radius 5
            :background-color panel-hi :border-color :transparent :color ink
            :on-click |e| (play/add-song! self s.hash s.title)))))))

(def session-row (self i s)
  (let ((base (= i (get self.session :base))))
    (h-stack :key (str "spores-session-" i) :gap 0.3 :align :center :width :fill :height 1.6
      (button (if base "★" "☆") :debug-name "spores-make-base" :width 1.6 :height 1.3 :font-size 8.5
        :background-color :transparent :border-color :transparent :color (if base orb-green ink-faint)
        :on-click |e| (play/set-base! self i))
      (text (ss/song-label s) 8 ink :width 11)
      (text (str (round s.bpm)) 7.5 ink-dim :width 2.5)
      (button "×" :debug-name "spores-remove-song" :width 1.6 :height 1.3 :font-size 8.5
        :background-color :transparent :border-color :transparent :color ink-faint
        :on-click |e| (play/remove-song! self i)))))

(def job-row (j)
  (h-stack :gap 0.3 :align :center :width :fill :height 1.4
    (text (if (string? j.title) j.title (substring j.song 0 8)) 7.5 ink-dim :width 10)
    (box :width 5 :height 0.35 :corner-radius 2 :background-color (rgba 1 1 1 0.08)
      (box :width (* 5 (clamp j.progress 0 1)) :height 0.35 :corner-radius 2 :background-color orb-green))
    (text (str j.stage) 7 ink-faint :width 5)))

(def spores-sidebar (self)
  (let ((songs (get self.session :songs))
        (jobs (filter |j| (or (= j.status :running) (= j.status :queued)) (stem-jobs))))
    (box :key (str "spores-sidebar-" self.id) :debug-name "spores-sidebar"
      :width :fill :height :fill :padding 0.5 :background-color bg
      (v-stack :gap 0.45 :width :fill :height :fill
        (text "Session" 9 ink :width 8)
        (if (empty? songs)
          (text "double-click a song to start" 7.5 ink-faint :width 16)
          (v-stack :gap 0.1 :width :fill
            (each (range (len songs)) |i| (session-row self i (nth songs i)))))
        (when (not (empty? jobs))
          (v-stack :gap 0.1 :width :fill
            (text "Splitting" 8 ink-dim :width 8)
            (each jobs |j| (job-row j))))
        (h-stack :gap 0.3 :align :center :width :fill
          (text "Songs" 9 ink :width 5)
          (box :flex 1)
          (button "↻" :debug-name "spores-lib-refresh" :width 1.8 :height 1.3 :font-size 8.5
            :background-color panel-hi :border-color :transparent :color ink-dim
            :on-click |e| (set! self.lib nil)))
        (subtree :key "spores-search"
          (text-input :debug-name "spores-search" :width :fill :height 1.4 :font-size 8.2
            :value self.query :placeholder "Search songs…" :clearable true
            :on-change |v| (set! self.query v)))
        (scroll :width :fill :flex 1
          (v-stack :gap 0.2 :width :fill
            (each (library self) |s| (song-row self s))))))))

;; ── Tab icon: three cards under an orb ────────────────────────────────────

(defwidget spores-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((ink (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate 0 -0.28 (sdf/circle 0.28)) ink)
      (sdf/fill (sdf/translate -0.52 0.48 (sdf/rounded-rect 0.36 0.4 0.08)) ink)
      (sdf/fill (sdf/translate 0 0.48 (sdf/rounded-rect 0.36 0.4 0.08)) ink)
      (sdf/fill (sdf/translate 0.52 0.48 (sdf/rounded-rect 0.36 0.4 0.08)) ink))))

(def-kind spores
  :document ()
  :state ((orb-x 0) (orb-y 0) (press-x 0) (press-y 0) (press 0)
          (grab-x 0) (grab-y 0) (pin-x 0) (pin-y 0) (pin 0) (vel-x 0) (vel-y 0)
          (session :any :default nil)
          (rig-stage 0) (rig-wait 0)
          (was-playing false)
          (mode :fx) (mode-card :any :default nil) (last-pick -1) (fade-start -1) (release-guard 0)
          (pressed-card :any :default nil) (expanded :any :default nil)
          (overlay "") (overlay-age 9)
          (pos-rhythm -1) (pos-vocals -1) (pos-synths -1)
          (query "") (lib :any :default nil) (lib-query :any :default nil))
  :view spores-view
  :sidebar spores-sidebar
  :singleton true
  :icon "spores-tab-icon"
  :icon-fill '(0.30 0.95 0.50)
  :keymap "alez.spores.kind/spores-mode"
  :on-create spores-create
  :on-tick spores-tick)
