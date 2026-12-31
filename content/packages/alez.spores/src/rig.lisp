;; alez.spores.rig — the tracks, buses, effects and macros a Spores session
;; plays through (docs/spores-spec.md §5.1, §7.3, §8.1).
;;
;; The rig is ordinary project material, visible and editable on Main:
;;
;;   Rhythm group        Rhythm A · Drums, Rhythm A · Bass,
;;                       Rhythm B · Drums, Rhythm B · Bass
;;                       bus: Spore Roll → Compressor 17.6:1
;;   Vocals group        Vocals A, Vocals B
;;                       bus: Filter HP 49 Hz → Space Echo (tape delay) →
;;                            Utility → Compressor 3.6:1
;;   Instrumental group  Synths A, Synths B
;;                       bus: Spore Halftime → EQ8 tilt → Filter LP →
;;                            Spore Gate → Compressor 19.7:1
;;   Mix                 Compressor −3.6 dB 5.3:1 (zp-shield's master)
;;
;; "A" is a card's base slot (the base song's stem), "B" its alt slot (a stem
;; from another song). Every track is an audio track playing its stems as
;; session clips (Complex warp) with a Utility insert: Utility `gain` is driven by the track's own gain macro (the base ↔
;; alt crossfade, which is a performance control and so never an undo
;; entry), `trim` holds the LUFS match, and the track fader stays the user's.
;;
;; The four quadrant macros carry the orb's FX (spec §7.3).
;;
;; The instance owns the eight tracks and the three group buses, so deleting
;; it removes the rig in one undo step. Building takes a few frames (each
;; step waits for the host to publish what the previous one made); the
;; kind's :on-tick drives `advance!` until the stage reads :ready.

(module alez.spores.rig)

(import eseq.kinds :refer (project tracks buses groups macros device-param))
(import eseq.macros :refer (macro-ensure-owned))

(export track-roles track-count slot-track card-group-name
        fx-quadrants quadrant-names gain-macro-key fx-macro-key
        rig-tracks rig-track rig-track-index rig-bus rig-ready? rig-tracks-ready? owned-row
        start! advance! stage-label gain-macro fx-macro set-gain! set-fx! set-fx-all!
        device-of bus-device set-param! set-param-live! chain-of)

;; ── The tracks ────────────────────────────────────────────────────────────

;; The rig's tracks in creation order: (card slot role name).
(def track-roles
  (list (list :rhythm :base "drums" "Rhythm A · Drums")
        (list :rhythm :base "bass" "Rhythm A · Bass")
        (list :rhythm :alt "drums" "Rhythm B · Drums")
        (list :rhythm :alt "bass" "Rhythm B · Bass")
        (list :vocals :base "vocals" "Vocals A")
        (list :vocals :alt "vocals" "Vocals B")
        (list :synths :base "other" "Synths A")
        (list :synths :alt "other" "Synths B")))

(def track-count (len track-roles))

;; Position k of the card's slot's tracks (0, and 1 for the rhythm bass):
;; its index in track-roles.
(def slot-track (card slot k)
  (let ((hits (filter |i| (let ((r (nth track-roles i)))
                            (and (= (nth r 0) card) (= (nth r 1) slot)))
                      (range track-count))))
    (if (< k (len hits)) (nth hits k) -1)))

(def card-group-name (card)
  (cond ((= card :rhythm) "Rhythm")
        ((= card :vocals) "Vocals")
        (else "Instrumental")))

;; ── Effects ───────────────────────────────────────────────────────────────

;; One insert: its name, :builtin or :dgen (a content/effects folder), and
;; its starting params as (name value) pairs, enums by option index.
(def fx (name kind params) (dict :name name :kind kind :params params))

