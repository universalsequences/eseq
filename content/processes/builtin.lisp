; Builtin scheduler process definitions.

(def-process prob-mask
  :doc "Veto the current step when a deterministic process RNG roll exceeds the probability inlet."
  :in ((prob :float 0 1 :default 1 :lane true))
  :seed :locked
  :run (if (> (rand) (in :prob))
         (veto!)
         nil))

(def-process repeater
  :doc "Clone the current step into a ratchet burst. Mode 0 subdivides the span; mode 1 repeats at the span interval."
  :in ((times :int 0 8 :default 0 :lane true)
       (mode :int 0 1 :default 0)
       (decay :float 0 1 :default 0.7)
       (spread :float 0.5 2 :default 1))
  :seed :locked
  :run (if (> (in :times) 0)
         (ratchet! :times (in :times)
                   :mode (if (> (in :mode) 0.5) :repeat :subdivide)
                   :span (* (step-length) (in :spread))
                   :shape (lambda (i ev)
                            (vel! ev (* (vel ev) (pow (in :decay) i)))))
         nil))

(def-process dice
  :doc "Roll a deterministic integer and write it to a connected process inlet."
  :targets ((out :process-inlet))
  :in ((lo :int 0 16 :default 1 :lane true)
       (hi :int 0 16 :default 4 :lane true)
       (roll :gate :default 1 :lane true))
  :seed :locked
  :state ((held 1))
  :run (do
         (if (> (in :roll) 0.5)
           (set! held
             (+ (min (in :lo) (in :hi))
                (floor (* (rand)
                          (+ 1 (- (max (in :lo) (in :hi))
                                  (min (in :lo) (in :hi))))))))
           nil)
         (target-set! :out held)))

(def-process echo-track
  :doc "Add a previous-tick resolved transpose from another track; lag is measured in source-track grid steps."
  :target (step-param :transpose)
  :in ((source :track :default 0)
       (lag :int 0 255 :default 8)
       (amount :float 0 1 :default 1 :lane true))
  :run (target-add!
         (* (in :amount)
            (read (track (in :source)
                         :transpose
                         :steps-ago (in :lag))))))

(def-process wrap-crash
  :doc "Accumulate a lane delta, emit a crash to the selected track on each octave wrap, and add the held phase to transpose."
  :target (step-param :transpose)
  :in ((delta :float 0 4 :default 0 :lane true)
       (track :track :default 7))
  :state ((acc 0))
  :run (do
         (set! acc (+ acc (in :delta)))
         (if (>= acc 12)
           (do
             (set! acc (- acc 12))
             (emit :track (in :track) :note 0 :vel 0.9 :duration 0.5))
           nil)
         (target-add! acc)))

