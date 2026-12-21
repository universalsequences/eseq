;; alez.fx.catalog — curated performance effects as data
;; (docs/spores-dj-fx-spec.md §2).
;;
;; A DJ-mixer style FX section never shows raw params: each effect is a
;; device (or a few) plus hand-tuned macro curves. This module holds those
;; curations as plain data so Spores, the mixer, macros and the orb quadrants
;; draw from one place. `alez.fx.chain` applies an entry to a bus.
;;
;; Beat FX entry (a dict):
;;   :id :label
;;   :route   :insert (in the host chain) or :send (on a return bus fed by
;;            track sends; switching off closes the send so tails ring out)
;;   :devices (dev tag name init) …     init = ((param value) …), display units
;;   :beat    ((tag param) …)           enum params written from the division
;;   :beats   (beats …)                 allowed divisions in beats (1 = ♩)
;;   :default beats
;;   :depth   ((tag param lo hi curve) …)   the Depth knob (macro 0 → 1)
;;   :gate    ((tag param lo hi curve) …)   ON/OFF (macro 0 or 1); a :send
;;            entry's gate is its send levels, added by the host
;;
;; Color FX entry: a bipolar knob, centre dry.
;;   :id :label :devices
;;   :left  (targets …)   knob 0 → −1 drives macro 0 → 1
;;   :right (targets …)   knob 0 → +1
;;   :both  (targets …)   |knob| (a param both sides move, e.g. echo level:
;;                        one param can only follow one macro)
;;   :param (targets …)   the shared PARAMETER knob
;;
;; Extend or retune with `override` on `beat-entries` / `color-entries`
;; (content-tiers ladder): an entry with an existing :id replaces it.

(module alez.fx.catalog)

(export beat-entries color-entries beat-entry color-entry
        entry-device-names device-index target-tag
        div-label label-beats option-for-beats next-div)

(def dev (tag name init) (dict :tag tag :name name :init init :kind :builtin))
;; A content/effects (dgenlisp) device.
(def dgen (tag name init) (dict :tag tag :name name :init init :kind :dgen))

;; ── Divisions ────────────────────────────────────────────────────────────

;; Device enum labels (note values) → beats. Unknown labels are nil.
(def label-table
  (list (list "1/32" 0.125) (list "1/16t" (/ 1 6)) (list "1/16" 0.25)
        (list "1/8t" (/ 1 3)) (list "1/8T" (/ 1 3)) (list "1/8" 0.5) (list "1/8." 0.75)
        (list "1/4t" (/ 2 3)) (list "1/4" 1) (list "1/4." 1.5)
        (list "1/2" 2) (list "1" 4) (list "1 bar" 4) (list "2 bars" 8)))

(def label-beats (label)
  (let ((hit (first (filter |r| (= (first r) label) label-table))))
    (if hit (nth hit 1) nil)))

;; Index of the enum option of param p closest to `beats` (log distance),
;; or -1 when no option is a division.
(def option-for-beats (p beats)
  (let ((opts (if p p.options (list)))
        (scored (filter |r| (not (= (nth r 1) nil))
                        (map |i| (list i (label-beats (nth opts i))) (range (len opts))))))
    (if (empty? scored)
      -1
      (first (reduce |best r| (let ((d (abs (log (/ (nth r 1) beats)))))
                                (if (or (= best nil) (< d (nth best 1))) (list (first r) d) best))
                     nil scored)))))

;; A division as a DJ mixer shows it, in beats: 1/8 1/4 1/2 3/4 1 2 4 …
(def div-label (beats)
  (cond ((< beats 0.2) "1/8") ((< beats 0.3) "1/4") ((< beats 0.4) "1/3")
        ((< beats 0.6) "1/2") ((< beats 0.9) "3/4") ((< beats 1.2) "1")
        ((< beats 1.7) "3/2") ((< beats 2.5) "2") ((< beats 5) "4")
        ((< beats 10) "8") (else "16")))

;; The entry's division `step` places from `beats` (clamped to its list).
(def next-div (entry beats step)
  (let ((bs entry.beats)
        (i (reduce |acc k| (if (<= (abs (- (nth bs k) beats)) 0.0001) k acc) -1 (range (len bs))))
        (j (clamp (+ (if (< i 0) 0 i) step) 0 (- (len bs) 1))))
    (nth bs j)))

;; ── Entry helpers ────────────────────────────────────────────────────────

(def entry-device-names (entry) (map |d| d.name entry.devices))

(def device-index (entry tag)
  (let ((ds entry.devices)
        (hits (filter |k| (= (get (nth ds k) :tag) tag) (range (len ds)))))
    (if (empty? hits) -1 (first hits))))