(def bus-chains
  (list
    (list :rhythm
      (list (fx "Spore Roll" :dgen (list (list "amount" 0) (list "grid" 1) (list "gate" 0.25)))
            (fx "Compressor" :builtin (list (list "threshold" -5.5) (list "ratio" 17.6)
                                            (list "attack" 0.3) (list "knee" 0.76)))))
    (list :vocals
      (list (fx "Filter" :builtin (list (list "mode" 1) (list "cutoff" 49) (list "resonance" 0.7)))
            (fx "Space Echo" :builtin (list (list "mode" 0) (list "sync" 1) (list "sync div" 3)
                                            (list "intensity" 10) (list "echo volume" 0)
                                            (list "reverb volume" 0) (list "dry" 100)))
            (fx "Utility" :builtin (list))
            (fx "Compressor" :builtin (list (list "threshold" -6) (list "ratio" 3.6)
                                            (list "attack" 2.5) (list "release" 150) (list "knee" 1)))))
    (list :synths
      (list (fx "Spore Halftime" :dgen (list (list "halftime" 0) (list "granular" 0) (list "reverse" 0)
                                             (list "reverse_wet" 0) (list "flanger" 0)))
            (fx "EQ8" :builtin (list (list "b1 enabled" 1) (list "b1 type" 1) (list "b1 freq" 80) (list "b1 gain" 0)
                                     (list "b5 enabled" 1) (list "b5 type" 1) (list "b5 freq" 431)
                                     (list "b5 q" 0.85) (list "b5 gain" 0)
                                     (list "b8 enabled" 1) (list "b8 type" 1) (list "b8 freq" 1883)
                                     (list "b8 gain" -0.8)))
            (fx "Filter" :builtin (list (list "mode" 0) (list "cutoff" 20000) (list "resonance" 0.7)))
            (fx "Spore Gate" :dgen (list (list "amount" 0) (list "rate" 0) (list "depth" 1)))
            (fx "Compressor" :builtin (list (list "threshold" -4) (list "ratio" 19.7)
                                            (list "attack" 3.4) (list "knee" 0.58)))))))

(def master-chain
  (list (fx "Compressor" :builtin (list (list "threshold" -3.6) (list "ratio" 5.3)
                                        (list "attack" 5.2) (list "release" 150) (list "knee" 1.8)))))

(def chain-of (card)
  (nth (first (filter |c| (= (first c) card) bus-chains)) 1))

;; ── The quadrant macros (spec §1.4, §7.3) ─────────────────────────────────

;; Q2 was "Filter" until the Color FX knobs took filtering over (it keeps
;; the vocal cut, triplet delay and reverse-halftime flanger).
(def quadrant-names (list "Throw" "Reverse" "Halftime" "Gate"))

;; Quadrant n's targets:
;;   bus effect param: (card effect-name param-name min max curve)
;;   track send A:     (card :send-a slot min max curve)
;; Values are in display units (e.g. Space Echo `intensity` is 0..100%).
(def fx-quadrants
  (list
    (list (list :vocals "Space Echo" "echo volume" 0 0.85 "linear")
          (list :vocals "Space Echo" "intensity" 10 60 "linear")
          (list :vocals :send-a :base 0 0.7 "exp")
          (list :vocals :send-a :alt 0 0.7 "exp")
          (list :synths "Spore Halftime" "granular" 0 0.7 "log"))
    ;; Q2 no longer sweeps the instrumental LP / vocal HP filters: each
    ;; card's Color FX knob owns filtering (docs/spores-dj-fx-spec.md §3.1).
    (list (list :vocals "Utility" "gain" 0 -70 "exp")
          (list :vocals "Space Echo" "sync div" 3 4 "linear")
          (list :synths "Spore Halftime" "reverse" 0 1 "linear")
          (list :synths "Spore Halftime" "reverse_wet" 0 1 "linear")
          (list :synths "Spore Halftime" "flanger" 0 1 "linear"))
    (list (list :synths "Spore Halftime" "halftime" 0 1 "linear")
          (list :synths "EQ8" "b5 gain" 0 -3.2 "linear")
          (list :synths "EQ8" "b1 gain" 0 -2.4 "linear")
          (list :synths "EQ8" "b8 gain" -0.8 4.24 "linear"))
    (list (list :synths "Spore Gate" "amount" 0 1 "linear")
          (list :rhythm "Spore Roll" "amount" 0 1 "linear"))))

