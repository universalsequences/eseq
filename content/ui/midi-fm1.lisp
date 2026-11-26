;; M-VAVE FM-1 running the eseq controller firmware (its USB name is
;; "FM-1 eseq"). Hardware assignments and policy live here, not in the MIDI
;; driver. The firmware's side of the protocol: firmware/ctl/ctl.c and
;; ctl_app.c of the eseq-ctl branch of the Felucca fork. docs/midi-fm1.md
;; has the table of controls.
;;
;; The device is on one track at a time, the current track: the armed one.
;; Turning SELECT walks the track list (a drum rack is one row) and arms the
;; row it lands on, disarming everything else, and selects it; a track armed
;; from the computer becomes the current track too. The keys play it, SEQ
;; edits its steps, EDIT held clears its pattern.
;;
;; From the device, MIDI channel 1 (zero-based 0): the keys as notes (not
;; mapped here: they play the armed instrument), buttons as CC 102..113,
;; encoders as relative CC 20..26, the MASTER pot as CC 7. EDIT sends CC 106
;; = 127 only once held for a second. SEQ switches the device between
;; keyboard mode and SEQ mode and says which with CC 111 (127 / 0). In SEQ
;; mode the 16 white keys are the steps of one page of the current track and
;; arrive on channel 2 (zero-based 1) as notes 0..15 (down and up: a step
;; held), ALGORITHM turns the page (CC 25 on channel 2) and KNOB 1..4 set the
;; held steps' transpose, velocity, duration and ratchet, or print them while
;; recording (CC 20..23 on channel 2; 0 when let go). GLO (CC 107) and EDIT
;; (CC 114) are layers over the knobs, one at a time, over either keys mode:
;; GLO's KNOB 1..4 are the metronome, record quantize, scene transpose and
;; tempo (channel 3, zero-based 2), EDIT's the pattern's length, timebase,
;; swing and the tempo (channel 4, zero-based 3).
;;
;; To the device, SysEx F0 7D 45 cmd .. F7: 01 page pages s0..s15 (the page
;; shown; 0 pages: nothing to show, a drum rack), 02 step (the playhead
;; within it, 7F none), 03 line text (the left pane: 0 the current track's
;; name, 1 under it, 2..5 four lines, the knobs' values in SEQ and GLO mode),
;; 04 flags bpm-hi bpm-lo bar-hi bar-lo beat (flags: 1 playing, 2 recording,
;; 8 the metronome on; PLAY and REC light with them), 06 row flags name (a
;; row of the track list; flags: 0..3 its depth, 4 current, 8 armed, 16 a
;; group's header, 32 a drum rack), 07 rows total first (how many rows are
;; shown, of how many, from which), 08 param levels (the graph of a step
;; value being set or printed across the page; 08 7F over). The device keeps
;; no state of its own: a
;; step's or a button's LED changes when eseq says so.
(module eseq.midi-fm1)
(import eseq.midi :as midi)
(import eseq.mixer :as mixer)
(import eseq.transport :as seq-transport)
(import eseq.view-kit :refer (find index-of))
(import eseq.kinds :refer (selection tracks ordered-tracks groups settings project transport
                           timebase-options record-quantize-options))

(export install device-name seq-mode page glo-mode edit-mode open-rack last-pad held-steps graph-param
        print-values track-rows current-row ratchet-hits duration-ladder)

(def page-size 16)
(def macro-step 0.02)
(def list-size 11)
(def name-chars 40)
(def row-chars 18)

;; The output (and input) name feedback goes to; `install` sets it.
(defstate device-name "FM-1 eseq")
;; The device is in SEQ mode (its CC 111), and the page it shows.
(defstate seq-mode false)
(defstate page 0)
;; The knobs' layer: GLO mode (CC 107) or EDIT mode (CC 114), over either
;; keys mode; the device keeps them apart.
(defstate glo-mode false)
(defstate edit-mode false)
;; SEQ mode's step keys held: (step was-on turned) each, step in the pattern.
(defstate held-steps (list))
;; The step param the device graphs (0 transpose, 1 velocity, 2 duration,
;; 3 ratchet) while a knob sets it on held steps or prints it, else nil.
(defstate graph-param nil)
(defstate graph-printing false)
;; What the knobs print: transpose, velocity, duration, ratchet hits.
(defstate print-values (list 0 0.8 1 1))
;; The knobs printing now (0..3), until let go.
(defstate print-live (list))
;; The drum rack opened with SEL (its gid), listed as its pads, or nil.
(defstate open-rack nil)
;; The pad last played on the armed rack, (gid track-index), or nil: where
;; SEL opens that rack.
(defstate last-pad nil)

(def connected? ()
  (not (empty? (filter |d| (and d.connected (= d.name device-name))
                 settings.midi-devices))))

(def send (bytes)
  (host-command "midi-send"
    (dict :device device-name :bytes (append (list 240 125 69) bytes (list 247)))))

(def clip (s n) (if (> (len s) n) (substring s 0 n) s))

;; ── The track list ──
;;
;; Rows in display order: a track (:track), a drum rack (:rack, one row for
;; its pads) and a plain group's header (:group, above its members, which sit
;; one deeper; a rack drawn inside a group sits one deeper too).

