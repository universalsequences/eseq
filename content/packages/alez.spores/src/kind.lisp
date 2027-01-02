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
;;                                   arrows step them while looping, u expands,
;;                                   l loops at the playhead, f stars the segment
;;   a / s / d                       shuffle the card's stem
;;   r                               reverse halftime
;;   Shift while dragging            lock the FX quadrant (stack two)

(module alez.spores.kind)

(import eseq.kinds :refer (transport project))
(import eseq.seq-core-state)
(import eseq.gestures :refer (drag-gesture))
(import eseq.views :as views)
(import eseq.view-kit :as vk)
(import eseq.preview-strip :refer (stop-preview toggle-preview! preview-strip))
;; The orb widget comes in through alez.spore.kind's own import of
;; alez.spore.orb. Do not `(import alez.spore.orb :refer (spore-orb))` here:
;; once the widget is defined, a later :refer of its name expands it and
;; fails with ":refer expects symbols".
(import alez.spore.kind :as spore)
(import alez.spore.orb)
(import alez.spores.session :as ss)
(import alez.spores.rig :as rig)
(import alez.spores.play :as play)
(import alez.spores.fx :as fx)
(import alez.fx.catalog :as cat)

(export spores-view spores-sidebar spores-tick spores-create spores-key
        drop-song! drop-on-card! drop-song-on-orb!
        card-color active-spores shown-section select-sidebar-item! sidebar-preview)

;; ── Palette ───────────────────────────────────────────────────────────────

;; Follow the active app theme for all surfaces, borders, controls, and ink;
;; matching the mixer's strip/control/border tokens. Only the three stem
;; identity colors stay fixed.
(def bg :buffer-bg)
(def panel :mixer-strip-bg)
(def panel-hi :mixer-control-bg)
(def well-bg :bg)
(def border-subtle :mixer-strip-border)
(def ink :fg)
(def ink-dim :dim)
(def ink-faint :dimmer)
(def ink-on-accent :white)
(def orb-green :green)
(def card-font 10)

;; Rhythm #035FFF, vocals #FF6C03, synths #FF0331.
(def card-rgb (card)
  (cond ((= card :rhythm) (list 0.012 0.373 1.0))
        ((= card :vocals) (list 1.0 0.424 0.012))
        (else (list 1.0 0.012 0.192))))

;; Mixer clip palette lift (matches `clip-pad-rgb` in ui/mixer.lisp) so dark
;; clip labels stay crisp on every stem color.
(def clip-rgb (card k lift)
  (let ((c (card-rgb card)))
    (map (lambda (i) (+ (* k (nth c i) (- 1 lift)) lift)) (range 3))))