(def fx-macro-key (id n) (str "spores/" id "/fx-" n))
(def gain-macro-key (id k) (str "spores/" id "/gain-" k))

(def owned-macros (self)
  (filter |m| (= m.owner-instance self.id) (macros)))

(def macro-by-key (self key)
  (first (filter |m| (= m.script-key key) (owned-macros self))))

(def fx-macro (self n) (macro-by-key self (fx-macro-key self.id n)))
(def mappings-of (m) (if m m.mappings (list)))
;; The tracks named in a group command are indices.
(def track-indices (ts) (map |t| t.index ts))
(def gain-macro (self k) (macro-by-key self (gain-macro-key self.id k)))

;; Utility gain in dB for a linear gain g (the gain macros map −70 … 0 dB).
(def gain-db (g)
  (if (<= g 0.000316) -70 (min 0 (* 20 (/ (log g) (log 10))))))

;; Track k's gain macro to linear gain g (0 is silent). Only a change is
;; written: a macro write is a host command.
(def set-gain! (self k g)
  (let ((m (gain-macro self k))
        (v (/ (+ (gain-db g) 70) 70)))
    (when (and m (> (abs (- m.value v)) 0.0005))
      (set! m.value v))))

(def set-fx! (self n v)
  (let ((m (fx-macro self n)))
    (when (and m (> (abs (- m.value v)) 0.0005))
      (set! m.value v))))

;; Drive all four quadrant macros in a single `(owned-macros self)` pass.
(def set-fx-all! (self amounts)
  (let ((ms (owned-macros self)))
    (for-each |n| (let ((key (fx-macro-key self.id n))
                        (m (first (filter |x| (= x.script-key key) ms)))
                        (v (nth amounts (- n 1))))
                    (when (and m (> (abs (- m.value v)) 0.0005))
                      (set! m.value v)))
              (list 1 2 3 4))))

;; ── Finding the rig ───────────────────────────────────────────────────────

;; The instance's project.instances row: :owned-tracks (indices, creation
;; order) and :owned-buses (bus ids).
(def owned-row (self)
  (let ((row (get project.instances-by-id (str self.id))))
    (if row row (dict :owned-tracks (list) :owned-buses (list)))))

;; The rig's track instances in track-roles order (nil where missing).
(def rig-tracks (self)
  (let ((idx (get (owned-row self) :owned-tracks))
        (all (tracks)))
    (map |i| (if (< i (len all)) (nth all i) nil) (if (list? idx) idx (list)))))

;; Track k of the rig (k as in track-roles), or nil.
(def rig-track (self k)
  (let ((ts (rig-tracks self)))
    (if (and (>= k 0) (< k (len ts))) (nth ts k) nil)))

;; Project track index of rig track k, or -1 (reads `:owned-tracks` directly
;; without materialising `(tracks)`).
(def rig-track-index (self k)
  (let ((idx (get (owned-row self) :owned-tracks)))
    (if (and (list? idx) (>= k 0) (< k (len idx))) (nth idx k) -1)))

;; A card's group bus, found by its group's members (the group may be
;; renamed): the bus of the group holding the card's base track.
(def rig-bus (self card)
  (let ((t (rig-track self (slot-track card :base 0))))
    (if (and t t.group) t.group.bus nil)))

(def device-of (t name)
  (if t (first (filter |d| (= d.type name) t.devices)) nil))

(def bus-device (b name)
  (if b (first (filter |d| (= d.type name) b.devices)) nil))

;; Param `name` of device d to v (display units), when it differs.
(def set-param! (d name v)
  (let ((p (if d (device-param d name) nil)))
    (when (and p (> (abs (- p.base v)) 0.0001))
      (set! p.base v))))