(def target-tag (spec) (first spec))

;; ── Beat FX ──────────────────────────────────────────────────────────────

(def echo-beats (list 0.125 0.25 0.5 0.75 1 2 4))
(def mod-beats (list 0.5 1 2 4))

(def factory-beat
  (list
    (dict :id :delay :label "Delay" :route :send
          :devices (list (dev :d "Str8 Delay"
                              (list (list "wet" 100) (list "feedback" 0) (list "link" 1)
                                    (list "left sync" 1) (list "right sync" 1))))
          :beat (list (list :d "left div") (list :d "right div"))
          :beats echo-beats :default 0.5
          :depth (list (list :d "wet" 0 100 "linear") (list :d "feedback" 0 15 "linear"))
          :gate (list))
    (dict :id :echo :label "Echo" :route :send
          :devices (list (dev :d "Str8 Delay"
                              (list (list "wet" 100) (list "link" 1)
                                    (list "left sync" 1) (list "right sync" 1))))
          :beat (list (list :d "left div") (list :d "right div"))
          :beats echo-beats :default 0.5
          :depth (list (list :d "wet" 0 100 "linear") (list :d "feedback" 25 82 "linear"))
          :gate (list))
    (dict :id :ping-pong :label "Ping Pong" :route :send
          :devices (list (dev :d "Str8 Delay"
                              (list (list "wet" 100) (list "link" 0)
                                    (list "left sync" 1) (list "right sync" 1)
                                    (list "left offset" 0) (list "right offset" 50))))
          :beat (list (list :d "left div") (list :d "right div"))
          :beats echo-beats :default 0.5
          :depth (list (list :d "wet" 0 100 "linear") (list :d "feedback" 25 80 "linear"))
          :gate (list))
    (dict :id :spiral :label "Spiral" :route :send
          :devices (list (dev :d "Space Echo"
                              (list (list "sync" 1) (list "dry" 0) (list "reverb volume" 0))))
          :beat (list (list :d "sync div"))
          :beats echo-beats :default 0.5
          :depth (list (list :d "echo volume" 0 1 "linear") (list :d "intensity" 40 88 "linear"))
          :gate (list))
    (dict :id :reverb :label "Reverb" :route :send
          :devices (list (dev :d "Reverb" (list (list "mix" 100) (list "size" 0.85))))
          :beat (list)
          :beats (list) :default 1
          :depth (list (list :d "decay" 0.3 0.92 "linear"))
          :gate (list))
    (dict :id :trans :label "Trans" :route :insert
          :devices (list (dgen :g "Spore Gate" (list (list "amount" 0) (list "depth" 1))))
          :beat (list (list :g "rate"))
          :beats (list 0.25 (/ 1 3) 1) :default 0.25
          :depth (list (list :g "depth" 0 1 "linear"))
          :gate (list (list :g "amount" 0 1 "linear")))
    (dict :id :filter :label "Filter" :route :insert
          :devices (list (dev :f "Filter"
                              (list (list "mode" 0) (list "cutoff" 900) (list "resonance" 2)
                                    (list "wet" 0) (list "lfo sync" 1))))
          :beat (list (list :f "lfo div"))
          :beats mod-beats :default 4
          :depth (list (list :f "lfo amt" 0 100 "linear"))
          :gate (list (list :f "wet" 0 100 "linear")))
    (dict :id :flanger :label "Flanger" :route :insert
          :devices (list (dev :p "Phaser-Flanger"
                              (list (list "mode" 1) (list "sync" 1) (list "dry/wet" 0))))
          :beat (list (list :p "sync div"))
          :beats mod-beats :default 4
          :depth (list (list :p "feedback" 20 85 "linear") (list :p "amount" 40 100 "linear"))
          :gate (list (list :p "dry/wet" 0 50 "linear")))
    (dict :id :phaser :label "Phaser" :route :insert
          :devices (list (dev :p "Phaser-Flanger"
                              (list (list "mode" 0) (list "sync" 1) (list "dry/wet" 0))))
          :beat (list (list :p "sync div"))
          :beats mod-beats :default 2
          :depth (list (list :p "feedback" 10 75 "linear") (list :p "spread" 30 100 "linear"))
          :gate (list (list :p "dry/wet" 0 50 "linear")))
    (dict :id :slip-roll :label "Slip Roll" :route :insert
;; DJ Mixer rests disabled (enabled with loop off it plays a copy
          ;; 230 ms late) and engages with enabled + loop together.
          :devices (list (dev :r "DJ Mixer" (list (list "sync" 1) (list "loop" 0) (list "enabled" 0))))
          :beat (list (list :r "div"))
          :beats (list 0.25 0.5 1 2 4) :default 0.5
          :depth (list)
          :gate (list (list :r "enabled" 0 1 "linear") (list :r "loop" 0 1 "linear")))
    (dict :id :roll :label "Roll" :route :insert
;; DJ Mixer rests disabled (enabled with loop off it plays a copy
          ;; 230 ms late) and engages with enabled + loop together.
          :devices (list (dev :r "DJ Mixer" (list (list "sync" 1) (list "loop" 0) (list "enabled" 0))))
          :beat (list (list :r "div"))
          :beats (list 0.25 0.5 1 2 4) :default 1
          :depth (list)
          :gate (list (list :r "enabled" 0 1 "linear") (list :r "loop" 0 1 "linear")))
    (dict :id :vinyl-brake :label "Vinyl Brake" :route :insert
          :devices (list (dev :s "Slowdown" (list)))
          :beat (list)
          :beats (list 1 2 4) :default 2
          :depth (list)
          :gate (list))))

