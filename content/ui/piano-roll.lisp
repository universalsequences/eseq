;; ui/piano-roll.lisp -- step-quantized piano roll for the current track.
;; Renders to *piano-roll* buffer. Loaded by ui/main.lisp.
;;
;; Host state comes from eseq.kinds (docs/kind-bindings-spec.md §14.2j,
;; §14.2r): `piano-roll` is the current track's edit focus (its pinned clip,
;; loop window and playhead) with its `note`s and its `focus-step`s, which
;; the automation lane draws and edits. The note grid's gestures (select,
;; marquee, move, resize, nudge, copy, paste, create, delete) go to the
;; host's piano roll editor, `seq-piano-roll-action`, which addresses a note
;; by `n.item`. The scroll, zoom, cursor, marquee, how the piano roll was
;; entered and the lane's parameter are this view's own state: the `:key ()`
;; singletons below. The scroll, zoom, cursor and playhead are bound (#'), so
;; they repaint without re-rendering; the clip panel, the note grid, the
;; automation row and the lane's value readout are subtrees of their own.
;;
;; Names reached from outside keep their spelling (identity compat aliases,
;; tools/module-compat-aliases.tsv): ui/seq-panels.lisp requests fits and
;; sets the entry mode, ui/arrangement.lisp asks for it,
;; ui/step-grid-interactions.lisp selects all notes, and the host invokes
;; `piano-roll-apply-pending-fit` after each note sync.
(module eseq.piano-roll)

;; Compile-time edge (spec §4): `piano-roll-default-pane-height` lives in
;; eseq.seq-step-tabs (the layout hub).
(import eseq.seq-step-tabs)
(import eseq.track-collapse)
(import eseq.audio-clip)
(import eseq.effects.pad-variants)
(import eseq.quantize)
(import eseq.view-kit :refer (nothing listed? color-rgba open-menu! menu-of track-color-part))
(import eseq.kinds :refer (track piano-roll pitch-min pitch-max focus-step-params
                           timebase-options swing-resolution-options
                           focus-step-value set-focus-step! lock-param! unlock-param!
                           lock-rack-macro! unlock-rack-macro!))

(export piano-roll-view
        piano-roll-menu
        lane-view
        num-steps
        set-view-range!
        piano-roll-arrangement-mode?
        set-arrangement-mode!
        piano-roll-request-fit-for-track
        piano-roll-request-fit
        piano-roll-apply-pending-fit
        piano-roll-action
        piano-roll-select-all
        open-piano-roll-menu
        piano-roll-context-menu)

;; The note grid's view: the time window (start, duration, in steps), the
;; first lane shown and the lane height (cells), the cursor, the marquee
;; being drawn (the timeline's event), the length a new note gets.
;; `lane-center`: a fit's target lane, which the timeline centers in its
;; real height (the pane is ratio-sized and its divider remembered, so this
;; file cannot know it); the first scroll or lane zoom adopts the scroll the
;; timeline actually shows and clears it.
;; `pressed-lane`: the keyboard-gutter key held down (sounding, and drawn
;; pressed), -1 for none: a bound float, which has no nil.
;; `arrangement`: the piano roll was entered from arrangement clip gestures,
;; so it shows the selected clip (or that none is). `fit`: the track whose
;; notes the view fits to once the piano roll shows them. Re-evaluating this
;; file (activating the buffer does) keeps them.
(def-kind piano-roll-view
  :key ()
  :state ((start 0)
          (duration 10.6667)
          (lane-scroll 36)
          (lane-center :number :default nil)
          (lane-height 0.5)
          (cursor 0)
          (marquee :any :default nil)
          (create-duration 1)
          (arrangement false)
          (fit track :default nil)
          (pressed-lane -1)
          ;; The loop (start end) a drag of the loop bar is previewing
          ;; (committed on release), nil when none.
          (loop-preview :any :default nil)))

;; The automation lane's parameter: a step param by name (`step`), or a
;; device param (`param`) or rack macro (`macro`) of the piano roll's track,
;; which shows instead while set and still on that track. `edit-value`: the
;; value being dragged (the axis readout). `shown`: whether the lane shows
;; above its footer (the footer's lane toggle).
(def-kind piano-roll-menu
  :key ()
  :state ((open false)
          (at :point :default nil)))

(def-kind lane-view
  :key ()
  :state ((shown true)
          (step "velocity")
          (param param :default nil)
          (macro rack-macro :default nil)
          (edit-value :number :default nil)))

(def piano-roll-arrangement-mode? () piano-roll-view.arrangement)

;; Entered from arrangement clip gestures (true) or from anywhere else.
(def set-arrangement-mode! (on) (set! piano-roll-view.arrangement on))

(def header-height 2.9)
(def stretch-gutter-height 0.9)
;; Automation lane row under the note grid (bead eseq-2k9p.21): a border
;; line over the lane's body.
(def automation-height 3.0)
(def lane-body-height (- automation-height 0.08))
;; The low-key row under it (Ableton's): the lane toggle and the picker.
(def lane-footer-height 1.0)
;; The note grid's keyboard strip (its :sidebar-width), which the lane's
;; axis and the footer's leading space match.
(def lane-gutter-width 5)
;; What sits under the note grid: the footer, and the lane while shown.
(def lower-height ()
  (+ lane-footer-height (if lane-view.shown automation-height 0)))
(def view-padding 1)
(def min-view-duration 4)
(def max-view-duration 256)

;; The grid's rows, top to bottom: lane i is pitch-max minus i. A C names
;; its octave.
(def black-keys (list 1 3 6 8 10))
(def lane-row (lane)
  (let ((pitch (- pitch-max lane))
        (pitch-class (mod (+ pitch 60) 12))
        (black (listed? pitch-class black-keys)))
    (dict :id lane
          :label (if (= pitch-class 0) (str "C" (+ 4 (/ pitch 12))) "")
          :sidebar-bg (if black :black :white)
          :label-fg (if black :white :black))))
(def lanes (map lane-row (range 0 (+ (- pitch-max pitch-min) 1))))

;; The timeline gestures the host's piano roll editor handles.
(def native-actions
  (list :select :clear-selection :finish-marquee-select :delete-items :copy-items
        :paste-items :nudge-selection :move-items-absolute :resize-item-absolute
        :stretch-items :quantize-items :finish-move-items :finish-resize-items
        :finish-stretch-items :finish-create-item))

(def event-num (event key fallback)
  (let ((value (get event key)))
    (if (= value nil) fallback value)))

;; The focus: the live pattern (follow mode), a pinned pattern or a pinned
;; take. A pinned pattern CLIP (whose pattern may also be the live one) has
;; a loop window to slide and a signed offset.
(def live-focus? () (= piano-roll.focus-kind "live"))
(def take-focus? () (= piano-roll.focus-kind "take"))
(def pinned-pattern? () (= piano-roll.clip-kind "pattern"))

(def content-height ()
  (max 1
    (- eseq.seq-step-tabs/piano-roll-default-pane-height
      header-height
      (lower-height))))

(def visible-lane-count ()
  (/ (content-height) piano-roll-view.lane-height))

(def max-lane-scroll ()
  (max 0 (- (len lanes) (visible-lane-count))))

(def set-lane-scroll (scroll)
  (set! piano-roll-view.lane-center nil)
  (set! piano-roll-view.lane-scroll (clamp scroll 0 (max-lane-scroll))))

;; The scroll the timeline was showing when it sent `event` (it differs from
;; lane-scroll while a lane-center is set).
(def shown-lane-scroll (event)
  (if (= piano-roll-view.lane-center nil)
    piano-roll-view.lane-scroll
    (event-num event :lane-scroll piano-roll-view.lane-scroll)))

(def action-duration (event)
  (max 0.03125
    (event-num event :duration
      (- (event-num event :end 1)
         (event-num event :start 0)))))

(def set-cursor-from-event (event)
  (let ((time (get event :time)))
    (unless (= time nil)
      (set! piano-roll-view.cursor time))))

;; The axis is the FOCUS length (clip-edit-target spec 3.5): a pinned
;; pattern's num-steps, a pinned take's playable length, or the live
;; pattern's in follow mode; the track's own until the host has a focus.
(def num-steps ()
  (let ((focus piano-roll.focus-num-steps) (t piano-roll.track))
    (if (or (> focus 0) (= t nil)) focus t.num-steps)))

(def set-view-start (start duration)
  (set! piano-roll-view.start
    (clamp start 0 (max 0 (- (+ (num-steps) 4) duration)))))

;; Programmatically set both visible start and duration (used by the bottom
;; detail bar's clip overview scrub/zoom).
(def set-view-range! (start duration)
  (let ((dur (clamp duration min-view-duration max-view-duration)))
    (set! piano-roll-view.duration dur)
    (set-view-start start dur)))

(def zoom-view (event)
  (let ((v piano-roll-view)
        (anchor (event-num event :anchor-time v.start))
        (next (clamp (/ v.duration (event-num event :factor 1))
                min-view-duration max-view-duration))
        (ratio (if (<= v.duration 0)
                 0.5
                 (clamp (/ (- anchor v.start) v.duration) 0 1))))
    (set! v.duration next)
    (set-view-start (- anchor (* ratio next)) next)))

(def zoom-lanes (event)
  (let ((v piano-roll-view)
        (shown (shown-lane-scroll event))
        (anchor (event-num event :anchor-lane shown))
        (height v.lane-height)
        (next (clamp (* height (event-num event :factor 1)) 0.5 6)))
    (set! v.lane-height next)
    (set-lane-scroll (- anchor (* (- anchor shown) (/ height next))))))

;; To an absolute position (`:view-start`, `:lane-scroll`) or by a delta.
(def scroll-view (event)
  (let ((v piano-roll-view))
    (set-view-start
      (event-num event :view-start (+ v.start (event-num event :delta-time 0)))
      v.duration)
    ;; A purely horizontal scroll leaves the lanes (and a fit's lane-center)
    ;; alone, so it stays a repaint.
    (unless (and (= (get event :lane-scroll) nil) (= (event-num event :delta-lanes 0) 0))
      (set-lane-scroll
        (event-num event :lane-scroll
          (+ (shown-lane-scroll event) (event-num event :delta-lanes 0)))))))

(def note-end (n) (+ n.start n.length))
(def note-lane (n) (- pitch-max n.pitch))
;; The smallest and largest of xs (`min` / `max` compile to an opcode in
;; call position only, so they cannot be applied).
(def least (xs) (reduce |lo x| (min lo x) (first xs) xs))
(def greatest (xs) (reduce |hi x| (max hi x) (first xs) xs))

(def fit-horizontal (min-start max-end)
  (let ((start (max 0 (- min-start view-padding)))
        (end (max min-start (+ max-end view-padding)))
        (duration (clamp (- end start) min-view-duration max-view-duration)))
    (set! piano-roll-view.duration duration)
    (set-view-start start duration)))

(def fit-vertical (min-lane max-lane)
  (let ((center (/ (+ min-lane max-lane 1) 2)))
    (set-lane-scroll (- center (/ (visible-lane-count) 2)))
    (set! piano-roll-view.lane-center center)))

(def fit-notes-to-view ()
  (let ((notes piano-roll.notes))
    (if (empty? notes)
      (let ((middle (floor (/ (- (len lanes) 1) 2))))
        (set! piano-roll-view.duration (clamp (num-steps) min-view-duration max-view-duration))
        (set-view-start 0 piano-roll-view.duration)
        (fit-vertical middle middle))
      (let ((rows (map note-lane notes)))
        (fit-horizontal (least (map |n| n.start notes)) (greatest (map note-end notes)))
        (fit-vertical (least rows) (greatest rows))))))

;; Fit the view to track t's notes: now when the piano roll shows t, else
;; once the host has moved it there (it invokes piano-roll-apply-pending-fit
;; after each note sync).
(def request-fit (t)
  (set! piano-roll-view.fit t)
  (piano-roll-apply-pending-fit))

(def piano-roll-request-fit-for-track (i) (request-fit (track i)))

(def piano-roll-request-fit () (request-fit piano-roll.track))

;; True when it fitted (the host then runs a reactive cycle).
(def piano-roll-apply-pending-fit ()
  (let ((t piano-roll-view.fit))
    (when (and t (= t piano-roll.track))
      (fit-notes-to-view)
      (set! piano-roll-view.fit nil)
      true)))

;; A focus command on the piano roll's track (they address it by position).
(def focus-command (name payload)
  (host-command name (merge payload :track piano-roll.track.index)))

(def set-live-length (length)
  (eseq.seq-core-state/cool-off-follow)
  (seq-set-track-param :num-steps length))

;; The loop bar and the panel's Length edit the FOCUSED source's length
;; (clip-edit-target spec 5, locked decision 3): the live pattern through
;; the track, a pinned pattern through the pattern-addressed write (the
;; SHARED pattern: every clip referencing it), a take's linear axis (which
;; can outgrow one pattern: chunks) through its own resize. Patterns and the
;; live path stay capped at MAX_STEPS.
(def set-focus-length (length)
  (match piano-roll.focus-kind
    ;; Coalesced take resize: grows mint silent chunks, shrinks keep noted
    ;; ones; one undo entry per drag.
    "take" (focus-command "focus-take-set-length" (dict :length length))
    ;; Stage only: frames coalesce into one undo entry, sealed like a
    ;; device-knob gesture (the seal drains the deferred song-row refresh).
    ;; The loop bar's release seals it (finish-focus-length).
    "pattern" (focus-command "focus-set-num-steps" (dict :length length))
    "live" (set-live-length length)))

(def finish-focus-length ()
  (when (= piano-roll.focus-kind "pattern")
    (focus-command "focus-finish-num-steps" (dict))))

;; ── The loop (clip-edit-target spec §5.2) ────────────────────────────────
;; A pattern loops steps [loop-start, loop-end), inside its length: the loop
;; is what plays, the length what the pattern holds (steps past it are
;; hidden). Notes outside the loop are kept and drawn dimmed. A take plays
;; once: its "loop" is its whole length.
(def loop-start () (if (take-focus?) 0 (or piano-roll.focus-loop-start 0)))
(def loop-end ()
  (let ((end piano-roll.focus-loop-end))
    (if (or (take-focus?) (not (number? end)) (< end 1)) (num-steps) end)))
(def loop-length () (max 1 (- (loop-end) (loop-start))))

;; Set the focused pattern's loop to [start, end): one undo entry. A
;; pinned pattern goes through its pattern-addressed write (every clip of it
;; hears it), the live one through the track.
;; A loop reaching past the length lengthens the pattern to hold it.
(def set-focus-loop (start end)
  (let ((end (clamp end 1 256))
        (start (clamp start 0 (- end 1))))
    (match piano-roll.focus-kind
      "pattern" (do (focus-command "focus-set-loop" (dict :start start :end end))
                    (focus-command "focus-finish-num-steps" (dict)))
      "live" (do (eseq.seq-core-state/cool-off-follow)
                 (host-command "slice2-history-action"
                   (dict :op :set-loop :track piano-roll.track.index :start start :end end))))))

;; Move the loop to start at `start`, keeping its length (within 256 steps).
(def move-loop (start)
  (let ((len (loop-length))
        (end (min 256 (+ (max 0 start) len))))
    (set-focus-loop (- end len) end)))

;; The loop bar's (start end): the drag's preview while one runs.
(def shown-loop ()
  (let ((preview piano-roll-view.loop-preview))
    (if (= preview nil) (list (loop-start) (loop-end)) preview)))

;; Release of a loop-bar drag: one edit. A take's bar sets its length only.
(def commit-loop-bar (start end)
  (let ((start (round start)) (end (min 256 (round end))))
    (if (take-focus?)
      (unless (= end (num-steps)) (set-focus-length end))
      (unless (and (= start (loop-start)) (= end (loop-end)))
        (set-focus-loop start end)))))

;; ── Keyboard gutter audition ──────────────────────────────────────────────
;; Pressing a piano key sounds the track at that pitch until the release;
;; gliding along the keys moves the held note, like a keyboard glissando.
;; The pitch is the note's own (semitones from C4), which is the live
;; keyboard's transpose, so a drum rack plays the pad on that row.
(def audition-note (pitch on)
  (let ((t piano-roll.track))
    (when t
      (host-command "audition-track-note" (dict :track t.index :pitch pitch :on on)))))

(def release-audition ()
  (let ((held piano-roll-view.pressed-lane))
    (when (>= held 0)
      (audition-note (- pitch-max held) false)
      (set! piano-roll-view.pressed-lane -1))))

(def press-audition (lane)
  (unless (= lane piano-roll-view.pressed-lane)
    (release-audition)
    (audition-note (- pitch-max lane) true)
    (set! piano-roll-view.pressed-lane lane)))

;; BS / Delete in the piano roll: the selected notes, whether or not the note
;; grid has keyboard focus (Cmd+A selects them from any panel and focuses
;; the piano roll's window, not its grid). No selection declines the key so
;; the inherited step keymap still gets it.
(def delete-selected-notes ()
  (let ((ids (map |n| n.item (filter |n| n.selected piano-roll.notes))))
    (if (empty? ids)
      false
      (do (piano-roll-action (dict :type :delete-items :ids ids))
          true))))

(def piano-roll-action (event)
  (match event.type
    :scroll-view (scroll-view event)
    :zoom-view (zoom-view event)
    :zoom-lanes (zoom-lanes event)
    ;; A press on the keyboard gutter carries a lane, not a time: it plays
    ;; the key and leaves the cursor where it was.
    :set-cursor (if event.sidebar
                  (press-audition event.lane)
                  (set! piano-roll-view.cursor event.time))
    :drag-sidebar (press-audition event.lane)
    :release-sidebar (release-audition)
    ;; A take's band is read-only here (its Length picker edits it).
    :resize-content-length (unless (take-focus?) (set-focus-length event.length))
    ;; The loop bar (the audio clip editor's): an end resizes the loop, the
    ;; body moves it. Previewed while dragged, one edit on release. A take
    ;; plays once from 1.1.1, so only its end moves.
    :loop-brace
    (set! piano-roll-view.loop-preview
      (list (if (take-focus?) 0 event.start) (min 256 event.end)))
    :finish-loop-brace
    (do (set! piano-roll-view.loop-preview nil)
        (commit-loop-bar (if (take-focus?) 0 event.start) event.end))
    :finish-resize-content-length (unless (take-focus?) (finish-focus-length))
    ;; Band-body slide (spec 5): live frames are preview-only; the release
    ;; carries the TOTAL delta and lowers to one undoable phase edit.
    :slide-band nil
    :finish-slide-band
    (let ((delta (round (event-num event :delta-time 0))))
      (when (and (pinned-pattern?) (not (= delta 0)))
        (focus-command "focus-slide-band" (dict :delta-steps delta))))
    :marquee-select (set! piano-roll-view.marquee event)
    :finish-marquee-select (set! piano-roll-view.marquee nil)
    :select (clear-marquee event)
    :clear-selection (clear-marquee event)
    :finish-create-item (set! piano-roll-view.create-duration (action-duration event))
    :resize-item-absolute (set! piano-roll-view.create-duration (action-duration event)))
  (when (listed? event.type native-actions)
    (seq-piano-roll-action event)))

(def clear-marquee (event)
  (set! piano-roll-view.marquee nil)
  (set-cursor-from-event event))

;; Cmd+A: select every NOTE of the focused content, not the step grid. A
;; chord's notes are separate items, so a later Backspace keeps the voices
;; that were not selected: the same :delete-items path a marquee uses. Goes
;; straight to the native so no cursor moves; without notes it does nothing.
(def piano-roll-select-all ()
  (let ((items (map |n| n.item piano-roll.notes)))
    (unless (empty? items)
      (set! piano-roll-view.marquee nil)
      (seq-piano-roll-action (dict :type :select :ids items)))))

(def open-piano-roll-menu (event)
  (open-menu! piano-roll-menu event))

(def piano-roll-context-menu ()
  (let ((selected-ids (map |n| n.item (filter |n| n.selected piano-roll.notes)))
        (has-selection (not (empty? selected-ids)))
        (has-notes (not (empty? piano-roll.notes)))
        (summary (eseq.quantize/quantize-summary)))
    (menu-of piano-roll-menu
      (menu-item (str (if has-selection "Quantize (" "Quantize All (") summary ")")
        :key "piano-roll-menu-quantize"
        :shortcut "Cmd+U"
        :disabled (not has-notes)
        :on-select (lambda (event)
          (set! piano-roll-menu.open false)
          (eseq.quantize/quantize-piano-roll)))
      (menu-item "Quantize Settings…"
        :key "piano-roll-menu-quantize-settings"
        :shortcut "Shift+Cmd+U"
        :on-select (lambda (event)
          (set! piano-roll-menu.open false)
          (eseq.quantize/open-quantize-settings)))
      (menu-separator :key "piano-roll-menu-sep-1")
      (menu-item "Select All"
        :key "piano-roll-menu-select-all"
        :shortcut "Cmd+A"
        :disabled (not has-notes)
        :on-select (lambda (event)
          (set! piano-roll-menu.open false)
          (piano-roll-select-all)))
      (menu-item "Copy"
        :key "piano-roll-menu-copy"
        :shortcut "Cmd+C"
        :disabled (not has-selection)
        :on-select (lambda (event)
          (set! piano-roll-menu.open false)
          (piano-roll-action (dict :type :copy-items :ids selected-ids))))
      (menu-item "Paste"
        :key "piano-roll-menu-paste"
        :shortcut "Cmd+V"
        :on-select (lambda (event)
          (set! piano-roll-menu.open false)
          (piano-roll-action (dict :type :paste-items :time piano-roll-view.cursor))))
      (menu-separator :key "piano-roll-menu-sep-2")
      (menu-item "Delete"
        :key "piano-roll-menu-delete"
        :shortcut "Backspace"
        :disabled (not has-selection)
        :on-select (lambda (event)
          (set! piano-roll-menu.open false)
          (delete-selected-notes))))))

;; A note as the timeline draws it, by the id the editor addresses. A note
;; on a step that plays a drum-rack pad variant takes the variant's colour
;; and names it (docs/rack-pad-variants-spec.md §6.3).
(def note-item (n)
  (if (and (not (take-focus?)) (or (< n.start (loop-start)) (>= n.start (loop-end))))
    ;; Outside the loop: kept, and drawn dimmed, as it does not play.
    (dict :id n.item :lane (note-lane n) :start n.start :end (note-end n)
          :selected n.selected :label n.label
          :color (map |i| (track-color-part piano-roll.track i true) (list 0 1 2)))
  (if (> n.pad-variant 0)
    (dict :id n.item :lane (note-lane n) :start n.start :end (note-end n)
          :selected n.selected :label (str n.label " v" n.pad-variant)
          :color (eseq.effects.pad-variants/pad-variant-rgb n.pad-variant))
    (dict :id n.item :lane (note-lane n) :start n.start :end (note-end n)
          :selected n.selected :label n.label))))

(def piano-roll-grid-subdivide 4)

(def piano-roll-timeline (t)
  (let ((v piano-roll-view))
    (box :height :fill :flex 1 :width 0
      ;; Flex child of the panel row (the arrangement-lane idiom): the
      ;; timeline absorbs exactly the width left of the clip panel — without
      ;; :width 0 :flex 1 an h-stack child lays out against an INFINITE max
      ;; width.
      (timeline
        :key "note-grid-timeline"
        :width :fill
        :height :fill
        :focusable true
        :sidebar-width lane-gutter-width
        :sidebar-style :piano
        :header-height header-height
        :header-bottom-gutter stretch-gutter-height
        :selection-stretch true
        :time-ruler (piano-roll-time-ruler t)
        :item-color t.color
        ;; The loop bar: the audio clip editor's, in its color.
        :loop-brace true
        :loop-brace-style :bar
        :loop-start (first (shown-loop))
        :loop-end (nth (shown-loop) 1)
        :loop-on true
        :loop-color :clip-loop-bar
        :tool :pointer
        :playhead-time #'piano-roll.playhead
        :cursor-time #'piano-roll-view.cursor
        :cursor-blink true
        :cursor-marker-width-scale 1.5
        :pressed-lane #'piano-roll-view.pressed-lane
        :lanes lanes
        :items (map note-item piano-roll.notes)
        :selection-rect v.marquee
        :view-start #'piano-roll-view.start
        :view-duration #'piano-roll-view.duration
        :zoom-min-duration min-view-duration
        :zoom-max-duration max-view-duration
        ;; The pattern's length: the time past it is shaded unavailable.
        :content-length (num-steps)
        :content-length-min 1
        :content-length-max 256
        ;; Loop-window gestures + overlay (clip-edit-target spec 5): only a
        ;; pinned clip has a window to slide or mark.
        :band-slide (pinned-pattern?)
        :window-marker piano-roll.window-marker
        :window-span piano-roll.window-span
        :window-repeat piano-roll.window-repeat
        :lane-scroll v.lane-scroll
        :lane-center v.lane-center
        :lane-height v.lane-height
        :scroll-viewport-height (- eseq.seq-step-tabs/piano-roll-default-pane-height
          (lower-height))
        :snap 1
        ;; Four times the readable zoom-adaptive grid for drawn gridlines, and
        ;; twice the drawn gridlines for snapping (Ableton-style half-grid snap).
        :grid-subdivide piano-roll-grid-subdivide
        :snap-subdivide 2
        :min-duration 0.03125
        :create-duration v.create-duration
        :move-snap-mode :mouse-delta
        :resize-snap :grid
        :snap-mode :floor
        :resize-snap-mode :endpoint
        :scroll-mode :smooth
        :on-right-click |event| (open-piano-roll-menu event)
        :on-action piano-roll-action))))

;; ── Clip panel (clip-edit-target spec 6) ───────────────────────────────────
;; Ableton's MIDI clip sidebar, in the audio clip editor's look (its kit is
;; eseq.audio-clip's: fold headers, labels over fields, bar.beat.sixteenth
;; fields): the track and source, then folding sections.
;;   Clip   — Start (a pinned clip's signed start offset), the Loop state,
;;            Position and Length of the loop, Duplicate; a pinned clip's
;;            place in the song.
;;   Notes  — one-shot transforms of the selected notes (all when none is
;;            selected): transpose, ÷2 / ×2, reverse, invert, legato, quantize.
;;   Groove — the playing pattern's speed and swing (pattern settings: they
;;            swap with the scene).
;;
;; Widget `:key`s auto-qualify inside a module (hazard a), so the hand-rolled
;; "piano-roll-" prefix is dropped: "panel-start" renders as
;; "eseq.piano-roll/panel-start".

;; The sidebar's folded sections (Ableton's accordions), kept across
;; re-evaluation like the view.
(def-kind clip-panel-view
  :key ()
  :state ((clip-folded false)
          (notes-folded false)
          (groove-folded false)))

(def clip-panel-width eseq.audio-clip/session-panel-width)
(def column eseq.audio-clip/session-column)
(def half-column 6.4)
(def accent '(rgba 0.95 0.62 0.25 1))

;; Steps a beat at a track timebase (track.timebase, timebase-options): the
;; ruler counts bars and beats over the step axis with it, and the fields
;; read in sixteenths through it. Prh (no fixed grid) reads as 1/16.
(def timebase-steps-per-beat
  (dict "1" 0.25 "2" 0.5 "4" 1 "8" 2 "16" 4 "32" 8 "64" 16
        "2T" 0.75 "4T" 1.5 "8T" 3 "16T" 6 "32T" 12 "64T" 24))

(def steps-per-beat (t)
  (or (and t (get timebase-steps-per-beat t.timebase)) 4))

(def timebase-label (o) (if (= o "Prh") o (str "1/" o)))

(def piano-roll-time-ruler (t)
  (dict :mode :bars-beats :beats-per-bar 4 :steps-per-beat (steps-per-beat t)))

;; Steps as sixteenths for the bar.beat.sixteenth fields, and back (whole
;; steps: the pattern's grid).
(def steps->sixteenths (t steps) (round (/ (* steps 4) (steps-per-beat t))))
(def sixteenths->steps (t n) (round (/ (* n (steps-per-beat t)) 4)))

;; A caption over a field, Ableton's.
(def field-col (key text field)
  (v-stack :gap 0.1 (eseq.audio-clip/section-label key text) field))

;; A step position / length field in bar.beat.sixteenth: (on-set steps).
(def step-position-field (t key steps on-set)
  (eseq.audio-clip/bbs-field key (steps->sixteenths t steps) false false
    |n| (on-set (sixteenths->steps t n))))
(def step-length-field (t key steps on-set)
  (eseq.audio-clip/bbs-field key (steps->sixteenths t steps) true false
    |n| (on-set (max 1 (sixteenths->steps t n)))))
;; Song beats (a pinned clip's place) in bar.beat.sixteenth.
(def beat-position-field (key beats on-set)
  (eseq.audio-clip/bbs-field key (round (* beats 4)) false false
    |n| (on-set (/ n 4))))

;; Signed display (spec 6): an offset in the top half of the pattern reads as
;; a negative pickup — offset L−1 shows as −1, exactly Ableton's start = −1
;; with the loop at 0. A take's offset clamps at 0 and never wraps, so it
;; reads raw.
(def shown-offset (offset)
  (let ((steps (num-steps)))
    (if (and (pinned-pattern?) (> offset (/ steps 2)))
      (- offset steps)
      offset)))

(def resize-clip (start end)
  (focus-command "focus-clip-resize" (dict :start-beat start :end-beat end)))

(def set-offset (c steps)
  (unless (= steps (shown-offset c.offset))
    (focus-command "focus-set-offset" (dict :offset-steps steps))))

(def panel-button (text key width on-click &key (active false) (disabled false))
  (button text :key key :width width :height 1.05 :font-size 10
    :active active
    :disabled disabled
    :focusable false
    :active-background-color accent
    :active-color :black
    :on-click on-click))

;; A section: its fold header, then its fields inset from the panel's sides.
(def panel-section (key title folded? on-toggle body)
  (v-stack :key key :width :fill :gap 0.3
    (eseq.audio-clip/fold-header (str key "-header") title folded? on-toggle)
    (unless folded? (eseq.audio-clip/section-body body))))

;; Duplicate (Ableton's): double the playing pattern, its steps repeated.
;; The live pattern only: a pinned one is shared by its clips.
(def duplicate-loop ()
  (eseq.seq-core-state/cool-off-follow)
  (host-command "menu-pattern-double" (dict)))

(def clip-section (t)
  (let ((c piano-roll.clip)
        (take (take-focus?))
        (steps (num-steps)))
    (panel-section "panel-clip" "Clip" clip-panel-view.clip-folded
      (lambda () (set! clip-panel-view.clip-folded (not clip-panel-view.clip-folded)))
      (v-stack :width column :gap 0.3
        ;; Start: where the clip starts playing in its loop (the signed
        ;; offset); a pattern played live starts at its loop.
        (h-stack :width :fill :gap 0.4
          (field-col "panel-start-label" "Start"
            (if c
              (step-position-field t "panel-start" (shown-offset c.offset) |v| (set-offset c v))
              ;; The session pattern starts where its loop does.
              (step-position-field t "panel-start" (loop-start) |v| (unless (= v (loop-start)) (move-loop v)))))
          (when (and (not take) (live-focus?))
            (v-stack :gap 0.1
              (box :height 1.0 :width half-column)
              ;; Duplicate repeats the whole pattern, so a loop that starts
              ;; later than its first step has nothing it can double.
              (panel-button "Duplicate" "panel-duplicate" half-column
                |e| (duplicate-loop)
                :disabled (or (> (* steps 2) 256) (> (loop-start) 0))))))
        ;; A pattern loops, a take plays once (spec 6's duality).
        (panel-button "↺  Loop" "panel-loop" column |e| nil :active (not take))
        ;; The loop: where it starts and how long it runs (a take: its length).
        (h-stack :width :fill :gap 0.4
          (field-col "panel-position-label" "Position"
            (step-position-field t "panel-position" (loop-start)
              |v| (unless (or take (= v (loop-start))) (move-loop v))))
          (field-col "panel-length-label" "Length"
            (step-length-field t "panel-length" (if take steps (loop-length))
              |v| (if take
                    (let ((v (min v 4096))) (unless (= v steps) (set-focus-length v)))
                    (unless (= v (loop-length))
                      (set-focus-loop (loop-start) (+ (loop-start) v)))))))
        ;; The pattern's length, separate from its loop: what it holds. The
        ;; steps past it are hidden (kept, and back when it grows).
        (unless take
          (field-col "panel-pattern-length-label" "Pattern Length"
            (step-length-field t "panel-pattern-length" steps
              |v| (let ((v (min v 256)))
                    (unless (= v steps)
                      (set-focus-length v)
                      (finish-focus-length))))))
        ;; A pinned clip's place in the song (beats).
        (when c
          (h-stack :width :fill :gap 0.4
            (field-col "panel-song-start-label" "Song Start"
              (beat-position-field "panel-song-start" c.start
                |v| (unless (= v c.start) (resize-clip v c.end))))
            (field-col "panel-song-end-label" "Song End"
              (beat-position-field "panel-song-end" c.end
                |v| (unless (= v c.end) (resize-clip c.start v))))))))))

;; The ids a transform acts on: the selected notes, or none for all.
(def selected-note-ids ()
  (map |n| n.item (filter |n| n.selected piano-roll.notes)))

(def transform! (op &key (amount 0) (factor 1))
  (unless (empty? piano-roll.notes)
    (seq-piano-roll-action
      (dict :type :transform-items :op op :ids (selected-note-ids)
            :amount amount :factor factor))))

(def notes-section (t)
  (let ((n (len (selected-note-ids)))
        (none (empty? piano-roll.notes)))
    (panel-section "panel-notes"
      (if (> n 0) (str "Notes (" n " selected)") "Notes (all)")
      clip-panel-view.notes-folded
      (lambda () (set! clip-panel-view.notes-folded (not clip-panel-view.notes-folded)))
      (v-stack :width column :gap 0.3
        (eseq.audio-clip/section-label "panel-transpose-label" "Transpose")
        (h-stack :width :fill :gap 0.3
          (panel-button "-12" "panel-transpose-down-12" 3.05 |e| (transform! :transpose :amount -12) :disabled none)
          (panel-button "-1" "panel-transpose-down" 3.05 |e| (transform! :transpose :amount -1) :disabled none)
          (panel-button "+1" "panel-transpose-up" 3.05 |e| (transform! :transpose :amount 1) :disabled none)
          (panel-button "+12" "panel-transpose-up-12" 3.05 |e| (transform! :transpose :amount 12) :disabled none))
        (eseq.audio-clip/section-label "panel-time-label" "Time")
        (h-stack :width :fill :gap 0.4
          (panel-button "÷2" "panel-time-half" half-column |e| (transform! :scale-time :factor 0.5) :disabled none)
          (panel-button "×2" "panel-time-double" half-column |e| (transform! :scale-time :factor 2) :disabled none))
        (h-stack :width :fill :gap 0.4
          (panel-button "Reverse" "panel-reverse" half-column |e| (transform! :reverse) :disabled none)
          (panel-button "Invert" "panel-invert" half-column |e| (transform! :invert) :disabled none))
        (h-stack :width :fill :gap 0.4
          (panel-button "Legato" "panel-legato" half-column |e| (transform! :legato) :disabled none)
          (panel-button "Quantize" "panel-quantize" half-column
            |e| (eseq.quantize/quantize-piano-roll) :disabled none))))))

;; Speed and swing are the PATTERN's (they swap with the scene), read and
;; written through the track's live pattern: shown while the piano roll
;; follows it.
(def groove-section (t)
  (panel-section "panel-groove" "Groove" clip-panel-view.groove-folded
    (lambda () (set! clip-panel-view.groove-folded (not clip-panel-view.groove-folded)))
    (v-stack :width column :gap 0.3
      (h-stack :width :fill :gap 0.4
        (eseq.audio-clip/warp-dropdown "panel-speed" "Speed" half-column
          (timebase-label t.timebase) (map timebase-label timebase-options)
          |label| (let ((o (first (filter |o| (= (timebase-label o) label) timebase-options))))
                    (when o (set! t.timebase o))))
        (v-stack :gap 0.1
          (eseq.audio-clip/section-label "panel-swing-label" "Swing")
          (number-picker :key "panel-swing" :width half-column :height 1.05 :font-size 10
            :value t.swing :min 50 :max 75 :decimals 0 :unit "%"
            :on-change |v| (set! t.swing v))))
      (eseq.audio-clip/warp-dropdown "panel-swing-resolution" "Swing On" half-column
        t.swing-resolution swing-resolution-options
        |label| (set! t.swing-resolution label)))))

(def clip-panel (t)
  (box :key "clip-panel-box" :width clip-panel-width :height :fill
    :background-color :fx-panel-bg
    (v-stack :width :fill :height :fill :gap 0.15
      ;; The track (its colour) and the source the edits land in.
      (badge (substring t.name 0 15)
        :key (str "pianoroll-label-content-" t.index)
        :icon (eseq.track-collapse/instrument-icon t.instrument-type)
        :width clip-panel-width
        :height 1.2
        :padding 0
        :corner-radius 0
        :font-size 10
        :h-align :left
        :background-color (color-rgba t.color 1.0)
        :border-color :transparent
        :highlight-color :transparent
        :shadow-color :transparent
        :color :black
        :bg :transparent)
      (eseq.audio-clip/section-body
        (label piano-roll.focus-label
          :key "panel-source"
          :truncate true
          :width column
          :height 1.1
          :v-align :center
          :font-size 11 :color :white :bg :transparent))
      (scroll :key "panel-scroll" :width :fill :flex 1 :edge-fade false :scrollbar :auto
        (v-stack :width :fill :gap 0.5
          (clip-section t)
          (notes-section t)
          (if (live-focus?) (groove-section t) (nothing)))))))

;; ── Automation lane (bead eseq-2k9p.21) ───────────────────────────────────
;; One parameter across the focus axis, Ableton velocity-lane style: a dot at
;; each note's onset spanning the note's duration at the value in force.
;; Locked values draw in the track color; a device parameter's BASE value
;; (what plays when the step carries no lock) draws gray, and dragging it
;; writes a lock. The picker lists the step params plus only the device
;; params and rack macros that carry a lock somewhere in the pattern — never
;; every lockable parameter. A view over the focus steps (spec §14.2r).

;; A device's group in the picker: inst for the instrument, else its name.
(def device-group (d) (if (= d.role "instrument") "inst" d.name))

;; Whether x (a param or a rack macro) is on track t: a stale handle reads
;; no device (and a field of nil is an error).
(def on-track? (x t)
  (let ((d (and x x.device)))
    (and d (= d.track t))))

(def param-label (p) (str (device-group p.device) " " p.name))
(def macro-label (rm) (str "rack " rm.name))

;; What the lane edits and its scale, without its points.
(def step-target (row)
  (dict :kind :step :target (get row :name) :label (get row :label)
        :min (get row :min) :max (get row :max) :default (get row :default)
        :increment (get row :increment) :editable true))

;; The picker names a device param or rack macro by its group while it is
;; listed (it carries a lock), else by its own name. Device locks are the
;; live pattern's: editable on the live focus only.
(def device-target (kind x label lo hi increment)
  (dict :kind kind :target x :label (if x.has-locks label x.name)
        :min lo :max hi :default x.base :increment increment
        :editable (live-focus?)))

(def param-target (p)
  (device-target :param p (param-label p) p.min p.max (if (= p.type "continuous") 0 1)))

(def macro-target (rm)
  (device-target :macro rm (macro-label rm) 0 1 0))

(def step-param-row (name)
  (first (filter |row| (= (get row :name) name) (focus-step-params))))

;; The lane the piano roll shows: the selected device param or rack macro
;; while on its track, else the selected step param (velocity when that is
;; gone; nothing before the host lists them).
(def lane-target (t)
  (let ((p lane-view.param) (rm lane-view.macro))
    (if (on-track? p t)
      (param-target p)
      (if (on-track? rm t)
        (macro-target rm)
        (let ((row (or (step-param-row lane-view.step) (step-param-row "velocity"))))
          (if row
            (step-target row)
            (dict :label "Velocity" :editable false)))))))

(def selected-note-steps ()
  (map |n| (floor n.start) (filter |n| n.selected piano-roll.notes)))

(def lane-point (fs value locked selected)
  (dict :step fs.index :start fs.start :end fs.end :value value :locked locked
        :active fs.active :selected selected))

;; A device lane's points: each step holding a lock in `locks` ((step value)
;; rows), and each other active step at `base` (gray).
(def lock-points (locks base sel)
  (filter |point| point
    (map |fs| (let ((lock (first (filter |row| (= (first row) fs.index) locks)))
                    (selected (listed? fs.index sel)))
                (if lock
                  (lane-point fs (nth lock 1) true selected)
                  (when fs.active (lane-point fs base false selected))))
         piano-roll.steps)))

;; A step param's points are its values at the active steps; a device
;; param's or rack macro's its locks and base (live focus only).
(def lane-points (target)
  (let ((kind (get target :kind))
        (x (get target :target))
        (sel (selected-note-steps)))
    (if (= kind :step)
      (map |fs| (lane-point fs (focus-step-value fs x) true (listed? fs.index sel))
           (filter |fs| fs.active piano-roll.steps))
      (if (and kind (live-focus?)) (lock-points x.step-locks x.base sel) (list)))))

(def current-lane (t)
  (let ((target (lane-target t)))
    (merge target :points (lane-points target))))

;; What the picker lists: the step params, then the params and rack macros of
;; the track's devices that carry a lock, as the legacy lane ordered them
;; (instrument and effects, rack macros, MIDI effects).
(def locked-params (devices)
  (apply append
    (map |d| (map |p| (dict :label (param-label p) :param p)
                  (filter |p| p.has-locks d.params))
         devices)))

(def lane-options (t)
  (let ((instrument (first t.devices)))
    (append
      (map |row| (dict :label (get row :label) :step (get row :name))
           (focus-step-params))
      (locked-params t.devices)
      (if instrument
        (map |rm| (dict :label (macro-label rm) :macro rm)
             (filter |rm| rm.has-locks instrument.macros))
        (list))
      (locked-params t.midi-devices))))

(def select-lane (t label)
  (let ((option (first (filter |o| (= (get o :label) label) (lane-options t)))))
    (when option
      (set! lane-view.step (or (get option :step) "velocity"))
      (set! lane-view.param (get option :param))
      (set! lane-view.macro (get option :macro))
      (set! lane-view.edit-value nil))))

;; The live step `step` of the piano roll's track, as the lock actions take
;; steps (device locks are the live pattern's).
(def live-steps (step) (list (nth piano-roll.track.steps step)))

;; Write value at step: a lock of a device param or rack macro, a step
;; param's value (a drag's frames join one undo entry, per step for a lock).
(def write-lane (target step value)
  (let ((x (get target :target)))
    (match (get target :kind)
      :param (lock-param! x (live-steps step) value)
      :macro (lock-rack-macro! x (live-steps step) value)
      :step (set-focus-step! (nth piano-roll.steps step) x value))))

;; Clear step: a device lock goes, a step param returns to its default.
(def clear-lane (target step)
  (let ((x (get target :target)))
    (match (get target :kind)
      :param (unlock-param! x (live-steps step))
      :macro (unlock-rack-macro! x (live-steps step))
      :step (write-lane target step (get target :default)))))

;; Clear multiple selected steps at once.
(def clear-lane-many (target steps)
  (let ((x (get target :target))
        (live (map |s| (nth piano-roll.track.steps s) steps)))
    (match (get target :kind)
      :param (unlock-param! x live)
      :macro (unlock-rack-macro! x live)
      :step (each steps |s| (write-lane target s (get target :default))))))

;; The lane's `on-change` contract: `(:set step value)` or
;; `(:set-many ((step value) ...) anchor-value)` per press/drag frame,
;; `(:finish step value)` on release, `(:clear step value)` /
;; `(:clear-many (step ...) 0)` on double-click or alt-click.
(def automation-action (kind step value)
  (let ((target (lane-target piano-roll.track)))
    ;; Release always clears feedback, even if the focus became read-only.
    (when (= kind :finish) (set! lane-view.edit-value nil))
    (when (get target :editable)
      (match kind
        :set (do (set! lane-view.edit-value value) (write-lane target step value))
        :set-many (do (set! lane-view.edit-value value)
                      (each step |pair| (write-lane target (first pair) (nth pair 1))))
        :clear (do (set! lane-view.edit-value nil) (clear-lane target step))
        :clear-many (do (set! lane-view.edit-value nil) (clear-lane-many target step))))))

(def format-lane-value (v)
  (if (= v nil)
    ""
    (let ((rounded (/ (round (* v 100)) 100)))
      (if (= rounded (round rounded))
        (str (round rounded))
        (str rounded)))))

(def axis-label (text key v-align font-size color)
  (box :width :fill :height 1.0 :h-align :right :v-align v-align
    (label text
      :key key
      :width 4.4 :h-align :right
      :font-size font-size :color color :bg :transparent)))

;; Range axis in the sidebar strip left of the lane: max at the top, min at
;; the bottom, the edited value between them in white (a drag re-renders it
;; alone).
(def automation-axis (lane)
  (box :width 5 :height lane-body-height
    (v-stack :gap 0 :height lane-body-height :width :fill :align :end
      (axis-label (format-lane-value (get lane :max)) "automation-axis-max" :top 8 :dim)
      (subtree :key "automation-axis-readout"
        (axis-label (format-lane-value lane-view.edit-value) "automation-axis-value"
          :center 10 :white))
      (axis-label (format-lane-value (get lane :min)) "automation-axis-min" :bottom 8 :dim))))

;; The line over the lane row.
(def lane-border ()
  (box :width :fill :height 0.08 :background-color :mixer-strip-border))

;; Left of the lane, under the keyboard: the range axis.
(def automation-header (lane)
  (box :width lane-gutter-width :height automation-height
    :background-color :mixer-strip-bg
    (v-stack :gap 0 :height :fill :width :fill
      (lane-border)
      (automation-axis lane))))

(def automation-lane-row (t lane)
  (h-stack :width :fill :gap 0.0 :height automation-height
    (automation-header lane)
    (box 
      :height automation-height :flex 1 :width 0
      (v-stack :gap 0 :height :fill :width :fill
        (lane-border)
        (automation-lane
          :key "automation-lane"
          :width :fill
          :height lane-body-height
          :points (get lane :points)
          :min (get lane :min)
          :max (get lane :max)
          :default (get lane :default)
          :increment (get lane :increment)
          :time-ruler (piano-roll-time-ruler t)
          :background :piano-white-lane
          :grid-subdivide piano-roll-grid-subdivide
          :view-start #'piano-roll-view.start
          :view-duration #'piano-roll-view.duration
          :color t.color
          :base-color (list 0.55 0.55 0.55)
          :on-change automation-action)))))

;; Under the lane, Ableton-style: a small toggle that shows or hides the
;; lane (lit in the track color while shown), then the lane's parameter as
;; plain text with a chevron.
(def lane-footer (t lane)
  (box :width :fill :height lane-footer-height :background-color :mixer-strip-bg
    (v-stack :gap 0 :width :fill :height lane-footer-height
      (lane-border)
      (h-stack :gap 0 :width :fill :height (- lane-footer-height 0.08) :align :center
        ;; Under the keyboard/axis, so the toggle starts where the lane does.
        (box :width lane-gutter-width :height 1)
        (button ""
          :key "automation-lane-toggle"
          :icon :lane
          ;; Clicking either footer control keeps the keys on the note grid.
          :focusable false
          :width 2.2 :height 1.05 :corner-radius 4 :padding 0
          :background-color :transparent :color :dim
          :border-color :mixer-strip-selected-bg
          :highlight-color :transparent :shadow-color :transparent
          :active lane-view.shown
          :active-background-color t.color
          :active-color (rgba 0.1 0.1 0.1 1)
          :on-click |e| (set! lane-view.shown (not lane-view.shown)))
        (box :width 0.4 :height 1)
        (dropdown
          :key "automation-param"
          :focusable false
          :value (get lane :label)
          :options (map |o| (get o :label) (lane-options t))
          :on-change |label| (select-lane t label)
          :badge false
          :bg-color :transparent
          :border-color :transparent
          :text-color :fg
          :chevron-color :dim
          :height 1.05 :font-size 9)))))

(def automation-row (t)
  ;; The footer needs only the label: a hidden lane computes no points.
  (let ((target (lane-target t)))
    (v-stack :width :fill :gap 0.0 :height (lower-height)
      (if lane-view.shown
        (automation-lane-row t (merge target :points (lane-points target)))
        (nothing))
      (lane-footer t target))))

;; The clip panel, the note grid and the automation row are subtrees: a note
;; edit re-renders the grid (and the lane), a lane pick the row alone.
(def buffer-content ()
  (let ((t piano-roll.track))
    ;; An audio track has no notes: the lower panel shows its clip editor
    ;; (docs/audio-tracks-spec.md §8.2) in the piano roll's place.
    (if (eseq.audio-clip/audio-track? t)
      (subtree :key "audio-clip" (eseq.audio-clip/editor t))
      (if (and piano-roll-view.arrangement (not piano-roll.clip))
        (box
          :key "no-clip-selected"
          :width :fill :height :fill
          :h-align :center :v-align :center
          (label "No clip selected"
            :key "no-clip-selected-label"
            :font-size 11 :color :dim :bg :transparent))
        (if t
          ;; The clip panel runs the buffer's full height; the grid, the
          ;; lane and its footer stack to its right.
          (h-stack :width :fill :gap 0.0 :height :fill
            (subtree :key "piano-roll-context-menu" (piano-roll-context-menu))
            (subtree :key "clip-panel" (clip-panel t))
            (box :width 0.2 :height :fill :background-color :border-active)
            (box :flex 1 :width 0 :height :fill
              (v-stack :width :fill :gap 0.0 :height :fill
                (box :width :fill :flex 1 :height 0
                  (h-stack :width :fill :gap 0.0 :height :fill
                    (subtree :key "note-grid" (piano-roll-timeline t))))
                (subtree :key "automation-row" (automation-row t)))))
          (nothing))))))

;; Widget-only buffer: the piano roll's own keys over the audio clip editor's
;; mode (sequencer keys plus the arrangement region keys while an audio track
;; is being edited, eseq.audio-clip).
;; Spelled qualified: a bare mode name auto-qualifies to THIS module
;; (eseq.piano-roll/…), and a mode that does not exist left the buffer with
;; no keymap at all — no musical typing, no arrows, no Backspace.
(define-mode "piano-roll-mode" :read-only true :live-keys true
  :inherit "eseq.audio-clip/audio-clip-mode")
(mode-bind-key "piano-roll-mode" "BS" "delete-selected-notes")
(mode-bind-key "piano-roll-mode" "Delete" "delete-selected-notes")
(set-buffer-mode-for "*piano-roll*" "piano-roll-mode")
(effect-buffer "*piano-roll*"
  ;; Opaque, so the buffer's status text never shows through a gap.
  (box :key "piano-roll-panel" :width :fill :height :fill :background-color :buffer-bg
    (buffer-content)))