(def track-row (t depth)
  (dict :kind :track :item t :index t.index :name t.name :depth depth :armed t.armed))

(def group-row (g)
  (dict :kind :group :item g :gid g.gid :name g.name :depth 0 :armed false))

(def rack-row (g depth)
  (dict :kind :rack :item g :gid g.gid :name g.name :depth depth :armed g.armed))

(def listed-group? (rows gid)
  (not (= (find |r| (= (get r :gid) gid) rows) nil)))

(def add-rack (rows g)
  (if (listed-group? rows g.gid)
    rows
    (let ((parent g.parent)
          (with-header (if (and parent (not (listed-group? rows parent.gid)))
                         (append rows (list (group-row parent)))
                         rows)))
      (append with-header (list (rack-row g (if parent 1 0)))))))

(def add-track (rows t)
  (let ((g t.group))
    (cond
      ((= g nil) (append rows (list (track-row t 0))))
      (g.rack (add-rack rows g))
      (else (append (if (listed-group? rows g.gid) rows (append rows (list (group-row g))))
                    (list (track-row t 1)))))))

(def top-rows ()
  (reduce add-track (list) (ordered-tracks)))

;; A rack opened with SEL lists its own row first (all of its pads: the
;; rack armed), then a row per pad, one deeper.
(def open-rows (g)
  (append (list (dict :kind :rack :item g :gid g.gid :name (str "< " g.name) :depth 0 :armed g.armed))
          (map |t| (track-row t 1) g.tracks)))

(def group-of (gid)
  (find |g| (= g.gid gid) (groups)))

;; The row a track is listed under: its rack's for a pad (its own when the
;; rack is open), else its own.
(def listed-key (t)
  (if (and t.group t.group.rack (not (= t.group.gid open-rack)))
    (list :rack t.group.gid)
    (list :track t.index)))

(def armed-rack ()
  (find |g| (and g.rack g.armed) (groups)))

;; What the device is on: the armed rack when the selected track is one of
;; its pads, the selected track when it is armed, the armed rack, the first
;; armed track, else the selected track (unarmed). A (kind id) pair, or nil.
(def current-key ()
  (let ((sel selection.track)
        (rack (armed-rack))
        (armed (find |t| t.armed (ordered-tracks))))
    (cond
      ((and rack sel sel.group (= sel.group.gid rack.gid)) (list :rack rack.gid))
      ((and sel sel.armed) (listed-key sel))
      (rack (list :rack rack.gid))
      (armed (listed-key armed))
      (sel (listed-key sel))
      (else nil))))

;; The open rack while the device is on it or one of its pads, else nil
;; (something armed elsewhere leaves it): its group.
(def shown-rack ()
  (let ((key (current-key)))
    (cond
      ((or (= open-rack nil) (= key nil)) nil)
      ((= (first key) :rack) (if (= (nth key 1) open-rack) (group-of open-rack) nil))
      (else (let ((t (find |t| (= t.index (nth key 1)) (tracks))))
              (if (and t t.group (= t.group.gid open-rack)) t.group nil))))))