(def clip-rgba (card k lift &optional (a 1.0))
  (let ((c (clip-rgb card k lift)))
    (list 'rgba (nth c 0) (nth c 1) (nth c 2) a)))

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

;; Sessions saved with the project, as decoded (id session-dict) rows.
(def saved-rows (list))

;; Tracks which instance id has already synced its restored session onto the
;; live rig (gains, pitch, armed clips) once `rig/rig-ready?` becomes true.
(def synced-rig-id nil)

(def encode-saved-rows ()
  (let ((live (if (and active-spores (map? active-spores.session))
                (cons (list active-spores.id active-spores.session)
                      (filter |r| (not (= (first r) active-spores.id)) saved-rows))
                saved-rows)))
    (filter |r| (not (= (nth r 1) nil))
      (map |r| (list (first r) (play/encode-session (nth r 1))) live))))

(def find-saved-row (id)
  (let ((exact (first (filter |r| (= (first r) id) saved-rows))))
    (cond (exact exact)
          ((= (len saved-rows) 1) (first saved-rows))
          (else nil))))

(def restore-session! (self)
  (let ((row (find-saved-row self.id)))
    (do (play/set-session! self (if row (nth row 1) (play/empty-session)))
        (set! self.sec-rhythm -1)
        (set! self.sec-vocals -1)
        (set! self.sec-synths -1)
        (set! synced-rig-id nil)
        (instance-tick-wake self))))

(def live-spores ()
  (if (and active-spores (get project.instances-by-id (str active-spores.id)))
    active-spores
    (let ((row (first (filter |r| (= (get r :kind) "alez/spores:spores") project.instances))))
      (if row (instance-ref (get row :id)) nil))))

(def restore-saved-rows! (rows)
  (let ((decoded (filter |r| (not (= r nil))
                   (map play/decode-saved-row (if (list? rows) rows (list))))))
    (do (set! saved-rows decoded)
        (play/reset-launch-memo!)
        (set! last-fx-driven nil)
        (set! synced-rig-id nil)
        (when (empty? decoded)
          (do (set! active-spores nil)
              (play/sync-ui-session! nil)))
        ;; If the live instance already rendered empty (e.g. tick ran before
        ;; restore-extras-hook, or hot-reloading into an already-open project),
        ;; apply the restored session immediately.
        (let ((inst (live-spores)))
          (when (and inst
                     (not (empty? decoded))
                     (empty? (get (play/session-of inst) :songs)))
            (do (set! active-spores inst)
                (restore-session! inst)))))))

(views/def-saved-state "alez.spores"
  (lambda () (encode-saved-rows))
  (lambda (rows) (restore-saved-rows! rows)))

;; ── Waveforms ─────────────────────────────────────────────────────────────

;; Waveform buffers by stem hash (`dict` hash -> buffer-or-:none). Missing stems
;; decode asynchronously off the UI thread (`:async true`) so pointing at a new
;; stem while dragging the orb never stalls a frame; `wave-pending` tracks
;; in-flight hashes until they land and bump `spores-ui.wave-rev`.
(def wave-cache (dict))
(def wave-pending (list))

(def queue-wave-pending! (self hash)
  (when (and (string? hash) (empty? (filter |h| (= h hash) wave-pending)))
    (do (set! wave-pending (cons hash wave-pending))
        (when self (instance-tick-wake self)))))

(def wave-of (self hash)
  (if (not (string? hash))
    false
    (let ((hit (get wave-cache hash)))
      (if hit
        (if (= hit :none) false hit)
        (let ((buf (seq-sample-waveform (str "samples/" hash ".wav") :async true)))
          (if (= buf :loading)
            (do (queue-wave-pending! self hash) false)
            (do (set! wave-cache (merge wave-cache hash (if buf buf :none))) buf)))))))

(def poll-pending-waves! ()
  (when (not (empty? wave-pending))
    (let ((res (reduce |acc h|
                 (let ((still (nth acc 0))
                       (landed (nth acc 1))
                       (buf (seq-sample-waveform (str "samples/" h ".wav") :async true)))
                   (if (= buf :loading)
                     (list (cons h still) landed)
                     (do (set! wave-cache (merge wave-cache h (if buf buf :none)))
                         (when (= h sidebar-preview.hash)
                           (set! sidebar-preview.buffer (if buf buf false)))
                         (list still true))))
                 (list (list) false)
                 wave-pending)))
      (do (set! wave-pending (nth res 0))
          (when (nth res 1) (play/bump-wave-rev!))))))

;; Provenance (`seq-sample-source`) and tags (`seq-sample-tags-for-path`) by
;; sample hash (`dict` hash -> value-or-:none) so clicking or hovering songs
;; never hits SQLite more than once per song.
(def source-cache (dict))
(def tags-cache (dict))

(def cached-source (hash)
  (if (not (string? hash))
    nil
    (let ((hit (get source-cache hash)))
      (if hit
        (if (= hit :none) nil hit)
        (let ((src (seq-sample-source (str "samples/" hash ".wav"))))
          (do (set! source-cache (merge source-cache hash (if src src :none))) src))))))

(def cached-tags (hash)
  (if (not (string? hash))
    (list)
    (let ((hit (get tags-cache hash)))
      (if hit
        hit
        (let ((ts (or (seq-sample-tags-for-path (str "samples/" hash ".wav")) (list))))
          (do (set! tags-cache (merge tags-cache hash ts)) ts))))))

(def first-source-image (src)
  (if (not (map? src))
    nil
    (let ((sources (let ((ss (get src :sources))) (if (list? ss) ss (list))))
          (hit (first (filter |s| (and (map? s) (string? (get s :image))) sources)))
          (cap (get src :capture)))
      (cond (hit (get hit :image))
            ((and (map? cap) (string? (get cap :image))) (get cap :image))
            (else nil)))))

(def song-cover (hash)
  (first-source-image (cached-source hash)))

(def option-cover (song o)
  (or (and song (song-cover song.hash))
      (and o (song-cover (first o.stems)))))

;; ── Creating and ticking ──────────────────────────────────────────────────

(def spores-create (self)
  (do (set! active-spores self)
      (if (= self.session nil)
        (restore-session! self)
        (play/sync-ui-session! self.session))
      (rig/start! self)))

;; Which held key steers the orb: (mode card), mode one of :fx :pick :fade
;; :warp :chop :push.
(def held-card (a b c)
  (cond ((key-held? a) :rhythm) ((key-held? b) :vocals) ((key-held? c) :synths) (else nil)))

(def key-mode (self)
  (let ((fade (key-held? "v"))
        (pick (held-card "z" "x" "c"))
        (warp (held-card "1" "2" "3"))
        (exp self.expanded)
        (exp-hit (and exp (play/hit-on? (play/card-of self exp)))))
    (cond ((fx/any-engaged? self) (list :push nil))
          ((and fade pick) (list :fade pick))
          (pick (list :pick pick))
          ((and exp-hit self.hit-orb) (list :chop exp))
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

;; Last card crossfaded via v + z/x/c so the crossfade bar can linger briefly
;; after release without adding new fields to live `spores` instances.
;; `overlay-timer` lives in module state (not a reactive kind field) so
;; advancing it at 60 Hz never dirties `spores-mode-hint` on every frame.
(def last-xfade-card nil)
(def overlay-timer 9)

;; v + card: relative crossfade from where the gesture started.
(def steer-fade! (self card)
  (let ((c (play/card-of self card))
        (start (if (< self.fade-start 0) c.xfade self.fade-start))
        (x (orb-nx self))
        (v (+ start (- (* 2 (clamp (/ (+ (* x 0.3) 0.3) 0.6) 0 1)) 1))))
    (do (when (< self.fade-start 0) (set! self.fade-start c.xfade))
        (set! last-xfade-card card)
        (set! overlay-timer 0)
        (play/set-xfade! self card v))))

(def steer-warp! (self card)
  (let ((w (ss/warp-for-y (orb-ny self))))
    (play/set-warp! self card w)
    (overlay! self (str (ss/card-label card) " warp " (ss/warp-label w)))))

;; Spore orb X-scrub over the expanded Hit card: picks which chop plays on
;; the next quantized beat (never retriggering on pixel moves). With Punch on
;; (default), moving the orb prints directly into the brick sequence — on each
;; quantized step while playing, or as you cross chops while stopped.
(def last-orb-punch-slot -1)
(def last-orb-stop-pad -1)

(def steer-chop! (self card)
  (let ((c (play/card-of self card))
        (h (play/hit-of c))
        (t (clamp (/ (+ (orb-nx self) 1) 2) 0 0.9999))
        (pad (clamp (floor (* t h.chops)) 0 (- h.chops 1))))
    (do
      (play/set-hit-scrub! self card pad)
      (when (not (= self.hit-slice pad)) (set! self.hit-slice pad))
      (when self.hit-punch
        (if transport.playing
          (let ((slot (if (< last-orb-punch-slot 0)
                        (play/hit-quantized-slot self card)
                        (play/hit-play-slot c))))
            (when (and (>= slot 0) (not (= slot last-orb-punch-slot)))
              (do (set! last-orb-punch-slot slot)
                  (play/stamp-hit-pad! self card slot pad)
                  (when (not (= self.hit-slot slot)) (set! self.hit-slot slot)))))
          (when (not (= pad last-orb-stop-pad))
            (let ((slot (mod (max 0 (round self.hit-slot)) (max 1 h.len))))
              (do (set! last-orb-stop-pad pad)
                  (play/audition-hit-pad! self card pad)
                  (play/stamp-hit-pad! self card slot pad)
                  (set! self.hit-slot (mod (+ slot 1) (max 1 h.len)))))))))))

(def clear-chop-scrub! (self)
  (do (set! last-orb-punch-slot -1)
      (set! last-orb-stop-pad -1)
      (for-each |card| (play/set-hit-scrub! self card nil) ss/cards)))

;; Trigger chop `pad-idx` on `card`: audition immediately, highlight on the
;; zoomed waveform, and stamp into the brick sequence (quantized while
;; Punching in play, else at cursor + advance).
(def hit-trigger-chop! (self card pad-idx)
  (let ((c (play/card-of self card))
        (h (play/hit-of c))
        (pad (mod (round pad-idx) (max 1 h.chops))))
    (do
      (play/audition-hit-pad! self card pad)
      (set! self.hit-slice pad)
      (if (and transport.playing self.hit-punch)
        (let ((slot (play/hit-quantized-slot self card)))
          (do (play/stamp-hit-pad! self card slot pad)
              (set! self.hit-slot slot)))
        (let ((slot (mod (max 0 (round self.hit-slot)) (max 1 h.len))))
          (do (play/stamp-hit-pad! self card slot pad)
              (set! self.hit-slot (mod (+ slot 1) (max 1 h.len))))))
      (instance-tick-wake self))))

;; The orb's FX: each quadrant's |x|·|y| amount through its curve while the
;; orb is held, the Shift pin holding its own quadrant on. Let go, they are
;; 0 at once, as a joystick springs back: the release spring's jiggle is
;; only for the eye (through the steep curves its overshoot would flash the
;; opposite quadrant, gate and roll at 90%). A push move or chop scrub owns
;; the orb, so they rest while one is engaged.
(def fx-amounts (self)
  (let ((owned (or (= self.mode :push) (= self.mode :chop)))
        (now (if (and (= self.press 1) (not owned))
                 (ss/quadrant-amounts self.orb-x self.orb-y) (list 0 0 0 0)))
        (pin (if (and (= self.pin 1) (not owned)) (ss/quadrant-amounts self.pin-x self.pin-y) (list 0 0 0 0))))
    (map |n| (ss/curved-amount n (max (nth now (- n 1)) (nth pin (- n 1)))) (list 1 2 3 4))))

(def last-fx-driven nil)

(def drive-fx! (self)
  (let ((amounts (fx-amounts self)))
    (when (not (= amounts last-fx-driven))
      (do (set! last-fx-driven amounts)
          (rig/set-fx-all! self amounts)))))

(def overlay! (self text)
  (do (set! last-xfade-card nil)
      (set! overlay-timer 0)
      (when (not (= self.overlay text)) (set! self.overlay text))
      (instance-tick-wake self)))

(def fx-building false)

(def tick-keys! (self dt)
  (let ((mk (key-mode self)) (mode (first mk)) (card (nth mk 1)))
    (do
      (cond
        ((= mode :pick)
         (do (when (not (= self.release-guard 0.25)) (set! self.release-guard 0.25))
             (when (not (= self.fade-start -1)) (set! self.fade-start -1))
             (when (= self.press 1) (steer-pick! self card))))
        ((= mode :fade)
         (do (when (not (= self.last-pick -1)) (set! self.last-pick -1))
             (set! last-xfade-card card)
             (set! overlay-timer 0)
             (when (= self.press 1) (steer-fade! self card))))
        ((= mode :push)
         (do (when (not (= self.last-pick -1)) (set! self.last-pick -1))
             (when (not (= self.fade-start -1)) (set! self.fade-start -1))))
        ((= mode :warp)
         (do (when (not (= self.last-pick -1)) (set! self.last-pick -1))
             (when (not (= self.fade-start -1)) (set! self.fade-start -1))
             (clear-chop-scrub! self)
             (when (= self.press 1) (steer-warp! self card))))
        ((= mode :chop)
         (do (when (not (= self.last-pick -1)) (set! self.last-pick -1))
             (when (not (= self.fade-start -1)) (set! self.fade-start -1))
             (if (= self.press 1)
               (steer-chop! self card)
               (clear-chop-scrub! self))))
        (else
          (let ((rg (max 0 (- self.release-guard dt))))
            (do (when (not (= self.release-guard rg)) (set! self.release-guard rg))
                (when (not (= self.last-pick -1)) (set! self.last-pick -1))
                (when (not (= self.fade-start -1)) (set! self.fade-start -1))
                (clear-chop-scrub! self)))))
      (when (= self.press 0)
        (do (when (not (= self.fade-start -1)) (set! self.fade-start -1))
            (when (not (= self.last-pick -1)) (set! self.last-pick -1))
            (clear-chop-scrub! self)))
      ;; Always drive the orb's FX quadrants, including during key+orb combos
      ;; (e.g. holding v + z/x/c to crossfade while sweeping into Throw/Filter).
      (when (rig/rig-ready? self) (drive-fx! self))
      (when (not (= self.mode mode)) (set! self.mode mode))
      (when (not (= self.mode-card card)) (set! self.mode-card card)))))

;; Display positions (seconds into each card's playing song) and active
;; section index. `pos-*` feeds the waveforms' reactive `:playhead-time`
;; (GPU-only repaint, zero subtree rebuilds); `sec-*` only changes when a
;; segment switches.
(def card-sec (self card)
  (cond ((= card :rhythm) self.sec-rhythm) ((= card :vocals) self.sec-vocals) (else self.sec-synths)))

(def tick-positions! (self)
  (do
    (for-each |card| (let ((c (play/card-of self card))
                           (st (play/card-tick-state self c))
                           (v (nth st 0))
                           (sec-n (nth st 1))
                           (old (cond ((= card :rhythm) self.pos-rhythm) ((= card :vocals) self.pos-vocals) (else self.pos-synths)))
                           (old-sec (card-sec self card)))
                       (do
                         (when (> (abs (- old v)) 0.008)
                           (cond ((= card :rhythm) (set! self.pos-rhythm v))
                                 ((= card :vocals) (set! self.pos-vocals v))
                                 (else (set! self.pos-synths v))))
                         (when (not (= old-sec sec-n))
                           (cond ((= card :rhythm) (set! self.sec-rhythm sec-n))
                                 ((= card :vocals) (set! self.sec-vocals sec-n))
                                 (else (set! self.sec-synths sec-n))))))
              ss/cards)
    (let ((exp self.expanded))
      (when exp
        (let ((c (play/card-of self exp)))
          (when (play/hit-on? c)
            (let ((ps (play/hit-play-slot c))
                  (ap (play/hit-active-pad c)))
              (do (when (not (= self.hit-play ps)) (set! self.hit-play ps))
                  (when (and (= (play/hit-scrub-of exp) nil) (not (= self.hit-slice ap)))
                    (set! self.hit-slice ap))))))))))

;; :on-tick — build the rig, follow the transport, steer by keys and orb,
;; spring the orb home. Awake while anything moves or a session can play.
(def spores-tick (self dt)
  (do
    (set! active-spores self)
    (when (= self.session nil) (restore-session! self))
    (poll-pending-waves!)
    (let ((building (rig/advance! self))
          (springing (spore/spore-tick self dt false))
          (playing transport.playing))
      (do
        (when (and (rig/rig-ready? self)
                   (not (= synced-rig-id self.id))
                   (not (empty? (get (play/session-of self) :songs))))
          (do (set! synced-rig-id self.id)
              (play/start-all! self)))
        (when (rig/rig-ready? self)
          (play/sync-repitch-bpm! self))
        (when (play/hits-dirty?) (play/sync-hits! self))
        (set! fx-building (fx/tick-fx! self dt))
        (let ((sig (push-signature self)))
          (when (not (= self.push-live sig)) (set! self.push-live sig)))
        (when (not (= playing self.was-playing))
          (do (set! self.was-playing playing)
              (when (not playing)
                (do (set! self.hit-play -1)
                    (set! self.hit-slice -1)
                    (clear-chop-scrub! self)))
              (play/on-play-edge! self playing)))
        (tick-keys! self dt)
        (when playing (do (tick-positions! self) (play/tick-sections! self)))
        (when (< overlay-timer 3)
          (do (set! overlay-timer (+ overlay-timer dt))
              (when (and last-xfade-card (>= overlay-timer 1.4))
                (do (set! last-xfade-card nil)
                    (set! self.overlay-age 9)))
              (when (and (>= overlay-timer 2.5) (not (= self.overlay "")))
                (set! self.overlay ""))))
        (or building springing playing (= self.press 1) fx-building (= self.mode :push)
            ;; Stay up until a pending Hit projection is written.
            (and (play/hits-dirty?) (rig/rig-tracks-ready? self))
            (not (empty? (keys-held)))
            (not (empty? wave-pending))
            (< overlay-timer 3))))))

;; Wake Spores when transport starts/stops or BPM moves while sleeping idle
;; (e.g. pressing Space or adjusting BPM from the Main tab), and keep the
;; per-slice `spores-ui` projection synced even if `self.session` is replaced
;; directly (e.g. project restore or tests).
(observe
  (let ((_playing transport.playing)
        (_bpm transport.bpm)
        (inst active-spores))
    (when inst
      (let ((s inst.session))
        (do (when (= s nil) (restore-session! inst))
            (play/sync-ui-session! inst.session)
            (instance-tick-wake inst))))))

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
        (do
          (instance-tick-wake self)
          (cond
          ((push-key self key) true)
          (press (do (set! self.pressed-card (if (= pressed press) nil press)) true))
          ((and pressed (>= (digit-section key) 0))
           (do (play/set-section! self pressed (digit-section key)) true))
          ((and pressed (or (= key "LEFT") (= key "UP")))
           (do (play/step-section! self pressed -1) true))
          ((and pressed (or (= key "RIGHT") (= key "DOWN")))
           (do (play/step-section! self pressed 1) true))
          ((and pressed (= key "u"))
           (do (set! self.expanded (if (= self.expanded pressed) nil pressed)) true))
          ((and pressed (= key "l")) (do (play/toggle-playhead-loop! self pressed) true))
          ((and pressed (= key "f")) (do (star-card! self pressed) true))
          ((= key "ESC") (do (set! self.pressed-card nil) (set! self.expanded nil) true))
          ;; When expanded in Hit mode, 1..8 play & stamp chops A..H, BS/Delete
          ;; clears the selected step to a rest, and Left/Right walks steps.
          ((and self.expanded (not pressed) (play/hit-on? (play/card-of self self.expanded))
                (or (= key "BS") (= key "Delete")))
           (do (play/clear-hit-step! self self.expanded self.hit-slot) true))
          ((and self.expanded (not pressed) (play/hit-on? (play/card-of self self.expanded))
                (or (= key "LEFT") (= key "RIGHT")))
           (let ((h (play/hit-of (play/card-of self self.expanded)))
                 (d (if (= key "LEFT") -1 1)))
             (do (set! self.hit-slot (mod (+ (max 0 (round self.hit-slot)) d h.len) (max 1 h.len)))
                 true)))
          ((and self.expanded (not pressed) (play/hit-on? (play/card-of self self.expanded))
                (>= (digit-section key) 0) (< (digit-section key) 8))
           (do (hit-trigger-chop! self self.expanded (digit-section key)) true))
          (shuffle (do (play/shuffle! self shuffle) true))
          ((= key "r") (do (toggle-reverse! self) true))
          ((or (= key "z") (= key "x") (= key "c") (= key "v")
               (= key "1") (= key "2") (= key "3"))
           true)
          (else false)))))))

;; Push moves' keys: a move's key is only held (the tick reads it);
;; Shift + key latches it. 1/2/3 aim the held moves (or the latched ones) at
;; a card; Esc lets go of every latch.
(def move-for-key (self key)
  (first (filter |m| (= m.key key) (fx/bank self))))

(def lower-letters (list "a" "b" "c" "d" "e" "f" "g" "h" "i" "j" "k" "l" "m"
                         "n" "o" "p" "q" "r" "s" "t" "u" "v" "w" "x" "y" "z"))
(def upper-letters (list "A" "B" "C" "D" "E" "F" "G" "H" "I" "J" "K" "L" "M"
                         "N" "O" "P" "Q" "R" "S" "T" "U" "V" "W" "X" "Y" "Z"))

(def upper-key (k)
  (let ((i (first (filter |i| (= (nth lower-letters i) k) (range 26)))))
    (if (= i nil) k (nth upper-letters i))))

;; Shift + a move's key arrives as "S-t" or "T".
(def shifted-move (self key)
  (first (filter |m| (or (= key (str "S-" m.key)) (= key (upper-key m.key)))
                 (fx/bank self))))

(def push-key (self key)
  (let ((latch (shifted-move self key))
        (aim (card-for-key key "1" "2" "3")))
    (cond
      (latch (do (fx/toggle-latch! self latch.id)
                 (overlay! self (str latch.label (if (fx/latched? self latch.id) " latched" " off")))
                 true))
      ((move-for-key self key) true)
      ((and aim (fx/aim-held! self aim))
       (do (overlay! self (str "aimed at " (ss/card-label aim))) true))
      ((and (= key "ESC") (fx/any-engaged? self))
       (do (fx/unlatch-all! self) (overlay! self "moves off") true))
      (else false))))

(def toggle-reverse! (self)
  (let ((d (rig/bus-device (rig/rig-bus self :synths) "Spore Halftime"))
        (p (if d (first (filter |p| (= p.name "reverse") d.params)) nil)))
    (when p
      (do (set! p.base (if (> p.base 0.5) 0 1))
          (overlay! self (if (> p.base 0.5) "reverse off" "reverse halftime"))))))

(define-mode "alez.spores.kind/spores-mode" :read-only true :live-keys false
  :on-key "alez.spores.kind/spores-key")

;; ── Pieces ────────────────────────────────────────────────────────────────

;; Symbol icon for the per-song stem / full-original toggle:
;; separated horizontal stem layers when OFF (0), unified full record disc when ON (1).
(defwidget spores-source-icon
  :width 1 :height 1
  :state (full on-accent)
  :shader
  (if (> full 0.5)
    (let ((disc (if (> on-accent 0.5) :white :fg)))
      (sdf/layer
        (sdf/fill (max (sdf/circle 0.66) (- (sdf/circle 0.18)))
          (material :color disc))))
    (sdf/layer
      (sdf/fill (sdf/translate 0 -0.46 (sdf/rounded-rect 1.04 0.19 0.08)) (material :color :dimmer))
      (sdf/fill (sdf/rounded-rect 1.04 0.19 0.08) (material :color :fg))
      (sdf/fill (sdf/translate 0 0.46 (sdf/rounded-rect 1.04 0.19 0.08)) (material :color :dimmer)))))

;; Magnifier icon for the sidebar search input (matches ui/browser.lisp).
(defwidget spores-search-glass
  :width 2 :height 2
  :paint-margin 0.4
  :shader
  (let ((__cx -0.05) (__cy 0.08) (__r 0.5)
        (__lens (- (sqrt (+ (* (- x __cx) (- x __cx))
                            (* (- y __cy) (- y __cy)))) __r))
        (__ring (- (abs __lens) 0.07))
        (__px (- x 0.35)) (__py (- y 0.385))
        (__cos 0.866) (__sin 0.5)
        (__rx (+ (* __cos __px) (* __sin __py)))
        (__ry (- (* __cos __py) (* __sin __px)))
        (__hx (- __rx (clamp __rx 0.0 0.4)))
        (__handle (- (sqrt (+ (* __hx __hx) (* __ry __ry))) 0.08))
        (__shape (min __ring __handle)))
    (sdf/layer
      (sdf/fill __shape
        (material :color :search-icon)))))

;; Exact mixer clip-slot launch square (`clip-slot-launch-bg` in ui/mixer.lisp):
;; clip color with a dark ▶ at rest; solid black with a bright green ▶ while active.
(defwidget spores-clip-launch-bg
  :width 1 :height 1
  :state (active cr cg cb)
  :shader
  (let ((bg (if (> active 0.5)
              (rgba 0.0 0.0 0.0 1.0)
              (rgba cr cg cb 1.0)))
        (fg (if (> active 0.5)
              (rgba 0.45 1.0 0.35 1.0)
              (rgba 0.0 0.0 0.0 0.75)))
        (s (* height 0.46))
        (p1x (* -0.62 s)) (p1y (* -0.82 s))
        (p2x (* -0.62 s)) (p2y (* 0.82 s))
        (p3x (* 0.90 s))  (p3y 0.0)
        (d1 (/ (- (* (- p2x p1x) (- y p1y)) (* (- p2y p1y) (- x p1x))) (max (* 1.64 s) 0.001)))
        (d2 (/ (- (* (- p3x p2x) (- y p2y)) (* (- p3y p2y) (- x p2x))) (max (* 1.727 s) 0.001)))
        (d3 (/ (- (* (- p1x p3x) (- y p3y)) (* (- p1y p3y) (- x p3x))) (max (* 1.727 s) 0.001)))
        (tri (max (max d1 d2) d3)))
    (sdf/layer
      (sdf/fill (sdf/rounded-rect width height 0.0) (material :color bg))
      (sdf/fill tri (material :color fg)))))

(def slot-hover-style
  (ui/style :hover (dict :brightness 1.18 :transition (dict :brightness 0.06 :ease :smoothstep))))

(def text (s size color &key (width nil) (key nil) (bold false))
  (label s :font-size size :bold bold :color color :bg :transparent :width (if width width (* 0.62 (+ 1 (len (str s)))))))

;; Native app toggle button: keeps native bevel, rim, radius, and hover states.
(def pill (label-text on color on-click &key (width 3.2) (debug nil))
  (button label-text :debug-name debug
    :width width :height 1.2 :font-size card-font
    :active (if on 1 0)
    :active-background-color color
    :active-color ink-on-accent
    :on-click on-click))

(def transpose-text (n)
  (cond ((> n 0) (str "+" n)) ((< n 0) (str n)) (else "±0")))

;; Reactive playhead binding for card c (GPU-only updates, no tree rebuild).
(def card-pos-binding (self card)
  (cond ((= card :rhythm) #'self.pos-rhythm)
        ((= card :vocals) #'self.pos-vocals)
        (else #'self.pos-synths)))

;; The section a card shows (alez.spores.play/ui-shown-section). Reading the
;; card's section index makes what shows it re-run only on section changes,
;; not on every playhead tick.
(def shown-section (self c)
  (let ((idx (card-sec self c.card))
        (secs (play/ui-slot-sections c c.active)))
    (if (and (>= idx 0) (< idx (len secs)))
      (nth secs idx)
      (play/ui-shown-section self c c.active))))

;; 16 distinct chop colors (shared between zoomed waveform slices and bricks).
(def chop-rgbs
  (list (list 0.90 0.28 0.30) (list 0.97 0.42 0.08) (list 0.90 0.63 0.00) (list 0.19 0.64 0.42)
        (list 0.00 0.64 0.78) (list 0.23 0.51 0.96) (list 0.55 0.36 0.96) (list 0.85 0.27 0.94)
        (list 0.94 0.27 0.27) (list 0.98 0.57 0.24) (list 0.92 0.70 0.03) (list 0.06 0.73 0.51)
        (list 0.02 0.71 0.83) (list 0.39 0.40 0.95) (list 0.66 0.33 0.97) (list 0.93 0.28 0.60)))

(def chop-letters
  (list "A" "B" "C" "D" "E" "F" "G" "H" "I" "J" "K" "L" "M" "N" "O" "P"))

(def chop-rgba (i a)
  (let ((rgb (nth chop-rgbs (mod (max 0 (round i)) (len chop-rgbs)))))
    (list 'rgba (nth rgb 0) (nth rgb 1) (nth rgb 2) a)))

(def chop-letter (i)
  (nth chop-letters (mod (max 0 (round i)) (len chop-letters))))

(def card-wave (self c height &key (thumb false) (hash nil))
  ;; Stable key per card slot so swapping stems updates this waveform subtree in
  ;; place instead of creating a fresh subtree key on every quadrant crossing.
  ;; Playhead binds reactively via `#'self.pos-*` (GPU-only, zero rebuilds).
  (let ((hit-zoom (and (= height :fill) (not thumb) (play/hit-on? c))))
    (subtree :key (str "spores-wave-" c.card "-" (if (= height :fill) "exp" "card") "-" thumb "-" hit-zoom)
      (let ((_wrev (play/ui-wave-rev))
            (c (play/ui-card-of c.card))
            (stems (play/ui-slot-stems c c.active))
            (h (if hash hash (first stems)))
            (buf (wave-of self h))
            (dur (if buf (get buf :duration) 1)))
        (if buf
          (let ((secs (if thumb (list) (play/ui-slot-sections c c.active)))
                (sec (if thumb nil (shown-section self c)))
                (lp (if thumb nil (get c (if (= c.active :base) :base-loop :alt-loop))))
                (sel-start (cond (lp (nth lp 0)) (sec sec.downbeat) (else 0)))
                (sel-end (cond (lp (+ (nth lp 0) (nth lp 1))) (sec sec.loop-end) (thumb dur) (else dur))))
            (if hit-zoom
              (let ((info (play/hit-slice-times self c sel-start sel-end))
                    (z0 (nth info 0))
                    (z1 (nth info 1))
                    (times (nth info 2))
                    (n (len times))
                    (cols (map |i| (chop-rgba i 1.0) (range 0 n)))
                    (lbls (map |i| (chop-letter i) (range 0 n))))
                (waveform :debug-name (str "spores-wave-" (ss/card-label c.card))
                  :width :fill :height :fill :header-height 0
                  :bg :transparent :background-color :transparent
                  :grid-major-color :transparent :grid-minor-color :transparent
                  :waveform-color (card-color c.card)
                  :inactive-waveform-color ink-faint
                  :marker-color :border-active
                  :active-marker-color (card-color c.card)
                  :playhead-color ink
                  :view-start z0 :view-duration (max 0.05 (- z1 z0))
                  :selection-start -1 :selection-end -1
                  :slices times
                  :slice-end z1
                  :slice-colors cols
                  :slice-labels lbls
                  :active-slice #'self.hit-slice
                  :playhead-slice false
                  :slice-select true
                  :slices-editable false
                  :playhead-time -1
                  :on-action |e| (when (= e.type :select-slice)
                                   (hit-trigger-chop! self c.card e.index))
                  :buffer buf))
              (waveform :debug-name (if thumb "spores-thumb-wave" (str "spores-wave-" (ss/card-label c.card)))
                :width :fill :height height :header-height 0
                :bg :transparent :background-color :transparent
                :grid-major-color :transparent :grid-minor-color :transparent
                :waveform-color (card-color c.card)
                :inactive-waveform-color (if thumb (card-tint c.card 0.75) ink-faint)
                :marker-color :border-active
                :active-marker-color ink-dim
                :playhead-color ink
                :view-start 0 :view-duration dur
                :selection-start sel-start
                :selection-end sel-end
                :slices (if thumb (list) (map |s| s.downbeat secs))
                :slice-select (not thumb)
                :slices-editable false
                :playhead-time (if thumb -1 (card-pos-binding self c.card))
                ;; Every segment is marked as a clickable slice region; clicking
                ;; selects that segment (or toggles its 4-bar loop when already active).
                :on-action (if thumb nil
                             |e| (cond ((= e.type :select-slice) (play/set-section! self c.card e.index))
                                       ((= e.type :set-cursor) (play/section-at-time! self c.card e.time))))
                :buffer buf)))
          (box :width :fill :height height :corner-radius 4 :background-color well-bg
            :h-align :center :v-align :center
            (label (if thumb "" (if h "" "drop a song")) :font-size card-font :color ink-faint :bg :transparent :width 10 :h-align :center)))))))

;; Right-click context menu for an occupied stem slot inside any card.
(def-kind slot-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (card :any :default nil)
          (slot -1)))

(def open-slot-menu! (card i event)
  (do (set! slot-menu.card card)
      (set! slot-menu.slot i)
      (vk/open-menu! slot-menu event)))

(def slot-context-menu (self)
  (let ((card slot-menu.card)
        (slot slot-menu.slot)
        (c (if card (play/ui-card-of card) nil))
        (o (if (and c (>= slot 0)) (play/card-slot c slot) nil))
        (song (if o (play/ui-option-song o) nil))
        (orig (and c song (play/card-song-original? c song.hash)))
        (close (lambda () (set! slot-menu.open false))))
    (apply vk/menu-of slot-menu
      (if (and slot-menu.open card o)
        (list
          (menu-item "Play Stem" :key "spores-slot-menu-play" :icon :play
            :on-select (lambda (e) (close) (play/choose-option! self card slot)))
          (menu-item (if orig "Use Separated Stem" "Use Full Track")
            :key "spores-slot-menu-orig" :icon (if orig :layers :waveform)
            :on-select (lambda (e) (close) (play/toggle-slot-original! self card slot)))
          (menu-item "Remove Stem" :key "spores-slot-menu-remove" :icon :unlink
            :on-select (lambda (e) (close) (play/remove-card-slot! self card slot))))
        (list)))))

;; Compact stem-type badge shown inside an option clip whenever the option's
;; stem type differs from the card's native stem type (e.g. Vocals dragged
;; into Synths, Synths into Vocals, Drums into Synths, or a borrowed stem).
(def stem-type-badge (card i o)
  (let ((lbl (ss/option-badge o card)))
    (if lbl
      (let ((src-card (or (get o :source-card) (ss/type-card lbl))))
        (box :debug-name (str "spores-badge-" (ss/card-label card) "-" i)
          :height 0.96 :corner-radius 6
          :background-color '(rgba 0 0 0 0.42)
          :v-align :center
          (h-stack :gap 0.28 :align :center :height :fill
            (box :width 0.14 :height 0)
            (box :width 0.24 :height 0.56 :corner-radius 2
              :background-color (card-color src-card))
            (label lbl :font-size 8.2 :color '(rgba 1 1 1 0.95)
              :bg :transparent :wrap false :v-align :center)
            (box :width 0.22 :height 0))))
      nil)))

;; One of the card's four options — mirrors the mixer's `clip-slot-row`
;; (`[▶] [ Song Title  (badge) ]` inside a rounded tinted frame).
;; - Click ▶ (or double-click the clip) to play.
;; - Drag the clip pill to reorder slots within a card or route across cards.
;; - Drop a song or clip onto any slot to place it directly in that slot.
;; - Right-click an occupied slot to play, toggle full track, or remove it.
(def option-chip (self c i)
  (let ((o (play/card-slot c i))
        (song (if o (play/ui-option-song o) nil))
        (orig (and song (play/card-song-original? c song.hash)))
        (on (play/slot-active? c i)))
    (if o
      (let ((pill-rgb (clip-rgb c.card (if on 1.0 0.72) (if on 0.24 0.14)))
            (pill-bg (list 'rgba (nth pill-rgb 0) (nth pill-rgb 1) (nth pill-rgb 2) 1.0))
            (frame-bg (clip-rgba c.card (if on 0.55 0.35) 0.0 1.0))
            (title (ss/song-label song))
            (badge (stem-type-badge c.card i o)))
        (box :key (str "spores-chip-" c.card "-" i)
          :debug-name (str "spores-chip-" (ss/card-label c.card) "-" i)
          :width :fill :height 1.4 :padding 0.12 :corner-radius 16
          :background-color frame-bg
          :drop-types (list "sample" "spores-slot")
          :drop-hover-border-color :fg
          :on-drop |event| (drop-on-card! self c.card i event)
          :on-right-click |event| (open-slot-menu! c.card i event)
          (h-stack :width :fill :height :fill :gap 0
            (box :width 2.3 :height :fill :corner-radius 16
              :background "spores-clip-launch-bg"
              :active (if on 1 0)
              :cr (nth pill-rgb 0) :cg (nth pill-rgb 1) :cb (nth pill-rgb 2)
              :style slot-hover-style
              :on-click |x y r| (play/choose-option! self c.card i))
            (box :width 0 :flex 1 :height :fill :corner-radius 16
              :background-color pill-bg
              :style slot-hover-style
              :drag-type "spores-slot" :drag-modifier :none
              :drag-payload (dict :card c.card :slot i)
              :on-double-click |x y r| (play/choose-option! self c.card i)
              (h-stack :width :fill :height :fill :gap 0.25 :align :center
                (label (str " " title) :truncate true :width 0 :flex 1 :height :fill :v-align :center
                  :font-size card-font :bg :transparent :color '(rgba 0 0 0 0.88))
                (when orig
                  (box :width 1.1 :height :fill :h-align :center :v-align :center
                    (spores-source-icon :width 0.75 :height 0.75 :full 1 :on-accent 0)))
                badge
                (when (or orig badge) (box :width 0.2 :height 0)))))))
      (box :key (str "spores-chip-" c.card "-" i)
        :debug-name (str "spores-chip-" (ss/card-label c.card) "-" i)
        :width :fill :height 1.4 :corner-radius 16
        :background-color panel
        :border-width 1 :border-color border-subtle
        :drop-types (list "sample" "spores-slot")
        :drop-hover-border-color (card-color c.card)
        :on-drop |event| (drop-on-card! self c.card i event)
        :style slot-hover-style))))

;; Card volume fader & live stereo meter: the exact mixer control bound
;; reactively to the card's group bus (`b.volume`, `b.peak-l`, `b.peak-r`) so
;; dragging and metering repaint on the GPU without rebuilding the view.
(def fader-width 4.75)

(def fader (self c height)
  (let ((b (rig/rig-bus self c.card))
        (dbg (str "spores-fader-" (ss/card-label c.card))))
    (if b
      (apply box :key (str "spores-fader-" c.card "-" b.bid)
        :debug-name dbg
        :width fader-width :height height
        :focusable true :focus-decoration :corners :hidden-drag true
        (append
          (drag-gesture
            :begin (lambda (e)
                     (dict :level b.volume
                           :scale (if e.shift 0.25 1.0)
                           :span (max 1.0 (or e.height (if (number? height) height 5.0)))))
            :move (lambda (e start rows cols)
                    (set! b.volume
                      (clamp (- (get start :level)
                                (/ (* rows (get start :scale)) (get start :span)))
                             0.0 1.0))))
          (list (subtree :key (str "spores-meter-" c.card "-" b.bid)
                  (box :height :fill :padding 0.15
                    (mixer-meter
                      :value #'b.volume
                      :level-l #'b.peak-l
                      :level-r #'b.peak-r
                      :width fader-width
                      :height :fill
                      :label-color ink-dim))))))
      (box :debug-name dbg :width fader-width :height height :padding 0.15
        (mixer-meter :value 0.8 :level-l 0.0 :level-r 0.0 :width fader-width :height :fill :label-color ink-dim)))))

;; ── The card's loop button ────────────────────────────────────────────────
;;
;; The transport loop button's gestures, per card: a click loops the stem
;; around where it plays now (alez.spores.play/toggle-playhead-loop!);
;; Shift+drag up/down scrubs the loop length (re-placing a running loop
;; around the playhead); Shift+click opens the length picker. The pill's
;; border sweeps through the loop like the transport's.
(def-kind card-loop-gesture
  :key ()
  :state ((card :any :default nil)
          (picker :any :default nil)
          (dragging false)
          (dragged false)
          (start-index 4)
          (raw-index 4.0)
          (last-row 0.0)))

(def card-loop-down (self card event)
  (if event.shift
    (let ((i (play/card-loop-index (play/card-of self card))))
      (do (set! card-loop-gesture.card card)
          (set! card-loop-gesture.dragging true)
          (set! card-loop-gesture.dragged false)
          (set! card-loop-gesture.start-index i)
          (set! card-loop-gesture.raw-index i)
          (set! card-loop-gesture.last-row event.row)
          (grab-pointer true)))
    (do (set! card-loop-gesture.picker nil)
        (play/toggle-playhead-loop! self card)
        (let ((c (play/card-of self card))
              (on (get c (if (= c.active :base) :base-loop :alt-loop))))
          (overlay! self (str (ss/card-label card)
                              (if on (str " · loop " (play/card-loop-label c)) " · loop off")))))))

(def card-loop-drag (self card event)
  (when (and card-loop-gesture.dragging (= card-loop-gesture.card card))
    (let ((travel (- card-loop-gesture.last-row event.row))
          (top (- (len play/card-loop-lengths) 1)))
      (do (set! card-loop-gesture.last-row event.row)
          (when (<= (abs travel) 2.5)
            (let ((raw (clamp (+ card-loop-gesture.raw-index (* travel 0.4)) 0.0 top))
                  (idx (round raw)))
              (do (set! card-loop-gesture.raw-index raw)
                  (when (or (not (= idx card-loop-gesture.start-index))
                            (>= (abs (- raw card-loop-gesture.start-index)) 0.25))
                    (set! card-loop-gesture.dragged true))
                  (play/set-card-loop-length! self card idx))))))))

(def card-loop-up (self card event)
  (when (and card-loop-gesture.dragging (= card-loop-gesture.card card))
    (let ((was-dragged card-loop-gesture.dragged))
      (do (set! card-loop-gesture.dragging false)
          (set! card-loop-gesture.dragged false)
          (unless was-dragged
            (set! card-loop-gesture.picker card))))))

(def card-loop-button (self card &key (suffix nil))
  (subtree :key (str "spores-loop-" card "-" (if suffix suffix "card"))
    (let ((c (play/ui-card-of card))
          (lp (get c (if (= c.active :base) :base-loop :alt-loop)))
          (lo (if lp (nth lp 0) 0))
          (hi (if lp (+ (nth lp 0) (nth lp 1)) 0))
          (dragging (and card-loop-gesture.dragging (= card-loop-gesture.card card))))
      (box :debug-name (str "spores-loop-" (if suffix (str suffix "-") "") (ss/card-label card))
        :width 3.2 :height 1.2 :corner-radius 5
        :capture-pointer true
        :background-color (if dragging :mixer-strip-selected-bg '(rgba 0 0 0 0))
        :on-mouse-down |e| (card-loop-down self card e)
        :on-drag |e| (card-loop-drag self card e)
        :on-mouse-up |e| (card-loop-up self card e)
        (if dragging
          (label (play/card-loop-label c)
            :font-size card-font :width :fill :height :fill
            :h-align :center :v-align :center :color ink :bg :transparent)
          (box :width :fill :height :fill
            :background "loop-icon"
            :active (if lp 1 0)
            :session 1
            :playing #'transport.playing
            :pos (card-pos-binding self card)
            :loop-start lo
            :loop-end hi))))))

;; Shift+click on the loop button: the lengths, one click away.
(def card-loop-picker (self card)
  (let ((c (play/ui-card-of card))
        (cur (play/card-loop-index c)))
    (h-stack :gap 0.15 :align :center
      (each (range (len play/card-loop-lengths)) |i|
        (pill (get (nth play/card-loop-lengths i) :label) (= i cur) (card-color card)
              |e| (do (play/set-card-loop-length! self card i)
                      (set! card-loop-gesture.picker nil))
              :width 2.9
              :debug (str "spores-loop-len-" (ss/card-label card) "-" i))))))

;; ── Stars ─────────────────────────────────────────────────────────────────
;;
;; ★ on a card stars the segment its stem plays (with the loop, when one
;; runs); the sidebar's ★ filter lists every star for recall.
(def star-card! (self card)
  (let ((on (play/toggle-star! self card)))
    (do (set! self.star-rev (+ self.star-rev 1))
        (overlay! self (str (ss/card-label card) (if on " · starred" " · unstarred"))))))

(def card-star-button (self card &key (suffix nil))
  (subtree :key (str "spores-star-" card "-" (if suffix suffix "card"))
    (let ((_rev self.star-rev)
          (c (play/ui-card-of card))
          (song (play/ui-slot-song c c.active))
          (sec (shown-section self c))
          (lp (get c (if (= c.active :base) :base-loop :alt-loop)))
          (on (play/starred? (play/star-record song card sec lp))))
      (button "" :debug-name (str "spores-star-" (if suffix (str suffix "-") "") (ss/card-label card))
        :icon :star
        :width 2.2 :height 1.2
        :active (if on 1 0)
        :active-background-color (card-color card)
        :active-color ink-on-accent
        :on-click |e| (star-card! self card)))))

;; Per-card Mute (M) and Solo (S) bound directly to the card's group bus
;; (`b.muted`, `b.soloed`), matching the mixer's group-strip buttons and
;; repainting on the GPU without rebuilding the view.
(def mute-solo-buttons (self c &key (suffix nil))
  (let ((b (rig/rig-bus self c.card))
        (lbl (ss/card-label c.card))
        (tag (if suffix (str suffix "-") "")))
    (h-stack :gap 0.2 :align :center
      (button "M" :key (str "spores-mute-" c.card "-" (if suffix suffix "card"))
        :debug-name (str "spores-mute-" tag lbl)
        :width 2.2 :height 1.2 :font-size card-font
        :active (if b #'b.muted (if c.mute 1 0))
        :background-color :control-on-bg
        :active-background-color :mixer-control-bg
        :color :control-on-fg
        :active-color :dim
        ;; Wake the tick: the FX return gates follow mute / solo.
        :on-click |e| (do (if b (toggle! b.muted) (play/toggle-mute! self c.card))
                          (instance-tick-wake self)))
      (button "S" :key (str "spores-solo-" c.card "-" (if suffix suffix "card"))
        :debug-name (str "spores-solo-" tag lbl)
        :width 2.2 :height 1.2 :font-size card-font
        :active (if b #'b.soloed 0)
        :active-background-color :control-on-bg
        :active-color :control-on-fg
        :on-click |e| (when b (do (toggle! b.soloed) (instance-tick-wake self)))))))

(def source-toggle (self c &key (debug nil))
  (let ((song (play/ui-slot-song c c.active))
        (full (play/ui-slot-original? c c.active)))
    (button "" :key (str "spores-orig-" c.card "-" (if debug debug "card"))
      :debug-name (if debug debug (str "spores-orig-" (ss/card-label c.card)))
      :icon (if full :waveform :layers)
      :width 2.4 :height 1.2
      :active (if full 1 0)
      :active-background-color (card-color c.card)
      :active-color ink-on-accent
      :on-click |e| (when song
                      (let ((on (play/toggle-original! self c.card)))
                        (overlay! self (str (ss/card-label c.card) " · " (ss/song-label song)
                                            (if on " · full track" " · stem"))))))))

(def warp-pills (self c)
  (let ((w (play/ui-slot-warp self c c.active)))
  (h-stack :gap 0.25
    (pill "1x" (= w 2) (card-color c.card) |e| (play/set-warp! self c.card 2) :width 2.8
          :debug (str "spores-warp-1x-" (ss/card-label c.card)))
    ;; Warp is inverse (spec §1.3): 4 is half speed, 1 double.
    (pill "÷2" (= w 4) (card-color c.card) |e| (play/set-warp! self c.card 4) :width 2.8
          :debug (str "spores-warp-half-" (ss/card-label c.card)))
    (pill "×2" (= w 1) (card-color c.card) |e| (play/set-warp! self c.card 1) :width 2.8
          :debug (str "spores-warp-double-" (ss/card-label c.card))))))

;; What the card's selected slot plays at, in semitones: its transpose plus
;; the key match to the base song. Dragging snaps in octaves (12 st) relative
;; to the stem's auto key-match transpose (`auto`); Shift drags freely or
;; click to type any exact semitone offset.
(def transpose-control (self c)
  (let ((st (play/ui-slot-semitones c c.active))
        (auto (- st c.transpose))
        (set-to |v| (play/set-transpose! self c.card (- v auto))))
    (number-picker :key (str "spores-transpose-" c.card)
      :debug-name (str "spores-transpose-" (ss/card-label c.card))
      :width 6.4 :height 1.2 :font-size card-font
      :value st :min -48 :max 48 :decimals 0
      :step 1 :drag :relative :drag-step 12 :drag-snap 12 :drag-snap-origin auto :unit " st"
      :on-change |v| (set-to (round v)))))

;; Hit mode: the card fires short slices of its section instead of looping it.
(def hit-pill (self c &key (suffix nil))
  (pill "Hit" (play/hit-on? c) (card-color c.card)
        |e| (do (play/toggle-hit! self c.card)
                (overlay! self (str (ss/card-label c.card) (if (play/hit-on? (play/card-of self c.card)) " · hit" " · loop")))
                (instance-tick-wake self))
        :width 3.0
        :debug (str "spores-hit-" (if suffix (str suffix "-") "") (ss/card-label c.card))))

(def card-title-row (self c)
  (let ((pressed (= self.pressed-card c.card))
        (open (= self.expanded c.card)))
    (h-stack :gap 0.4 :align :center :width :fill :height 1.4
      (box :width 0.32 :height 1.05 :corner-radius 2 :background-color (card-color c.card))
      (label (ss/card-label c.card) :font-size card-font :bold true
        :color (if pressed (card-color c.card) ink) :bg :transparent :width 6.8)
      (box :flex 1)
      (hit-pill self c)
      (transpose-control self c)
      (box :key (str "spores-card-menu-" c.card)
        :debug-name (str "spores-card-menu-" (ss/card-label c.card))
        :width 2.4 :height 1.2
        :background "seqv-gear-button"
        :expanded (if open 1 0)
        :on-click |e| (set! self.expanded (if open nil c.card))))))

(def song-title-of (self c)
  (let ((song (play/ui-slot-song c c.active)))
    (if song (ss/song-label song) "no song")))

(def section-text (self c)
  (let ((sec (shown-section self c))
        (lp (get c (if (= c.active :base) :base-loop :alt-loop))))
    (str (if sec sec.label "—") (if lp (str " · " (play/card-loop-label c)) ""))))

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

(def extract-sample-drop (event)
  (let ((payload (get event :payload))
        (raw (if (map? payload) (or (get payload :hash) (get payload :path)) nil))
        (hash (if (string? raw) (path-hash raw) nil))
        (title (if (string? hash) (dropped-title payload hash) nil)))
    (if (string? hash) (list hash (if (string? title) title "")) nil)))

;; Drop a song onto the Spore orb: adds it to all three cards.
(def drop-song-on-orb! (self event)
  (let ((hit (extract-sample-drop event)))
    (when hit
      (play/add-song! self (nth hit 0) (nth hit 1)))))

;; Drop onto a card body (`target-slot` nil) or a specific slot (`0..3`):
;; - `"spores-slot"` reorders within the same card or moves across cards.
;; - `"sample"` adds ONLY that card's stem into `target-slot` (or next empty
;;   slot / replacing slot 3 when dropped on the card body).
(def drop-on-card! (self card target-slot event)
  (let ((drag-type (get event :drag-type))
        (payload (get event :payload)))
    (if (or (= drag-type "spores-slot")
            (and (map? payload) (get payload :card) (number? (get payload :slot))))
      (when (map? payload)
        (play/move-slot! self (get payload :card) (get payload :slot) card target-slot))
      (let ((hit (extract-sample-drop event)))
        (when hit
          (play/add-song-to-card! self card (nth hit 0) (nth hit 1) target-slot))))))

(def drop-song! (self card event)
  (drop-on-card! self card nil event))

;; ── Push moves (docs/spores-push-moves-spec.md) ───────────────────────────
;;
;; A row of big buttons above the cards, one per move. Hold a move's key to
;; push it (Shift + key latches), or click the button to latch it; while
;; one is latched, click cards to aim it at them. The orb is the pad.

(def card-height 14.2)

(def join-with (sep xs) (reduce |acc x| (if (= acc "") x (str acc sep x)) "" xs))

;; Drip: a water drop. Engaged, a droplet falls from it every beat.
(defwidget spores-drip-icon
  :width 1 :height 1
  :paint-margin 0.2
  :animates true
  :state (active bpm)
  :shader
  (let ((col (if (> active 0) :green :icon-fg))
        (t (fract (* itime (/ (max bpm 40) 60))))
        (body (sdf/smooth-union 0.42
                (sdf/translate 0 0.02 (sdf/circle 0.4))
                (- (sdf/line 0 -0.78 0 -0.2) 0.03)))
        (fall (* t t))
        (drop (sdf/translate 0 (+ 0.56 (* 0.42 fall)) (sdf/circle (* 0.11 (- 1 (* 0.4 t))))))
        (drop-a (* (if (> active 0) 1.0 0.0) (- 1.0 (smoothstep 0.6 1.0 t)))))
    (sdf/layer
      (sdf/fill body (material :color col))
      ;; A highlight on the drop.
      (sdf/fill (sdf/translate -0.15 -0.05 (sdf/circle 0.08))
        (material :color (* (rgba 1 1 1 1) (rgba 1 1 1 0.35))))
      (sdf/fill drop (material :color (* col (rgba 1 1 1 drop-a)))))))

;; Dance: a stick figure. Engaged, it dances on the beat.
(defwidget spores-dance-icon
  :width 1 :height 1
  :paint-margin 0.2
  :animates true
  :state (active bpm)
  :shader
  (let ((col (if (> active 0) :green :icon-fg))
        (on (if (> active 0) 1.0 0.0))
        (s (* on (sin (* itime (/ (max bpm 40) 60) 3.14159265))))
        (up (* on (abs s)))
        (bx (* 0.1 s))
        (hy (- 0.12 (* 0.06 up)))
        (head (sdf/translate (* 1.4 bx) -0.66 (sdf/circle 0.17)))
        (body (sdf/line bx -0.44 0 hy))
        (arm-l (sdf/line bx -0.3 (- bx 0.42) (- -0.08 (* 0.5 (max 0 s)))))
        (arm-r (sdf/line bx -0.3 (+ bx 0.42) (- -0.08 (* 0.5 (max 0 (- 0 s))))))
        (leg-l (sdf/line 0 hy -0.3 (- 0.78 (* 0.2 (max 0 s)))))
        (leg-r (sdf/line 0 hy 0.3 (- 0.78 (* 0.2 (max 0 (- 0 s))))))
        (limbs (sdf/union (sdf/union body (sdf/union arm-l arm-r)) (sdf/union leg-l leg-r))))
    (sdf/layer
      (sdf/fill (sdf/union head (- limbs 0.075)) (material :color col)))))

;; Wash: a whirlpool, three arms spiralling into an eye. Engaged, it turns.
(defwidget spores-wash-icon
  :width 1 :height 1
  :paint-margin 0.2
  :animates true
  :state (active bpm)
  :shader
  (let ((col (if (> active 0) :green :icon-fg))
        (r (max (sqrt (+ (* x x) (* y y))) 0.0001))
        (th (atan2 y x))
        (spin (* (if (> active 0) 1.0 0.0) itime 1.6))
        (k (pow r 0.6))
        (g (+ (* 3.2 k) (* 3.0 (/ (+ th spin) 6.2831853))))
        (q (fract g))
        (dg (* 3.2 0.6 (pow r -0.4)))
        (arm (- (/ (min q (- 1.0 q)) dg) (+ 0.035 (* 0.05 r))))
        (disc (- r 0.9))
        (eye (- r 0.11))
        (shape (min (max arm disc) eye))
        (fade (- 1.0 (smoothstep 0.6 0.9 r))))
    (sdf/layer
      (sdf/fill shape (material :color (* col (rgba 1 1 1 (+ 0.35 (* 0.65 fade)))))))))

(def move-icon (self m on)
  (cond ((= m.icon :drip) (spores-drip-icon   :width 7.6 :height 3.5 :active (if on 1 0) :bpm #'transport.bpm))
        ((= m.icon :dance) (spores-dance-icon   :width 7.6 :height 3.5 :active (if on 1 0) :bpm #'transport.bpm))
        (else (spores-wash-icon   :width 7.6 :height 3.5 :active (if on 1 0) :bpm #'transport.bpm))))

(def aim-text (self m)
  (let ((ts (fx/targets self m)))
    (if (= (len ts) (len fx/cards)) "all stems" (join-with " + " (map |c| (ss/card-label c) ts)))))

(def push-button (self m)
  (let ((on (fx/engaged? self m))
        (latch (fx/latched? self m.id)))
    (box :key (str "spores-move-" m.id) :debug-name (str "spores-move-" m.label)
;; Square: a layout row is ~2.2 columns tall.
      :width 10 :height 4.6 :corner-radius 12
      :h-align :center :v-align :center
      :background-color (if on panel-hi panel)
      :border-width 2
      :border-color (if latch orb-green border-subtle)
      :on-click |e| (fx/toggle-latch! self m.id)
      (move-icon self m on))))

;; Reads self.push-live so held keys (not reactive) re-render it.
(def push-bar (self)
  (let ((_live self.push-live))
    (h-stack :gap 0.8 :align :center :width :fill :height 4.6 :shrink 0
      :debug-name "spores-push-bar"
      (box :flex 1)
      (each (fx/bank self) |m| (push-button self m))
      (box :flex 1))))

;; The orb's corner labels while a move owns it: each corner is its x and y
;; ends ("short · flood"), lit as the orb nears it.
(def push-corner-text (m n)
  (let ((xl m.x-labels) (yl m.y-labels))
    (cond ((= n 4) (str (first xl) " · " (nth yl 1)))
          ((= n 1) (str (nth xl 1) " · " (nth yl 1)))
          ((= n 3) (str (first xl) " · " (first yl)))
          (else (str (nth xl 1) " · " (first yl))))))

(def push-corner-amount (self n)
  (let ((xy (fx/pad self))
        (x (first xy)) (y (nth xy 1))
        (cx (if (or (= n 4) (= n 3)) (- 1 x) x))
        (cy (if (or (= n 4) (= n 1)) y (- 1 y))))
    (clamp (* (- (* 2 cx) 1) (- (* 2 cy) 1)) 0 1)))

;; Push state for re-rendering: engaged moves and their aims.
(def push-signature (self)
  (str (map |m| (list m.id (fx/targets self m)) (fx/engaged-moves self))
       (get (if self.push self.push (dict)) :latched)))


;; One colored brick in the Hit sequence.
(def hit-brick-tag (b)
  (str (if b.rev "◀" "")
       (if b.stutter "×2" "")
       (if (> b.pitch 0) (str "+" b.pitch) (if (< b.pitch 0) (str b.pitch) ""))))

(def hit-brick (self c h i)
  (let ((b (nth h.steps i))
        (sel (= (mod (max 0 (round self.hit-slot)) (max 1 h.len)) i))
        (playing (= self.hit-play i))
        (is-chop (= b.type "chop"))
        (is-tie (= b.type "tie"))
        (bg (if is-chop (chop-rgba b.pad (cond (playing 0.55) (sel 0.34) (else 0.22))) well-bg))
        (bd (cond (sel ink)
                  (playing (if is-chop (chop-rgba b.pad 1.0) ink-dim))
                  (is-chop (chop-rgba b.pad 0.65))
                  (else border-subtle)))
        (fg (if is-chop '(rgba 0.98 0.98 1.0 0.98) ink-faint))
        (tag-fg '(rgba 0.95 0.95 0.98 0.85))
        (main (cond (is-chop (chop-letter b.pad)) (is-tie "→") (else "·")))
        (tag (if is-chop (hit-brick-tag b) "")))
    (box :key (str "spores-hit-brick-" c.card "-" i)
      :debug-name (str "spores-hit-brick-" (ss/card-label c.card) "-" i)
      :width 0 :flex 1 :height 1.7 :padding 0.35 :corner-radius 7
      :background-color bg
      :border-width (if sel 2 1) :border-color bd
      :on-click |e| (do (set! self.hit-slot i)
                        (when is-chop
                          (do (set! self.hit-slice b.pad)
                              (play/audition-hit-pad! self c.card b.pad :rev b.rev :pitch b.pitch))))
      :on-right-click |e| (do (set! self.hit-slot i)
                              (play/toggle-hit-step-type! self c.card i "rest"))
      (h-stack :gap 0.2 :align :center :width :fill :height :fill
        (label (str " " main) :font-size 9.5 :bold true :color fg :bg :transparent :width 0 :flex 1 :height :fill :v-align :center)
        (when (> (len tag) 0)
          (label (str tag " ") :font-size 7.8 :bold true :color tag-fg :bg :transparent :width 3.6 :height :fill :v-align :center :h-align :end))))))

(def hit-bricks-row (self c)
  (let ((h (play/hit-of c))
        (n h.len)
        (split (if (> n 8) (if (= n 12) 6 8) n)))
    (if (<= n 8)
      (apply h-stack :debug-name (str "spores-hit-bricks-" (ss/card-label c.card))
        :gap 0.35 :align :center :width :fill :height 1.75
        (map |i| (hit-brick self c h i) (range 0 n)))
      (v-stack :debug-name (str "spores-hit-bricks-" (ss/card-label c.card))
        :gap 0.3 :width :fill :height 3.8
        (apply h-stack :gap 0.35 :align :center :width :fill :height 1.75
          (map |i| (hit-brick self c h i) (range 0 split)))
        (apply h-stack :gap 0.35 :align :center :width :fill :height 1.75
          (map |i| (hit-brick self c h i) (range split n)))))))

(def hit-row (self c)
  (let ((lbl (ss/card-label c.card)))
    (if (not (play/hit-on? c))
      (h-stack :gap 0.45 :align :center :width :fill :height 1.3
        (hit-pill self c :suffix "exp"))
      (let ((h (play/hit-of c))
            (slot (mod (max 0 (round self.hit-slot)) (max 1 h.len)))
            (b (nth h.steps slot))
            (acc (card-color c.card)))
        (h-stack :gap 0.3 :align :center :width :fill :height 1.35
          (hit-pill self c :suffix "exp")
          (pill "Orb" self.hit-orb acc
                |e| (do (set! self.hit-orb (not self.hit-orb))
                        (when (not self.hit-orb) (clear-chop-scrub! self)))
                :width 3.2 :debug (str "spores-hit-orb-" lbl))
          (pill "● Punch" self.hit-punch '(rgba 0.90 0.25 0.28 1.0)
                |e| (set! self.hit-punch (not self.hit-punch))
                :width 5.6 :debug (str "spores-hit-punch-" lbl))
          (dropdown :key (str "spores-hit-rate-" c.card)
            :debug-name (str "spores-hit-rate-" lbl)
            :options play/hit-rate-options
            :value (play/hit-label :rate h.rate)
            :width 5.8 :height 1.2 :font-size card-font
            :on-change |v| (play/set-hit-rate-label! self c.card v))
          (dropdown :key (str "spores-hit-len-" c.card)
            :debug-name (str "spores-hit-len-" lbl)
            :options play/hit-len-options
            :value (play/hit-label :len h.len)
            :width 8.2 :height 1.2 :font-size card-font
            :on-change |v| (play/set-hit-len-label! self c.card v))
          (dropdown :key (str "spores-hit-chops-" c.card)
            :debug-name (str "spores-hit-chops-" lbl)
            :options play/hit-chop-options
            :value (play/hit-chop-label h)
            :width 9.4 :height 1.2 :font-size card-font
            :on-change |v| (play/set-hit-chop-label! self c.card v))
          (number-picker :key (str "spores-hit-swing-" c.card)
            :debug-name (str "spores-hit-swing-" lbl)
            :width 4.8 :height 1.2 :font-size card-font
            :value h.swing :min 50 :max 66 :decimals 0 :step 1 :unit "%"
            :on-change |v| (play/set-hit-swing! self c.card (round v)))
          (box :flex 1)
          ;; Selected brick modifiers
          (pill "·" (= b.type "rest") acc
                |e| (play/toggle-hit-step-type! self c.card slot "rest")
                :width 2.0 :debug (str "spores-hit-rest-" lbl))
          (pill "→" (= b.type "tie") acc
                |e| (play/toggle-hit-step-type! self c.card slot "tie")
                :width 2.0 :debug (str "spores-hit-tie-" lbl))
          (pill "◀" (and (= b.type "chop") b.rev) acc
                |e| (play/toggle-hit-step-flag! self c.card slot :rev)
                :width 2.0 :debug (str "spores-hit-rev-" lbl))
          (pill "×2" (and (= b.type "chop") b.stutter) acc
                |e| (play/toggle-hit-step-flag! self c.card slot :stutter)
                :width 2.5 :debug (str "spores-hit-stutter-" lbl))
          (pill "−" false acc
                |e| (play/nudge-hit-step-pitch! self c.card slot -1)
                :width 1.8 :debug (str "spores-hit-pitch-down-" lbl))
          (label (if (> b.pitch 0) (str "+" b.pitch) (str b.pitch))
            :font-size card-font :color ink-dim :bg :transparent :width 2.4 :h-align :center)
          (pill "+" false acc
                |e| (play/nudge-hit-step-pitch! self c.card slot 1)
                :width 1.8 :debug (str "spores-hit-pitch-up-" lbl))
          ;; Phrase moves
          (pill "Deal" false acc
                |e| (play/deal-hit-groove! self c.card)
                :width 3.6 :debug (str "spores-hit-deal-" lbl))
          (pill "~" false acc
                |e| (play/mutate-hit-steps! self c.card)
                :width 2.0 :debug (str "spores-hit-mutate-" lbl))
          (pill "←" false acc
                |e| (play/rotate-hit-steps! self c.card 1)
                :width 2.0 :debug (str "spores-hit-rot-l-" lbl))
          (pill "→" false acc
                |e| (play/rotate-hit-steps! self c.card -1)
                :width 2.0 :debug (str "spores-hit-rot-r-" lbl))
          (pill "Flip" false acc
                |e| (play/flip-hit-steps! self c.card)
                :width 3.2 :debug (str "spores-hit-flip-" lbl))
          (pill "Clr" false acc
                |e| (play/clear-hit-steps! self c.card)
                :width 2.8 :debug (str "spores-hit-clear-" lbl)))))))

(def stem-card (self card)
  (let ((c (play/ui-card-of card))
        (open (= self.expanded card))
        (pressed (= self.pressed-card card))
        (_live self.push-live)
        (aimed (not (empty? (filter |x| (= x card) (fx/push-cards self)))))
        (latched (not (empty? (get (if self.push self.push (dict)) :latched)))))
    (box :key (str "spores-card-" card)
      :debug-name (str "spores-card-" (ss/card-label card))
      :width 33 :height card-height :padding 0.65 :corner-radius (eseq.seq-core-state/radius 16)
      :background-color panel
      :border-width 2
      :border-color (cond (aimed orb-green) ((or open pressed) (card-color card)) (else border-subtle))
      ;; While a move is latched, clicking the card aims it here.
      :on-click |e| (when latched
                      (do (fx/aim-held! self card)
                          (overlay! self (str "aim · " (ss/card-label card)))))
      :drop-types (list "sample" "spores-slot")
      :drop-hover-border-color (card-color card)
      :on-drop |event| (drop-on-card! self card nil event)
      (v-stack :gap 0.4 :width :fill :height :fill
        (card-title-row self c)
        (box :width :fill :height 2.5 :corner-radius 10 :background-color well-bg
          :border-width 1 :border-color border-subtle :padding 0.1
          (card-wave self c 2.25))
        (h-stack :gap 0.35 :align :center :width :fill :height 1.3
          (warp-pills self c)
          (source-toggle self c)
          (mute-solo-buttons self c)
          (card-loop-button self card)
          (card-star-button self card)
          (box :flex 1)
          (if (= card-loop-gesture.picker card)
            (card-loop-picker self card)
            (subtree :key (str "spores-sec-text-" card)
              (label (section-text self (play/ui-card-of card))
                :debug-name (str "spores-sec-" (ss/card-label card))
                :font-size card-font :color (card-color card) :bg :transparent
                :width 8 :h-align :end :truncate true))))
        (h-stack :gap 0.5 :width :fill :flex 1
          (v-stack :gap 0.18 :width 0 :flex 1
            (option-chip self c 0) (option-chip self c 1)
            (option-chip self c 2) (option-chip self c 3))
          (fader self c :fill))))))

;; ── The expanded card ─────────────────────────────────────────────────────

(def warp-mode-pills (self c)
  (let ((wm (play/card-warp-mode c))
        (lbl (ss/card-label c.card)))
    (h-stack :gap 0.25
      (pill "Complex" (= wm :complex) (card-color c.card)
            |e| (do (play/set-warp-mode! self c.card :complex)
                    (overlay! self (str lbl " warp · Complex")))
            :width 6.0
            :debug (str "spores-warp-mode-complex-" lbl))
      (pill "Pro" (= wm :complex-pro) (card-color c.card)
            |e| (do (play/set-warp-mode! self c.card :complex-pro)
                    (overlay! self (str lbl " warp · Complex Pro")))
            :width 4.0
            :debug (str "spores-warp-mode-complex-pro-" lbl))
      (pill "Beats Transient" (= wm :beats) (card-color c.card)
            |e| (do (play/set-warp-mode! self c.card :beats)
                    (overlay! self (str lbl " warp · Beats Transient")))
            :width 10.6
            :debug (str "spores-warp-mode-beats-" lbl)))))

(def expanded-card (self card)
  (let ((c (play/ui-card-of card))
        (song (play/ui-slot-song c c.active))
        (secs (play/ui-slot-sections c c.active))
        (hit-on (play/hit-on? c))
        (h (if hit-on (play/hit-of c) nil))
        (tall (and hit-on (> h.len 8)))
        (exp-h (cond (tall 15.8) (hit-on 13.8) (else 11.4))))
    (box :key "spores-expanded" :debug-name "spores-expanded"
      :width :fill :height exp-h :padding 0.65 :corner-radius (eseq.seq-core-state/radius 16)
      :background-color panel
      :border-width 2 :border-color (card-tint card 0.65)
      (h-stack :gap 0.7 :width :fill :height :fill
        (v-stack :gap 0.45 :width 0 :flex 1 :height :fill
          (h-stack :gap 0.5 :align :center :width :fill :height 1.35
            (box :width 0.35 :height 1.05 :corner-radius 2 :background-color (card-color card))
            (label (ss/card-label card) :font-size card-font :bold true :color ink :bg :transparent :width 6.8)
            (label (song-title-of self c) :font-size card-font :color ink-dim :bg :transparent :width 0 :flex 1 :truncate true)
            (pill "‹" false (card-color card) |e| (play/step-section! self card -1)
                  :width 1.6 :debug (str "spores-exp-sec-prev-" (ss/card-label card)))
            (subtree :key (str "spores-exp-sec-text-" card)
              (let ((c-live (play/ui-card-of card))
                    (live-secs (play/ui-slot-sections c-live c-live.active))
                    (cur-sec (shown-section self c-live))
                    (sec-opt |s| (str (+ s.n 1) " " (if (and (string? s.label) (> (len s.label) 0)) s.label "seg"))))
                (if (empty? live-secs)
                  (label "—" :font-size card-font :color (card-color card) :bg :transparent :width 11 :h-align :center :truncate true)
                  (dropdown :key (str "spores-exp-sec-dd-" card)
                    :debug-name (str "spores-exp-sec-dd-" (ss/card-label card))
                    :options (map sec-opt live-secs)
                    :value (if cur-sec (sec-opt cur-sec) (sec-opt (first live-secs)))
                    :width 12.5 :height 1.2 :font-size card-font
                    :text-color (card-color card)
                    :on-change |v| (let ((hit (first (filter |s| (= (sec-opt s) v) live-secs))))
                                     (when hit (play/set-section! self card hit.n)))))))
            (pill "›" false (card-color card) |e| (play/step-section! self card 1)
                  :width 1.6 :debug (str "spores-exp-sec-next-" (ss/card-label card)))
            (button "×" :debug-name "spores-expanded-close" :width 2.0 :height 1.2 :font-size card-font
              :on-click |e| (set! self.expanded nil)))
          (box :width :fill :height 4.8 :corner-radius 10 :background-color well-bg
            :border-width 1 :border-color border-subtle :padding 0.1
            (card-wave self c :fill))
          (when hit-on (hit-bricks-row self c))
          (hit-row self c)
          (h-stack :gap 0.45 :align :center :width :fill :height 1.3
            (warp-pills self c)
            (warp-mode-pills self c)
            (source-toggle self c :debug (str "spores-exp-orig-" (ss/card-label card)))
            (pill (if c.quantize "☑ Quantize" "☐ Quantize") c.quantize (card-color card)
                  |e| (play/set-quantize! self card (not c.quantize)) :width 7.8 :debug "spores-quantize")
            (card-loop-button self card :suffix "exp")
            (card-star-button self card :suffix "exp")
            (if (= card-loop-gesture.picker card) (card-loop-picker self card) (box :width 0))
            (mute-solo-buttons self c :suffix "exp")
            (box :flex 1)
            (subtree :key (str "spores-exp-bpm-" card)
              (label (str (if song (round (/ transport.bpm (ss/warp-ratio (play/ui-slot-warp self c c.active)))) "—") " BPM")
                :font-size card-font :color ink-dim :bg :transparent :width 7.5 :h-align :end))
            (label (str (len secs) " sections") :font-size card-font :color ink-faint :bg :transparent :width 8 :h-align :end)))
        (v-stack :gap 0.2 :width 23 :v-align :center
          (option-chip self c 0) (option-chip self c 1)
          (option-chip self c 2) (option-chip self c 3))
        (fader self c :fill)))))

;; ── The orb and its overlays ──────────────────────────────────────────────

(def pick-quadrant-card (self card opt-idx h-align)
  (let ((c (play/ui-card-of card))
        (o (play/card-slot c opt-idx))
        (right (= h-align :end)))
    (if (= o nil)
      (label (str (+ opt-idx 1) " · —") :font-size 8 :color ink-faint :bg :transparent
             :width 14 :h-align h-align)
      (let ((song (play/ui-option-song o))
            (cover (option-cover song o))
            (is-orig (and song (play/card-song-original? c song.hash)))
            (selected (play/slot-active? c opt-idx))
            ;; Discrete hovered quadrant (`self.last-pick`): never reads
            ;; `self.orb-x`/`self.orb-y`, so moving within a quadrant triggers
            ;; zero quadrant-card rebuilds.
            (hovered (and (= self.press 1) (= self.last-pick opt-idx)))
            (active (or selected hovered))
            (kind-lbl (cond (is-orig "Full Track")
                            ((= o.borrowed true) (str o.type " ↺"))
                            (else o.type)))
            (title-lbl (if song (short-title (ss/song-label song) 18) "—"))
            (accent (card-color card))
            (info-w (if cover 9.4 13.0))
            (info (v-stack :gap 0.1 :width info-w
                    (label kind-lbl :font-size 8.5 :color (if active accent ink) :bg :transparent
                           :width info-w :h-align h-align :truncate true)
                    (label title-lbl :font-size 7.5 :color (if active ink ink-dim) :bg :transparent
                           :width info-w :h-align h-align :truncate true)))
            (art (if cover
                   (box :width 3.4 :height 3.4 :corner-radius 6
                     :border-width (if active 1 0) :border-color accent
                     (image :src cover :width 3.4 :height 3.4 :aspect 1 :fit :cover
                            :radius 6 :opacity (if active 1.0 0.72)))
                   nil)))
        (box :debug-name (str "spores-pick-q-" opt-idx)
          :width 14.2 :height 4.2 :padding 0.35 :corner-radius 8
          :background-color (if active (card-tint card 0.22) panel)
          :border-width 1 :border-color (if active accent border-subtle)
          :v-align :center :h-align h-align
          (if art
            (h-stack :gap 0.45 :align :center
              (if right info art)
              (if right art info))
            info))))))

(def quadrant-label (self n name opt-idx h-align v-align)
  (box :width 14.2 :height 4.6 :h-align h-align :v-align v-align
    (subtree :key (str "spores-q-label-" n)
      (cond
        ((and (= self.mode :pick) self.mode-card)
         (pick-quadrant-card self self.mode-card opt-idx h-align))
        ((= self.mode :push)
         (let ((m (first (fx/engaged-moves self)))
               (a (push-corner-amount self n)))
           (v-stack :gap 0.05 :width 14.2 :height 2
             (label (if m (push-corner-text m n) "") :font-size 8.5 :color (if (> a 0.05) orb-green ink-dim)
                    :bg :transparent :width 14.2 :h-align h-align)
             (label (if (> a 0.05) (str (round (* 100 a)) "%") "") :font-size 7.5 :color ink-dim :bg :transparent
                    :width 14.2 :h-align h-align))))
        (else
        (let ((a (nth (fx-amounts self) (- n 1))))
          (v-stack :gap 0.05 :width 14.2 :height 2
            (label name :font-size 8.5 :color (if (> a 0.01) orb-green ink-faint) :bg :transparent
                   :width 14.2 :h-align h-align)
            (label (if (> a 0.01) (str (round (* 100 a)) "%") "") :font-size 7.5 :color ink-dim :bg :transparent
                   :width 14.2 :h-align h-align))))))))

(def mode-hint (self)
  (cond
    ((= self.mode :pick) (str "pick " (ss/card-label self.mode-card) " · NW NE SW SE"))
    ((= self.mode :fade) (str "crossfade " (ss/card-label self.mode-card) " · drag sideways"))
    ((= self.mode :warp) (str "warp " (ss/card-label self.mode-card) " · drag up / down  ¼x ½x 1x 2x 4x"))
    ((= self.mode :chop) (str (ss/card-label self.mode-card) (if self.hit-punch " · punch" "")))
    ((= self.mode :push)
     (let ((ms (fx/engaged-moves self)))
       (str (join-with " + " (map |m| m.label ms)) " · "
            (if (empty? ms) "" (aim-text self (first ms)))
            " · drag the orb · 1 2 3 aim · esc lets go")))
    ((not (= self.overlay "")) self.overlay)
    ((= self.pin 1) "locked · release Shift to unlock")
    (else "drag the orb · Shift locks a quadrant")))

(def quadrant-column (self top top-name top-opt bottom bottom-name bottom-opt h-align)
  (v-stack :width 15 :height :fill :padding 0.4
    (quadrant-label self top top-name top-opt h-align :start)
    (box :flex 1)
    (quadrant-label self bottom bottom-name bottom-opt h-align :end)))

;; Luminous crossfade bridge shader between Stem A (left, xfade=0) and
;; Stem B (right, xfade=1): dark recessed rail, dual opposing energy streams
;; scaled by each side's weight, subtle living shimmer during blends, and a
;; glowing orb handle at the current crossfade position.
(defwidget spores-xfade-bar
  :width 22 :height 1.2
  :animates true
  :state (xfade cr cg cb)
  :shader
  (let ((pad (* height 0.65))
        (span (max (- width pad) 0.1))
        (xf (clamp xfade 0.0 1.0))
        (tx (mix (- span) span xf))
        (blend (* 4.0 xf (- 1.0 xf)))
        (ay (abs y))
        ;; Horizontal distance along the clamped rail [-span, +span].
        (rx (clamp x (- span) span))
        (d-rail (length (vec2 (- x rx) y)))
        (rail-h (* height 0.14))
        (rail-mask (smoothstep (+ rail-h 0.06) (- rail-h 0.04) d-rail))
        ;; Subtle 50% center detent tick.
        (d-mid (max (- (abs x) (* height 0.045)) (- ay (* height 0.34))))
        (mid-mask (* (smoothstep 0.05 -0.02 d-mid) 0.32))
        ;; Endpoint nodes at A (-span) and B (+span).
        (d-a (length (vec2 (+ x span) y)))
        (d-b (length (vec2 (- x span) y)))
        (dot-r (* height 0.20))
        (node-a (* (smoothstep (+ dot-r 0.06) (- dot-r 0.04) d-a) (+ 0.25 (* 0.75 (- 1.0 xf)))))
        (node-b (* (smoothstep (+ dot-r 0.06) (- dot-r 0.04) d-b) (+ 0.25 (* 0.75 xf))))
        ;; Opposing energy filaments meeting at tx.
        (on-left (smoothstep 0.05 -0.05 (- x tx)))
        (on-right (- 1.0 on-left))
        (wave-a (+ 0.86 (* 0.14 (sin (+ (* x 4.5) (* itime 4.2))))))
        (wave-b (+ 0.86 (* 0.14 (sin (- (* x 4.5) (* itime 4.2))))))
        (beam-y (smoothstep (* height 0.24) (* height 0.04) d-rail))
        (glow-y (exp (* -2.8 (/ d-rail (max height 0.001)))))
        (near-tx (exp (* -0.55 (/ (abs (- x tx)) (max height 0.001)))))
        (lvl-a (* on-left (- 1.0 xf) (+ 0.55 (* 0.45 near-tx)) wave-a))
        (lvl-b (* on-right xf (+ 0.55 (* 0.45 near-tx)) wave-b))
        (stream-core (* beam-y (+ lvl-a lvl-b)))
        (stream-halo (* glow-y (+ (* 0.38 (+ lvl-a lvl-b)) (* 0.22 blend near-tx))))
        ;; Glowing orb handle at tx.
        (d-orb (length (vec2 (- x tx) y)))
        (orb-r (* height 0.36))
        (orb-core (smoothstep (+ orb-r 0.05) (- orb-r 0.05) d-orb))
        (orb-spec (smoothstep (* height 0.20) 0.0 (length (vec2 (- x (- tx (* height 0.08))) (+ y (* height 0.08))))))
        (orb-ring (smoothstep 0.09 0.0 (abs (- d-orb (* height 0.46)))))
        (orb-halo (* (exp (* -2.2 (/ d-orb (max height 0.001)))) (+ 0.55 (* 0.25 blend))))
        ;; Colors: accent RGB + cool luminous white for core & neutral translucent rail.
        (acc (vec3 cr cg cb))
        (white (vec3 0.96 0.97 1.0))
        (rail-col (vec3 0.48 0.50 0.56))
        (acc-bright (mix acc white 0.35))
        (a-tint (mix white acc 0.55))
        (b-tint (mix acc white 0.18))
        (stream-rgb (+ (* a-tint lvl-a) (* b-tint lvl-b)))
        ;; Compose premultiplied rgb + alpha, then output straight alpha.
        (rgb (+ (* rail-col (* rail-mask 0.38))
                (* white mid-mask)
                (* a-tint (* node-a 0.9))
                (* b-tint (* node-b 0.95))
                (* stream-rgb (* beam-y 0.95))
                (* acc (* stream-halo 0.9))
                (* acc (* orb-halo 0.85))
                (* acc-bright (* orb-ring 0.65))
                (* (mix acc white (+ 0.45 (* 0.55 orb-spec))) orb-core)))
        (a (clamp (max (max (* rail-mask 0.38) mid-mask)
                       (max (max node-a node-b)
                            (max (max stream-core stream-halo)
                                 (max orb-core (max (* orb-ring 0.65) orb-halo)))))
                  0.0 1.0)))
    (rgba (/ (clamp rgb 0.0 1.0) (max a 0.0001)) a)))

(def xfade-viz-card (self)
  (let ((_age self.overlay-age))
    (cond ((= self.mode :fade) self.mode-card)
          ((and last-xfade-card (= self.mode :fx) (= self.press 0) (< overlay-timer 1.4))
           last-xfade-card)
          (else nil))))

(def short-title (s n)
  (if (> (len s) n) (str (substring s 0 (- n 1)) "…") s))

(def hint-strip (self)
  (let ((card (xfade-viz-card self)))
    (if card
      (let ((c (play/ui-card-of card))
            (base-song (play/ui-slot-song c :base))
            (alt-song (or (play/ui-slot-song c :alt)
                          (let ((other-i (play/first-other-slot c (play/card-base-slot c))))
                            (if (not (= other-i nil))
                              (play/ui-option-song (play/card-slot c other-i))
                              nil))))
            (a-name (if base-song (short-title (ss/song-label base-song) 22) "—"))
            (b-name (if alt-song (short-title (ss/song-label alt-song) 22) "no alt song"))
            (x (clamp c.xfade 0 1))
            (a-col (if base-song (if (<= x 0.72) ink ink-dim) ink-faint))
            (b-col (if alt-song (if (>= x 0.28) ink ink-dim) ink-faint))
            (rgb (card-rgb card)))
        (h-stack :debug-name "spores-xfade-viz" :gap 0.6 :align :center :height 1.25
          (label a-name :font-size 8.2 :color a-col :bg :transparent :width 20 :height 1.2 :h-align :end :truncate true)
          (spores-xfade-bar :debug-name "spores-xfade-bar"
            :width 22 :height 1.2 :xfade x
            :cr (nth rgb 0) :cg (nth rgb 1) :cb (nth rgb 2))
          (label b-name :font-size 8.2 :color b-col :bg :transparent :width 20 :height 1.2 :h-align :start :truncate true)))
      (label (mode-hint self) :font-size 8.5 :color ink-dim :bg :transparent :width 42 :height 1.2 :h-align :center))))

(def orb-stage (self)
  (box :key "spores-orb-stage-drop" :debug-name "spores-orb-drop"
    :width :fill :flex 1 :shrink 1 :corner-radius 10
    :border-width 1 :border-color :transparent
    :drop-types (list "sample")
    :drop-hover-border-color orb-green
    :on-drop |event| (drop-song-on-orb! self event)
    (v-stack :key "spores-orb-stage" :width :fill :height :fill :gap 0.1
      (h-stack :width :fill :flex 1 :shrink 1 :v-align :center :align :center
        (quadrant-column self 4 "Gate" 0 3 "Halftime" 2 :start)
        (subtree :key "spores-orb-wrap"
          (alez.spore.orb/spore-orb :key (str "spores-orb-" self.id) :debug-name "spores-orb"
            :width :fill :height (if self.expanded 6 15.5) :flex 1 :shrink 1
            :orb-x #'self.orb-x :orb-y #'self.orb-y
            :press-x #'self.press-x :press-y #'self.press-y :press #'self.press
            :pin-x #'self.pin-x :pin-y #'self.pin-y :pin #'self.pin
            :on-pointer |p| (spore/spore-pointer self p false)))
        (quadrant-column self 1 "Throw" 1 2 "Reverse" 3 :end))
      (box :width :fill :height 1.25 :h-align :center :v-align :center
        (subtree :key "spores-mode-hint"
          (hint-strip self))))))

;; ── Header ────────────────────────────────────────────────────────────────

(def base-song (self) (play/ui-base-song))

(def header (self)
  (let ((base (base-song self)))
    (h-stack :gap 0.6 :align :center :width :fill :height 1.7
      (box :width 0.35 :height 1.05 :corner-radius 2 :background-color orb-green)
      (label "Spores" :font-size 11 :bold true :color ink :bg :transparent :width 5.5)
      (label (if base (ss/song-label base) "add songs from the sidebar")
        :font-size card-font :color ink-dim :bg :transparent :width 24 :truncate true)
      (box :flex 1)
      (h-stack :gap 0.4 :align :center
        (label "BPM" :font-size card-font :color ink-faint :bg :transparent :width 3.2)
        (hslider :key "spores-bpm-slider" :debug-name "spores-bpm-slider" :width 11 :height 1
          :value #'transport.bpm :min 40 :max 220 :fill orb-green
          :on-change |v| (play/set-bpm! self v))
        (number-picker :key "spores-bpm-picker" :debug-name "spores-bpm"
          :value #'transport.bpm :min 20 :max 300 :decimals 0 :step 1 :unit " bpm"
          :font-size card-font :width 7.4 :height 1.2
          :on-change |v| (play/set-bpm! self v))
        (pill "Repitch" (play/ui-repitch?) orb-green
          |e| (let ((on (play/toggle-repitch! self)))
                (overlay! self (if on "BPM repitch on · tape speed" "BPM repitch off · fixed pitch")))
          :width 5.6 :debug "spores-repitch"))
      (when base (label (ss/key-label base.key) :font-size card-font :color ink-dim :bg :transparent :width 5))
      (when (not (rig/rig-ready? self))
        (label (str "rig: " (rig/stage-label self)) :font-size card-font :color :yellow :bg :transparent :width 13))
      (subtree :key "spores-play-btn"
        (button (if transport.playing "■ Stop" "▶ Play") :debug-name "spores-play"
          :width 5.8 :height 1.25 :font-size card-font
          :active (if transport.playing 1 0)
          :active-background-color orb-green
          :active-color :black
          :on-click |e| (seq-set-playing (not transport.playing)))))))

(def spores-view (self)
  (do
    (set! active-spores self)
    (box :key (str "spores-" self.id) :debug-name "spores-view"
      :width :fill :height :fill :padding 0.5 :background-color bg
      (v-stack :gap 0.45 :width :fill :height :fill
        (subtree :key "spores-header" (header self))
        (orb-stage self)
        (subtree :key "spores-push-bar" (push-bar self))
        (h-stack :gap 0.8 :width :fill :h-align :center :height card-height :shrink 0
          (box :flex 1)
          (subtree :key "spores-card-sub-rhythm" (stem-card self :rhythm))
          (subtree :key "spores-card-sub-vocals" (stem-card self :vocals))
          (subtree :key "spores-card-sub-synths" (stem-card self :synths))
          (box :flex 1))
        (subtree :key "spores-expanded-sub"
          (if self.expanded (expanded-card self self.expanded) (box :width 0 :height 0)))
        (subtree :key "spores-slot-menu"
          (slot-context-menu self))))))

;; ── Sidebar: native browser-style library & session tree ──────────────────

(def-kind sidebar-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (item :any :default nil)))

(def-kind sidebar-preview
  :key ()
  :state ((selected-path "")
          (path "")
          (hash "")
          (title "")
          (detail "")
          (buffer :any :default false)
          (auto false)
          (source :any :default nil)
          (tags :any :default (list))))

(def select-sidebar-item! (item)
  (when (map? item)
    (let ((kind (get item :kind))
          (hash (get item :hash)))
      (when (and (or (= kind "song") (= kind "session-song")) (string? hash) (> (len hash) 0))
        (let ((row-path (or (get item :path) ""))
              (sample-path (str "samples/" hash ".wav")))
          (do (when (not (= row-path sidebar-preview.selected-path))
                (set! sidebar-preview.selected-path row-path))
              (when (not (= hash sidebar-preview.hash))
                (let ((buf (wave-of active-spores hash)))
                  (do (set! sidebar-preview.hash hash)
                      (set! sidebar-preview.path sample-path)
                      (set! sidebar-preview.title (or (get item :label) (get item :title) ""))
                      (set! sidebar-preview.detail (or (get item :detail) ""))
                      (set! sidebar-preview.source (cached-source hash))
                      (set! sidebar-preview.tags (cached-tags hash))
                      (set! sidebar-preview.buffer (if buf buf false))
                      (if sidebar-preview.auto
                        (host-command "preview-sample" (dict :path sample-path))
                        (stop-preview)))))))))))

(def sidebar-primary-source ()
  (let ((s sidebar-preview.source))
    (if (and (map? s) (list? (get s :sources)) (> (len (get s :sources)) 0))
      (first (get s :sources))
      nil)))

(def sidebar-capture ()
  (let ((s sidebar-preview.source))
    (if (map? s) (get s :capture) nil)))

(def sidebar-provenance-meta (src cap)
  (let ((sm (if (and src (string? (get src :meta)) (> (len (get src :meta)) 0)) (get src :meta) nil))
        (up (if (and cap (string? (get cap :uploader)) (> (len (get cap :uploader)) 0)) (get cap :uploader) nil))
        (med (if (and cap (string? (get cap :medium)) (> (len (get cap :medium)) 0)) (get cap :medium) nil)))
    (cond (sm sm)
          ((and up med) (str up " · " med))
          (up up)
          (med med)
          (else ""))))

(def sidebar-preview-panel ()
  (subtree :key "spores-sidebar-preview"
    (let ((has-song (> (len sidebar-preview.hash) 0))
          (src (sidebar-primary-source))
          (cap (sidebar-capture))
          (art (or (and src (get src :image)) (and cap (get cap :image))))
          (creator (if (and src (string? (get src :creator)) (> (len (get src :creator)) 0)) (get src :creator) nil))
          (album (if (and src (string? (get src :title)) (> (len (get src :title)) 0)) (get src :title) nil))
          (year (if (and src (number? (get src :year)) (> (get src :year) 0)) (str (round (get src :year))) nil))
          (line1 (cond ((and creator year) (str creator " · " year))
                       (creator creator)
                       ((and src (string? (get src :line)) (> (len (get src :line)) 0)) (get src :line))
                       ((and cap (string? (get cap :title)) (> (len (get cap :title)) 0)) (get cap :title))
                       ((and cap (string? (get cap :medium)) (> (len (get cap :medium)) 0)) (get cap :medium))
                       (else "")))
          (line2 (cond ((and creator album) album)
                       (else (sidebar-provenance-meta src cap))))
          (url (if (and cap (string? (get cap :url)) (> (len (get cap :url)) 0)) (get cap :url) nil))
          (tags sidebar-preview.tags))
      (if (not has-song)
        (box :key "spores-sidebar-preview-empty" :debug-name "spores-sidebar-preview"
          :width :fill :height 2.4 :padding 0.45 :background-color bg :v-align :center
          (label "Select a song to inspect its record" :font-size 10 :color ink-faint :bg :transparent :width :fill :truncate true))
        (box :key "spores-sidebar-preview-body" :debug-name "spores-sidebar-preview"
          :width :fill :padding 0.5 :background-color well-bg
          (v-stack :width :fill :gap 0.35
            (h-stack :width :fill :gap 0.55 :align :center
              (if art
                (box :key "spores-sidebar-cover" :debug-name "spores-sidebar-cover"
                  :bg :transparent
                  (image :key "spores-sidebar-cover-img" :src art :width 7.2 :aspect 1 :fit :cover :radius 6))
                (box :width 0 :height 0))
              (v-stack :width 0 :flex 1 :gap 0.14
                (label sidebar-preview.title :debug-name "spores-sidebar-preview-title"
                  :font-size 11 :bold true :color ink :bg :transparent :width :fill :truncate true)
                (h-stack :width :fill :gap 0.25 :align :center
                  (label (if (= line1 "") "Unknown source" line1)
                    :debug-name "spores-sidebar-preview-origin"
                    :font-size 10 :color (if (= line1 "") ink-faint ink)
                    :bg :transparent :width 0 :flex 1 :truncate true)
                  (if url
                    (label "↗" :font-size 10.5 :color ink-dim :hover-color ink :bg :transparent :wrap false
                      :on-click |e| (host-command "open-url" (dict :url url)))
                    (box :width 0 :height 0)))
                (when (> (len line2) 0)
                  (label line2 :debug-name "spores-sidebar-preview-meta"
                    :font-size 9.5 :color ink-dim :bg :transparent :width :fill :truncate true))
                (when (> (len sidebar-preview.detail) 0)
                  (label sidebar-preview.detail :debug-name "spores-sidebar-preview-detail"
                    :font-size 9.5 :color ink-faint :bg :transparent :width :fill :truncate true))))
            (when (and (list? tags) (> (len tags) 0))
              (wrap :width :fill :max-rows 1 :gap 0.22 :align :center
                (each (range 0 (min 6 (len tags))) |i|
                  (let ((tag (nth tags i)))
                    (box :key (str "spores-sb-tag-" i "-" tag)
                      :height 0.85 :padding 0.2 :corner-radius 5
                      :background-color panel-hi :v-align :center
                      (label (str " " tag " ") :font-size 9 :color ink-dim :bg :transparent :wrap false))))))
            (preview-strip sidebar-preview "spores-sb-" :transparent
              (box :key "spores-sb-preview-loading" :width :fill :height 2.5
                :background-color :bg :corner-radius 16)
              (lambda () (toggle-preview! sidebar-preview)))))))))

(def library (self)
  (if (and (list? self.lib) (= self.lib-query self.query))
    self.lib
    (let ((songs (songs-query self.query)))
      (do (set! self.lib songs) (set! self.lib-query self.query) songs))))

;; The records the library's songs are from (`song-albums`), cached like
;; the songs themselves: ↻ reads both again.
(def library-albums (self)
  (if (and (list? self.albums) (= self.albums-query self.query))
    self.albums
    (let ((albums (song-albums self.query)))
      (do (set! self.albums albums) (set! self.albums-query self.query) albums))))

;; The library browsed by album: the cover grid until one is opened.
(def album-view? (self)
  (and (= self.lib-view "albums") (not self.stars-only)))

(def album-grid? (self)
  (and (album-view? self) (not (string? self.album))))

;; The opened album's songs; "" is the songs from no record.
(def album-songs (self lib)
  (filter |s| (if (= self.album "") (not (string? s.album-uid)) (= s.album-uid self.album)) lib))

(def session-index-of (songs hash)
  (let ((hit (first (filter |i| (= (get (nth songs i) :hash) hash) (range (len songs))))))
    (if (= hit nil) -1 hit)))

(def song-meta-detail (s)
  (let ((bpm (if (number? s.bpm) (str (round s.bpm) " BPM") "? BPM"))
        (k (ss/key-label s.key)))
    (if (= k "") bpm (str bpm " · " k))))

(def session-tree-item (i base-idx s)
  (let ((base (= i base-idx)))
    (dict :kind "session-song"
          :label (ss/song-label s)
          :detail (song-meta-detail s)
          :icon (if base :star :waveform)
          :tags (if base (list (dict :label "base" :color :green)) (list))
          :path (str "session:" s.hash)
          :hash s.hash
          :title s.title
          :session-index i)))

(def library-tree-item (songs s)
  (let ((here (>= (session-index-of songs s.hash) 0)))
    (dict :kind "song"
          :label (ss/song-label s)
          :detail (song-meta-detail s)
          :icon :waveform
          :status-icon (if here :check nil)
          :path s.path
          :hash s.hash
          :title s.title)))

(def star-matches? (q rec)
  (or (= q "")
      (str-contains? (str rec.title " " rec.label " " rec.card) q)))

;; The ★ filter's rows: every star (matching the search), newest first.
(def star-tree-rows (self)
  (let ((all (reverse (play/stars)))
        (hits (filter |rec| (star-matches? self.query rec) all)))
    (cons (dict :kind "header" :label (str "Starred (" (len hits) ")"))
          (if (empty? hits)
            (list (dict :kind "hint"
                        :label (if (empty? all) "Star a segment with ★ on a card" "No matching stars")
                        :path "spores:stars-hint" :draggable false :compact true))
            (map |i| (let ((rec (nth hits i))
                           (lp (get rec :loop-len)))
                       (dict :kind "star"
                             :label (str (if (> (len rec.label) 0) rec.label "segment")
                                         (if (number? lp) (str " · " (/ (round (* lp 10)) 10) "s loop") ""))
                             :detail (str rec.title " · " rec.card)
                             :icon :star
                             :path (str "spores:star:" i ":" rec.song ":" rec.card ":" rec.start)
                             :draggable false
                             :star rec))
                 (range (len hits)))))))

;; Memoized tree item list so changing `sidebar-preview.selected-path` on click
;; never rebuilds all song rows when `(songs, base-idx, lib, query)` is unchanged.
(def cached-tree-key nil)
(def cached-tree-items (list))

(def sidebar-tree-items (self)
  (let ((songs (play/ui-songs))
        (base-idx (play/ui-base))
        (lib (library self))
        (tkey (list songs base-idx lib self.query self.stars-only self.star-rev self.lib-view self.album)))
    (if (= tkey cached-tree-key)
      cached-tree-items
      (let ((session-rows
              (cons (dict :kind "header"
                          :label (if (empty? songs) "Session" (str "Session (" (len songs) ")")))
                    (if (empty? songs)
                      (list (dict :kind "hint"
                                  :label "Double-click or drag a song"
                                  :path "spores:session-hint"
                                  :draggable false
                                  :compact true))
                      (map |i| (session-tree-item i base-idx (nth songs i))
                           (range (len songs))))))
            (song-rows
              (cons (dict :kind "header" :label (str "Songs (" (len lib) ")"))
                    (if (empty? lib)
                      (list (dict :kind "hint"
                                  :label (if (= self.query "") "No split songs yet" "No matching songs")
                                  :path "spores:songs-hint"
                                  :draggable false
                                  :compact true))
                      (map |s| (library-tree-item songs s) lib))))
            (items (append session-rows
                     (cond (self.stars-only (star-tree-rows self))
                           ((album-grid? self) (list))
                           ((album-view? self)
                            (let ((hits (album-songs self lib)))
                              (cons (dict :kind "header" :label (str "Songs (" (len hits) ")"))
                                    (map |s| (library-tree-item songs s) hits))))
                           (else song-rows)))))
        (do (set! cached-tree-key tkey)
            (set! cached-tree-items items)
            items)))))

(def activate-sidebar-item! (self item)
  (when (map? item)
    (let ((kind (get item :kind)))
      (cond
        ((= kind "song")
         (play/add-song! self (get item :hash) (get item :title)))
        ((= kind "session-song")
         (play/set-base! self (get item :session-index)))
        ((= kind "star")
         (let ((rec (get item :star)))
           (when (play/recall-star! self rec)
             (overlay! self (str "recalled " rec.label " · " rec.title)))))
        (else nil)))))

(def open-sidebar-menu! (event)
  (let ((item (get event :item))
        (kind (if (map? item) (get item :kind) nil)))
    (when (or (= kind "session-song") (= kind "song"))
      (do (set! sidebar-menu.item item)
          (vk/open-menu! sidebar-menu event)))))

(def sidebar-context-menu (self)
  (let ((item sidebar-menu.item)
        (songs (play/ui-songs))
        (base-idx (play/ui-base))
        (hash (if (map? item) (get item :hash) nil))
        (title (if (map? item) (get item :title) ""))
        (idx (if (string? hash) (session-index-of songs hash) -1))
        (close (lambda () (set! sidebar-menu.open false))))
    (apply vk/menu-of sidebar-menu
      (if (and sidebar-menu.open (map? item) (string? hash))
        (if (>= idx 0)
          (append
            (if (= idx base-idx)
              (list)
              (list (menu-item "Set as Base" :key "spores-menu-base" :icon :star
                      :on-select (lambda (e) (close) (play/set-base! self idx)))))
            (list (menu-item "Remove from Session" :key "spores-menu-remove" :icon :unlink
                    :on-select (lambda (e) (close) (play/remove-song! self idx)))))
          (list (menu-item "Add to Session" :key "spores-menu-add" :icon :plus
                  :on-select (lambda (e) (close) (play/add-song! self hash title)))))
        (list)))))

(def spores-sidebar (self)
  (box :key (str "spores-sidebar-" self.id) :debug-name "spores-sidebar"
    :width :fill :height :fill :padding 0 :background-color bg
    (v-stack :gap 0 :width :fill :height :fill
      (box :height 0.2 :width 0)
      (h-stack :width :fill :gap 0.25 :align :center
        (box :width 0.45 :height 0)
        (box :width 0 :flex 1 :padding 0.15
          (subtree :key "spores-search"
            (text-input :debug-name "spores-search" :width :fill :height 1.5 :font-size 11
              :value self.query :placeholder "Search songs..." :clearable true
              :on-change |v| (set! self.query v)
              (spores-search-glass))))
        (button "" :debug-name "spores-lib-stars"
          :icon :star :variant :ghost :width 1.6 :height 1.4
          :active (if self.stars-only 1 0)
          :color ink-dim
          :on-click |e| (set! self.stars-only (not self.stars-only)))
        (lib-view-button self "list" list-icon)
        (lib-view-button self "albums" covers-icon)
        (button "↻" :debug-name "spores-lib-refresh"
          :variant :ghost :width 1.6 :height 1.4 :font-size 10 :color ink-dim
          :on-click |e| (do (set! self.lib nil) (set! self.albums nil)))
        (box :width 0.25 :height 0))
      (box :height 0.2 :width 0)
      (vk/hairline)
      (when (and (album-view? self) (string? self.album))
        (opened-album-header self))
      (scroll :key (str "spores-sidebar-scroll-" self.id) :width :fill :flex 1
       (v-stack :width :fill :gap 0
        (subtree :key "spores-sidebar-tree"
          (tree :key (str "spores-lib-tree-" self.id)
            :debug-name "spores-lib-tree"
            :width :fill
            :background-color bg
            :row-height 1.25
            :row-bg-alt :tree-row-alt-bg
            :file-color :widget-label-fg
            :detail-color ink-dim
            :detail-yields true
            :font-size 12
            :focusable true
            :selected-path sidebar-preview.selected-path
            :drag-type "sample"
            :items (sidebar-tree-items self)
            :on-select |item| (select-sidebar-item! item)
            :on-cursor-change |item| (select-sidebar-item! item)
            :on-activate |item| (activate-sidebar-item! self item)
            :on-right-click |event| (open-sidebar-menu! event)))
        (when (album-grid? self)
          (album-grid self))))
      (vk/hairline)
      (sidebar-preview-panel)
      (subtree :key "spores-sidebar-menu"
        (sidebar-context-menu self)))))

;; ── Browsing by album ──
;; The songs can give way to a grid of the records they are from, by their
;; covers, as the sample browser's do; a cover opens that record's songs
;; under a header whose arrow returns to the grid.

(def view-icon-ink (on) (if on ink ink-faint))

(def list-icon (on)
  (v-stack :gap 0.1
    (each (range 0 3) |i|
      (box :width 0.9 :height 0.07 :background-color (view-icon-ink on)))))

(def covers-icon (on)
  (v-stack :gap 0.1
    (each (range 0 2) |row|
      (h-stack :gap 0.16
        (each (range 0 2) |col|
          (box :width 0.36 :height 0.18 :background-color (view-icon-ink on)))))))

(def lib-view-button (self view icon)
  (let ((on (= self.lib-view view)))
    (box :key (str "spores-lib-view-" view) :debug-name (str "spores-lib-view-" view)
      :width 1.7 :height 1.3 :padding 0.3 :corner-radius 5
      :h-align :center :v-align :center
      :background-color (if on panel-hi :transparent)
      :on-click |e| (do (set! self.lib-view view) (set! self.album nil))
      (icon on))))

(def album-tile (self a)
  (let ((uid (get a :uid))
        (art (get a :image)))
    (box :key (str "spores-album-" uid) :debug-name "spores-album-tile"
      :width :fill :bg :transparent
      :on-click |e| (set! self.album uid)
      (v-stack :width :fill :gap 0.12
        (if art
          (image :key (str "spores-album-img-" uid) :src art :width :fill :aspect 1 :fit :cover :radius 5)
          (box :width :fill :aspect 1 :padding 0.4 :corner-radius 5 :background-color panel-hi
            (label (get a :line) :font-size 10 :color ink-dim :bg :transparent :width :fill :wrap true)))
        (label (or (get a :title) (get a :line)) :font-size 9.5 :color ink-dim :bg :transparent
          :width :fill :truncate true)))))

(def album-grid (self)
  (let ((albums (or (library-albums self) (list))))
    (if (empty? albums)
      (box :width :fill :padding 0.6 :bg :transparent
        (label (if (= self.query "") "No split songs yet" "No matching albums")
          :font-size 10 :color ink-faint :bg :transparent :width :fill))
      (box :width :fill :padding 0.4 :bg :transparent
        (responsive-grid :key (str "spores-album-grid-" self.id) :debug-name "spores-album-grid"
          :min-columns 1 :max-columns 8 :min-item-width 6.5 :gap 0.45
          ;; A square cover (a cell is about 0.46 as wide as it is tall) and
          ;; one line of name under it: the grid holds a row to this height.
          :row-aspect 0.55
          (each (range 0 (len albums)) |i|
            (album-tile self (nth albums i))))))))

(def opened-album (self)
  (first (filter |a| (= (get a :uid) self.album) (or (library-albums self) (list)))))

(def opened-album-header (self)
  (let ((a (opened-album self))
        (art (if a (get a :image) nil))
        (meta (if a (get a :meta) "")))
    (box :key "spores-album-header" :debug-name "spores-album-header"
      :width :fill :padding 0.35 :background-color well-bg
      (h-stack :width :fill :gap 0.45 :align :center
        (box :key "spores-album-back" :debug-name "spores-album-back"
          :padding 0.25 :corner-radius 5 :bg :transparent
          :on-click |e| (set! self.album nil)
          (label "‹" :font-size 18 :color ink-dim :hover-color ink :wrap false :bg :transparent))
        (if art
          (image :key "spores-album-header-img" :src art :width 3.4 :aspect 1 :fit :cover :radius 4)
          (box :width 0 :height 0))
        (v-stack :width 0 :flex 1 :gap 0.1
          (label (if a (get a :line) "Album") :font-size 11 :bold true :color ink :bg :transparent
            :width :fill :truncate true)
          (when (and (string? meta) (> (len meta) 0))
            (label meta :font-size 9.5 :color ink-dim :bg :transparent :width :fill :truncate true)))))))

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
  ;; Hit mode (docs/audio-slice-events-spec.md §6): the generator fires
  ;; slices of each card listed in `hits`, which play/sync-hits! writes.
  :generator (:resolution :16
              :requires (alez.spores.hits)
              :tick (alez.spores.hits/hit-tick self))
  :document ((hits (list)))
  :state ((orb-x 0) (orb-y 0) (press-x 0) (press-y 0) (press 0)
          (grab-x 0) (grab-y 0) (pin-x 0) (pin-y 0) (pin 0) (vel-x 0) (vel-y 0)
          (session :any :default nil)
          (rig-stage 0) (rig-wait 0)
          (was-playing false)
          (mode :fx) (mode-card :any :default nil) (last-pick -1) (fade-start -1) (release-guard 0)
          (pressed-card :any :default nil) (expanded :any :default nil)
          (hit-slot 0) (hit-punch true) (hit-orb true) (hit-play -1) (hit-slice -1)
          (overlay "") (overlay-age 9)
          (pos-rhythm -1) (pos-vocals -1) (pos-synths -1)
          (sec-rhythm -1) (sec-vocals -1) (sec-synths -1)
          (tape-speed 1)
          (query "") (lib :any :default nil) (lib-query :any :default nil)
          (stars-only false) (star-rev 0)
          ;; The library as a list of songs or a grid of albums ("albums"),
          ;; and the album opened from it (its uid; "" for no album).
          (lib-view "list") (album :any :default nil)
          (albums :any :default nil) (albums-query :any :default nil)
          ;; Retired (the DJ-mixer FX section, 2026-12); kept so saved
          ;; instances restore.
          (djfx :any :default nil)
          (push :any :default nil) (push-live ""))
  :view spores-view
  :sidebar spores-sidebar
  :singleton true
  :icon "spores-tab-icon"
  :icon-fill '(0.30 0.95 0.50)
  :keymap "alez.spores.kind/spores-mode"
  :on-create spores-create
  :on-tick spores-tick)

;; On hot-reload into a running session, immediately re-sync `spores-ui` from
;; the live instance's `self.session` so cards and waveforms stay populated.
(let ((inst (live-spores)))
  (when inst
    (do (set! active-spores inst)
        (play/sync-ui-session! inst.session)
        (instance-tick-wake inst))))