;; ── Color FX ─────────────────────────────────────────────────────────────

(def factory-color
  (list
    (dict :id :filter :label "Filter"
          ;; Each filter's wet follows its own side, so at centre both are out
          ;; of the signal (a resonant HP parked at 20 Hz still rings).
          :devices (list (dev :lp "Filter" (list (list "mode" 0) (list "cutoff" 20000) (list "resonance" 1) (list "wet" 0)))
                         (dev :hp "Filter" (list (list "mode" 1) (list "cutoff" 20) (list "resonance" 1) (list "wet" 0))))
          :left (list (list :lp "cutoff" 20000 180 "log-domain") (list :lp "wet" 0 100 "log"))
          :right (list (list :hp "cutoff" 20 7000 "log-domain") (list :hp "wet" 0 100 "log"))
          :both (list)
          :param (list (list :lp "resonance" 0.7 6 "linear") (list :hp "resonance" 0.7 6 "linear")))
    ;; Space and Dub Echo add their effect over a clean dry signal (as on a
    ;; DJ mixer): the knob's side colours only the reverb / echo, through
    ;; the device's own input or tone controls, and |knob| brings it in
    ;; fast ("log").
    (dict :id :space :label "Space"
          :devices (list (dev :rv "Reverb" (list (list "mix" 0) (list "size" 0.9) (list "decay" 0.7)
                                                 (list "in hi cut" 20000) (list "in lo cut" 20)
                                                 ;; mix is a linear crossfade: keep it low
                                                 ;; (dry −3.7 dB at 35%) and lift the
                                                 ;; reverb with its makeup gain instead.
                                                 (list "wet gain" 18))))
          ;; in hi cut 1000..20000 Hz, in lo cut 20..2000 Hz (the device's ranges).
          :left (list (list :rv "in hi cut" 20000 1000 "log-domain"))
          :right (list (list :rv "in lo cut" 20 2000 "log-domain"))
          :both (list (list :rv "mix" 0 45 "log"))
          :param (list (list :rv "decay" 0.5 0.95 "linear")))
    (dict :id :dub-echo :label "Dub Echo"
          :devices (list (dev :e "Space Echo" (list (list "sync" 1) (list "sync div" 3) (list "echo volume" 0)
                                                    (list "reverb volume" 0) (list "dry" 100)
                                                    (list "bass" 0) (list "treble" 0))))
          :left (list (list :e "treble" 0 -1 "linear"))
          :right (list (list :e "bass" 0 -1 "linear"))
          :both (list (list :e "echo volume" 0 1.5 "log"))
          :param (list (list :e "intensity" 45 85 "linear")))
    (dict :id :sweep :label "Sweep"
          :devices (list (dgen :g "Spore Gate" (list (list "amount" 0) (list "depth" 1)))
                         (dev :bp "Filter" (list (list "mode" 2) (list "cutoff" 1000) (list "wet" 0))))
          :left (list (list :g "amount" 0 1 "linear"))
          :right (list (list :bp "wet" 0 100 "linear") (list :bp "resonance" 0.7 5 "linear"))
          :both (list)
          :param (list (list :bp "cutoff" 300 5000 "log-domain")))))

;; ── Lookup ───────────────────────────────────────────────────────────────

(def beat-entries () factory-beat)
(def color-entries () factory-color)

(def by-id (entries id)
  (first (filter |e| (= e.id id) entries)))

(def beat-entry (id) (by-id (beat-entries) id))
(def color-entry (id) (by-id (color-entries) id))