;; ---------------------------------------------------------------------------
;; Default project lanes (docs/default-process-lanes-spec.md).
;;
;; These classes back the always-on project layer that every scene carries:
;; prob, tacc, reset, acc A, acc B, grab, rand, count. The Rust side installs
;; the instances (`crate::process::ensure_default_project_layer`); the classes
;; live here so they survive a project switch with the rest of the package
;; layer. Class names carry a `lane-` prefix because every def-process name is
;; also a constructor native, and `rand` / `count` are already taken.
;;
;; Every generator exposes two output ports: `out` (parameter-mappable) and
;; `wire` (connectable to another lane's inlet). Both receive the same value
;; each fire, so one lane can drive a synth param and feed another lane at
;; once. Mappable ports never bind to process inlets and vice versa, which is
;; why the pair exists.

(def-process lane-prob
  :doc "Step probability: veto the step when the seeded roll exceeds the lane."
  :in ((prob :float 0 1 :default 1 :lane true))
  :seed :per-cycle
  :run (if (> (rand) (in :prob))
         (veto!)
         nil))

(def-process lane-acc
  :doc "Accumulator lane. Mode 0 folds lane deltas into a running value that wraps inside lo..hi; mode 1 passes each fire's input straight through. Reset clears the running value before the step."
  :targets ((out :mappable)
            (wire :process-inlet))
  :in ((amount :float -24 24 :default 0 :lane true)
       (reset :gate :default 0)
       (mode :int 0 1 :default 0)
       (lo :float -128 128 :default -48)
       (hi :float -128 128 :default 48))
  :state ((value 0))
  ;; State writes stay at the top level of the body: `set!` inside a nested
  ;; `let` does not reach the process state cell.
  :run (do
         (if (> (in :reset) 0.5) (set! value 0) nil)
         (set! value (+ value (in :amount)))
         (if (> (- (in :hi) (in :lo)) 0)
           (set! value
             (+ (in :lo)
                (- (- value (in :lo))
                   (* (- (in :hi) (in :lo))
                      (floor (/ (- value (in :lo)) (- (in :hi) (in :lo))))))))
           nil)
         (target-add! :out (if (> (in :mode) 0.5) (in :amount) value))
         (target-set! :wire (if (> (in :mode) 0.5) (in :amount) value))))

(def-process lane-reset
  :doc "Shared reset lane: a high step resets every accumulator wired to its port before that step plays."
  ;; One out port, three cables: the primary binding reaches tacc and two
  ;; fan-out entries reach acc A and acc B (rev 4; the a/b/c trio predates
  ;; fan-out on connectable ports).
  :targets ((wire :process-inlet))
  :in ((reset :gate :default 0 :lane true))
  :run (if (> (in :reset) 0.5)
         (target-set! :wire 1)
         nil))

;; ---------------------------------------------------------------------------
;; Listening to another track (docs/manual/process-lanes.md, "Listening to
;; another track"). grab, xpose, xpose+b, harmony and listen follow what the
;; source track PLAYS, never its stored pattern: the `:output` reads see the
;; notes the source's instrument is sent, whatever drove them (steps, lanes,
;; graph nodes, neural sequencers), after its own lanes, MIDI FX and
;; fit-to-scale and before scene transpose. So a neural or graph-driven track
;; is a source like any other, a source's accumulators and bar transpose come
;; along (the Cirklon's nte+A and nte+B are simply "the note"), and a muted
;; track keeps playing into its listeners. Same tick: a listening track is
;; scheduled after the tracks it listens to. A source step with its gate off
;; plays nothing, so the listener holds the last note it heard; before the
;; source has played at all the read is nil and the step plays as written.
;;
;; The source track: the `source` setting, or the track painted on the `trk`
;; lane for that step (1 to 16; 0 keeps `source`), so one lane can listen to
;; track 2 on step 1 and track 5 on step 9, like the Cirklon's per-step
;; target track. `trk` is a lane inlet, so a count or rand can be wired into
;; it too.

;; Cirklon "xpose by trk n" (manual ch. 13, Inter Track events): on a high
;; step, transpose this track's note by the note the source track is playing.
;; The Cirklon measures that note from middle C; eseq notes are already
;; semitones from the track root, so the played note IS the offset (a source
;; on its root adds nothing). Held until the source plays its next note, so a
;; source at a slower timebase transposes a whole bar at once.
(def-process xpose-by-track
  :doc "Cirklon xpose by track: a high step transposes this track's note by the note the source track is playing (semitones from its root, its own accumulators and bar transpose included), on top of this step's own transpose. trk picks the source per step (0 keeps source). The source's silent steps hold the last note it played."
  :target (step-param :transpose)
  :in ((gate :gate :default 0 :lane true)
       (trk :int 0 16 :default 0 :lane true)
       (source :track :default 0))
  :run (if (> (in :gate) 0.5)
         (let ((src (read (track (if (> (in :trk) 0.5) (- (floor (+ (in :trk) 0.5)) 1) (in :source))
                                 :note :output))))
           (if (= src nil) nil (target-add! src)))
         nil))

;; Cirklon "xpose by trk n+B". A played note already carries the source's bar
;; transpose, so this is the same lane as xpose now; it stays as a default
;; lane so saved projects keep their wires and values.
(def-process xpose-by-track-b
  :doc "Cirklon xpose by trk n+B: the same as xpose, which now follows the note the source plays, bar transpose included. Kept so saved projects keep their lane."
  :target (step-param :transpose)
  :in ((gate :gate :default 0 :lane true)
       (trk :int 0 16 :default 0 :lane true)
       (source :track :default 0))
  :run (if (> (in :gate) 0.5)
         (let ((src (read (track (if (> (in :trk) 0.5) (- (floor (+ (in :trk) 0.5)) 1) (in :source))
                                 :note :output))))
           (if (= src nil) nil (target-add! src)))
         nil))

;; Cirklon "grab" (manual ch. 13, Inter Track events): on a high step, the
;; chosen value on this track is REPLACED by the one the source track is
;; playing, same tick, no scaling.
;;
;; A note grab keeps this track's own accumulator/process offsets: the write
;; is the resolved transpose so far, minus this step's authored pitch, plus
;; the source's. A chord step moves as a block so its base note lands on the
;; source's note; a chord the source plays counts as its lowest note. vel,
;; pan, rtrg and rate take the value the source's note played with, and dur
;; its length measured in this track's steps. gate keeps this step only when
;; the source started a note during it, so this track plays on the source's
;; rhythm (a step that is off here stays off). note+b is the same as note: the
;; played note already carries the source's bar transpose.
(def-process lane-grab
  :doc "Cirklon grab: a high step replaces one value on this track with the one the source track is playing, same tick. value: note, vel, dur, note+b (the same as note), gate (keep this step only when the source started a note during it), pan, rtrg or rate. trk picks the source per step (0 keeps source). The source's silent steps hold the last note it played. Note keeps this track's accumulator offsets and moves a chord with its base note."
  :targets ((note (step-param :transpose))
            (vel (step-param :velocity))
            (dur (step-param :duration))
            (pan (step-param :pan))
            (rtrg (step-param :retrig))
            (rate (step-param :rate)))
  :in ((grab :gate :default 0 :lane true)
       (trk :int 0 16 :default 0 :lane true)
       (source :track :default 0)
       (value :enum ("note" "vel" "dur" "note+b" "gate" "pan" "rtrg" "rate") :default 0))
  :run (if (> (in :grab) 0.5)
         (let ((src-track (if (> (in :trk) 0.5) (- (floor (+ (in :trk) 0.5)) 1) (in :source)))
               (which (floor (+ (in :value) 0.5))))
           (if (or (= which 0) (= which 3))
             (let ((src (read (track src-track :note :output))))
               (if (= src nil)
                 nil
                 (target-set! :note (+ (current-note) (- src (step-note))))))
             (if (= which 4)
               (let ((src (read (track src-track :onset :output))))
                 (if (= src nil) nil (if (< src 0.5) (veto!) nil)))
               (let ((src (read (track src-track
                                       (if (= which 1) :velocity
                                         (if (= which 2) :duration
                                           (if (= which 5) :pan
                                             (if (= which 6) :retrig :retrig-rate))))
                                       :output))))
                 (if (= src nil)
                   nil
                   (if (= which 1) (target-set! :vel src)
                     (if (= which 2) (target-set! :dur src)
                       (if (= which 5) (target-set! :pan src)
                         (if (= which 6) (target-set! :rtrg src)
                           (target-set! :rate src))))))))))
         nil))

;; listen: the general form of the lanes above. It sends what the source track
;; is playing (note, vel, dur, onset, pan, rtrg or rate) out of its ports, so
;; any lane's input can take it through a cable (listen -> acc amount, listen
;; -> cmp a -> veto) and OUT can map it onto any control. A low step sends
;; nothing. onset sends 1 when the source started a note during this step and
;; 0 when it did not, so it can gate another lane.
(def-process lane-listen
  :doc "Listen to another track: on a high step, send what the source track is playing (value: note in semitones from its root, vel, dur in this track's steps, onset 1 or 0, pan, rtrg or rate) on out and wire. Wire it into another lane's input, or map out to a control. trk picks the source per step (0 keeps source). The source's silent steps hold the last note it played; nothing is sent before it has played."
  :targets ((out :mappable)
            (wire :process-inlet))
  :in ((on :gate :default 1 :lane true)
       (trk :int 0 16 :default 0 :lane true)
       (source :track :default 0)
       (value :enum ("note" "vel" "dur" "onset" "pan" "rtrg" "rate") :default 0))
  ;; `heard` at the top level of the body, so the strip's NOW scope shows
  ;; what the lane last heard (a `set!` inside a nested `let` does not reach
  ;; the cell).
  :state ((heard 0))
  :run (do
         (set! heard
           (if (> (in :on) 0.5)
             (read (track (if (> (in :trk) 0.5) (- (floor (+ (in :trk) 0.5)) 1) (in :source))
                          (let ((which (floor (+ (in :value) 0.5))))
                            (if (= which 0) :note
                              (if (= which 1) :velocity
                                (if (= which 2) :duration
                                  (if (= which 3) :onset
                                    (if (= which 4) :pan
                                      (if (= which 5) :retrig :retrig-rate)))))))
                          :output))
             nil))
         (if (= heard nil)
           nil
           (do
             (target-add! :out heard)
             (target-set! :wire heard)))))

(def-process lane-rand
  :doc "Random generator: on a high roll step, draw a new value between lo and hi and send it. Quiet steps send nothing, so a wired accumulator only moves on a roll; hold 1 keeps sending the last draw every fire (sample-and-hold)."
  :targets ((out :mappable)
            (wire :process-inlet))
  :in ((roll :gate :default 1 :lane true)
       (lo :float -128 128 :default 0)
       (hi :float -128 128 :default 12)
       (whole :int 0 1 :default 1)
       (hold :int 0 1 :default 0))
  :seed :per-cycle
  :state ((held 0))
  :run (do
         (if (> (in :roll) 0.5)
           (set! held
             (+ (min (in :lo) (in :hi))
                (* (rand) (- (max (in :lo) (in :hi)) (min (in :lo) (in :hi))))))
           nil)
         (if (and (> (in :roll) 0.5) (> (in :whole) 0.5))
           (set! held (floor (+ held 0.5)))
           nil)
         (if (or (> (in :roll) 0.5) (> (in :hold) 0.5))
           (do
             (target-add! :out held)
             (target-set! :wire held))
           nil)))

(def-process neural-transpose
  :doc "Adds amount to the trigger's transpose before it is emitted and propagated: turn the knob, or wire a generator (rand, count, acc) into amount. Works on tracks too."
  :target (step-param :transpose)
  :in ((amount :float -48 48 :default 0 :lane true))
  :run (target-add! (in :amount)))

(def-process neural-delay
  :doc "Graph nodes: adds amount (steps) to this fire's propagation delay, so what this neuron feeds arrives later or sooner. Turn the knob, or wire a generator in: acc with amount 1 makes each successive fire wait one step longer. No effect on a track."
  :target (step-param :delay)
  :in ((amount :float -16 16 :default 0 :lane true))
  :run (target-add! (in :amount)))

(def-process neural-reset
  :doc "Graph nodes: the neuron's reset, both ways. fired sends 1 on this node's first fire after a reset (the bar reset, or one triggered here): wire it into acc reset, count reset, ... A high trigger (knob, or wired from cmp / veto logic) resets the graph after this fire commits: group all, or one neural group only."
  :targets ((fired :process-inlet))
  :in ((trigger :gate :default 0 :lane true)
       (group :enum ("all" "A" "B" "C" "D") :default 0))
  :run (do
         (if (reset-fired?) (target-set! :fired 1) nil)
         (if (> (in :trigger) 0.5) (graph-reset! (in :group)) nil)))

(def-process neural-scale
  :doc "Snap the trigger's transpose to a scale (nearest pitch class, octave kept). Pick the scale and root; gate is a knob, or wire cmp/veto-style logic into it to switch the snap on by condition. Runs on whatever earlier slots wrote, so rand -> transpose -> scale gives an evolving melody inside a scale, and harmony -> scale keeps a follower inside its own scale. Works on tracks too."
  :target (step-param :transpose)
  :in ((gate :gate :default 1 :lane true)
       (scale :enum ("major" "minor" "harm minor" "mel minor" "dorian" "phrygian" "lydian" "mixolydian" "locrian" "maj pent" "min pent" "blues" "whole tone" "chromatic") :default 0)
       (root :enum ("C" "C#" "D" "D#" "E" "F" "F#" "G" "G#" "A" "A#" "B") :default 0))
  :run (if (> (in :gate) 0.5)
         (target-add!
           (pitch-class-nearest-delta
             (scale-pitch-classes (in :scale) (in :root))
             (current-note)))
         nil))

(def-process lane-count
  :doc "Counter generator: each nonzero step advances the count by step and wraps from hi back to lo, then sends it. Zero steps send nothing, so a wired accumulator only moves when the count does; hold 1 sends the count every fire."
  :targets ((out :mappable)
            (wire :process-inlet))
  :in ((step :float -24 24 :default 0 :lane true)
       (lo :float -128 128 :default 0)
       (hi :float -128 128 :default 8)
       (hold :int 0 1 :default 0))
  :state ((count 0))
  :run (do
         (set! count (+ count (in :step)))
         (if (> count (in :hi)) (set! count (in :lo)) nil)
         (if (< count (in :lo)) (set! count (in :hi)) nil)
         (if (or (> (in :step) 0) (< (in :step) 0) (> (in :hold) 0.5))
           (do
             (target-add! :out count)
             (target-set! :wire count))
           nil)))

(def-process lane-cmp
  :doc "Comparator: sends 1 when the input satisfies op against value, else 0. The input is the painted lane, or whatever another lane wires in (the wire replaces the painted value on the fires it sends). hold 1 keeps comparing the last wired input on fires that bring none, instead of the lane."
  :targets ((out :mappable)
            (wire :process-inlet))
  :in ((a :float -128 128 :default 0 :lane true)
       (op :enum ("<" ">" ">=" "<=" "==" "!=") :default 1)
       (value :float -128 128 :default 0)
       (hold :int 0 1 :default 0))
  ;; `hit` first so the strip's scope draws the 1/0 output; `last` is the
  ;; most recent wired input, for hold. `in?` tells a quiet fire from an
  ;; input of 0: inlet writes are per fire. == / != use a small tolerance
  ;; since inputs are floats.
  :state ((hit 0) (last 0))
  :run (do
         (if (in? :a) (set! last (in :a)) nil)
         (set! hit
           (let ((op (in :op))
                 (d (- (if (and (> (in :hold) 0.5) (not (in? :a))) last (in :a))
                       (in :value))))
             (let ((near (and (< d 0.0001) (> d -0.0001))))
               (if (or (and (= op 0) (< d 0))
                       (and (= op 1) (> d 0))
                       (and (= op 2) (or (> d 0) near))
                       (and (= op 3) (or (< d 0) near))
                       (and (= op 4) near)
                       (and (= op 5) (not near)))
                 1
                 0))))
         (target-add! :out hit)
         (target-set! :wire hit)))

(def-process lane-veto
  :doc "Veto lane: a high step, painted or wired from a comparator, silences the step's note. Later lanes still run and advance."
  :in ((gate :gate :default 0 :lane true))
  :run (if (> (in :gate) 0.5)
         (veto!)
         nil))

(def-process lane-roll
  :doc "Roll lane: a high step, painted or wired from a comparator, rolls the whole project from that step for the step's duration, looping a window at rate. A roll already running is never restarted, so the re-fired step inside the loop cannot chain it."
  :in ((gate :gate :default 0 :lane true)
       (rate :enum ("1/4" "1/4T" "1/8" "1/8T" "1/16" "1/16T" "1/32" "1/32T") :default 4))
  :run (if (> (in :gate) 0.5)
         (roll! (in :rate))
         nil))

;; Pattern length: the own-track `length!` the default-lanes spec deferred.
;; Pull, never push: a lane only ever sets the length of the track it runs
;; on. The change is scheduler-side and lands at the end of the current
;; cycle, so a pattern always finishes before it changes; under the Prh
;; timebase a cycle is exactly one bar, which turns `rand -> length` into a
;; bar-by-bar polyrhythm generator. The authored length (the *track* steps
;; picker) is never written; Stop or a pattern switch restores it.
(def-process lane-length
  :doc "Length lane: a nonzero step sets this track's pattern length to that many steps from the end of the current cycle; 0 leaves it alone. Wire rand or count into steps for algorithmic lengths. Under the Prh timebase every cycle is one bar, so each bar plays its own subdivision. The authored length is untouched: Stop or a pattern switch restores it."
  :in ((steps :int 0 64 :default 0 :lane true))
  :state ((len 0))
  :run (if (>= (in :steps) 1)
         (do
           (set! len (floor (+ (in :steps) 0.5)))
           (length! len))
         nil))

;; Harmony by track: listens to a source track like grab/xpose do and reads
;; what it is playing, same tick: the chord it is sounding (or its single
;; note) and the key of what it sounded over the last four bars.
;;
;; Amount is strictness, not distance. Every pitch class is scored against
;; the chord on a ladder (runtime/harmony.rs): chord tones 1.0, key tones
;; ~0.6-0.75, color tones ~0.3-0.45, clashes (a semitone above a chord tone,
;; the tritone on the root) below 0.2. A follower note that scores at least
;; amount plays as authored; one that does not snaps to the nearest pitch
;; class that does. So 1 allows only chord tones, ~0.5 lets the follower
;; play its own melody as long as it stays in key, ~0.3 admits chromatic
;; color and only corrects clashes, and 0 leaves everything alone. No amount
;; ever produces a fractional transpose. Grace is a dead zone in semitones:
;; a snap that small is skipped. A chord stays in effect through the source's
;; silent steps until its next note, so a chord track with rests between
;; changes harmonizes every follower step. Before the source has played
;; anything the read is nil and the step plays untouched. Both tracks'
;; pitches are taken relative to their own roots, as with grab.
(def-process lane-harmony
  :doc "Harmony lane: hold this step's note to the chord and key of what the source track is playing, same tick: the chord it is sounding and the key of what it sounded over the last four bars, after its lanes and MIDI FX, whatever drives it. The source's silent steps hold the last chord it played. trk picks the source per step (0 keeps source). Amount is strictness: 1 chord tones only, ~0.5 anything in key, ~0.3 anything but clashes, 0 free. A note that fails snaps to the nearest pitch class that passes. Grace is a dead zone in semitones. On a graph node patch a negative source -(k+1) follows neuron k instead: its last note is the chord, its recent notes the key."
  :target (step-param :transpose)
  :in ((amount :float 0 1 :default 1 :lane true)
       (trk :int 0 16 :default 0 :lane true)
       (source :track :default 0)
       (grace :int 0 3 :default 0))
;; The last fire's decision, for the card's snap meter (scope history per
  ;; cell): the move, the pitch classes either side of it, the chord and key
  ;; it was judged against (bit masks) and their tier scores. source-kind:
  ;; 0 no source yet, 2 played output, 3 neuron (1, the source's stored
  ;; pattern, is no longer read). `analysis` parks the whole map between the
  ;; writes and `src` the source this fire follows: state writes stay at the
  ;; top level of the body (a `set!` inside a nested `let` does not reach the
  ;; cell).
  :state ((snap 0) (in-pc 0) (out-pc 0) (root 0) (chord-mask 0) (key-mask 0)
          (in-score 1) (out-score 1) (source-kind 0) (analysis nil) (src 0))
  :run (do
         (set! src (if (> (in :trk) 0.5) (- (floor (+ (in :trk) 0.5)) 1) (in :source)))
         (set! source-kind
           (if (< src 0)
             3
             (if (= (read (track src :chord :output)) nil) 0 2)))
         (set! analysis
           (if (= source-kind 0)
             nil
             (harmonic-analysis
               (if (= source-kind 3)
                 (read (neuron (- -1 src) :chord))
                 (read (track src :chord :output)))
               (if (= source-kind 3)
                 (read (neuron (- -1 src) :key))
                 (read (track src :key :output)))
               (current-note)
               (in :amount)
               (in :grace))))
         (if (= analysis nil) (set! source-kind 0) nil)
         (set! snap (if (= analysis nil) 0 (get analysis :delta)))
         (if (= analysis nil)
           nil
           (do
             (set! in-pc (get analysis :in-pc))
             (set! out-pc (get analysis :out-pc))
             (set! root (get analysis :root))
             (set! chord-mask (get analysis :chord-mask))
             (set! key-mask (get analysis :key-mask))
             (set! in-score (get analysis :in-score))
             (set! out-score (get analysis :out-score))))
         (if (= analysis nil) nil (target-add! (get analysis :delta)))))

(def-process expr
  :doc "Expression card: type a Lisp body with the card's edit button. Free names in the body become inlets (knobs, or wire targets); the body's value goes out on wire and can be mapped like acc. nil sends nothing. An empty card passes nothing."
  :targets ((out :mappable)
            (wire :process-inlet))
  :run nil)