;; Param `name` of track device d to v as a performance value, when it
;; differs: no undo entry, since the session (not the project's history)
;; owns it, and a tape stop moves it every frame.
(def set-param-live! (d name v)
  (let ((p (if d (device-param d name) nil)))
    (when (and p (> (abs (- p.base v)) 0.0001))
      (host-command "set-device-param"
        (dict :track-id d.track.tid :device d.did :param-idx p.index :value v :live true)))))

;; ── Building ──────────────────────────────────────────────────────────────
;;
;; self.rig-stage:  0 unknown (a reopened project: ready when the tracks
;; are there), 1 tracks requested, 2 grouped + inserts requested, 3 bus
;; effects requested, 4 mapped, 5 ranges set (:ready). self.rig-wait
;; counts frames spent waiting on one stage.

(def rig-ready? (self) (= self.rig-stage 5))

;; The rig's tracks exist and are grouped (their indices are final); their
;; effects and the orb's mapping may still be building.
(def rig-tracks-ready? (self) (and (>= self.rig-stage 3) (not (= (rig-track self 0) nil))))

(def stage-label (self)
  (cond ((= self.rig-stage 5) "ready")
        ((= self.rig-stage 1) "adding tracks")
        ((= self.rig-stage 2) "grouping")
        ((= self.rig-stage 3) "adding effects")
        ((= self.rig-stage 4) "mapping the orb")
        (else "no rig")))

;; :on-create: the tracks and the macros. Everything else waits for them.
(def start! (self)
  (do
    (host-command "instance-add-owned-track" (dict :id self.id :type "audio" :count track-count))
    (for-each |n| (macro-ensure-owned (fx-macro-key self.id n) (str "Spores " (nth quadrant-names (- n 1)))
                                      self.id "")
              (list 1 2 3 4))
    (for-each |k| (macro-ensure-owned (gain-macro-key self.id k)
                                      (str "Spores " (nth (nth track-roles k) 3) " gain") self.id "")
              (range track-count))
    (set! self.rig-stage 1)
    (set! self.rig-wait 0)))

(def tracks-ready? (self)
  (let ((ts (rig-tracks self)))
    (and (= (len ts) track-count)
         (= (len (filter |t| t ts)) track-count))))

(def grouped? (self)
  (and (rig-bus self :rhythm) (rig-bus self :vocals) (rig-bus self :synths)))

(def inserts-ready? (self)
  (= (len (filter |t| (device-of t "Utility") (rig-tracks self))) track-count))

(def chain-ready? (b chain)
  (and b (= (len (filter |f| (bus-device b f.name) chain)) (len chain))))

(def mix-bus () (first (filter |b| (= b.index 0) (buses))))

(def bus-effects-ready? (self)
  (and (chain-ready? (rig-bus self :rhythm) (chain-of :rhythm))
       (chain-ready? (rig-bus self :vocals) (chain-of :vocals))
       (chain-ready? (rig-bus self :synths) (chain-of :synths))
       (chain-ready? (mix-bus) master-chain)))

(def macros-ready? (self)
  (and (= (len (filter |n| (fx-macro self n) (list 1 2 3 4))) 4)
       (= (len (filter |k| (gain-macro self k) (range track-count))) track-count)))

;; Stage 1 → 2: name the tracks, group each card, add the Utility inserts.
(def group-and-insert! (self)
  (let ((ts (rig-tracks self)))
    (do
      (for-each |k| (let ((t (nth ts k)) (r (nth track-roles k)))
                      (do (when (not (= t.name (nth r 3)))
                            (host-command "rename-track" (dict :track t.index :name (nth r 3))))
                          (when (not (device-of t "Utility"))
                            (host-command "add-builtin-effect-to-track"
                              (dict :track t.index :name "Utility")))))
                (range track-count))
      (when (not (grouped? self))
        (for-each |card| (host-command "group-selected-tracks"
                           (dict :tracks (track-indices
                                           (map |k| (nth ts k)
                                                (filter |k| (= (nth (nth track-roles k) 0) card) (range track-count))))
                                 :name (card-group-name card) :owner self.id))
                  (list :rhythm :vocals :synths))))))

;; Stage 2 → 3: each group bus's chain and the master compressor, in order.
(def add-bus-chain! (b chain)
  (for-each |f| (when (not (bus-device b f.name))
                  (host-command (if (= f.kind :dgen) "add-bus-effect" "add-builtin-bus-effect")
                    (dict :bus b.index :name f.name)))
            chain))

(def add-effects! (self)
  (do
    (add-bus-chain! (rig-bus self :rhythm) (chain-of :rhythm))
    (add-bus-chain! (rig-bus self :vocals) (chain-of :vocals))
    (add-bus-chain! (rig-bus self :synths) (chain-of :synths))
    (add-bus-chain! (mix-bus) master-chain)))

(def chain-params! (b chain)
  (for-each |f| (let ((d (bus-device b f.name)))
                  (for-each |p| (set-param! d (nth p 0) (nth p 1)) f.params))
            chain))

(def target-device (self card name)
  (bus-device (rig-bus self card) name))

;; The macro-map-param target dict for param `pname` of bus effect d.
(def bus-target (d pname)
  (let ((p (device-param d pname)))
    (if p
      (dict :kind "bus-effect" :bus-id d.bus.bid :slot-idx d.slot
            :effect d.type :param-idx p.index :param pname)
      nil)))

(def track-target (t d pname)
  (let ((p (device-param d pname)))
    (if p
      (dict :kind "effect" :track t.index :slot-idx d.slot
            :effect d.type :param-idx p.index :param pname)
      nil)))

;; The macro-map-param target dict for one fx-quadrants spec.
(def spec-target (self spec)
  (if (= (nth spec 1) :send-a)
    (let ((t (rig-track self (slot-track (nth spec 0) (nth spec 2) 0))))
      (if t (dict :kind "bus-send" :track t.index :bus-id 1) nil))
    (bus-target (target-device self (nth spec 0) (nth spec 1)) (nth spec 2))))

;; Does mapping `mm` realise `spec`?
(def mapping-matches-spec? (self mm spec)
  (if (= (nth spec 1) :send-a)
    (let ((t (rig-track self (slot-track (nth spec 0) (nth spec 2) 0))))
      (and t (= mm.target nil) (= mm.param-label "send:A")
           (= mm.path (str "Track " (+ t.index 1)))))
    (let ((p mm.target))
      (and (not (= p nil))
           (= (nth spec 2) p.name)
           (= (nth spec 1) p.device.type)
           (let ((b (rig-bus self (nth spec 0))))
             (and b p.device.bus (= b.bid p.device.bus.bid)))))))

;; Mappings a quadrant macro carries that its spec no longer lists (a
;; project saved before a spec change), as indices.
(def stray-mappings (self n)
  (let ((ms (mappings-of (fx-macro self n))))
    (filter |k| (empty? (filter |spec| (mapping-matches-spec? self (nth ms k) spec)
                                (nth fx-quadrants (- n 1))))
            (range (len ms)))))

;; Stage 3 → 4: starting params, strays unmapped, then every missing mapping.
(def map-macros! (self)
  (do
    (for-each |n| (let ((m (fx-macro self n)))
                    (for-each |k| (host-command "macro-unmap" (dict :id m.mid :mapping-idx k))
                              (reverse (stray-mappings self n))))
              (list 1 2 3 4))
    (chain-params! (rig-bus self :rhythm) (chain-of :rhythm))
    (chain-params! (rig-bus self :vocals) (chain-of :vocals))
    (chain-params! (rig-bus self :synths) (chain-of :synths))
    (chain-params! (mix-bus) master-chain)
    (for-each |n| (let ((m (fx-macro self n))
                        (ms (mappings-of m)))
                    (for-each |spec| (when (empty? (filter |mm| (mapping-matches-spec? self mm spec) ms))
                                       (let ((target (spec-target self spec)))
                                         (when target
                                           (host-command "macro-map-param" (merge target :id m.mid)))))
                              (nth fx-quadrants (- n 1))))
              (list 1 2 3 4))
    (for-each |k| (let ((m (gain-macro self k)) (t (rig-track self k)))
                    (when (= (len m.mappings) 0)
                      (let ((target (track-target t (device-of t "Utility") "gain")))
                        (when target (host-command "macro-map-param" (merge target :id m.mid))))))
              (range track-count))))

;; The spec entry a mapping realises.
(def spec-for (self n mm)
  (first (filter |spec| (mapping-matches-spec? self mm spec) (nth fx-quadrants (- n 1)))))

;; Stage 4 → 5: ranges and curves via the macro-mapping kind setters so
;; display-unit bounds (such as Space Echo's 0..100% intensity) convert
;; cleanly to stored parameter units and validate against the descriptor.
(def set-range! (m mm lo hi curve)
  (do (when (> (abs (- mm.min lo)) 0.0001) (set! mm.min lo))
      (when (> (abs (- mm.max hi)) 0.0001) (set! mm.max hi))
      (when (not (= mm.curve curve)) (set! mm.curve curve))))

(def set-ranges! (self)
  (do
    (for-each |n| (let ((m (fx-macro self n)))
                    (for-each |mm| (let ((spec (spec-for self n mm)))
                                     (when spec (set-range! m mm (nth spec 3) (nth spec 4) (nth spec 5))))
                              (mappings-of m)))
              (list 1 2 3 4))
    (for-each |k| (let ((m (gain-macro self k)))
                    (for-each |mm| (set-range! m mm -70 0 "linear") (mappings-of m)))
              (range track-count))))

(def all-mapped? (self)
  (and (= (len (filter |n| (= (len (mappings-of (fx-macro self n))) (len (nth fx-quadrants (- n 1))))
                       (list 1 2 3 4))) 4)
       (= (len (filter |k| (= (len (mappings-of (gain-macro self k))) 1) (range track-count))) track-count)))

;; One step of the build, run per frame by the kind's :on-tick: acts when
;; the previous step's results are published, else counts the wait.
;; Returns true while building.
(def advance! (self)
  (let ((stage self.rig-stage))
    (cond
      ((= stage 5) false)
      ;; A reopened project: the rig is there once the host publishes it.
      ;; Any newly added mappings (such as Vocals Send A) are mapped and
      ;; ranges brought up to the current spec, sending only what differs.
      ((= stage 0)
       (if (tracks-ready? self)
         (cond
           ((all-mapped? self)
            (do (set-ranges! self)
                (set! self.rig-stage 5)
                false))
           ((and (macros-ready? self) (bus-effects-ready? self))
            (do (map-macros! self)
                (set! self.rig-stage 4)
                (set! self.rig-wait 0)
                true))
           (else
            (do (set! self.rig-stage 5) false)))
         (do (set! self.rig-wait (+ self.rig-wait 1)) (< self.rig-wait 120))))
      ((and (= stage 1) (tracks-ready? self) (macros-ready? self))
       (do (group-and-insert! self) (set! self.rig-stage 2) (set! self.rig-wait 0) true))
      ((and (= stage 2) (grouped? self) (inserts-ready? self))
       (do (add-effects! self) (set! self.rig-stage 3) (set! self.rig-wait 0) true))
      ((and (= stage 3) (bus-effects-ready? self))
       (do (map-macros! self) (set! self.rig-stage 4) (set! self.rig-wait 0) true))
      ((and (= stage 4) (all-mapped? self))
       (do (set-ranges! self) (set! self.rig-stage 5) (set! self.rig-wait 0) true))
      (else (do (set! self.rig-wait (+ self.rig-wait 1)) true)))))