;; The rows shown: the open rack's, else the whole list.
(def track-rows ()
  (let ((g (shown-rack)))
    (if g (open-rows g) (top-rows))))

(def row-is? (r key)
  (and (not (= key nil))
       (= (get r :kind) (first key))
       (= (get r (if (= (first key) :track) :index :gid)) (nth key 1))))

;; The current row's place in rows, or nil.
(def current-at (rows)
  (let ((key (current-key)))
    (find |i| (row-is? (nth rows i) key) (range 0 (len rows)))))

(def current-row ()
  (let ((rows (track-rows))
        (at (current-at rows)))
    (if (= at nil) nil (nth rows at))))

;; The current track when it is a track (SEQ mode, the macros), nil on a rack.
(def current-track ()
  (let ((r (current-row)))
    (if (and r (= (get r :kind) :track)) (get r :item) nil)))

(def row-flags (r current)
  (+ (min 3 (get r :depth))
     (if current 4 0)
     (if (get r :armed) 8 0)
     (if (= (get r :kind) :group) 16 0)
     (if (= (get r :kind) :rack) 32 0)))

;; A window of list-size rows around the current one.
(def send-rows ()
  (let ((rows (track-rows))
        (total (len rows))
        (at (current-at rows))
        (shown (min list-size total))
        (start (clamp (- (if (= at nil) 0 at) (floor (/ list-size 2))) 0 (max 0 (- total list-size)))))
    (send (list 7 shown (min total 127) (min start 127)))
    (for-each
      (lambda (i)
        (let ((r (nth rows (+ start i))))
          (send (list 6 i (row-flags r (= (+ start i) at)) (clip (get r :name) row-chars)))))
      (range 0 shown))))

;; The device lands on row r: it alone is armed, and selected (a rack: its
;; first pad, which keeps the rack current).
(def focus! (r)
  (let ((kind (get r :kind))
        (item (get r :item)))
    (for-each (lambda (g)
                (when (and g.rack g.armed (not (and (= kind :rack) (= g.gid item.gid))))
                  (set! g.armed false)))
      (groups))
    (for-each (lambda (t)
                (when (and t.armed (not (and (= kind :track) (= t.index item.index))))
                  (set! t.armed false)))
      (tracks))
    (when (not item.armed) (set! item.armed true))
    (if (= kind :rack)
      (let ((pad (first item.tracks)))
        (when pad (set! selection.track pad)))
      (set! selection.track item))))

(def select-relative (delta)
  (when (= (shown-rack) nil) (set! open-rack nil))
  (let ((rows (filter |r| (not (= (get r :kind) :group)) (track-rows)))
        (at (current-at rows)))
    (when (> (len rows) 0)
      (focus! (nth rows (clamp (+ (if (= at nil) (if (> delta 0) -1 0) at) delta) 0 (- (len rows) 1)))))))

;; SEL on a drum rack opens it on the pad last played (else its first): the
;; pad alone is armed, the rack not. SEL or HOME in it closes it, back on the
;; rack's row with the rack armed again, and remembers the pad it was on.
(def open-rack! (g)
  (let ((remembered (if (and last-pad (= (first last-pad) g.gid))
                      (find |t| (= t.index (nth last-pad 1)) g.tracks)
                      nil))
        (pad (if remembered remembered (first g.tracks))))
    (set! open-rack g.gid)
    (when pad (focus! (track-row pad 1)))))

(def close-rack! ()
  (let ((g (shown-rack))
        (t (current-track)))
    (when g
      (when t (set! last-pad (list g.gid t.index)))
      (set! open-rack nil)
      (focus! (rack-row g 0)))))

(def toggle-rack ()
  (let ((r (current-row)))
    (cond
      ((shown-rack) (close-rack!))
      ((and r (= (get r :kind) :rack)) (open-rack! (get r :item)))
      (else nil))))

(def go-home ()
  (when (shown-rack) (close-rack!)))

;; A note played on the armed rack (any input; on the device only its keys,
;; channel 1) remembers its pad. A pad note is the MIDI note less 60.
(def remember-pad (msg)
  (let ((rack (if (and (= (get msg :kind) :note-on) (> (get msg :velocity) 0)
                       (or (= (get msg :channel) 0) (not (= (get msg :device-name) device-name))))
                (armed-rack)
                nil))
        (p (if rack
             (find |p| (and (= p.variant 0) (= p.note (- (get msg :note) 60))) rack.pads)
             nil)))
    (when (and p p.track)
      (when (not (and last-pad (= (first last-pad) rack.gid) (= (nth last-pad 1) p.track.index)))
        (set! last-pad (list rack.gid p.track.index))))))

(add-hook "midi-message-hook" "midi-fm1-last-pad" remember-pad)

;; EDIT held: the current pattern cleared (a rack: each pad's).
(def clear-track! (t)
  (host-command "menu-pattern-transform" (dict :operation "clear" :track t.index)))

(def clear-current ()
  (let ((r (current-row)))
    (when r
      (let ((item (get r :item)))
        (if (= (get r :kind) :rack)
          (for-each clear-track! item.tracks)
          (clear-track! item))))))

;; ── The current track's steps, a page at a time ──

(def page-count (t)
  (max 1 (floor (/ (+ t.num-steps (- page-size 1)) page-size))))

;; The page shown: the one asked for, within the track's pages.
(def shown-page (t)
  (min page (- (page-count t) 1)))

(def step-level (t index)
  (let ((s (if (< index t.num-steps) (nth t.steps index) nil)))
    (if (and s s.active) 1 0)))

(def send-page ()
  (let ((t (current-track)))
    (if t
      (let ((p (shown-page t)))
        (send (append (list 1 p (page-count t))
                (map |i| (step-level t (+ (* p page-size) i)) (range 0 page-size)))))
      (send (append (list 1 0 0) (map |i| 0 (range 0 page-size)))))))

(def send-playhead ()
  (let ((t (current-track)))
    (if t
      (let ((first-step (* (shown-page t) page-size))
            (at (- t.playhead first-step)))
        (send (list 2 (if (and (>= at 0) (< at page-size)) at 127))))
      (send (list 2 127)))))

;; ── The left pane ──

(def scene-transpose () eseq.transport/scene-transpose)

(def signed (n) (if (> n 0) (str "+" n) (str n)))

(def armed-count ()
  (+ (len (filter |t| t.armed (tracks)))
     (len (filter |g| (and g.rack g.armed) (groups)))))

(def status-kind (r)
  (let ((item (get r :item)))
    (cond ((= (get r :kind) :rack) "drum rack")
          ((and item.group item.group.rack) (str "pad of " item.group.name))
          (else "track"))))

;; Under the name: what it is, whether it is armed, and how many more are.
(def status-text (r)
  (let ((others (- (armed-count) (if (get r :armed) 1 0))))
    (str (status-kind r)
         (if (get r :armed) "  armed" "  not armed")
         (if (> others 0) (str "  +" others) ""))))

;; The four lines: the knobs' values in SEQ and GLO mode, the project otherwise.
(def detail-lines (r)
  (let ((t (current-track)))
    (cond
      (glo-mode (list (str "1 MET  " (if transport.metronome "on" "off"))
                      (str "2 QUANT  " transport.record-quantize)
                      (str "3 XPOSE  " (signed (scene-transpose)))
                      (str "4 BPM  " transport.bpm)))
      ((and edit-mode t) (list (str "1 LEN  " t.num-steps)
                               (str "2 TB  " t.timebase)
                               (str "3 SWING  " (round t.swing))
                               (str "4 BPM  " transport.bpm)))
      (edit-mode (list "a drum rack:" "SEL opens it" "to edit a pad" ""))
      ((and seq-mode t (not (empty? held-steps)))
       (param-lines (step-values t (first (first held-steps)))))
      ((and seq-mode t) (list "hold a step," "turn a knob:" "1 XPOSE 2 VEL" "3 DUR 4 RATCHET"))
      (seq-mode (list "a drum rack:" "SEL opens it" "to pick a pad" ""))
      (else (list (if (= project.name "") "untitled" project.name) "" "" "")))))

(def send-text ()
  (let ((r (current-row))
        (t (current-track)))
    (send (list 3 0 (if r (clip (get r :name) name-chars) "no track")))
    (send (list 3 1 (cond
                      ((and t (not (= graph-param nil))) (graph-status t))
                      (r (status-text r))
                      (else ""))))
    (for-each (lambda (i) (send (list 3 (+ 2 i) (nth (detail-lines r) i)))) (range 0 4))))

;; The transport: flags, the tempo and bar.beat (the position counts 16
;; steps to a bar, 4 to a beat).
(def send-state ()
  (let ((bpm (clamp transport.bpm 0 16383))
        (position (max 0 transport.position))
        (bar (clamp (+ 1 (floor (/ position 16))) 1 16383))
        (beat (+ 1 (floor (/ (mod position 16) 4)))))
    (send (list 4 (+ (if transport.playing 1 0)
                     (if transport.recording 2 0)
                     (if transport.metronome 8 0))
            (floor (/ bpm 128)) (mod bpm 128)
            (floor (/ bar 128)) (mod bar 128)
            beat))))

;; Each reruns when what it read changes: the device's presence, the tracks,
;; the arming, the selection, the page, a step, the playhead. Nothing is sent
;; to a device that is not there, and the steps only while it shows them.
(observe (when (connected?) (send-rows)))
(observe (when (connected?) (send-text)))
(observe (when (connected?) (send-state)))
(observe (when (and (connected?) seq-mode) (send-page)))
(observe (when (and (connected?) seq-mode) (send-playhead)))
(observe (when (connected?) (send-graph)))

;; ── Step values: held steps and the print ──
;;
;; KNOB 1..4 in SEQ mode set transpose, velocity, duration and the ratchet
;; (retrig and rate together: n hits evenly across the step) on the steps
;; held, or print them while playing and recording, as the sequencer's
;; footer pickers do. The device graphs the value across the page (08).

(def param-names (list "XPOSE" "VEL" "DUR" "RATCHET"))
(def duration-ladder (list 0.125 0.25 0.375 0.5 0.75 1 1.5 2 3 4 6 8 12 16 24 32))
(def ratchet-ladder (list 1 2 3 4 6 8 12 16 24 32))

;; One step's length in beats on a timebase label (data.rs Timebase).
(def step-beats (t)
  (match t.timebase
    "1" 4 "2" 2 "4" 1 "8" 0.5 "16" 0.25 "32" 0.125 "64" 0.0625
    "2T" (/ 4 3) "4T" (/ 2 3) "8T" (/ 1 3) "16T" (/ 1 6) "32T" (/ 1 12) "64T" (/ 1 24)
    _ (/ 4 (max 1 t.num-steps))))

(def distance (a b) (if (> a b) (- a b) (- b a)))

;; The ladder's place nearest x.
(def nearest (ladder x)
  (reduce |best i| (if (< (distance (nth ladder i) x) (distance (nth ladder best) x)) i best)
    0 (range 0 (len ladder))))

(def ladder-step (ladder x delta)
  (nth ladder (clamp (+ (nearest ladder x) delta) 0 (- (len ladder) 1))))

;; The hits a step's retrig and rate make: 1 without a retrig, else the
;; repeats + 1 (a roll to the next trig counts as the ladder's top).
(def ratchet-hits (retrig)
  (cond ((<= retrig 0) 1) ((>= retrig 127) 32) (else (+ retrig 1))))

;; A step's four values, as the knobs show them.
(def step-values (t index)
  (let ((s (nth t.steps index)))
    (list s.transpose s.velocity s.duration (ratchet-hits s.retrig))))

(def value-text (k v)
  (match k
    0 (signed (round v))
    1 (str (round (* v 127)))
    2 (str v)
    _ (if (<= v 1) "off" (str v "x"))))

(def param-lines (vals)
  (map |k| (str (+ k 1) " " (nth param-names k) "  " (value-text k (nth vals k))) (range 0 4)))

;; Line 1 while a knob sets steps: which, and the value.
(def graph-status (t)
  (let ((k graph-param))
    (if graph-printing
      (str "PRINT  " (nth param-names k) " " (value-text k (nth print-values k)))
      (let ((h (first held-steps)))
        (if h
          (str "STEP " (+ (first h) 1) "  " (nth param-names k) " "
               (value-text k (nth (step-values t (first h)) k)))
          "")))))

;; 0..126 for the graph (transpose: 63 none), 127 a step without a trig.
(def graph-level (t k index)
  (let ((s (if (< index t.num-steps) (nth t.steps index) nil)))
    (if (or (= s nil) (not s.active))
      127
      (match k
        0 (clamp (round (+ 63 (/ (* s.transpose 63) 48))) 0 126)
        1 (clamp (round (* s.velocity 126)) 0 126)
        2 (round (/ (* (nearest duration-ladder s.duration) 126) (- (len duration-ladder) 1)))
        _ (round (/ (* (nearest ratchet-ladder (ratchet-hits s.retrig)) 126) (- (len ratchet-ladder) 1)))))))

(def send-graph ()
  (let ((t (current-track))
        (k graph-param))
    (if (and t (not (= k nil)) seq-mode)
      (let ((first-step (* (shown-page t) page-size)))
        (send (append (list 8 k) (map |i| (graph-level t k (+ first-step i)) (range 0 page-size)))))
      (when seq-mode (send (list 8 127))))))

;; Set param k of step `index` from its value: step `delta` on its scale.
(def set-step-value (t index k delta)
  (let ((s (nth t.steps index)))
    (match k
      0 (seq-set-track-step-param t.index index :transpose (clamp (+ (round s.transpose) delta) -48 48))
      1 (seq-set-track-step-param t.index index :velocity (clamp (+ s.velocity (* delta 0.02)) 0 1))
      2 (seq-set-track-step-param t.index index :duration (ladder-step duration-ladder s.duration delta))
      _ (let ((hits (ladder-step ratchet-ladder (ratchet-hits s.retrig) delta)))
          (seq-set-track-step-param t.index index :retrig (- hits 1))
          (seq-set-track-step-param t.index index :retrig-rate
            (clamp (/ hits (step-beats t)) 1 1024))))))

(def print-keywords (k)
  (match k 0 (list :transpose) 1 (list :velocity) 2 (list :duration) _ (list :retrig :retrig-rate)))

;; Print param k: the latch's value stepped by delta (from the step under
;; the playhead when the knob starts), on the triggered steps as they pass.
(def print-value (t k delta)
  (let ((at (clamp t.playhead 0 (max 0 (- t.num-steps 1))))
        (from (if (>= (index-of print-live k) 0) (nth print-values k)
                  (if (< at t.num-steps) (nth (step-values t at) k) (nth print-values k))))
        (v (match k
             0 (clamp (+ (round from) delta) -48 48)
             1 (clamp (+ from (* delta 0.02)) 0 1)
             ;; The footer's print range for duration.
             2 (clamp (ladder-step duration-ladder from delta) 0.125 2)
             _ (ladder-step ratchet-ladder from delta))))
    (set! print-values (map |i| (if (= i k) v (nth print-values i)) (range 0 4)))
    (when (< (index-of print-live k) 0) (set! print-live (append print-live (list k))))
    (if (= k 3)
      (do (seq-print-step-param at :retrig (- v 1))
          (seq-print-step-param at :retrig-rate (clamp (/ v (step-beats t)) 1 1024)))
      (seq-print-step-param at (first (print-keywords k)) v))))

(def release-print (k)
  (when (>= (index-of print-live k) 0)
    (for-each |kw| (seq-print-step-param-release kw) (print-keywords k))
    (set! print-live (filter |i| (not (= i k)) print-live))
    (when (and graph-printing (empty? print-live))
      (set! graph-param nil)
      (set! graph-printing false))))

(def release-all ()
  (for-each release-print print-live)
  (set! held-steps (list))
  (set! graph-param nil)
  (set! graph-printing false))

;; A SEQ mode knob: a turn, or 0 when the device says it was let go.
(def seq-knob (k msg)
  (let ((raw (get msg :raw))
        (t (current-track)))
    (cond
      ((= raw 0) (release-print k))
      ((= t nil) nil)
      ((not (empty? held-steps))
       (let ((delta (delta-of msg)))
         (for-each |h| (set-step-value t (first h) k delta) held-steps)
         (set! held-steps (map |h| (list (first h) (nth h 1) true) held-steps))
         (set! graph-printing false)
         (set! graph-param k)))
      ((and transport.playing transport.recording)
       ;; Prints go to the selected track: select it when it was armed from
       ;; elsewhere.
       (when (not (and selection.track (= selection.track.index t.index)))
         (set! selection.track t))
       (print-value t k (delta-of msg))
       (set! graph-printing true)
       (set! graph-param k))
      (else nil))))

;; A step key: down turns an off step on at once; up turns an on step off,
;; unless a knob set it while held (a p-lock, not a toggle).
(def step-key (index msg)
  (let ((t (current-track))
        (on (= (get msg :kind) :note-on)))
    (when t
      (let ((step (+ (* (shown-page t) page-size) index)))
        (when (< step t.num-steps)
          (if on
            (let ((was-on (= (step-level t step) 1)))
              (when (not was-on) (seq-toggle-track-step t.index step))
              (set! held-steps (append (filter |h| (not (= (first h) step)) held-steps)
                                       (list (list step was-on false)))))
            (let ((h (find |h| (= (first h) step) held-steps)))
              (when h
                (when (and (nth h 1) (not (nth h 2))) (seq-toggle-track-step t.index step))
                (set! held-steps (filter |x| (not (= (first x) step)) held-steps))
                (when (and (empty? held-steps) (not graph-printing))
                  (set! graph-param nil))))))))))

;; ── From the device ──

(def pressed? (msg) (> (get msg :raw) 63))

;; The device asks again each time it changes mode (it may have been
;; restarted since): answer even when nothing here changed.
(def resend ()
  (send-rows)
  (send-text)
  (send-state)
  (when seq-mode (send-page) (send-playhead)))

(def set-mode (msg)
  (set! seq-mode (pressed? msg))
  (when (not seq-mode) (release-all))
  (resend))

(def set-glo-mode (msg)
  (set! glo-mode (pressed? msg))
  (when glo-mode (set! edit-mode false))
  (resend))

(def set-edit-mode (msg)
  (set! edit-mode (pressed? msg))
  (when edit-mode (set! glo-mode false))
  (resend))

(def turn-page (delta)
  (let ((t (current-track)))
    (when t
      (set! page (clamp (+ (shown-page t) delta) 0 (- (page-count t) 1))))))

;; EDIT mode's KNOB 1..4, the current track's pattern: its length in steps,
;; its timebase (through timebase-options), its swing, and the tempo.
(def nudge-length (delta)
  (let ((t (current-track)))
    (when t
      ;; The length is set on the selected track: select it first when it
      ;; was armed from elsewhere.
      (when (not (and selection.track (= selection.track.index t.index)))
        (set! selection.track t))
      (seq-set-track-param :num-steps (clamp (+ t.num-steps delta) 1 256)))))

(def step-option (options current delta)
  (let ((at (index-of options current)))
    (nth options (clamp (+ (if (< at 0) 0 at) delta) 0 (- (len options) 1)))))

(def nudge-timebase (delta)
  (let ((t (current-track)))
    (when (and t (>= (index-of timebase-options t.timebase) 0))
      (set! t.timebase (step-option timebase-options t.timebase delta)))))

(def nudge-swing (delta)
  (let ((t (current-track)))
    (when t (set! t.swing (clamp (+ t.swing delta) 50 75)))))

(def nudge-bpm (delta)
  (set! transport.bpm (clamp (+ transport.bpm delta) 20 300)))

;; GLO mode's KNOB 1..3: the metronome (clockwise on, back off), the record
;; quantize, the scene transpose (KNOB 4 is the tempo, as in SEQ mode).
(def turn-metronome (delta)
  (set! transport.metronome (> delta 0)))

(def nudge-record-quantize (delta)
  (set! transport.record-quantize
    (step-option record-quantize-options transport.record-quantize delta)))

(def nudge-scene-transpose (delta)
  (__defscene-set "eseq.transport/scene-transpose" (clamp (+ (scene-transpose) delta) -48 48)))

;; Keyboard mode's KNOB 1..4: the first four macros of the current track's
;; Instrument Rack (nothing on a track without one, nor on a drum rack).
(def nudge-macro (index delta)
  (let ((t (current-track))
        (current (if t (seq-rack-macro-value t.index index) nil)))
    (when (not (= current nil))
      (midi/set-rack-macro-value t.index index
        (clamp (+ current (* delta macro-step)) 0.0 1.0)))))

(def master-volume (value)
  (let ((b (mixer/main-bus)))
    (when b (set! b.volume value))))

;; A relative CC: two's complement, 1..63 clockwise, 127..65 back.
(def delta-of (msg)
  (let ((raw (get msg :raw)))
    (if (< raw 64) raw (- raw 128))))

(def source (device channel source)
  (midi/on-device device (midi/on-channel channel source)))

(def knob (device channel controller action)
  (midi/midi-map (source device channel (midi/cc controller))
    (lambda (value msg) (action (delta-of msg)))))

;; Re-evaluation replaces the same sources. A different endpoint name can be
;; installed from init.lisp without changing this factory module.
(def install (device)
  (set! device-name device)
  (for-each (lambda (index) (knob device 0 (+ 20 index) |d| (nudge-macro index d)))
    (range 0 4))
  (knob device 0 24 select-relative)
  (knob device 0 26 seq-transport/seq-switch-relative)
  (midi/midi-map (source device 0 (midi/cc 7))
    (lambda (value msg) (master-volume value)))
  (midi/midi-map (source device 0 (midi/cc 111))
    (lambda (value msg) (set-mode msg)))
  (midi/midi-map (source device 0 (midi/cc 107))
    (lambda (value msg) (set-glo-mode msg)))
  (midi/midi-map (source device 0 (midi/cc 114))
    (lambda (value msg) (set-edit-mode msg)))
  (midi/midi-map (source device 0 (midi/cc 103))
    (lambda (value msg) (when (pressed? msg) (toggle-rack))))
  (midi/midi-map (source device 0 (midi/cc 108))
    (lambda (value msg) (when (pressed? msg) (go-home))))
  (midi/midi-map (source device 0 (midi/cc 106))
    (lambda (value msg) (when (pressed? msg) (clear-current))))
  (midi/midi-map (source device 0 (midi/cc 112))
    (lambda (value msg) (when (pressed? msg) (seq-toggle-play))))
  (midi/midi-map (source device 0 (midi/cc 113))
    (lambda (value msg) (when (pressed? msg) (seq-toggle-record))))
  ;; GLO mode.
  (knob device 2 20 turn-metronome)
  (knob device 2 21 nudge-record-quantize)
  (knob device 2 22 nudge-scene-transpose)
  (knob device 2 23 nudge-bpm)
  ;; SEQ mode. A step key's release is consumed too, so it never reaches
  ;; the live keyboard.
  (for-each
    (lambda (index)
      (midi/midi-map (source device 1 (midi/note index))
        (lambda (value msg)
          (step-key index msg))))
    (range 0 page-size))
  (knob device 1 25 turn-page)
  (for-each (lambda (k)
              (midi/midi-map (source device 1 (midi/cc (+ 20 k)))
                (lambda (value msg) (seq-knob k msg))))
    (range 0 4))
  ;; EDIT mode, over either keys mode.
  (knob device 3 20 nudge-length)
  (knob device 3 21 nudge-timebase)
  (knob device 3 22 nudge-swing)
  (knob device 3 23 nudge-bpm))

(install "FM-1 eseq")
