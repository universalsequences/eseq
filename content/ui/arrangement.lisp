;; ui/arrangement.lisp -- arrangement timeline view over song mode
;; (docs/arrangement-timeline-ui-spec.md). Renders to *arrangement* buffer;
;; loaded by ui/main.lisp. One timeline widget instance per lane: the scene
;; lane (with the primary time ruler) plus one headerless, sidebar-less
;; instance per visible track. A trailing grid fills unused scroll space and
;; a pinned footer mirrors the ruler. All share one time axis (spec 5).
;;
;; The song is the host kinds' (kind-bindings spec §14.2d, §14.2o): `song`,
;; its `spans`, each track's `clips` and `cells`, the `region` and the
;; provisional capture surface (`song.pending-*`). Lanes are addressed by
;; track position (`i`), the address of the timeline commands and the
;; sequencer's track helpers; `(track i)` is the lane's track.

(module eseq.arrangement)

;; Migration aliases (module spec §10 step 2,
;; tools/module-compat-aliases.tsv) for the names unconverted callers still
;; spell flat: transport.lisp's `set-arrangement-cursor` and the entry points
;; the Rust arrangement tests drive by name. Deleted as each consumer
;; converts.

;; Declared dependencies (spec §4). `import` is a *runtime* form — it runs
;; after this file is compiled — so it guarantees only that the target is
;; evaluated before our body executes. That is exactly what the lane bodies
;; need: they call `seq-visible-track-indices` and `sound-palette-panel`
;; while the buffer tree is being built. These two edges are the ordering
;; ui/main.lisp used to encode by listing those files above us.
(import eseq.seq-core-state)
(import eseq.track-collapse)
(import eseq.audio-clip :refer (audio-track? song-region-copy song-region-paste
                               song-region-duplicate song-region-key))
(import eseq.sound-palette)
(import eseq.sample-import)
(import eseq.retrospective)
(import eseq.resample)
(import eseq.sample-region)
(import eseq.chop-to-pads)
(import eseq.factory-promote)
(import eseq.export-song)
(import eseq.file-dialogs)
(import eseq.views :as views)
(import eseq.gestures :refer (drag-gesture))
(import eseq.view-kit :refer (open-menu! menu-of nothing listed? index-of rgb-part color-rgba))
(import eseq.kinds :refer (track tracks ordered-tracks track-order groups scenes banks song transport selection project
                           select-region! clear-region! fork-sound!))

(export arr-view
        arr-select
        arr-lanes
        arr-drag
        arr-drop
        arr-lane
        arr-placement
        arr-scene-menu
        arr-pattern-menu
        arr-audio-menu
        arr-audio-rename
        open-audio-menu
        audio-toggle-mute-selected
        audio-toggle-reverse-selected
        audio-consolidate-selected
        audio-nudge-selected
        begin-audio-rename
        finish-audio-rename
        track-row-pitch
        collapsed-lane-height
        lane-height-for
        lane-collapsed?
        scroll-extent
        set-view-start
        view-action
        set-cursor
        lane-cursor-time
        scene-name
        scene-items
        content-length
        content-length-min
        clip-color
        track-clips
        pattern-dots
        clip-cycle
        track-items
        lane-selection
        region-other-track
        region-other-row
        row-at-offset
        track-row-key
        rack-row-key
        rack-lane-region
        arr-row-items
        arr-row-keys
        group-lane-action
        group-overview-items
        scene-action
        lane-region-rect
        lane-ghost
        track-drag-kind
        track-action
        drop-scene
        select-all-clips
        clip-span-all-tracks
        everything-span
        begin-placement
        cancel-placement
        push-items
        pending-push-items
        push-curve
        push-selection-rect
        push-lane-action
        automation-action)

;; ── View state (`:key ()` singletons) ──────────────────────────────────────
;; Every fast-changing surface a lane draws is a field bound with #': scroll
;; and zoom, the edit cursor, the click selection, the sound binding, the
;; region highlight and the drag ghosts repaint the bound timeline widgets
;; without rerunning the arrangement effect (UI_PERFORMANCE_TUNING.md). The
;; track lanes all bind the same fields; each passes its `:lane-key` (its
;; track position) and the timeline draws a per-lane channel only on the lane
;; (or lane range) that owns it.

;; The shared time axis and the edit cursor. The cursor is track-specific
;; (Ableton-style): clicking a time in a track lane parks it on that track;
;; -1 is the scene lane. Later edits ("paste clip at cursor") get both a time
;; and a target track.
(def-kind arr-view
  :key ()
  :state ((start 0)
          (duration 64)
          (content-length 64)
          (cursor-time 0)
          (cursor-track -1)
          ;; The loop brace the ruler draws: the song's, or the live drag
          ;; while `loop-dragging`. `loop-on` is 1 while looping (bound as
          ;; a number).
          (loop-start 0)
          (loop-end 16)
          (loop-on 0)
          (loop-dragging false)))

;; Playhead follow: while the song plays, the view pages to the playhead
;; whenever it leaves the window, and otherwise holds still (a loop inside
;; the window never scrolls it). A hand scroll or zoom pauses it for a cooloff,
;; so you can look elsewhere without being dragged back mid-glance.
(defcustom arrangement-follow-playhead true
  :type :bool
  :doc "Scroll the arrangement to keep the playhead in view while the song plays.")

(defcustom arrangement-follow-cooloff 2
  :type :number :min 0 :max 120 :step 0.5
  :doc "Seconds playhead follow stays paused after you scroll or zoom the arrangement yourself. Starting playback ends the pause.")

;; now-ms of the last hand scroll/zoom, or nil: plain module state, not a
;; kind field, so pausing never repaints anything.
(def follow-paused-ms nil)
;; Whether the song was stopped when follow last ran: going from stopped to
;; playing clears a hand-scroll pause, so Play always follows again.
(def follow-was-stopped true)

;; The click selection. `scenes` are the scene lane's selected events (their
;; start beats) and `rect` its marquee echo while a drag is live. Track-clip
;; selection (spec 9.2 extension): `clips` are the clicked lane's clip ids;
;; `lane` and `clip` are what the lanes draw (-1: none). Selecting in any
;; lane clears the other kind so Backspace is never ambiguous.
(def-kind arr-select
  :key ()
  :state ((scenes '())
          (rect :any :default nil)
          (clips '())
          (lane -1)
          (clip -1)
          ;; The selected rack member item's string id (rack-member-select,
          ;; then song.bound-rack-item), or nil: the widget's :selected-id is
          ;; numeric, so these light through the item's own :selected.
          (rack-item :any :default nil)
          ;; The audio regions effect edits lock (eseq-a921), as last sent
          ;; to the host: the selected regions of one audio lane.
          (lock-ids '())))

;; The host's song selection as the lanes draw it (the lane sync below): the
;; bound clip (takes spec 16.6) and the committed region (region spec 4.4),
;; with the lanes they light.
(def-kind arr-lanes
  :key ()
  :state ((bound-lane -1)
          (bound-clip -1)
          (region-on false)
          (region-lane-a -1)
          (region-lane-b -1)
          (region-a 0)
          (region-b 0)))

;; Live drags. `scene` is the SCENE lane's ghost (spec 9.1): live gesture
;; actions update it only; the terminal :finish-* action lowers to exactly
;; one song primitive via seq-arrangement-action and clears it. A primitive
;; rejection reports in song.edit-error and, because items derive from the
;; committed song, the view snaps back on its own. `track` is the TRACK-lane
;; drag's commit data and `region` the region the pointer is sweeping
;; (region spec 4.4); no render reads either. The rest is the lanes' ghost
;; channel, which wins over the committed region while set: `ghost` is its
;; kind (the widget decoder's: 0 none, 1 move, 2 resize-start, 3 resize-end,
;; 4 marquee rect, 5 region-move), `clip` the clip it moves or resizes.
(def-kind arr-drag
  :key ()
  :state ((scene :any :default nil)
          (track :any :default nil)
          (region :any :default nil)
          (ghost 0)
          (clip -1)
          (time -1)
          (region-a 0)
          (region-b 0)
          (lane-a -1)
          (lane-b -1)))

;; Where a sample dragged over an audio lane would land: lane `lane`
;; (-1: none) from `start` to `end` in beats. The lane draws it only while
;; the drag hovers it, so a drag that leaves or ends needs no clearing.
;; One dragged file also draws its waveform as it decodes: `sample` is its
;; drag preview id (-1: none), `seconds` its length, and `generation` bumps
;; as more of it decodes.
(def-kind arr-drop
  :key ()
  :state ((lane -1)
          (start 0)
          (end 0)
          (sample -1)
          (seconds 0)
          (generation 0)))

;; The rack rows' own gesture state (docs/arrangement-rack-lanes-spec.md
;; §5): the selected rack-lane clip, the lane that owns it and the live drag.
;; A rack lane's :lane-key is (rack-lane-key g), below every track index, so
;; the track lanes' shared selection and ghosts never draw here.
(def-kind arr-rack
  :key ()
  :state ((lane 0)
          (selected -1)
          (drag :any :default nil)))

;; One rack lane's drawn ghost and region highlight, keyed by group id: its
;; own clip drags (ghost 1-3, `clip` at `time`), a region sweep or move over
;; its row (ghost 4/5 over `ghost-a`..`ghost-b`, shifted by `time`), and the
;; committed region when it covers the row (`region-on`, `region-a`..`b`).
(def-kind arr-rack-lane
  :key (gid)
  :state ((ghost 0)
          (clip -1)
          (time -1)
          (ghost-a 0)
          (ghost-b 0)
          (region-on false)
          (region-a 0)
          (region-b 0)))

;; A rack row's context menu: its rack, the rack-lane clip under the pointer
;; (nil: empty lane) and the beats it opened at (raw and bar-snapped).
(def-kind arr-rack-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (group group :default nil)
          (clip :any :default nil)
          (time 0)
          (snapped 0)))

;; Pattern placement is a sticky mode: it stays active across clicks until
;; Command-P toggles it off, Escape cancels it, or the track list changes.
;; `active` holds the tracks and each one's source, captured on activation.
(def-kind arr-placement
  :key ()
  :state ((active :any :default nil)))

;; The scene lane's context menu: the beat it opened at and the span under
;; the pointer, with the beat that span started at then (spans are
;; positional: an edit while the menu is open can put another scene change
;; in the same instance).
(def-kind arr-scene-menu
  :key ()
  :state ((open false)
          ;; Opened on the ruler: the loop menu, not the scene one.
          (ruler false)
          (at :point :default nil)
          (time 0)
          (span scene-span :default nil)
          (span-start 0)))

;; A track lane's context menu: its track, the pattern placement would put,
;; the beat it opened at and the clip under the pointer.
(def-kind arr-pattern-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (track track :default nil)
          (source :any :default nil)
          (time 0)
          (clip clip :default nil)
          ;; The rack member item under the pointer when no clip is.
          (rack-item :any :default nil)))

;; An audio lane's right-click context menu: its track, the beat it opened at,
;; and the audio region under the pointer (nil: empty lane).
(def-kind arr-audio-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (track track :default nil)
          (time 0)
          (region :any :default nil)))

;; Rename modal for an audio region.
(def-kind arr-audio-rename
  :key ()
  :state ((open false)
          (cid -1)
          (draft "")
          (placeholder "")))

;; The narrowest view, in beats: a sixteenth of a beat across the whole lane
;; (Ableton zooms to a few ms), so grid-quantized moves and trims — the grid
;; refines with the zoom — can make micro edits.
(def min-view-duration 0.0625)
(def max-view-duration 1024)
(def view-padding 8)
(def beats-per-bar 4)
(def snap beats-per-bar)
(def header-height 2.6)
;; One cell (~20 px at the default scale) between ruler/loop chrome and the
;; scene lane. The transport-start triangle lives in this gutter.
(def cursor-gutter-height 0.5)
;; Scenes are the arrangement's locators: one slim labeled bar per scene
;; change, right under the ruler and its loop brace.
(def scene-bar-height 1.15)
(def scene-lane-height (+ header-height scene-bar-height))
;; The gutter is the bottom of `header-height`, not on top of it: the scene
;; clips start right below.
(def scene-ruler-band-height header-height)
;; All tracks (MIDI, sampler, instrument, audio, modulator) default to the same
;; lane height and resize in rounded steps down to `collapsed-lane-height`.
(def collapsed-lane-height 1.75)
(def lane-resize-step 0.75)
;; Tall enough for a name and the two automation menus under it.
(def track-lane-height 4.0)
(def max-lane-height 16.0)
;; Timeline borders are drawn inside the widget, in physical pixels, without
;; changing row pitch or the shared ruler/grid alignment. Lanes that stack
;; flush (the track rows) must draw only ONE of the two edges, otherwise two
;; adjacent 1 px borders read as a 2 px seam — see `track-lane`.
(def lane-border-top-color :bg)
(def lane-border-bottom-color :transparent)
(def lane-border-width 3)
;; Vertical distance in CELLS between one track row's top and the next.
;; Track rows stack in a :gap 0 v-stack (see the buffer composition below), so
;; the pitch is exactly the lane height — no gap and no per-row chrome to add.
;; A cross-track region drag converts the widget's `row-delta` (cells) into a
;; count of tracks by dividing by this, so it MUST track the lane height and
;; the v-stack gap; metal_seq_arrangement_region_row_pitch_matches_layout
;; measures the rendered rows and fails if they ever drift apart.
(def track-row-pitch track-lane-height)

;; Per-track lane state, by track id: collapsed to a strip, plus custom
;; expanded height in cells (0 means the default `track-lane-height`), and
;; `resizing` (1 while this track's header separator is being dragged).
;; Collapse and height are saved with the project (`lane-saved-rows`,
;; below); `resizing` is transient.
(def-kind arr-lane
  :key (tid)
  :state ((collapsed false)
          (height 0)
          (resizing 0)))

;; ── Saving lane heights with the project ──
;; Kinds cannot list their instances, so this remembers every track id whose
;; lane was collapsed or resized: those are the lanes a save writes and an
;; open resets before applying what the project carried (track ids repeat
;; across projects, so one project's heights must not leak into the next).
(def-kind arr-lane-store
  :key ()
  :state ((tids '())))

(def touch-lane! (tid)
  (unless (listed? tid arr-lane-store.tids)
    (set! arr-lane-store.tids (cons tid arr-lane-store.tids))))

;; `(tid collapsed height)` per live track's lane off the defaults;
;; collapsed is 1/0 (a printed boolean reads back as a symbol), height 0
;; means the default. Deleted tracks' lanes are dropped from the store here.
(def lane-saved-rows ()
  (let ((live (map |t| t.tid (tracks))))
    (do
      (set! arr-lane-store.tids (filter |tid| (listed? tid live) arr-lane-store.tids))
      (filter (lambda (r) (or (= (nth r 1) 1) (> (nth r 2) 0)))
        (map (lambda (tid)
               (let ((h (arr-lane tid)))
                 (list tid (if h.collapsed 1 0) h.height)))
             arr-lane-store.tids)))))

(def valid-lane-row? (r)
  (and (list? r) (= (len r) 3) (number? (nth r 0)) (number? (nth r 1)) (number? (nth r 2))))

(def restore-lane-rows! (rows)
  (do
    (for-each (lambda (tid)
                (let ((h (arr-lane tid)))
                  (do (set! h.collapsed false) (set! h.height 0) (set! h.resizing 0))))
              arr-lane-store.tids)
    (let ((valid (filter valid-lane-row? (if (list? rows) rows (list)))))
      (do
        (for-each (lambda (r)
                    (let ((h (arr-lane (nth r 0)))
                          (height (nth r 2)))
                      (do
                        (set! h.collapsed (= (nth r 1) 1))
                        (set! h.height (if (> height collapsed-lane-height)
                                         (snap-lane-height height)
                                         0)))))
                  valid)
        (set! arr-lane-store.tids (map (lambda (r) (nth r 0)) valid))))))

(def expanded-lane-height (h)
  (if (> h.height collapsed-lane-height) h.height track-lane-height))

(def lane-collapsed? (t)
  (and (not (= t nil)) (let ((h (arr-lane t.tid))) h.collapsed)))

;; Snap a raw cell height onto the discrete resize ladder anchored at
;; `collapsed-lane-height` (1.75, 2.5, 3.25, 4.0, ... 16.0; the default is 4.0).
(def snap-lane-height (raw)
  (let ((clamped (clamp raw collapsed-lane-height max-lane-height))
        (steps (round (/ (- clamped collapsed-lane-height) lane-resize-step))))
    (+ collapsed-lane-height (* steps lane-resize-step))))

;; Track t's lane height: collapsed strip or expanded (custom or default).
(def lane-height-for (t)
  (cond
    ((= t nil) track-lane-height)
    ((lane-collapsed? t) collapsed-lane-height)
    (else (expanded-lane-height (arr-lane t.tid)))))

(views/def-saved-state "eseq.arrangement.lanes"
  (lambda () (lane-saved-rows))
  (lambda (rows) (restore-lane-rows! rows)))

;; A header-separator drag on track t's lane: what the drag starts from, the
;; height shown and the expanded height a collapse keeps (0: the default).
(def lane-resize-start (t)
  (let ((h (arr-lane t.tid)))
    (do
      (touch-lane! t.tid)
      (set! h.resizing 1)
      (dict :start (lane-height-for t) :restore h.height))))

;; Resize track t's lane to `start` + `rows`, snapped to the ladder. At the
;; minimum the lane collapses (its disclosure flips) and keeps `restore` for
;; the disclosure to expand back to. A snap onto the default stores 0, so the
;; lane follows the default and is not saved as a custom height.
(def resize-lane! (t start restore rows)
  (let ((h (arr-lane t.tid))
        (snapped (snap-lane-height (+ start rows)))
        (height (if (= snapped track-lane-height) 0 snapped)))
    (if (<= snapped collapsed-lane-height)
      (do
        (unless h.collapsed (set! h.collapsed true))
        (unless (= h.height restore) (set! h.height restore)))
      (do
        (when h.collapsed (set! h.collapsed false))
        (unless (= h.height height) (set! h.height height))))))

;; Subtle highlight drawn along a track header's horizontal separator on hover
;; or while resizing that track's height.
(defwidget arr-lane-resize-handle
  :width 1 :height 1
  :state (edge active)
  :shader
  (if (or hit/hover (> active 0))
    (let ((cy (if (> edge 0) 0.78 -0.78)))
      (sdf/fill (sdf/translate 0.0 cy (sdf/rect width 0.22))
        (material :color :mixer-strip-selected-border)))
    (rgba 0 0 0 0)))

;; Interactive horizontal separator overlay for track t (`edge`: 1 for t's
;; bottom seam, -1 for the top seam of the row immediately below t).
(def lane-resize-handle (t edge)
  (let ((h (arr-lane t.tid)))
    (apply box
      :key (str "arr-lane-resize-" t.tid (if (> edge 0) "-bottom" "-top"))
      :width :fill
      :height (if (> edge 0) 0.28 0.18)
      :background "arr-lane-resize-handle"
      :edge edge
      :active #'h.resizing
      :cursor :ns-resize
      (drag-gesture
        :begin (lambda (e) (lane-resize-start t))
        :move (lambda (e s rows cols)
                (resize-lane! t (get s :start) (get s :restore) rows))
        :end (lambda (e s) (set! h.resizing 0))))))

;; A lane's disclosure: a bare chevron in the name block's ink, pointing
;; right when the lane is collapsed and down when it is open. No capsule: the
;; whole box is the target, and hovering darkens the ink.
(defwidget arr-lane-chevron
  :width 1.9 :height 1.15
  :state (collapsed)
  :shader
  ;; Two segments meeting at the tip, by true distance: an even stroke with
  ;; round caps and clean edges at any scale.
  (let ((u (if (> collapsed 0.5) x y))
        (v (abs (if (> collapsed 0.5) y x)))
        ;; from the tip (0.20, 0) to the arm's end (-0.20, 0.40), in (u, v)
        (h (clamp (/ (+ (* -0.40 (- u 0.20)) (* 0.40 v)) 0.32) 0.0 1.0))
        (du (- (- u 0.20) (* -0.40 h)))
        (dv (- v (* 0.40 h)))
        (stroke (- (sqrt (+ (* du du) (* dv dv))) 0.085)))
    (sdf/fill stroke
      (material :color (rgba 0.08 0.08 0.10 (if hit/hover 1.0 0.80))))))

(def lane-collapse-toggle (t)
  (let ((h (arr-lane t.tid)))
    (box :background "arr-lane-chevron"
      :key (str "arr-lane-collapse-" t.tid)
      :width 1.9 :height header-row-height
      :collapsed #'h.collapsed
      :on-click (lambda (event) (do (touch-lane! t.tid) (toggle! h.collapsed))))))

;; Clips are tinted badges (`:item-tint`): a deep tint of the track's color,
;; with the name and the notes in the color itself. `arrangement-bright-clips`
;; swaps the two.

;; Clip title-bar height in cells (region spec 3.1): the move/resize strip
;; above each clip's body. Fixed rather than proportional so clips read the
;; same at any lane height; tune by eye against the Ableton reference.
(def clip-title-bar-height 1.1)
(def clip-label-font-size 10)

(def scene-color () THEME.scene_clip_bg)
(def timeline-background-color :buffer-bg)
(def cursor-color :arrangement-cursor)
;; A track lane's edit cursor (where Cmd+V pastes): a bold line in the
;; theme's ink across the whole lane, clips and waveforms included, as
;; Ableton draws it.
(def track-cursor-color :fg)
(def track-cursor-width 2)

(defcustom arrangement-pinch-zoom 1.5
  :type :number :min 1 :max 32 :step 0.5
  :doc "How far one trackpad pinch zooms the arrangement (1 is the piano roll's rate).")
;; Clip corner radius in CELLS (GarageBand-style rounded clips), so it scales
;; with the UI zoom like the lane heights above. 0 gives the square clips
;; every other timeline host draws.
(def clip-corner-radius 0)
;; Requests one finer candidate from the timeline's zoom-adaptive grid. The
;; widget promotes crowded candidates to a readable aligned interval, and that
;; one resolved interval drives lines, labels, cursor placement, marquee, and
;; resize snapping. Every arrangement lane passes the same value or the ruler
;; and lanes would quantize differently; the piano roll uses the stock density.
(def grid-density 2)
;; ── The header column's geometry ──
;; One layout for every kind of track, Ableton's mirrored (its headers are
;; right of the lanes): meter, mixer controls, the I/O section (when shown),
;; then the name block in the track's color and the return strip against the
;; lane, so a track's name meets its clips. Controls
;; sit in rows of one fixed pitch from the header's top, so they keep their
;; place at any lane height; a taller lane only adds rows below.
;; The rows share the card's height, within these bounds, and are centered in
;; it: no lane height leaves a band of padding under the controls.
(def header-row-min 1.0)
(def header-row-max 1.35)
(def header-row-gap 0.15)
;; The name's row.
(def header-row-height 1.15)
(def header-pad 0.3)
;; Each header is a card, the mixer's strip on its side: `header-inset` of
;; the pane shows around it, and `header-card-pad` is its own padding (the
;; two make up `header-pad`).
(def header-inset 0.1)
(def header-card-pad 0.2)
(def header-card-radius 1)
(def header-slab-radius 5)
(def header-slab-pad 0.12)
(def header-name-width 12.6)
(def header-controls-width 11.6)
;; The override tile at the header's right edge: as wide as the button above
;; it that returns every track.
(def header-return-width 2.6)
(def header-io-width 10.4)

;; Whether the headers show the I/O section (right-click a header; shown
;; unless the project hid it), saved
;; with the project, and that menu.
(def-kind arr-header
  :key ()
  :state ((io true)
          (open false)
          (at :point :default nil)))

(views/def-saved-state "eseq.arrangement.show-io"
  (lambda () (if arr-header.io 1 0))
  (lambda (v) (set! arr-header.io (not (= (views/saved-flag v) false)))))

;; How many control rows (3 at most) a lane `height` cells tall has room for,
;; and how tall each is.
(def header-rows (height)
  (clamp (floor (/ (+ (- height (* 2 header-pad)) header-row-gap)
                   (+ header-row-min header-row-gap)))
    1 3))
(def header-row-size (height rows)
  (min header-row-max
    (/ (- height (* 2 header-pad) (* (- rows 1) header-row-gap)) rows)))

;; The header column's width: the same for every row, so every lane's time
;; axis starts at the same x (spec 4.2).
(def header-width ()
  (+ (* 2 header-pad) 0.3 header-name-width header-controls-width header-return-width (if arr-header.io header-io-width 0)))

;; Back to Arrangement above the tracks' override tiles, in line with them:
;; lit while any of them is; a click clears them all.
(def arrangement-return-button ()
  (subtree :key "arr-back-to-arrangement-row"
    (h-stack :gap 0
      (box :key "arr-back-to-arrangement"
        :width header-return-width :height 1.8
        :on-click |x y r| (eseq.transport/back-to-arrangement!)
        (eseq.transport/back-to-arrangement-icon :width header-return-width :height 1.8 :active #'song.overriding))
      (box :width (+ (* 2 header-inset) 0.35) :height 1))))

;; Whether lane i is within lanes a..b (inclusive, either order).
(def lane-in? (i a b)
  (and (>= i (min a b)) (<= i (max a b))))

;; ── Per-lane channels ──────────────────────────────────────────────────────

;; Lane i's click selection is clip clip-id (-1 for none).
(def select-lane-clip! (i clip-id)
  (set! arr-select.lane i)
  (set! arr-select.clip clip-id))

;; Regions `ids` of audio lane i are what effect edits lock (i -1: none):
;; with them selected, turning an effect knob p-locks the regions instead
;; of moving the track's one value (eseq-a921). Only "none again" is
;; skipped: the host drops a deleted or undone region from its copy on its
;; own, so re-selecting the same ids must still be sent.
(def set-lock-regions! (i ids)
  (unless (and (empty? ids) (empty? arr-select.lock-ids))
    (set! arr-select.lock-ids ids)
    (host-command "audio-lock-select"
      (if (< i 0) (dict :ids '()) (dict :track i :ids ids)))))

;; No clip is clicked on any lane.
(def deselect-clips! ()
  (set-lock-regions! -1 '())
  (set! arr-select.clips '())
  (set! arr-select.rack-item nil)
  (set! arr-rack.selected -1)
  (select-lane-clip! -1 -1))

(def clear-ghost! ()
  (set! arr-drag.ghost 0))

;; Lane i's ghost for clip clip-id: a move (1) or an edge resize (2, 3) to
;; `time`.
(def ghost-clip! (i kind clip-id time)
  (set! arr-drag.lane-a i)
  (set! arr-drag.lane-b i)
  (set! arr-drag.clip clip-id)
  (set! arr-drag.time time)
  (set! arr-drag.ghost kind))

(def clear-region-ghost! ()
  (set! arr-drag.region nil)
  (clear-ghost!)
  (each (arr-groups) |g|
    (let ((h (rack-lane-state g)))
      (when (>= h.ghost 4) (set! h.ghost 0)))))

;; The region the pointer sweeps (nil: none), drawn as a ghost rect over the
;; lanes it spans: 4 for a marquee sweep, 5 for a region move, whose `delta`
;; shifts the region and the clips it covers. Its ends are row keys
;; (`:row-a`, `:row-b`), so it can start or end on a rack row; the track
;; lanes draw the tracks between them and each rack lane in between mirrors
;; the same ghost.
(def ghost-region! (region kind delta)
  (if (= region nil)
    (clear-region-ghost!)
    (let ((start (get region :start))
          (end (get region :end))
          (top (min (get region :row-a) (get region :row-b)))
          (bottom (max (get region :row-a) (get region :row-b))))
      (set! arr-drag.region (merge region :start (+ start delta) :end (+ end delta)))
      ;; A rack row sits above its first member's row, so a region ending on
      ;; one stops at the track before it. A region on rack rows alone covers
      ;; no track: -1/-1 (as region-lane-a/-b), which no track lane owns.
      (let ((lane-a (row-key-track top))
            (lane-b (- (row-key-track bottom) (if (row-key-rack? bottom) 1 0)))
            (tracks? (<= lane-a lane-b)))
        (set! arr-drag.lane-a (if tracks? lane-a -1))
        (set! arr-drag.lane-b (if tracks? lane-b -1)))
      (set! arr-drag.region-a start)
      (set! arr-drag.region-b end)
      (set! arr-drag.time delta)
      (set! arr-drag.ghost kind)
      (each (arr-groups) |g|
        (let ((h (rack-lane-state g))
              (keys (group-keys g)))
          (if (and (<= top (first keys)) (<= (nth keys 1) bottom))
            (do
              (set! h.ghost-a start)
              (set! h.ghost-b end)
              (set! h.time delta)
              (set! h.ghost kind))
            (when (>= h.ghost 4) (set! h.ghost 0))))))))

;; ── Shared time axis (spec 5.1) ────────────────────────────────────────────

;; The furthest beat there is anything to look at. While a capture runs the
;; committed song end can still be BEHIND the recording (it is zero for a
;; whole-song capture), and clamping the view to it pinned the arrangement at
;; bar 1 with no way to scroll after the playhead. The record head is the
;; honest extent for as long as the recording is the content; it reads 0 when
;; no capture is running, so nothing else changes.
(def scroll-extent ()
  (max song.end
    song.pending-head
    ;; Open-ended playback runs PAST the end (jam room, unified-transport
    ;; spec 4.2); the playhead is the honest extent out there. Reads 0
    ;; while stopped, so the parked view is unchanged.
    (if (= song.mode "stopped") 0 song.position)))

(def max-view-start (duration)
  (max 0 (- (+ (scroll-extent) view-padding) duration)))

(def set-view-start (start duration)
  (set! arr-view.start
    (max 0 (min (max-view-start duration) start))))

;; Where in the window a page puts the playhead (0 left edge, 1 right): a
;; third in, so more of what is coming is on screen than what has passed.
(def follow-anchor 0.33)

;; Page the view to the playhead only when it leaves the window (runs off
;; the right edge, or a loop wraps it back before the left one), unless
;; follow is off or a hand scroll is still inside its cooloff. While the
;; playhead is on screen the view never moves. It bypasses set-view-start's
;; extent clamp on purpose: that clamp ends the view a padding past the
;; playhead, which would pin the playhead to the right edge.
(def follow-playhead ()
  ;; Read the position FIRST, unconditionally: the subtree reruns only on
  ;; what its last run read, so a run that bailed inside the cooloff before
  ;; reading it would never run again and follow would never come back.
  (let ((pos song.position)
        (stopped (= song.mode "stopped")))
    (when (and follow-was-stopped (not stopped))
      (set! follow-paused-ms nil))
    (set! follow-was-stopped stopped)
    (when (and arrangement-follow-playhead
            (not stopped)
            (or (< pos arr-view.start)
              (>= pos (+ arr-view.start arr-view.duration)))
            (or (= follow-paused-ms nil)
              (>= (- (now-ms) follow-paused-ms)
                (* 1000 arrangement-follow-cooloff))))
      (set! arr-view.start
        (max 0 (- pos (* follow-anchor arr-view.duration)))))))

;; Zoom by the event's factor around its anchor time, which keeps its place
;; on screen.
(def set-zoom (event)
  (let ((start arr-view.start)
        (duration arr-view.duration)
        (next-duration (max min-view-duration
                         (min max-view-duration
                           (/ duration (or (get event :factor) 1)))))
        (anchor (or (get event :anchor-time) start))
        (anchor-ratio (if (<= duration 0)
                        0.5
                        (max 0 (min 1 (/ (- anchor start) duration))))))
    (set! arr-view.duration next-duration)
    ;; The time under the pointer stays under it (Ableton): no clamp to
    ;; the song's extent, which would drag a zoom aimed past the last clip
    ;; back toward it on every step.
    (set! arr-view.start (max 0 (- anchor (* anchor-ratio next-duration))))))

(def set-cursor (time track)
  (unless (= time nil)
    (let ((beat (max 0 time)))
      (set! arr-view.cursor-time beat)
      (set! arr-view.cursor-track track)
      ;; Mirror into Rust (region spec 5.3): Cmd-V is handled Rust-side and
      ;; pastes at the cursor, so the paste target cannot live only here.
      (seq-song-set-arr-cursor beat track))))

;; The lane that owns the cursor shows it; every other lane passes nil.
(def lane-cursor-time (track)
  (when (= arr-view.cursor-track track) arr-view.cursor-time))

;; Shared view-action routing (spec 5.2): every lane funnels scroll/zoom
;; into the one shared time axis, regardless of which lane the pointer is
;; over. `:lane-scroll`/`:delta-lanes` are ignored per spec 4.2 — vertical
;; navigation belongs to the track scroll container.
(def view-action (event)
  (set! follow-paused-ms (now-ms))
  (match event.type
    :scroll-view
    ;; An absolute start (0 included) wins over a delta.
    ;; A view a zoom left past the song's extent scrolls back from there
    ;; rather than snapping: only scrolling further right is held back.
    (let ((start (get event :view-start))
          (next (if (= start nil) (+ arr-view.start (or (get event :delta-time) 0)) start))
          (limit (max (max-view-start arr-view.duration) arr-view.start)))
      (set! arr-view.start (max 0 (min limit next))))
    :zoom-view
    (set-zoom event)))

(def view-action? (event)
  (or (= event.type :scroll-view)
      (= event.type :zoom-view)))

;; ── Items from the song (spec 6/8) ─────────────────────────────────────────

(def scene-name (s)
  (if (= s nil) "" s.name))

(def pattern-label (pid) (str "Pattern " pid))

;; A clip's or a captured launch's cell as its label (nil: a take's).
(def cell-label (cell)
  (pattern-label (if (= cell nil) "" cell.pid)))

;; The scene lane's ghost kind.
(def ghost-kind ()
  (let ((ghost arr-drag.scene))
    (when ghost (get ghost :kind))))

;; Scene-lane gestures address a scene EVENT, whose identity is its start
;; beat (lane spec 12: every span IS a scene event, so there is no ambiguity
;; left to resolve).
(def ghost-event? (kind beat)
  (and (= (ghost-kind) kind)
    (= (get arr-drag.scene :beat) beat)))

;; Ghost overlay for one scene span (spec 9.1 live preview): a move ghost
;; shifts its event's span; a resize ghost moves the boundary shared by the
;; resized span's end and the next event's start.
(def scene-span-start (spans index start)
  (if (ghost-event? :move start)
    (get arr-drag.scene :start)
    (if (and (> index 0)
          (let ((previous (nth spans (- index 1))))
            (ghost-event? :resize previous.start)))
      (get arr-drag.scene :end)
      start)))

(def scene-span-end (start end)
  (if (ghost-event? :move start)
    (+ (get arr-drag.scene :start) (- end start))
    (if (ghost-event? :resize start)
      (get arr-drag.scene :end)
      end)))

(def row-selected? (id)
  (listed? id arr-select.scenes))

;; Scene-lane items (lane spec 12): ONE span per scene EVENT, running to the
;; next event (song.spans derives the end). A clip edge on any track can no
;; longer split this lane, so every span is labeled.
(def scene-row-items ()
  (let ((spans song.spans)
        ;; The scene identity is the performer's while scene-latched: dim
        ;; the lane like any overridden track (rev 4).
        (color (scene-color)))
    (map |index|
      (let ((span (nth spans index)))
        (dict
          :id span.start
          :lane 0
          :start (scene-span-start spans index span.start)
          :end (scene-span-end span.start span.end)
          :label (scene-name span.scene)
          :kind :scene
          :selected (row-selected? span.start)
          :dimmed song.scene-latched
          :color color))
      (range 0 (len spans)))))

(def scene-items ()
  (append
    (scene-row-items)
    (if (= (ghost-kind) :create)
      (list (dict
              :id :ghost-create
              :lane 0
              :start (get arr-drag.scene :start)
              :end (get arr-drag.scene :end)
              :kind :scene
              :label (scene-name transport.scene)
              :color (list 0.72 0.76 0.82)))
      '())
    ;; Launches captured so far, filling in the scene lane as you perform
    ;; (realtime feedback spec 3.1). Defined below with the rest of the
    ;; provisional surface.
    (pending-scene-items)))

;; Song end, with the content-length drag ghost applied so the end marker
;; previews in every lane while dragging (spec 9.3).
;; While a capture runs past the old song end the marker follows the record
;; head: that IS where the song will end once the take commits (the splice
;; extends `end_beat` to the Stop beat), so leaving it behind would draw the
;; recording as if it fell outside the song.
(def content-length ()
  (if (= (ghost-kind) :end)
    (get arr-drag.scene :length)
    (scroll-extent)))

;; f folded over every stored clip of every track, from init.
(def fold-clips (f init)
  (reduce |acc t|
      (reduce f acc (if (audio-track? t) (or t.audio-regions '()) t.clips))
    init (tracks)))

;; f folded over every committed rack-lane clip's start and end, from init.
(def fold-rack-spans (f init)
  (reduce |acc g| (reduce |acc c| (f acc (get c :start) (get c :end)) acc g.arr-clips)
    init (clip-racks)))

;; The furthest beat any stored clip, track or rack lane, runs to (0 when the
;; lanes are empty).
(def last-clip-end ()
  (fold-rack-spans |acc start end| (max acc end) (fold-clips |acc c| (max acc c.end) 0)))

;; App::arr_set_end rejects an end AT or before the last scene change, and an
;; end before the last clip's end (spec 9.3). The clamp has to stay strictly
;; inside both boundaries: the widget clamps inclusively, so a min that equals
;; the last scene start hands the primitive the one value it refuses and the
;; drag comes back as an error banner instead of a clamp.
(def content-length-min ()
  (let ((spans song.spans))
    (max 1 (last-clip-end)
      (if (empty? spans)
        0
        (let ((last (nth spans (- (len spans) 1))))
          (+ last.start 1))))))

;; An :rgb value as the (r g b) list timeline items take.
(def rgb-list (c)
  (map |k| (rgb-part c k) (range 0 3)))

;; An (r g b) list scaled by k, each part at most 1.
(def scale-rgb (color k)
  (map |part| (min 1 (* k part)) color))

(def track-color (i)
  (let ((t (track i)))
    (if (= t nil) (list 0.34 0.48 0.98) (rgb-list t.color))))

;; Every audible span is a clip now (lane spec 6.2), so there is exactly one
;; clip tint: the track color lifted slightly. The lift is multiplicative, not
;; a lerp toward white: mixing in white desaturated the track color into
;; pastel, so arrangement clips no longer read as the same color the session
;; grid and piano roll use for the track.
(def clip-color (i)
  (scale-rgb (track-color i) 1.15))

;; The STORED clips of one track lane (lane spec 12): already merged, with
;; real ids — the view derives nothing, and every clip has a source. A stretch
;; of lane with no clip is silence and draws as empty.
(def track-clips (i)
  (let ((t (track i)))
    ;; An audio track's scene patterns play nothing (audio-tracks spec
    ;; §9.3), so any clip scene stamping left on its lane is not shown or
    ;; edited: the lane is its regions.
    (if (or (= t nil) (audio-track? t)) '() t.clips)))

;; ── Audio regions (docs/audio-tracks-spec.md §8.1) ─────────────────────────
;; An audio track's lane holds its regions (`t.audio-regions`, host maps with
;; :cid :start :end :name :sample :offset :span ...). Region ids come from the
;; clip-id allocator, so the lanes' shared selection and ghost channels
;; address them like clips.

(def audio-regions (i)
  (let ((t (track i)))
    (if (audio-track? t) (or t.audio-regions '()) '())))

(def find-audio-region (i id)
  (first (filter |r| (= r.cid id) (audio-regions i))))

(def real-region-ids (i ids)
  (filter |id| (not (= (find-audio-region i id) nil)) (or ids '())))

(def find-track-clip (i clip-id)
  (first (filter |c| (= c.cid clip-id) (track-clips i))))

;; The ids from a :select that name a REAL stored clip. Provisional recording
;; items (realtime feedback spec 3.4) carry no id, so selecting one selects
;; nothing — and every other gesture already resolves through
;; find-track-clip, which cannot match them either.
(def real-clip-ids (i ids)
  (filter |id| (not (= (find-track-clip i id) nil)) ids))

;; Same guard for the scene lane, whose item ids are scene-event start beats.
(def real-scene-ids (ids)
  (let ((starts (map |span| span.start song.spans)))
    (filter |id| (listed? id starts) ids)))

;; A take clip (else a pattern clip).
(def take? (c) (>= c.take 0))

;; ── MIDI content (spec 7.1) ────────────────────────────────────────────────
;; A clip's notes arrive flattened (`c.note-dots`: the host flattens each
;; clip once, not on every lane re-render). The provisional capture content
;; below still carries raw (time transpose velocity duration) events, so it
;; flattens here, the same way: normalized (offset, value) dots — a
;; snapshot-time preview, deliberately impressionistic at arrangement zoom.

(def dot-cap 256)

;; Vertical placement: spread the pattern's own transpose range across the
;; item rect (single-pitch patterns sit mid-rect).
(def dot-value (note lo hi)
  (if (= hi lo)
    0.5
    (+ 0.15 (* 0.7 (/ (- note lo) (- hi lo))))))

;; Note length in steps (4th event element, region spec 3.2). Older/short
;; event rows degrade to a point dot rather than erroring.
(def event-duration (event)
  (if (< (len event) 4)
    0
    (max 0 (or (nth event 3) 0))))

;; Cap dots per item at dot-cap, densest-first: events collapse
;; into 1/cap-wide time buckets (one dot per bucket), so dense clusters thin
;; out first while isolated events always survive. Events arrive step-ordered.
;; Only events inside the step window [from, from + span) are shown,
;; normalized to the window — a re-anchored take renders the slice it
;; actually plays.
(def windowed-dots (all-events from span)
  (let ((events (filter |event| (and (>= (nth event 0) from)
                                     (< (nth event 0) (+ from span)))
                  all-events))
        (notes (map |event| (nth event 1) events)))
    (unless (empty? events)
      (let ((lo (reduce |acc note| (min acc note) (first notes) notes))
            (hi (reduce |acc note| (max acc note) (first notes) notes)))
        ;; Accumulate with cons + one final reverse: `append` copies the
        ;; whole accumulated list per event, which is quadratic at the
        ;; 256-dot cap.
        (reverse
          (get
            (reduce |acc event|
              (let ((offset (max 0 (min 0.999 (/ (- (nth event 0) from) span))))
                    (bucket (floor (* offset dot-cap))))
                (if (= bucket (get acc :last))
                  acc
                  (dict :last bucket
                    :dots (cons (dict :offset offset
                                  :value (dot-value (nth event 1) lo hi)
                                  ;; Real note length normalized to the
                                  ;; drawn window, clamped so a note never
                                  ;; paints past the item's end.
                                  :width (max 0
                                           (min (- 1 offset)
                                             (/ (event-duration event) span))))
                            (get acc :dots)))))
              (dict :last -1 :dots '())
              events)
            :dots))))))

;; One whole source (a pattern cycle) of `num-steps` steps as dots.
(def pattern-dots (events num-steps)
  (windowed-dots events 0 (max 1 num-steps)))

;; True drawn end of a take clip (takes spec 11.3): a take is finite and
;; never loops, so the item ends at min(clip end, start + remaining take
;; length at this clip's offset). A clip extending past the take's end is the
;; silent tail — it renders as empty lane, matching what plays.
(def take-clip-end (c)
  (if (or (<= c.length 0) (<= c.num-steps 0))
    c.end
    (let ((step-beats (/ c.length c.num-steps))
          (remaining-steps (max 0 (- c.num-steps c.offset))))
      (min c.end (+ c.start (* remaining-steps step-beats))))))

;; One repetition's length relative to the clip span (widget :cycle key).
;; This is deliberately allowed above 1: a clip shorter than its pattern
;; shows only the source window it actually plays instead of squeezing the
;; whole pattern into the clip.
(def clip-cycle (c)
  (let ((span (- c.end c.start)))
    (if (and (> c.length 0) (> span 0))
      (/ c.length span)
      1)))

;; A pattern clip's dots are its whole source cycle, tiled and phased by the
;; widget; a take clip's are already the exact step window it plays,
;; normalized to the drawn item, so they start at phase zero and never
;; repeat (takes spec 11.3).
(def clip-content (c)
  (unless (empty? c.note-dots)
    (if (take? c)
      (dict :dots c.note-dots :cycle 1 :phase 0 :wrap false)
      (dict :dots c.note-dots
        :cycle (clip-cycle c)
        :phase (if (<= c.num-steps 0) 0 (/ c.offset c.num-steps))
        ;; The widget's live start-edge ghost wraps a pattern's phase and
        ;; clamps a take's at zero (takes spec 8).
        :wrap true))))

(def track-clip-label (c)
  (if (take? c)
    ;; Take ids are zero-based internally; their default user-facing names
    ;; and every other take badge are one-based.
    (str "Take " (+ c.take 1))
    (cell-label c.cell)))

;; ── Per-lane override dim (unified-transport rev 4, Ableton-style) ────────
;; A latched lane's committed clips recede (`:dimmed`): the arrangement is NOT what you
;; hear on that lane until Back to Arrangement. Per-track, not global —
;; un-latched lanes keep playing (and showing) the arrangement at full color.
(def lane-latched? (i)
  (let ((t (track i)))
    (and (not (= t nil)) t.latched)))

;; Rack g's row speaks for all its members: it recedes once none of them
;; plays the rack lane any more.
(def rack-latched? (g)
  (and (not (empty? g.tracks))
    (empty? (filter |t| (not (lane-latched? t.index)) g.tracks))))

;; Track-lane items (lane spec 12): the stored clips, and nothing else. A gap
;; between clips produces NO item — the lane really is silent there.
(def track-clip-items (i)
  (let ((color (clip-color i))
        (dimmed (lane-latched? i)))
    (map |c|
      (dict
        :id c.cid
        :lane 0
        :start c.start
        ;; Take items clamp to the take's true remaining length (takes spec
        ;; 11.3) — the clip may extend past the take's end, but that tail is
        ;; silent and draws as empty lane.
        :end (if (take? c) (take-clip-end c) c.end)
        :kind :midi
        :label (track-clip-label c)
        :content (clip-content c)
        :dimmed dimmed
        :color color)
      (track-clips i))))

;; ── Provisional capture content (realtime feedback spec 3) ────────────────
;; song.pending-* is the recording IN FLIGHT: the pending take lanes and the
;; launches captured so far, present only while arrangement capture is
;; running and emptied on stop, cancel and failure alike. Its items are drawn
;; and never edited — provisional content has no clip id yet, so it appears
;; nowhere in track-clips and no gesture can resolve one. That is the same
;; items-for-drawing vs clips-for-editing split the ghost preview uses
;; (spec 3.4).

;; Provisional items wear the SAME tint and labels as the committed clips
;; they are about to become: a capture preview whose whole job is to show
;; where the music is landing should not be a differently-coloured stand-in
;; for it. What marks them as in-flight is that they are growing under the
;; playhead, not a paint job.

;; Provisional lanes carry raw events in clip.events' shape, so they go
;; through the windowed-dots pipeline.
;;
;; The window is the recorded content (`num-steps` steps of `length` beats,
;; stretched to cover a note that starts at its very end), and `:cycle-beats`
;; pins it to beats: the timeline sizes the cycle against the item's span as
;; it grows to the playhead, so the dots keep their beat positions instead of
;; stretching across an ever-wider rect. A take never loops (`:wrap false`),
;; so the span past the last note is honestly empty.
(def pending-window-steps (lane)
  (max 1 lane.num-steps
    (if (empty? lane.events)
      0
      (+ 1 (nth (nth lane.events (- (len lane.events) 1)) 0)))))

(def pending-content (lane)
  (let ((window (pending-window-steps lane))
        (dots (windowed-dots lane.events 0 window)))
    (unless (or (empty? dots) (<= lane.num-steps 0))
      (dict :dots dots
        :cycle-beats (* window (/ lane.length lane.num-steps))
        :phase 0 :wrap false))))

;; Whether pending row p (a lane or a launch) is on track lane i.
(def on-lane? (p i)
  (and (not (= p.track nil)) (= p.track.index i)))

;; No :id — the one thing that would make a provisional item addressable.
;; The take has no TakeId until the stop-commit registers it, so the label
;; cannot name a number yet.
(def pending-track-items (i)
  (let ((color (clip-color i)))
    (map |lane|
      (dict
        :lane 0
        :start lane.start
        ;; The music it holds so far, never the record head: the timeline
        ;; grows it to the playhead (see pending-span-items).
        :end (+ lane.start (max 0 lane.length))
        :kind :midi
        :label "Take"
        :content (pending-content lane)
        ;; Once a launch takes the lane the take is its notes, and the
        ;; pattern after them shows.
        :grow (not (= lane.growing false))
        :color color)
      (filter |lane| (on-lane? lane i) song.pending-lanes))))

;; ── Provisional launch clips ──────────────────────────────────────────────
;; What each captured launch put on a TRACK lane: a clip-launched pattern, or
;; the scene's cell pattern on every lane a captured scene change claimed.
;; These are the clips the stop-commit will write, so they preview the same
;; way — a looping pattern tiled over its span.

;; The fraction of a `span`-beat item one `length`-beat cycle covers (1 when
;; either is empty).
(def span-cycle (length span)
  (if (and (> length 0) (> span 0)) (/ length span) 1))

(def pending-launch-content (launch span)
  (let ((dots (pattern-dots launch.events launch.num-steps)))
    (unless (empty? dots)
      (dict :dots dots
        :cycle (span-cycle launch.length span)
        ;; The growing last launch has no span: the timeline sizes its cycle
        ;; from beats against the playhead.
        :cycle-beats launch.length
        :phase 0))))

;; The captured launches `rows` as items, `(item row end)` each. A launch's
;; span runs to the next one's start; the last one is still being recorded,
;; so it is pushed with no span and marked `:grow`, and the timeline stretches
;; it to the playhead at paint time (hiding it until the playhead reaches it).
;; A row `item` gives nil for is not drawn: it only ends the one before.
;; Nothing here reads the record head: it moves every 16th, and reading it
;; would rerun every lane holding a capture, rebuilding all its items, at
;; that rate for as long as the capture runs.
(def pending-span-items (rows item)
  (filter |x| (not (= x nil))
    (map |index|
      (let ((row (nth rows index))
            (last? (= (+ index 1) (len rows)))
            (end (if last? row.start (let ((next (nth rows (+ index 1)))) next.start))))
        (when (or last? (> end row.start))
          (let ((drawn (item row end)))
            (when drawn (merge drawn :grow last?)))))
      (range 0 (len rows)))))

(def pending-launch-items (i)
  (let ((color (clip-color i)))
    (pending-span-items (filter |launch| (on-lane? launch i) song.pending-launches)
      |launch end| (when (> launch.num-steps 0)
                     (dict
                       :lane 0
                       :start launch.start
                       :end end
                       :kind :midi
                       :label (cell-label launch.cell)
                       :content (pending-launch-content launch (- end launch.start))
                       :color color)))))

(def pending-scene-items ()
  (pending-span-items song.pending-scenes
    |launch end| (when launch.scene
                   (dict
                     :lane 0
                     :start launch.start
                     :end end
                     :kind :scene
                     :label (scene-name launch.scene)
                     :color (scene-color)))))

;; A rack member's rack-lane patterns first (its own clips override them),
;; then committed clips, provisional content on top (spec 3.4). Recorded
;; takes last of all: the stop-commit paints them OVER whatever the launches
;; put on the lane, so the preview stacks the same way.
(def track-items (i)
  (append (rack-member-items i)
    (track-clip-items i)
    (pending-launch-items i)
    (pending-track-items i)))

;; Selection surface for one lane, as the lane draws it (for handlers and
;; tests): only the owning track shows its click selection; the bound clip
;; (takes spec 16.6) is the host's persistent timeline state, so it carries
;; the highlight after a view switch.
(def lane-selection (i)
  (let ((selected (if (= arr-select.lane i) arr-select.clip -1))
        (bound (if (= arr-lanes.bound-lane i) arr-lanes.bound-clip -1)))
    (append
      (if (>= selected 0) (list selected) '())
      (if (and (>= bound 0) (not (= bound selected))) (list bound) '()))))

;; ── Region selection (region spec 4) ───────────────────────────────────────

;; Drag capture is per widget instance, so a cross-track marquee never reaches
;; the lanes it sweeps over: the originating lane reports the pointer's
;; VERTICAL TRAVEL (`:row-delta`, cells, signed and unclamped) and the host
;; reconstructs the track span from it (spec 4.2).

;; A region's ends are ROWS of the track list, each one number in top-to-
;; bottom order (docs/arrangement-rack-lanes-spec.md §5): 2i+1 for track i's
;; row, 2m for the rack row drawn above its rack's first member m.
(def track-row-key (i) (+ (* 2 i) 1))
(def rack-row-key (g) (* 2 (rack-first-member g)))
(def row-key-track (k) (floor (/ k 2)))
(def row-key-rack? (k) (= k (* 2 (row-key-track k))))

;; The visible rows' keys, top to bottom. A plain group's row (or a rack's
;; without clips) is no lane of its own: closed, it is its first track, which
;; it hides; open, it is the row below it, so a drag crossing it goes on into
;; the group.
(def arr-row-keys () (row-keys-of (arr-row-items)))

(def row-keys-of (items)
  (reduce |keys item| (cons (row-item-key item keys) keys) '() (reverse items)))

(def row-item-key (item below)
  (let ((rack (get item :rack))
        (g (get item :group)))
    (cond
      ((not (= rack nil)) (rack-row-key rack))
      ((= g nil) (track-row-key (get item :track)))
      ((or g.collapsed (empty? below)) (track-row-key (group-first-track g)))
      (else (first below)))))

;; Where the row with key `key` is in `rows`: the last with it, since an open
;; group's row has the key of the one below.
(def row-ordinal (rows key)
  (let ((from-end (index-of (reverse rows) key)))
    (if (< from-end 0) -1 (- (len rows) 1 from-end))))

;; The far end of a region drag that started on row `key`: convert the
;; vertical travel to a count of rows, step that many places through the
;; visible rows, and return that row's key. Collapsed tracks are simply
;; absent from that order, so a region drag always spans visible rows, and
;; one that runs off the top or bottom selects out to the edge.
(def region-other-row (key row-delta)
  (let ((items (arr-row-items))
        (rows (row-keys-of items))
        (ordinal (row-ordinal rows key)))
    (if (< ordinal 0)
      key
      (nth rows (row-at-offset (map row-item-height items) ordinal (or row-delta 0))))))

;; A visible row's height in cells (group rows keep the stock lane height).
(def row-item-height (item)
  (let ((i (get item :track)))
    (if (= i nil) track-lane-height (lane-height-for (track i)))))

;; The row a drag lands on that started at the middle of row `ordinal` and
;; travelled `delta` cells, given every row's height: rows differ (audio
;; lanes stand taller, collapsed ones shrink), so travel is measured against
;; the rows it actually crosses. One that runs off either end selects out to
;; the edge.
(def row-at-offset (heights ordinal delta)
  (let ((top (reduce |acc k| (+ acc (nth heights k)) 0 (range ordinal)))
        (y (+ top (* 0.5 (nth heights ordinal)) delta))
        ;; Walk the rows down to the first whose bottom is below y.
        (walk (reduce |acc h|
                  (if (get acc :done)
                    acc
                    (let ((bottom (+ (get acc :edge) h)))
                      (if (< y bottom)
                        (dict :done true :row (get acc :row) :edge bottom)
                        (dict :done false :row (+ (get acc :row) 1) :edge bottom))))
                (dict :done false :row 0 :edge 0)
                heights)))
    (if (< y 0) 0 (min (get walk :row) (- (len heights) 1)))))

;; region-other-row from track i's row, as the track it lands on (a rack
;; row answers its first member).
(def region-other-track (i row-delta)
  (row-key-track (region-other-row (track-row-key i) row-delta)))

(def region-from-row (key event)
  (dict
    :row-a key
    :row-b (region-other-row key (get event :row-delta))
    :start (get event :time-a)
    :end (get event :time-b)))

(def region-from-event (i event)
  (region-from-row (track-row-key i) event))

;; The region from `start` to `end` over every visible row (nil when none is
;; visible).
(def visible-region (start end scene-lane)
  (let ((rows (arr-row-keys)))
    (unless (empty? rows)
      (dict
        :row-a (first rows)
        :row-b (nth rows (- (len rows) 1))
        :start start
        :end end
        :scene-lane scene-lane))))

;; Scene-lane marquees select the time span across EVERY visible track
;; (spec 4.2): the scene lane spans the whole arrangement, so its vertical
;; travel carries no track information.
(def region-all-tracks (event)
  (visible-region (get event :time-a) (get event :time-b) true))

;; The committed region's first and last lanes (track positions); -1 when it
;; spans only rack rows.
(def region-lane-a (r) (if (empty? r.tracks) -1 (let ((t (first r.tracks))) t.index)))
(def region-lane-b (r)
  (if (empty? r.tracks) -1 (let ((t (nth r.tracks (- (len r.tracks) 1)))) t.index)))

;; The committed region's rows, as a ghost-region! region over `start`..`end`.
(def committed-region-rows (r)
  (let ((keys (append (map |t| (track-row-key t.index) r.tracks)
                (map |g| (rack-row-key g) r.racks))))
    (dict :row-a (reduce |acc k| (min acc k) (first keys) keys)
      :row-b (reduce |acc k| (max acc k) (first keys) keys)
      :start r.start :end r.end :scene-lane r.scene-lane)))

;; The scene-lane bit (lane spec 8): a marquee swept in the scene lane
;; copies/pastes/deletes the scene EVENTS inside it as well as the clips,
;; which a track-lane marquee covering the same rectangle never does.
(def region-commit (region)
  (clear-region-ghost!)
  (drop-push-selection!)
  (let ((row-a (when region (get region :row-a)))
        (row-b (when region (get region :row-b)))
        (a (when region (track (row-key-track row-a))))
        (b (when region (track (row-key-track row-b)))))
    (if (or (= a nil) (= b nil))
      (clear-region!)
      (select-region! a b (get region :start) (get region :end)
        :scene-lane (= (get region :scene-lane) true)
        :rack-a (row-key-rack? row-a)
        :rack-b (row-key-rack? row-b)))))

;; Clicking a clip's title bar is BOTH gestures: it binds the track's sound to
;; the clip AND selects the clip's span as a one-track region, so the body
;; lights up exactly like a swept region does and copy/delete have a target
;; (Ableton; song.bound-clip does both). A free marquee, which names no single
;; clip, still releases the binding — and so does a click on a BACKDROP ghost
;; (negative id, lane spec 12): a gap is not a clip, so there is nothing to
;; bind or select.
(def select-clip (c)
  (drop-push-selection!)
  (set! song.bound-clip c)
  (when (= c nil) (clear-region!)))

;; Cmd+A (Ableton): select EVERYTHING as one region — every visible track
;; over [first clip or scene event start, last clip or scene event end). A
;; region is the thing copy/duplicate/delete already act on, so this needs no
;; new verb. It carries the scene-lane bit (lane spec 8), so the scene events
;; inside go with the clips: Cmd+A + Backspace empties the song.
;; Returns nil when the song holds no clips so the caller can say so.
(def clip-span-all-tracks ()
  (let ((hi (fold-rack-spans |acc start end| (max acc end)
              (fold-clips |acc c| (max acc c.end) -1))))
    (unless (< hi 0)
      ;; Seeded with `hi`, so the min is a real clip start, never the seed.
      (dict :start (max 0 (fold-rack-spans |acc start end| (min acc start)
                            (fold-clips |acc c| (min acc c.start) hi)))
        :end hi))))

;; The clip span widened to every scene event and recorded scene push; nil
;; when the song holds none of them.
(def everything-span ()
  (let ((clips (clip-span-all-tracks))
        (spans song.spans)
        (pushes (or song.pushes '()))
        ;; Both lanes are in time order (scene spans contiguous, pushes never
        ;; overlapping), so their first and last entries bound them.
        (scene-span
          (unless (empty? spans)
            (let ((a (first spans)) (b (nth spans (- (len spans) 1))))
              (dict :start a.start :end b.end))))
        (push-span
          (unless (empty? pushes)
            (let ((a (first pushes)) (b (nth pushes (- (len pushes) 1))))
              (dict :start a.start :end b.end)))))
    (reduce |acc span|
      (cond
        ((= span nil) acc)
        ((= acc nil) span)
        (else (dict :start (min (get acc :start) (get span :start))
                :end (max (get acc :end) (get span :end)))))
      nil
      (list clips scene-span push-span))))

(def select-all-clips ()
  (let ((span (everything-span))
        (region (when span (visible-region (get span :start) (get span :end) true))))
    (if (= region nil)
      false
      (do
        (set! arr-select.scenes '())
        (set! arr-select.rect nil)
        (deselect-clips!)
        (region-commit region)
        true))))

;; Any other selection gesture drops the region: the two are mutually
;; exclusive (spec 4.1). Clip selection additionally clears it host-side, so
;; this is really about the in-flight ghost and the scene-row path.
(def drop-region! ()
  (clear-region-ghost!)
  (clear-region!)
  (drop-push-selection!))

;; What a gesture that names no single clip does: drop the region and release
;; the sound binding (takes spec 16.6 cause 2).
(def release-selection! ()
  (drop-region!)
  (set! song.bound-clip nil))

;; The push lane's own selection (picked pushes, a swept range) yields to
;; any other selection gesture, as the lanes' selections yield to it.
;; The automation lanes' swept range goes with it.
(def drop-push-selection! ()
  (set! arr-automation.owner "")
  (set! arr-push.selected '())
  (set! arr-push.range nil))

;; The scene lane draws its own marquee echo while a drag is live, then keeps
;; the committed rect lit for a SCENE-LANE region (region spec 4.4) — the
;; visible sign that the region carries the scene events, not just the clips.
(def scene-region-rect ()
  (let ((rect arr-select.rect)
        (r song.region))
    (if (not (= rect nil))
      rect
      (when (and (not (= r nil)) r.scene-lane)
        (dict :time-a r.start :time-b r.end :lane-a 0 :lane-b 0)))))

;; ── Action handlers ────────────────────────────────────────────────────────

;; Lower one finished gesture to song primitives through the Rust translator
;; (spec 9.1): exactly one primitive per gesture, validation/undo/rejection
;; reporting owned by the song host commands.
(def edit-finish (payload)
  (set! arr-drag.scene nil)
  (seq-arrangement-action payload))

;; The scene to create or drop: the playing one.
(def current-scene-index ()
  (let ((s transport.scene))
    (if (= s nil) 0 s.index)))

;; A scene-lane click selects scene events. A scene span covers every track
;; and names no single clip, so it releases the sound binding — and, for the
;; same reason, drops the region (region spec 4.1).
(def scene-select (event)
  (set! arr-select.rect nil)
  (deselect-clips!)
  ;; Provisional captured launches carry no id (realtime feedback spec
  ;; 3.4), so only real scene events can enter the selection.
  (set! arr-select.scenes (real-scene-ids (get event :ids)))
  (release-selection!)
  (set-cursor (get event :time) -1))

;; Play the arrangement from `beat`, restarting it when it already runs.
;; While recording it only moves the cursor: a restart would end the take.
(def play-from (beat)
  (set-cursor beat -1)
  (unless (and transport.playing transport.recording)
    (when transport.playing (set! transport.playing false))
    (set! transport.playing true)))

;; Go to the scene bar before or after the playhead (the edit cursor while
;; stopped): play on from it, or just put the cursor there. "Before" goes to
;; the start of the current bar first, unless it only just began.
(def scene-jump-slack 1)

(def jump-scene (forward)
  (let ((at (if transport.playing song.position (or arr-view.cursor-time 0)))
        (slack (if transport.playing scene-jump-slack 0))
        (starts (map |span| span.start song.spans))
        (ahead (filter |beat| (> beat at) starts))
        (behind (filter |beat| (< beat (- at slack)) starts))
        (beat (if forward
                (first ahead)
                (if (empty? behind) 0 (nth behind (- (len behind) 1))))))
    (unless (= beat nil)
      (if transport.playing (play-from beat) (set-cursor beat -1)))))

(def scene-clear-selection (event)
  (set! arr-select.rect nil)
  (set! arr-select.scenes '())
  (release-selection!)
  (set-cursor (get event :time) -1))

;; Commit the scene lane's move ghost (the widget's finish actions carry ids,
;; not times); any other ghost just goes.
(def scene-move-finish ()
  (if (= (ghost-kind) :move)
    (edit-finish
      (dict :type :finish-move-items
        :from-beat (get arr-drag.scene :beat)
        :start (get arr-drag.scene :start)))
    (set! arr-drag.scene nil)))

(def scene-delete (event)
  ;; The ids ARE the scene events' beats (lane spec 12). Removing a scene
  ;; change can never touch a clip, but the selection/region were measured
  ;; against the old lane — drop them with it.
  (set! arr-select.scenes '())
  (drop-region!)
  ;; A provisional captured launch has no id, so a delete aimed at one
  ;; resolves to nothing and never reaches a primitive.
  (let ((ids (real-scene-ids (get event :ids))))
    (unless (empty? ids)
      (edit-finish (dict :type :delete-items :ids ids)))))

;; Scene lane (spec 9.2: the only editable lane). View actions route to the
;; shared axis; live edit actions update the ghost preview only; terminal
;; actions commit through edit-finish.
(def scene-action (event)
  (if (view-action? event)
    (view-action event)
    (match event.type
      :select
      (scene-select event)
      :clear-selection
      (scene-clear-selection event)
      :set-cursor
      (set-cursor (get event :time) -1)
      ;; An item's id is its scene event's beat; a captured launch has none.
      :double-click-item
      (let ((ids (real-scene-ids (get event :ids))))
        (unless (empty? ids) (play-from (first ids))))
      :loop-brace
      (loop-brace-drag event)
      :finish-loop-brace
      (loop-brace-finish event)
      ;; A scene-lane marquee selects the time span across ALL visible tracks
      ;; (region spec 4.2): the lane has no per-track geometry to sweep. The
      ;; scene lane keeps its own dashed marquee echo while the drag is live.
      :marquee-select
      (do
        (set! arr-select.rect event)
        (ghost-region! (region-all-tracks event) 4 0))
      :finish-marquee-select
      (do
        (set! arr-select.rect nil)
        (region-commit (region-all-tracks event)))
      ;; Live drags: ghost only, never a primitive (spec 9.1). A scene-lane
      ;; item's id IS its scene event's start beat (lane spec 12).
      :move-items-absolute
      (set! arr-drag.scene
        (dict :kind :move
          :beat (get event :anchor-id)
          :start (get event :start)))
      ;; The scene lane is contiguous, so dragging an event's START edge IS
      ;; moving that event: the boundary it owns is the same one the previous
      ;; span's end handle drags. Lower it to the move ghost rather than the
      ;; resize one, or the drag would write the event's start into its end.
      :resize-item-absolute
      (set! arr-drag.scene
        (if (= (get event :edge) :start)
          (dict :kind :move
            :beat (get event :id)
            :start (get event :time))
          (dict :kind :resize
            :beat (get event :id)
            :end (get event :time))))
      :create-item
      (set! arr-drag.scene
        (dict :kind :create
          :start (get event :start)
          :end (get event :end)))
      :resize-content-length
      (set! arr-drag.scene
        (dict :kind :end :length (get event :length)))
      ;; Terminal actions: one primitive each, from the ghost's final values.
      :finish-move-items
      (scene-move-finish)
      :finish-resize-items
      (if (= (ghost-kind) :resize)
        (edit-finish
          (dict :type :finish-resize-items
            :from-beat (get arr-drag.scene :beat)
            :end (get arr-drag.scene :end)))
        ;; Start-edge drag: the ghost is a move (see above), so it commits as
        ;; one.
        (scene-move-finish))
      :finish-create-item
      (edit-finish
        (dict :type :finish-create-item
          :start (get event :start)
          :end (get event :end)
          :scene (current-scene-index)))
      :finish-resize-content-length
      (edit-finish
        (dict :type :finish-resize-content-length
          :length (get event :length)))
      :delete-items
      (scene-delete event)
      ;; A scene-lane marquee selects the span across every track, so its
      ;; clipboard keys drive the same region commands (region spec 5.3).
      :copy-items
      (seq-song-region-copy)
      :paste-items
      (seq-song-region-paste (get event :time)))))

;; Track-lane clip editing (Ableton-style): select a clip, Backspace deletes
;; it, dragging its end edge resizes it — fewer loops shortens it, more eats
;; into whatever follows. Every gesture lowers to ONE clip primitive
;; (arrangement-lane-model-spec 8/12: a clip is a first-class object, so
;; resize is a resize, not "move the next row").
;;
;; The view speaks STORED clip ids (lane spec 12), so each gesture names the
;; object it edits — no span-to-clip resolution anywhere.
(def clip-edit (i c payload)
  (edit-finish (merge payload :track i :clip-id c.cid)))

(def track-resize-end-finish (i c time)
  ;; A resize past the song end extends the song (arr_clip_resize).
  (let ((new-end (max 0 time)))
    (unless (= new-end c.end)
      (if (<= new-end c.start)
        ;; Dragged past its own start: the clip is gone.
        (clip-edit i c (dict :type :clip-delete))
        (clip-edit i c (dict :type :clip-resize :start c.start :end new-end))))))

;; Start-edge resize is NOT a move: the span's left edge and the clip's phase
;; anchor move together, so the surviving music stays where it was (lane spec
;; 8 / takes spec 8 — `arrangement-clip-resize` re-stamps `offset-steps` by
;; the split rule, in both directions). Same primitive as the end edge, only
;; the other coordinate changes.
(def track-resize-start-finish (i c time)
  (let ((new-start (max 0 time)))
    (unless (= new-start c.start)
      (if (>= new-start c.end)
        ;; Dragged past its own end: the clip is gone.
        (clip-edit i c (dict :type :clip-delete))
        (clip-edit i c (dict :type :clip-resize :start new-start :end c.end))))))

(def track-drag-kind ()
  (let ((drag arr-drag.track))
    (when drag (get drag :kind))))

;; Live edge drag on lane i: ghost preview only (spec 9.1). Either edge; the
;; ghost carries which one so the preview and the commit agree.
(def track-resize-ghost (i event)
  (let ((edge (if (= (get event :edge) :start) :start :end))
        (id (get event :id)))
    (set! arr-drag.track
      (dict :kind :track-resize :track i
        :clip-id id
        :edge edge
        :time (get event :time)))
    ;; A provisional item has no id: its ghost names no clip.
    (ghost-clip! i (if (= edge :start) 2 3) (if (= id nil) -1 id) (get event :time))))

;; Release: lane i's resize commits when the live drag is its own, and the
;; ghost goes on every path.
(def track-resize-finish (i)
  (let ((drag arr-drag.track)
        (mine (and (= (track-drag-kind) :track-resize) (= (get drag :track) i)))
        (c (when mine (find-track-clip i (get drag :clip-id)))))
    (set! arr-drag.track nil)
    (clear-ghost!)
    (unless (= c nil)
      (if (= (get drag :edge) :start)
        (track-resize-start-finish i c (get drag :time))
        (track-resize-end-finish i c (get drag :time))))))

;; ── Clip / region move (region spec 6) ─────────────────────────────────────

;; Does the committed region cover this clip?
(def clip-in-region? (i c)
  (let ((r song.region))
    (and (not (= r nil)) (not (= c nil))
      (lane-in? i (region-lane-a r) (region-lane-b r))
      (> c.end r.start)
      (< c.start r.end))))

;; ...and does it reach BEYOND it — another track, or more time?
;;
;; This is what separates the two title-bar gestures. Selecting a clip makes
;; its own span a one-clip region (spec 4.1), and the widget selects before it
;; drags, so "the region covers this clip" is true of every single-clip drag:
;; testing only that would turn every move into a region move, previewed as a
;; bare rectangle instead of the clip itself. A rectangle that is exactly the
;; dragged clip IS the clip, so it moves as one.
(def region-beyond-clip? (i c)
  (let ((r song.region))
    (and (not (= r nil)) (not (= c nil))
      (or (< (region-lane-a r) i)
        (> (region-lane-b r) i)
        (< r.start c.start)
        (> r.end c.end)))))

(def clip-drags-region? (i c)
  (and (clip-in-region? i c)
    (region-beyond-clip? i c)))

;; A region move: the widget shifts every covered clip and the region rect by
;; the published delta, clamped so the rectangle can never run before beat 0
;; (the primitive rejects that rather than truncating the leading clips).
(def region-move-ghost (i c event)
  (let ((delta (ghost-region-move! c.start (get event :start))))
    (set! arr-drag.track (dict :kind :region-move :track i :delta delta))))

;; Ghost the committed region moved by a clip dragged from `from` to `to`
;; (never before beat 0), returning the move's delta.
(def ghost-region-move! (from to)
  (let ((r song.region)
        (delta (max (- 0 r.start) (- to from))))
    (ghost-region! (committed-region-rows r) 5 delta)
    delta))

;; Live title-bar drag: ghost only, never a primitive (spec 9.1). Vertical
;; travel is ignored — cross-track moves are invalid for the same per-track
;; pattern-pool reason as cross-track paste (region spec 8), so the widget's
;; :lane is dropped here.
(def track-move-ghost (i event)
  (let ((c (find-track-clip i (get event :anchor-id)))
        (start (max 0 (get event :start))))
    (if (= c nil)
      (set! arr-drag.track nil)
      (if (clip-drags-region? i c)
        (region-move-ghost i c event)
        (do
          (set! arr-drag.track (dict :kind :track-move :track i :clip-id c.cid :start start))
          (ghost-clip! i 1 c.cid start))))))

;; Test/introspection surface: the region rect lane i currently renders, as
;; the widget reconstructs it from the bound fields (the in-flight ghost wins
;; over the committed region).
(def lane-region-rect (i)
  (let ((kind arr-drag.ghost))
    (if (and (>= kind 4) (lane-in? i arr-drag.lane-a arr-drag.lane-b))
      (let ((delta (if (>= kind 5) arr-drag.time 0)))
        (dict
          :time-a (+ arr-drag.region-a delta)
          :time-b (+ arr-drag.region-b delta)))
      (when (and arr-lanes.region-on
              (lane-in? i arr-lanes.region-lane-a arr-lanes.region-lane-b))
        (dict :time-a arr-lanes.region-a :time-b arr-lanes.region-b)))))

;; Test/introspection surface: the ghost lane i draws, as the widget reads
;; the bound fields (kind 0 on a lane outside the ghost's lanes).
(def lane-ghost (i)
  (if (lane-in? i arr-drag.lane-a arr-drag.lane-b)
    (dict :kind arr-drag.ghost :clip arr-drag.clip :time arr-drag.time)
    (dict :kind 0 :clip -1 :time -1)))

;; Release: one primitive from the ghost's final values, and never a stale
;; ghost on any path (including the guard failures).
(def track-move-finish (i)
  (let ((drag arr-drag.track)
        (kind (when (and drag (= (get drag :track) i)) (get drag :kind))))
    (set! arr-drag.track nil)
    (clear-region-ghost!)
    (match kind
      :region-move
      (unless (= (get drag :delta) 0)
        (edit-finish (dict :type :region-move :delta (get drag :delta))))
      :track-move
      (let ((c (find-track-clip i (get drag :clip-id))))
        (unless (or (= c nil) (= (get drag :start) c.start))
          (clip-edit i c (dict :type :clip-move :start (get drag :start))))))))

;; Cmd+E: split the items (clips or audio regions) of lane i. A time
;; selection on the lane cuts at both of its ends (Ableton), so the selected
;; span becomes its own item; otherwise the cut is at the cursor `time`, on
;; the selected items there when the selection holds one, else whichever
;; the cursor is inside. `split` sends one item's split at a beat.
(def items-under (items time)
  (filter |c| (and (> time c.start) (< time c.end)) items))

(def split-under (i items time noun split)
  (let ((r song.region)
        ;; End first: a split keeps the left half's id, so the start cut
        ;; still finds its item in `items` afterwards.
        (cuts (if (and (not (= r nil)) (> r.end r.start)
                       (lane-in? i (region-lane-a r) (region-lane-b r)))
                (filter |t| (not (empty? (items-under items t))) (list r.end r.start))
                '())))
    (if (empty? cuts)
      (unless (= time nil)
        (let ((under (items-under items time))
              (selected (filter |c| (listed? c.cid arr-select.clips) under))
              (targets (if (empty? selected) under selected)))
          (if (empty? targets)
            (status (str "Place the cursor inside a " noun " to split it"))
            (each targets |c| (split c time)))))
      (each cuts |t| (each (items-under items t) |c| (split c t))))))

(def track-split (i time)
  (split-under i (track-clips i) time "clip"
    |c beat| (host-command "arrangement-clip-split" (dict :clip-id c.cid :beat beat))))

(def track-delete (i ids)
  (let ((member (selected-rack-member i)))
    (if (and member (empty? (real-clip-ids i ids)))
      (rack-member-delete i member)
      (do
        (deselect-clips!)
        ;; Deleting the clip deletes what the selection pointed at: the
        ;; region goes with it, or the highlight would stay lit over empty
        ;; lane (region spec 4.1 — a clip selection IS its region).
        (release-selection!)
        (each ids |clip-id|
          (let ((c (find-track-clip i clip-id)))
            (unless (= c nil)
              (clip-edit i c (dict :type :clip-delete)))))))))

;; The single-click select body, shared with :double-click-item (clip-edit
;; target spec 4.2: a double-click is "bind + ensure the editor is open", so
;; it must run the exact same bind/region/track-select path first). Returns
;; the clicked clip.
(def track-select (i event)
  ;; Only ids that name a stored clip survive: a provisional recording
  ;; item has none, so clicking one selects nothing (realtime feedback
  ;; spec 3.4).
  (let ((ids (real-clip-ids i (get event :ids)))
        (c (if (empty? ids) nil (find-track-clip i (first ids)))))
    (eseq.sequencer/select-track-for-edit (track i))
    (set! arr-select.scenes '())
    (set! arr-select.rect nil)
    ;; A clip and a region are mutually exclusive (region spec 4.1); the
    ;; host drops the region too, this clears the in-flight ghost.
    (clear-region-ghost!)
    (set-lock-regions! -1 '())
    (set! arr-select.clips ids)
    (set! arr-select.rack-item nil)
    (set! arr-rack.selected -1)
    (select-lane-clip! i (if (= c nil) -1 c.cid))
    ;; Selecting a clip is the explicit sound-binding gesture (takes spec
    ;; 16.2/16.6): it re-binds this track's device panel, monitor sound and
    ;; take punch-in template. The binding lives in the host so it survives
    ;; view switches and transport.
    (select-clip c)
    ;; A clip click also parks the transport start at the clip's beginning,
    ;; independent of where in its title bar was hit.
    (set-cursor (if (= c nil) (get event :time) c.start) i)
    c))

(def track-clear-selection (i event)
  (eseq.sequencer/select-track-for-edit (track i))
  (deselect-clips!)
  (release-selection!)
  (set-cursor (get event :time) i))

;; Background double-click: follow the same empty-space selection path as the
;; first click, then atomically mint a real silent take + clip. The host
;; command selects the new clip when it commits, so the track-shaped open
;; call resolves onto that take on the next UI tick.
(def create-empty-take (i start end)
  (track-select i (dict :ids '() :time start))
  (seq-arrangement-empty-take-create i start end)
  (eseq.seq-panels/seq-open-arrangement-piano-roll-bottom-for-track i))

;; ── Pattern placement ──────────────────────────────────────────────────────

(def cancel-placement ()
  (let ((was-active (not (= arr-placement.active nil))))
    (set! arr-placement.active nil)
    was-active))

;; The pattern placement would put on track t: the chosen cell when it is
;; t's, else the track's playing pattern (nil without patterns).
(def placement-source (t)
  ;; These reads invalidate the source when the scene or a pattern's
  ;; activity changes.
  transport.scene
  (let ((cells (if (audio-track? t) '() t.cells)))
    (unless (empty? cells)
      (map |c| c.active cells)
      (let ((source (seq-arrangement-pattern t.index nil)))
        (when source (merge source :track t))))))

(def placement-label (pid) (str pid))

(def begin-placement ()
  (if (= arr-placement.active nil)
    (let ((ts (tracks))
          (sources (map |t| (placement-source t) ts)))
      (unless (empty? (filter |source| (not (= source nil)) sources))
        (set! arr-placement.active (dict :tracks ts :sources sources))))
    (cancel-placement)))

;; The placement source for lane i, while placing and the lane still holds
;; the track it was captured for.
(def placement-target-source (i)
  (let ((active arr-placement.active)
        (sources (if (= active nil) '() (get active :sources)))
        (source (when (and (>= i 0) (< i (len sources))) (nth sources i))))
    (when (and source (= (get source :track) (track i)))
      source)))

;; A placement captured for another track list ends.
(def sync-placement-target ()
  (let ((active arr-placement.active))
    (when (and active (not (= (tracks) (get active :tracks))))
      (cancel-placement))))

(def place-pattern (source time)
  (unless (= source nil)
    (let ((t (get source :track)))
      (set! arr-pattern-menu.open false)
      (when (listed? t (tracks))
        (host-command "arrangement-pattern-place"
          (dict :track t.index :pattern-id (get source :pattern-id) :track-id t.tid
                :start-beat time))))))

(def track-action (i event)
  (let ((hit (unless (view-action? event)
               (rack-member-hit i (append (or (get event :ids) '())
                                    (list (get event :id) (get event :anchor-id)))))))
    (if (= hit nil)
      (track-lane-action i event)
      (rack-member-action i hit event))))

;; A gesture on a rack member item: a click binds its pattern, a
;; double-click also opens the piano roll; it cannot be moved or resized
;; (the rack row owns its span).
(def rack-member-action (i item event)
  (match event.type
    :select
    (rack-member-select i item)
    :double-click-item
    (do
      (rack-member-select i item)
      (eseq.seq-panels/seq-open-arrangement-piano-roll-bottom-for-track i))
    :clear-selection
    (rack-member-select i item)
    :resize-item-absolute nil
    :finish-resize-items nil
    :move-items-absolute nil
    :finish-move-items nil
    :delete-items
    (rack-member-delete i item)
    _
    (track-lane-action i event)))

(def track-lane-action (i event)
  (if (view-action? event)
    (view-action event)
    (match event.type
      :place-item
      (place-pattern (placement-target-source i) (get event :time))
      :cancel-placement
      (cancel-placement)
      :select
      (track-select i event)
      ;; Title-bar double-click (clip-edit-target spec 4): bind exactly like a
      ;; single click, then open the piano roll on the bound source. The
      ;; piano-roll targeting comes from the binding itself, so the open call
      ;; stays track-shaped.
      :double-click-item
      (when (track-select i event)
        (eseq.seq-panels/seq-open-arrangement-piano-roll-bottom-for-track i))
      :finish-create-item
      (create-empty-take i (get event :start) (get event :end))
      ;; Degenerate zero-movement release, or a click on empty lane space:
      ;; in FX mode a clip BODY remains a region/cursor surface. In the
      ;; arrangement piano-roll mode the widget includes the body clip id,
      ;; and the same press retargets the editor instead. A true background
      ;; click carries no real id, so it clears focus and the piano roll shows
      ;; "No clip selected".
      :clear-selection
      (if (and (eseq.piano-roll/piano-roll-arrangement-mode?)
            (eseq.seq-panels/clip-editor-lower-visible?)
            (not (empty? (real-clip-ids i (or (get event :ids) '())))))
        ;; Retarget the editor, but the cursor still lands where the press
        ;; did: the body is where the transport start is placed.
        (do
          (track-select i event)
          (set-cursor (get event :time) i))
        (track-clear-selection i event))
      :set-cursor
      (do
        (eseq.sequencer/select-track-for-edit (track i))
        (set-cursor (get event :time) i))
      ;; Cross-track region sweep (region spec 4.2/4.4): live frames update
      ;; the ghost only; the release commits the host's region.
      :marquee-select
      (ghost-region! (region-from-event i event) 4 0)
      :finish-marquee-select
      (region-commit (region-from-event i event))
      :resize-item-absolute
      (track-resize-ghost i event)
      :finish-resize-items
      (track-resize-finish i)
      :delete-items
      (track-delete i (get event :ids))
      ;; Clipboard (region spec 5.3): focused lanes and the arrangement mode
      ;; both converge on these region primitives, which read the host's
      ;; region — a clip click already made that a one-clip region.
      :copy-items
      (seq-song-region-copy)
      :paste-items
      (seq-song-region-paste (get event :time))
      :split-items
      (track-split i (get event :time))
      ;; Title-bar drag (region spec 6): one rigid clip move, or a move of the
      ;; whole region when the dragged clip lies inside it.
      :move-items-absolute
      (track-move-ghost i event)
      :finish-move-items
      (track-move-finish i))))

;; ── Scene drag-and-drop (Ableton-style, replaces the draw tool) ────────────
;; The transport scene pills are drag sources (:drag-type "transport-scene");
;; dropping one on any lane sets scene state, preserving clips, at the drop
;; beat, snapped to the bar grid. The drop event's :sx is the normalized
;; (-1..1) position within the lane, which maps straight onto the shared view
;; span because lanes have no sidebar.
(def pointer-time (event)
  ;; 0 is the lane's middle: only a missing :sx falls back to its left edge.
  (let ((sx (get event :sx))
        (ratio (max 0 (min 1 (/ (+ (if (= sx nil) -1 sx) 1) 2)))))
    (+ arr-view.start (* ratio arr-view.duration))))

(def drop-time (event)
  (max 0 (* snap (floor (/ (pointer-time event) snap)))))

;; Dropping a transport scene pill writes the scene AND its linked track
;; patterns / rack clips under the new span, as a recorded launch would.
;; The pill launches its scene on press, which latches every lane over the
;; arrangement; the drop hands them back (a no-op when nothing latched).
(def drop-scene (event)
  (let ((scene (get (get event :payload) :scene)))
    (unless (= scene nil)
      (let ((start (drop-time event)))
        (edit-finish
          (dict :type :finish-create-item
            :start start
            ;; Dropping at/past the song end extends it by four bars from
            ;; the drop point (the translator only uses :end in that case).
            :end (+ start (* beats-per-bar 4))
            :scene scene
            :place-patterns true))
        (set! song.manual-latch false)))))

(def scene-choice-label (s)
  (str (+ s.index 1) " · " s.name))

;; Setting a span's scene replaces the track patterns and rack clips under
;; it with that scene's, up to the next scene change.
(def set-scene-at (beat s)
  (set! arr-scene-menu.open false)
  (host-command "arrangement-scene-insert"
    (dict :beat beat :scene s.index :place-patterns true)))

;; Close the clip menu, then run (f) if track t and its clip c still exist
;; (a menu stays open across edits that can delete either).
(def with-menu-clip (t c f)
  (do
    (set! arr-pattern-menu.open false)
    (when (and (listed? t (tracks)) (listed? c t.clips))
      (f))))

(def open-scene-menu (event)
  (cancel-placement)
  (set! arr-pattern-menu.open false)
  (set! arr-scene-menu.ruler (< (get event :y) header-height))
  (let ((at (pointer-time event))
        (span (first (filter |span| (and (<= span.start at) (> span.end at)) song.spans))))
    (set! arr-scene-menu.time (drop-time event))
    (set! arr-scene-menu.span span)
    (set! arr-scene-menu.span-start (if (= span nil) 0 span.start))
    (open-menu! arr-scene-menu event)))

;; The span the menu opened on, while the lane still has it where it was
;; (nil once it is gone or another scene change took its place).
(def scene-menu-span ()
  (let ((span arr-scene-menu.span))
    (when (and (listed? span song.spans) (= span.start arr-scene-menu.span-start))
      span)))

(def scene-menu-scene-items (scene-list beat current prefix)
  (each scene-list |s|
    (menu-item (scene-choice-label s) :key (str prefix s.index)
      :checked (= s current)
      :on-select |event| (set-scene-at beat s))))

;; One submenu per scene bank; a single bank lists its scenes directly.
(def scene-menu-choices (beat current prefix)
  (let ((all (banks)))
    (if (< (len all) 2)
      (scene-menu-scene-items (scenes) beat current prefix)
      (each all |b|
        (menu-item (str "Bank " b.label) :key (str prefix "bank-" b.bid)
          :disabled (empty? b.scenes)
          :checked (and current (= current.bank b))
          (scene-menu-scene-items b.scenes beat current prefix))))))

;; ── Loop brace (Ableton's loop) ─────────────────────────────────────────────
;; The ruler's brace is the loop playback wraps inside while song.loop is on.
;; Off by default; the ruler's right-click menu and the transport's loop
;; button toggle it, and dragging it moves or resizes it.

;; The ruler draws the song's brace, except while a drag owns it: from the
;; first drag frame until the song holds what the release committed, so the
;; brace never flicks back to the old span for a frame in between.
(def sync-loop-brace ()
  (when (and arr-view.loop-dragging
             (= song.loop-start arr-view.loop-start)
             (= song.loop-end arr-view.loop-end))
    (set! arr-view.loop-dragging false))
  (unless arr-view.loop-dragging
    (set! arr-view.loop-start song.loop-start)
    (set! arr-view.loop-end song.loop-end))
  (set! arr-view.loop-on (if song.loop 1 0)))

;; Loop `start`..`end` and turn looping on (Ableton's Loop Selection): one
;; undo step.
(def loop-span! (start end)
  (when (> end start)
    (host-command "song-set-loop-range" (dict :start start :end end :enabled true))))

;; A brace drag frame: the ruler shows it, nothing commits.
(def loop-brace-drag (event)
  (set! arr-view.loop-dragging true)
  (set! arr-view.loop-start (get event :start))
  (set! arr-view.loop-end (get event :end)))

;; The release: one commit; `sync-loop-brace` hands the ruler back to the
;; song once it holds the new span.
(def loop-brace-finish (event)
  (loop-brace-drag event)
  (if (and (= arr-view.loop-start song.loop-start) (= arr-view.loop-end song.loop-end))
    (set! arr-view.loop-dragging false)
    (host-command "song-set-loop-range"
      (dict :start arr-view.loop-start :end arr-view.loop-end))))

(def loop-context-menu ()
  (let ((r song.region))
    (menu-of arr-scene-menu
      (menu-item "Loop" :key "arr-loop-toggle"
        :checked song.loop
        :on-select |event| (do (set! arr-scene-menu.open false) (toggle! song.loop)))
      (menu-item "Loop Selection" :key "arr-loop-selection"
        :disabled (= r nil)
        :on-select |event|
          (do (set! arr-scene-menu.open false)
              (loop-span! r.start r.end))))))

(def close-scene-menu-with (command payload)
  (set! arr-scene-menu.open false)
  (host-command command payload))

(def scene-context-menu ()
  (if arr-scene-menu.ruler
    (loop-context-menu)
    (scene-lane-context-menu)))

(def scene-lane-context-menu ()
  (let ((span (scene-menu-span))
        (beat arr-scene-menu.span-start))
    (apply menu-of arr-scene-menu
      (menu-item "Set Scene Here" :key "arr-set-scene"
        (scene-menu-choices arr-scene-menu.time nil "arr-set-scene-"))
      (if (= span nil)
        '()
        (list
          (menu-item "Change Scene" :key "arr-change-scene"
            (scene-menu-choices beat span.scene "arr-change-scene-"))
          (menu-separator)
          (menu-item "Place Scene Patterns" :key "arr-place-scene-patterns"
            :on-select |event|
              (close-scene-menu-with "arrangement-scene-patterns-place" (dict :beat beat)))
          (menu-item "Remove Scene" :key "arr-remove-scene"
            :on-select |event|
              (close-scene-menu-with "arrangement-scene-remove" (dict :beat beat))))))))

;; The hint in the scene ruler gutter while placing via Cmd+P.
(def placement-hint ()
  (if (= arr-placement.active nil)
    (nothing)
    (h-stack :gap 0
      (box :width 0.6)
      (label "Click to place · Esc cancels" :font-size 8 :color :dim))))

(def placement-item (i)
  (let ((source (placement-target-source i)))
    (unless (= source nil)
      (dict :id -1 :lane 0 :start 0 :end (get source :length-beats)
        :label (pattern-label (placement-label (get source :pattern-id)))
        :color (clip-color i)
        :content (dict :dots (windowed-dots (get source :events) 0 (get source :num-steps))
                   :cycle 1 :phase 0 :wrap true)))))

(def open-placement-menu (i event)
  (set! arr-scene-menu.open false)
  (set! arr-audio-menu.open false)
  (cancel-placement)
  (let ((t (track i))
        (at (pointer-time event)))
    (set! arr-pattern-menu.track t)
    (set! arr-pattern-menu.source (if (= t nil) nil (placement-source t)))
    (set! arr-pattern-menu.time (drop-time event))
    (set! arr-pattern-menu.clip
      (first (filter |c| (and (<= c.start at) (> c.end at)) (track-clips i))))
    (set! arr-pattern-menu.rack-item
      (when (= arr-pattern-menu.clip nil) (rack-member-at i at)))
    (open-menu! arr-pattern-menu event)))

;; Retarget clip c (a pattern clip of the menu's track) to the track's cell,
;; while both are still listed.
(def change-clip-pattern (c cell)
  (set! arr-pattern-menu.open false)
  (let ((t arr-pattern-menu.track))
    (when (and (listed? t (tracks)) (listed? c t.clips) (not (= c.cell cell)))
      (set! c.cell cell))))

(def pattern-context-menu ()
  (let ((t arr-pattern-menu.track)
        (c arr-pattern-menu.clip)
        (source arr-pattern-menu.source)
        (time arr-pattern-menu.time))
    (apply menu-of arr-pattern-menu
      (if (and (= c nil) (not (= arr-pattern-menu.rack-item nil)))
        (let ((item arr-pattern-menu.rack-item))
          (list
            (menu-item (str "Edit " (get item :label)) :key "arr-rack-member-edit"
              :on-select |event|
                (do
                  (set! arr-pattern-menu.open false)
                  (when (listed? t (tracks))
                    (rack-member-select t.index item)
                    (eseq.seq-panels/seq-open-arrangement-piano-roll-bottom-for-track t.index))))
            (menu-item "Make Own Clip" :key "arr-rack-member-own"
              :on-select |event|
                (do
                  (set! arr-pattern-menu.open false)
                  (when (listed? t (tracks))
                    (make-own-clip t.index item))))
            ;; The item is the rack-lane clip's span: deleting it deletes
            ;; that clip for every pad.
            (menu-item "Delete Rack Clip" :key "arr-rack-member-delete"
              :on-select |event|
                (do
                  (set! arr-pattern-menu.open false)
                  (when (listed? t (tracks))
                    (rack-member-delete t.index item))))))
      (if (not (= c nil))
        (if (>= c.take 0)
          (list
            (menu-item "Fork Sound" :key "arr-take-fork-sound"
              :on-select |event|
                (with-menu-clip t c (lambda ()
                  (do (set! song.bound-clip c)
                      (fork-sound! t :target "take" :id c.take)))))
            (menu-item "Sound Palette…" :key "arr-take-sound-palette"
              :on-select |event|
                (with-menu-clip t c (lambda ()
                  (do (set! song.bound-clip c)
                      (eseq.sound-palette/open-for-clip t c))))))
          (list
            (menu-item "Change Pattern" :key "arr-change-pattern"
              (each (if (= t nil) '() t.cells) |cell|
                (menu-item (pattern-label cell.pid) :key (str "arr-change-pattern-" cell.pid)
                  :checked (= c.cell cell)
                  :on-select |event| (change-clip-pattern c cell))))
            (menu-item "Sound Palette…" :key "arr-pattern-sound-palette"
              :on-select |event|
                (with-menu-clip t c (lambda ()
                  (eseq.sound-palette/open-for-clip t c))))))
        (list
          (menu-item "Create empty take here" :key "arr-create-empty-take"
            :on-select |event|
              (do
                (set! arr-pattern-menu.open false)
                (when (listed? t (tracks))
                  (create-empty-take t.index time (+ time beats-per-bar)))))
          (menu-item
            (if (= source nil)
              "Insert current pattern here"
              (str "Insert " (pattern-label (placement-label (get source :pattern-id))) " here"))
            :key "arr-insert-pattern" :disabled (= source nil)
            :on-select |event| (place-pattern source time))))))))

(def drop-track-pattern (i event)
  (let ((payload (get event :payload))
        (t (track i)))
    (when (and (not (= t nil)) (= (get payload :track) i))
      (let ((source (seq-arrangement-pattern i (get payload :pattern-id))))
        (unless (= source nil)
          (place-pattern (merge source :track t) (drop-time event)))))))

;; ── Lane instances (spec 4.1/4.2) ──────────────────────────────────────────

;; The scene lane owns the primary bar/beat ruler and transport-start marker;
;; the footer mirrors its time scale without duplicating scene editing.
;; Every lane is a flex child (:width 0 :flex 1) of its row: it absorbs
;; exactly the width remaining after the fixed header column, so no row can
;; overflow the pane and drag the buffer viewport into horizontal scrolling.
(def scene-lane ()
  (timeline
    :key "scene-lane"
    :border-top-color lane-border-top-color
    :border-bottom-color lane-border-bottom-color
    :border-width lane-border-width
    :width 0 :flex 1
    :height scene-lane-height
    :focusable true
    :sidebar-width 0
    :header-height header-height
    :header-bottom-gutter cursor-gutter-height
    :time-ruler (dict :mode :bars-beats :beats-per-bar beats-per-bar)
    :grid-density grid-density
    :fine-grid true
    :background-color timeline-background-color
    :title-bar-height clip-title-bar-height
    :item-label-font-size clip-label-font-size
    :item-tint true
    :item-tint-bright eseq.seq-core-state/arrangement-bright-clips
    :item-corner-radius clip-corner-radius
    :item-color :scene-clip-bg
    ;; The whole bar is a title strip: drag it anywhere, double-click plays.
    :collapsed true
    :double-click-items true
    :loop-brace true
    :loop-start #'arr-view.loop-start
    :loop-end #'arr-view.loop-end
    :loop-on #'arr-view.loop-on
    :playhead-time #'song.position
    ;; The ruler always owns the transport-start triangle, while the
    ;; track-specific cursor line remains in the lane the user clicked.
    :cursor-time #'arr-view.cursor-time
    :cursor-marker-visible true
    :cursor-marker-scale 1.6
    :cursor-marker-width-scale 1.5
    :cursor-marker-height-scale 0.7
    :cursor-line-visible false
    :cursor-color cursor-color
    :drop-types (list "transport-scene")
    :on-drop |event| (drop-scene event)
    :on-right-click |event| (open-scene-menu event)
    :items (scene-items)
    :selection arr-select.scenes
    :selection-rect (scene-region-rect)
    :view-start #'arr-view.start
    :view-duration #'arr-view.duration
    :zoom-min-duration min-view-duration
    :zoom-max-duration max-view-duration
    :magnify-sensitivity arrangement-pinch-zoom
    :content-length #'arr-view.content-length
    ;; Open-ended: no song-end shade or drag limit. The arrangement runs on
    ;; past it (the loop brace bounds playback, and a clip landing past
    ;; the end extends the song).
    :open-ended true
    :content-length-min (content-length-min)
    :content-length-max 8192
    :lane-scroll 0
    :snap snap
    :min-duration 1
    :create-duration (* beats-per-bar 4)
    :move-snap-mode :alignment-helper
    :resize-snap :grid
    ;; Region drags quantize to the zoom-adaptive grid, min down / max up
    ;; (region spec 4.3), so "grab exactly 4 bars" is a sloppy drag.
    :marquee-snap :grid
    :snap-mode :floor
    :resize-snap-mode :alignment-helper
    :scroll-mode :smooth
    :on-action |event| (scene-action event)))

;; ── Push lane (eseq-vum0) ────────────────────────────────────────────────
;; Scene pushes (Shift/Cmd-drag on a transport scene) recorded during an
;; arrangement take: one region per gesture, labeled with the scene it
;; pushed toward, its push amount drawn as a curve whose points are edited. Regions are clicked to
;; select, dragged by their title bar to move, and deleted with Backspace;
;; playback replays them through the live push path.
(def push-lane-height 3.25)
(def push-curve-color (rgba 0.86 0.88 0.94 1.0))
;; The shortest a push resizes to, in beats (the ghost clamps to it).
(def push-min-length 0.25)

;; The range swept in an automation lane: the lane's owner
;; (automation-key), or "".
(def-kind arr-automation
  :key ()
  :state ((owner "") (start 0) (end 0)))

(def-kind arr-push
  :key ()
  :state ((selected '())
          ;; The live drag ghost while a gesture runs: {:id :start} for a
          ;; title-bar move, {:id :edge :time} for an edge resize.
          (drag :any :default nil)
          ;; A time range swept on the lane: {:start :end}. Backspace clears
          ;; just that range of the push lane, cutting what straddles it.
          (range :any :default nil)))

;; "→ <scene>" for a push toward scene index `target` of `all`.
(def push-target-label (all push)
  (str "→ "
    (if (< push.target (len all)) (scene-name (nth all push.target)) "?")))

;; Where push `push` draws while a drag of it runs: (start end).
(def push-ghost-span (push)
  (let ((drag arr-push.drag)
        (mine (and drag (= (get drag :id) push.cid)))
        (length (- push.end push.start)))
    (cond
      ((not mine) (list push.start push.end))
      ((= (get drag :edge) :start)
       (list (min (max 0 (get drag :time)) (- push.end push-min-length)) push.end))
      ((= (get drag :edge) :end)
       (list push.start (max (get drag :time) (+ push.start push-min-length))))
      (else (list (get drag :start) (+ (get drag :start) length))))))

;; The push amount at fraction `at` of a curve published as region
;; fractions: linear between points, held past either end.
(def push-curve-at (points at)
  (let ((before (filter |p| (<= p.offset at) points))
        (after (filter |p| (> p.offset at) points)))
    (cond
      ((= (len before) 0) (if (= (len after) 0) 0 (get (first after) :value)))
      ((= (len after) 0) (get (nth before (- (len before) 1)) :value))
      (else
       (let ((p (nth before (- (len before) 1)))
             (q (first after))
             (frac (/ (- at p.offset) (- q.offset p.offset))))
         (+ p.value (* frac (- q.value p.value))))))))

;; Push `push`'s curve redrawn over `span` (start end) while an edge of it
;; is dragged: every point keeps its beat, so an edge cut in trims the
;; curve there and one pulled out holds its value, as the committed resize
;; will. Without this the fractions stretch across the ghost until release.
;; A move or no drag keeps the curve as published.
(def push-ghost-curve (push span)
  (let ((drag arr-push.drag)
        (resizing (and drag (= (get drag :id) push.cid) (get drag :edge))))
    (if (not resizing)
      push.points
      (let ((length (- push.end push.start))
            (points push.points)
            (a (/ (- (first span) push.start) length))
            (b (/ (- (nth span 1) push.start) length))
            (cut-a (> a 0))
            (cut-b (< b 1)))
        (map |p| (dict :offset (/ (- p.offset a) (- b a)) :value p.value)
          (append
            (if cut-a (list (dict :offset a :value (push-curve-at points a))) '())
            (filter |p| (and (or (not cut-a) (> p.offset a))
                             (or (not cut-b) (< p.offset b)))
              points)
            (if cut-b (list (dict :offset b :value (push-curve-at points b))) '())))))))

(def push-items ()
  (let ((all (scenes)))
    (map |push|
      (let ((span (push-ghost-span push)))
        (dict
          :id push.cid
          :lane 0
          :start (first span)
          :end (nth span 1)
          :label (push-target-label all push)
          :selected (listed? push.cid arr-push.selected)
          :color (scene-color)))
      (or song.pushes '()))))

;; The pushes the running capture has recorded so far, drawn over the
;; committed ones they will replace. Like the other provisional items they
;; carry no :id, so no gesture can select or move them; a held push ends
;; at the record head and grows with it.
(def pending-push-items ()
  (let ((all (scenes)))
    (map |push|
      (dict
        :lane 0
        :start push.start
        :end push.end
        :label (push-target-label all push)
        :color (scene-color))
      (or song.pending-pushes '()))))

;; A push's curve for the timeline's :curve, from region fractions to beats.
(def push-curve-span (id span points recording)
  (let ((start (first span)) (length (- (nth span 1) (first span))))
    (dict :id id :start start :end (nth span 1) :recording recording
      :points (map |p| (list (+ start (* length p.offset)) p.value) points))))

;; The pushes' amounts (0 the playing scene, 1 the target), edited as
;; automation is: the lane below the title bars is the curve's.
(def push-curve ()
  (dict :min 0 :max 1 :shape :linear :unit "%" :display-scale 100
    :color push-curve-color
    :spans (append
             (map |push|
               (let ((span (push-ghost-span push)))
                 (push-curve-span push.cid span (push-ghost-curve push span) false))
               (or song.pushes '()))
             (map |push| (push-curve-span -1 (list push.start push.end) push.points true)
               (or song.pending-pushes '())))))

(def find-push (id)
  (first (filter |push| (= push.cid id) (or song.pushes '()))))

;; The swept range ordered, from a marquee event.
(def push-range (event)
  (let ((a (get event :time-a)) (b (get event :time-b)))
    (dict :start (max 0 (min a b)) :end (max a b))))

;; The lane's highlight: its own swept range, else a scene-lane region
;; (Cmd+A, a scene-lane sweep), whose copy/move/duplicate/delete carry the
;; pushes it covers. Drawn in the :region style, so it lights exactly the
;; span inside each push, as the track lanes do.
(def push-selection-rect ()
  (let ((range arr-push.range))
    (if range
      (dict :time-a (get range :start) :time-b (get range :end) :lane-a 0 :lane-b 0)
      (scene-region-rect))))

;; A push-lane selection replaces every other one: the region, the bound
;; clip, scene and clip picks, and its own previous range or picks.
(def drop-other-selections! ()
  (release-selection!)
  (set! arr-select.scenes '())
  (set! arr-select.rect nil)
  (deselect-clips!))

(def push-lane-action (event)
  (if (view-action? event)
    (view-action event)
    (match event.type
      ;; Picking pushes is a selection of its own: it drops the region, as a
      ;; scene-lane click does.
      :select
      (do
        (drop-other-selections!)
        (set! arr-push.selected (or (get event :ids) '())))
      :clear-selection
      (do
        (set! arr-push.range nil)
        (set! arr-push.selected '()))
      ;; A sweep on the lane selects a time range of the push lane alone.
      :marquee-select
      (do
        (drop-other-selections!)
        (set! arr-push.range (push-range event)))
      :finish-marquee-select
      (let ((range (push-range event)))
        (set! arr-push.range
          (when (> (get range :end) (get range :start)) range)))
      ;; The curve's own sweep; a click drops what was selected.
      :select-range
      (do
        (drop-other-selections!)
        (set! arr-push.selected '())
        (set! arr-push.range
          (when (> (get event :end) (get event :start))
            (dict :start (get event :start) :end (get event :end)))))
      :add-point (host-command "arrangement-push-edit" event)
      :move-point (host-command "arrangement-push-edit" event)
      :delete-point (host-command "arrangement-push-edit" event)
      :move-items-absolute
      (let ((push (find-push (get event :anchor-id))))
        (set! arr-push.drag
          (when push (dict :id push.cid :start (max 0 (get event :start))))))
      :resize-item-absolute
      (let ((push (find-push (get event :id))))
        (set! arr-push.drag
          (when push
            (dict :id push.cid
              :edge (if (= (get event :edge) :start) :start :end)
              :time (get event :time)))))
      :finish-move-items
      (let ((drag arr-push.drag)
            (push (when drag (find-push (get drag :id)))))
        (set! arr-push.drag nil)
        (unless (or (= push nil) (= (get drag :start) push.start))
          (host-command "arrangement-push-move"
            (dict :clip-id push.cid :start-beat (get drag :start)))))
      :finish-resize-items
      (let ((drag arr-push.drag)
            (push (when drag (find-push (get drag :id))))
            (span (when push (push-ghost-span push))))
        (set! arr-push.drag nil)
        (unless (or (= push nil)
                  (and (= (first span) push.start) (= (nth span 1) push.end)))
          (host-command "arrangement-push-resize"
            (dict :clip-id push.cid :start (first span) :end (nth span 1)))))
      ;; Backspace with nothing picked: the lane's own swept range clears
      ;; just that span of the push lane; a song region (Cmd+A, a sweep
      ;; elsewhere) deletes as a region, clips and all.
      :delete-range
      (let ((range arr-push.range))
        (cond
          (range
           (do
             (set! arr-push.range nil)
             (host-command "arrangement-push-clear"
               (dict :start (get range :start) :end (get range :end)))))
          ((not (= song.region nil))
           (seq-song-region-delete))
          (else nil)))
      :delete-items
      (let ((ids (or (get event :ids) '())))
        (set! arr-push.selected '())
        (set! arr-push.range nil)
        (unless (empty? ids)
          (host-command "arrangement-push-delete" (dict :ids ids))))
      _ nil)))

(def push-lane ()
  (timeline
    :key "push-lane"
    :border-top-color :transparent
    :border-bottom-color lane-border-bottom-color
    :border-width lane-border-width
    :width 0 :flex 1
    :height push-lane-height
    ;; It scrolls with the track rows, so vertical deltas go to the scroller.
    :scroll-passthrough :vertical
    :focusable true
    :sidebar-width 0
    :header-height 0
    :time-ruler (dict :mode :bars-beats :beats-per-bar beats-per-bar)
    :grid-density grid-density
    :fine-grid true
    :background-color timeline-background-color
    :title-bar-height clip-title-bar-height
    :item-label-font-size clip-label-font-size
    :item-tint true
    :item-tint-bright eseq.seq-core-state/arrangement-bright-clips
    :item-corner-radius clip-corner-radius
    :item-color :scene-clip-bg
    :loop-visible false
    :playhead-time #'song.position
    :items (append (push-items) (pending-push-items))
    :curve (push-curve)
    :selection-rect (push-selection-rect)
    ;; Light the swept span inside the pushes, as the track lanes do.
    :selection-rect-style :region
    :view-start #'arr-view.start
    :view-duration #'arr-view.duration
    :zoom-min-duration min-view-duration
    :zoom-max-duration max-view-duration
    :magnify-sensitivity arrangement-pinch-zoom
    :content-length #'arr-view.content-length
    ;; Open-ended: no song-end shade or drag limit. The arrangement runs on
    ;; past it (the loop brace bounds playback, and a clip landing past
    ;; the end extends the song).
    :open-ended true
    :snap snap
    :move-snap-mode :alignment-helper
    :resize-snap :grid
    :resize-snap-mode :alignment-helper
    :marquee-snap :grid
    :snap-mode :floor
    :scroll-mode :smooth
    :on-action |event| (push-lane-action event)))

;; The push lane's header: a quiet name in line with the tracks' slabs and
;; level with the pushes' title bars. No card, so it reads as part of the
;; timeline and not as a track.
(def push-header ()
  (h-stack :width :fill :height clip-title-bar-height :gap 0.5 :align :center
    (box :width 0 :flex 1 :height 1)
    (box :width (+ header-name-width header-return-width 0.55) :height clip-title-bar-height :v-align :center
      (h-stack :gap 0.5 :align :center
        (box :width 0.1 :height 0.8)
        (label "Scene pushes" :font-size 10 :color :dim :bg :transparent)))))

(def has-pushes? ()
  (not (and (empty? (or song.pushes '())) (empty? (or song.pending-pushes '())))))

;; The first row of the track scroller, there only while the song (or the
;; take being recorded) has pushes. Framed as a track row is, so the lanes
;; share one x-range.
(def push-row ()
  (if (has-pushes?)
    (box :width :fill :border-color :bg :border-width 3
      (h-stack :width :fill :align :start :gap 0
        (box :key "push-header" :width (header-width) :height push-lane-height :v-align :start
          (push-header))
        (h-stack :width 0 :flex 1 :align :start :gap 0
          (push-lane))))
    (nothing)))

;; The footer and the unused track area share the same time transform as
;; real lanes, but cannot create scene clips or acquire track selection.
(def continuation-lane (key height ruler-height)
  (timeline :key key :width 0 :flex 1 :height height
    :loop-visible false
    :border-top-color (if (> ruler-height 0) lane-border-top-color :transparent)
    :border-bottom-color (if (> ruler-height 0) lane-border-bottom-color :transparent)
    :border-width lane-border-width
    :sidebar-width 0 :header-height ruler-height
    :time-ruler (dict :mode :bars-beats :beats-per-bar beats-per-bar)
    :grid-density grid-density
    :fine-grid true
    :background-color timeline-background-color
    :items '()
    :playhead-time #'song.position
    :view-start #'arr-view.start
    :view-duration #'arr-view.duration
    :content-length #'arr-view.content-length
    ;; Open-ended: no song-end shade or drag limit. The arrangement runs on
    ;; past it (the loop brace bounds playback, and a clip landing past
    ;; the end extends the song).
    :open-ended true
    :zoom-min-duration min-view-duration
    :zoom-max-duration max-view-duration
    :magnify-sensitivity arrangement-pinch-zoom
    :scroll-passthrough :vertical
    :scroll-mode :smooth
    :on-action |event| (when (view-action? event) (view-action event))))

;; Headerless, sidebar-less, single-lane track instance (spec 4.2). Lane
;; scrolling is inert; the outer buffer viewport owns vertical navigation.
;; `top?`: the lane is the first visible one.
;; ── Audio lane gestures (docs/audio-tracks-spec.md §8) ─────────────────────
;; A title-bar click selects a region (and its span as a one-track region,
;; as a clip click does), a double-click opens the clip editor, title-bar
;; drags move and edge drags trim through the same ghost channel clips use,
;; Backspace deletes. A press in the body is a region surface, as on a clip:
;; it parks the cursor where it lands and a drag sweeps a time selection, so
;; part of a region can be copied, pasted, deleted or duplicated with the
;; shared region verbs. Cmd+E splits at the cursor, and a sample dropped from
;; the browser becomes a region where it lands.

(def audio-select (i event)
  (let ((ids (real-region-ids i (get event :ids)))
        (pressed (if (empty? ids) nil (first ids))))
    (cond
      ((= (get event :mode) :toggle) (audio-toggle-select i pressed))
      ;; Pressing a clip of a multi-selection keeps the selection, so the
      ;; drag that follows moves them all.
      ((and (= arr-select.lane i) (> (len arr-select.clips) 1) (listed? pressed arr-select.clips))
       (do
         (eseq.audio-clip/bind! i pressed)
         (set-cursor (get event :time) i)
         (find-audio-region i pressed)))
      (else (audio-select-one i ids event)))))

;; Shift+click: add region `cid` of lane i to the selection, or drop it.
;; A selection on another lane starts over. As in Ableton, the selection is
;; also the time span from the first selected region's start to the last
;; one's end, gaps and all, so the region verbs (copy, paste, duplicate,
;; delete) act on it like any other span.
(def audio-toggle-select (i cid)
  (let ((current (if (= arr-select.lane i) arr-select.clips '()))
        (next (if (listed? cid current)
                (filter |c| (not (= c cid)) current)
                (append current (list cid)))))
    (eseq.sequencer/select-track-for-edit (track i))
    (release-selection!)
    (set! arr-select.clips next)
    (set-lock-regions! (if (empty? next) -1 i) next)
    (if (empty? next)
      (do
        (select-lane-clip! -1 -1)
        (eseq.audio-clip/clear!))
      (let ((newest (nth next (- (len next) 1)))
            (span (audio-span i next)))
        (select-lane-clip! i newest)
        (eseq.audio-clip/bind! i newest)
        (select-region! (track i) (track i) (get span :start) (get span :end))))
    nil))

;; The span regions `ids` of lane i cover, `(dict :start :end)` from the
;; first start to the last end, or nil when none of them exist.
(def audio-span (i ids)
  (let ((rs (map |id| (find-audio-region i id) (real-region-ids i ids))))
    (unless (empty? rs)
      (let ((f (first rs)))
        (dict :start (reduce |acc r| (min acc r.start) f.start rs)
              :end (reduce |acc r| (max acc r.end) f.end rs))))))

(def audio-select-one (i ids event)
  (let ((r (if (empty? ids) nil (find-audio-region i (first ids)))))
    (eseq.sequencer/select-track-for-edit (track i))
    (set! arr-select.scenes '())
    (set! arr-select.rect nil)
    (release-selection!)
    (set! arr-select.clips ids)
    (set-lock-regions! (if (empty? ids) -1 i) ids)
    (set! arr-select.rack-item nil)
    (set! arr-rack.selected -1)
    (select-lane-clip! i (if (= r nil) -1 r.cid))
    (if (= r nil)
      (eseq.audio-clip/clear!)
      (do
        (eseq.audio-clip/bind! i r.cid)
        ;; The region's span becomes a one-track region, so Cmd+C / Cmd+D /
        ;; Backspace act on it through the region verbs like a clip's.
        (select-region! (track i) (track i) r.start r.end)))
    (set-cursor (if (= r nil) (get event :time) r.start) i)
    r))

;; A press in a region's body: the cursor lands where the press did and the
;; selection goes, so the drag that follows sweeps a time region. The clip
;; editor follows the region pressed.
(def audio-body-press (i event)
  (track-clear-selection i event)
  (let ((ids (real-region-ids i (get event :ids))))
    (if (empty? ids)
      (eseq.audio-clip/clear!)
      (eseq.audio-clip/bind! i (first ids)))))

(def audio-split (i time)
  (split-under i (audio-regions i) time "region"
    |r beat| (host-command "audio-region-split" (dict :id r.cid :beat beat))))

(def audio-open-editor (i event)
  (when (audio-select i event)
    (eseq.seq-panels/seq-open-arrangement-piano-roll-bottom-for-track i)))

;; The audio track an audio region drag lands on, given vertical travel
;; `row-delta` from lane i: stays on source lane i whenever the pointer is over
;; a non-audio row.
(def audio-drag-target (i row-delta)
  (let ((delta (or row-delta 0)))
    (if (< (abs delta) 0.25)
      i
      (let ((other (region-other-track i delta)))
        (if (and (>= other 0) (audio-track? (track other))) other i)))))

(def audio-move-ghost (i event)
  (let ((r (find-audio-region i (get event :anchor-id)))
        (start (max 0 (get event :start)))
        (target (audio-drag-target i (get event :row-delta)))
        (copy (= (get event :copy) true)))
    (if (= r nil)
      (do
        (set! arr-drag.track nil)
        (set! arr-drop.lane -1))
      (do
        (set! arr-drag.track
          (dict :kind :audio-move :track i :target target :copy copy
            :id r.cid :ids (real-region-ids i (get event :ids)) :start start))
        (if (and (= target i) (not copy))
          (do
            (set! arr-drop.lane -1)
            (ghost-clip! i 1 r.cid start))
          (do
            (clear-ghost!)
            (set! arr-drop.lane target)
            (set! arr-drop.start start)
            (set! arr-drop.end (+ start (- r.end r.start)))
            (set! arr-drop.sample -1)))))))

(def audio-move-finish (i event)
  (let ((drag arr-drag.track)
        (mine (and drag (= (get drag :kind) :audio-move) (= (get drag :track) i)))
        (r (when mine (find-audio-region i (get drag :id)))))
    (set! arr-drag.track nil)
    (set! arr-drop.lane -1)
    (clear-region-ghost!)
    (unless (= r nil)
      (let ((target (if (= (get event :row-delta) nil)
                      (or (get drag :target) i)
                      (audio-drag-target i (get event :row-delta))))
            (copy (if (= (get event :copy) nil)
                    (= (get drag :copy) true)
                    (= (get event :copy) true)))
            (start (get drag :start))
            (ids (get drag :ids)))
        (unless (and (= target i) (not copy) (= start r.start))
          (let ((delta (- start r.start)))
            (if (> (len ids) 1)
              ;; A multi-selection moves (or copies) together; its span follows.
              (let ((span (audio-span i ids)))
                (host-command "audio-regions-move"
                  (dict :ids ids :delta delta :track target :copy copy))
                (select-region! (track target) (track target)
                  (+ delta (get span :start)) (+ delta (get span :end))))
              (do
                (host-command "audio-region-move"
                  (dict :id r.cid :start start :track target :copy copy))
                ;; The selected span follows the region to where it landed.
                (select-region! (track target) (track target)
                  start (+ start (- r.end r.start)))))))))))

(def audio-resize-ghost (i event)
  (let ((edge (if (= (get event :edge) :start) :start :end))
        (id (get event :id))
        (stretch (and (= edge :end) (if (get event :stretch) true false))))
    (set! arr-drag.track
      (dict :kind :audio-resize :track i :id id :edge edge :time (get event :time) :stretch stretch))
    (ghost-clip! i (if (= edge :start) 2 3) (if (= id nil) -1 id) (get event :time))))

;; An edge dragged past the other one deletes the region, as for clips.
;; Shift+drag on a warped region's right edge stretches `sample-bpm` to fit.
(def audio-resize-finish (i)
  (let ((drag arr-drag.track)
        (mine (and drag (= (get drag :kind) :audio-resize) (= (get drag :track) i)))
        (r (when mine (find-audio-region i (get drag :id))))
        (time (when mine (max 0 (get drag :time))))
        (stretch (when mine (get drag :stretch))))
    (set! arr-drag.track nil)
    (clear-ghost!)
    (unless (= r nil)
      (let ((start (if (= (get drag :edge) :start) time r.start))
            (end (if (= (get drag :edge) :start) r.end time)))
        (if (>= start end)
          (audio-delete i (list r.cid))
          (unless (and (= start r.start) (= end r.end))
            (if (and stretch r.warp (= (get drag :edge) :end))
              (host-command "audio-region-resize" (dict :id r.cid :start start :end end :stretch true))
              (host-command "audio-region-resize" (dict :id r.cid :start start :end end)))))))))

(def audio-delete (i ids)
  (let ((ids (real-region-ids i ids)))
    (deselect-clips!)
    (release-selection!)
    (eseq.audio-clip/clear!)
    (unless (empty? ids)
      (host-command "audio-regions-delete" (dict :ids ids)))))

;; A sample dropped on the lane: a region at the drop beat (the beat grid,
;; finer than the bar snap scene drops use).
;; The beat a sample dropped at the pointer lands on.
(def audio-drop-beat (event)
  (max 0 (floor (pointer-time event))))

;; The sample files a drop or drag `payload` carries (`:paths`, else its
;; one `:path`), or '() for a folder.
(def dropped-files (payload)
  (let ((paths (get payload :paths))
        (path (get payload :path)))
    (cond
      ((not (= paths nil)) paths)
      ((or (= path nil) (= path "")) '())
      (else (list path)))))

;; What a lane takes for its track rather than its timeline: an instrument,
;; preset or sound replaces the track's instrument and an effect joins its
;; chain, wherever along the lane it lands. A sample is left to the header:
;; over a timeline it reads as "put it here", which only an audio lane can.
(def lane-sound-drags
  '("instrument" "instrument-preset" "sound" "audio-effect" "midi-effect"))
(def lane-sound-drop-types (t)
  (filter (lambda (kind) (listed? kind lane-sound-drags)) (eseq.mixer/track-drop-types t)))
(def sound-drop? (event) (listed? (get event :drag-type) lane-sound-drags))

;; While a sample is dragged over lane i: preview the regions it would make,
;; laid end to end as the drop lays them (a file the drop cannot read adds
;; nothing). Any other drag clears it, so a cancelled sample drag's ghost
;; never shows under the next one.
(def audio-drag-over (i event)
  (let ((files (if (= (get event :drag-type) "sample")
                 (dropped-files (get event :payload))
                 '())))
    (if (empty? files)
      (set! arr-drop.lane -1)
      (do
        (audio-drag-preview files)
        (let ((beats-per-second (/ transport.bpm 60))
              (beats (reduce |acc f|
                       (let ((secs (seq-audio-file-seconds f)))
                         (+ acc (if (= secs nil) 0 (* secs beats-per-second))))
                       0 files))
              (start (audio-drop-beat event)))
          (set! arr-drop.lane i)
          (set! arr-drop.start start)
          (set! arr-drop.end (+ start beats)))))))

;; One dragged file draws its waveform in the preview: its decode starts the
;; moment the drag reaches a lane. Several draw as a plain ghost.
(def audio-drag-preview (files)
  (let ((preview (if (= (len files) 1) (seq-audio-drag-preview (first files)) nil)))
    (set! arr-drop.sample (if (= preview nil) -1 (get preview :id)))
    (set! arr-drop.seconds (if (= preview nil) 0 (get preview :seconds)))))

(def audio-drop (i event)
  (set! arr-drop.lane -1)
  ;; The drop imports the file for real; its preview waveform is done.
  (seq-audio-drag-preview-clear)
  (let ((files (dropped-files (get event :payload))))
    (if (empty? files)
      (status "Drop a sample file, not a folder")
      (host-command "audio-regions-drop"
        (dict :track i :beat (audio-drop-beat event) :paths files)))))

;; The take lane i is recording, as an item that grows with the playhead.
(def recording-items (i)
  (let ((t (track i)))
    (if (or (= t nil) (= t.audio-recording nil))
      '()
      (list (dict
        :id -1
        :lane 0
        :start (get t.audio-recording :start)
        :end (get t.audio-recording :end)
        :kind :audio
        :label "Recording"
        ;; The waveform so far, registered by the host as the take grows;
        ;; :span is the item's whole length, so it fills in from the left.
        :content (dict :sample (get t.audio-recording :sample) :offset 0
                   :span (get t.audio-recording :span)
                   :loop-start 0 :loop-end 0)
        :color '(0.78 0.16 0.14))))))

(def audio-items (i)
  (append (audio-region-items i) (recording-items i)))

(def audio-region-items (i)
  (let ((color (clip-color i))
        (dimmed (lane-latched? i)))
    (map |r|
      (dict
        :id r.cid
        :lane 0
        :start r.start
        :end r.end
        :kind :audio
        ;; Shift+click selections light every selected region.
        :selected (and (= arr-select.lane i) (listed? r.cid arr-select.clips))
        :label (eseq.audio-clip/region-label r)
        ;; An offline source draws an empty body: there is nothing to show.
        ;; loop-start/-end are 0 (no loop) unless the region loops.
        :content (when r.loaded
                   (dict :sample r.sample :offset r.offset :span r.span
                     :loop-start r.loop-start :loop-end r.loop-end
                     :gain (pow 10 (/ r.gain 20))
                     :reversed r.reversed))
        ;; Fade and crossfade handles (beats), dragged as :fade-item.
        :fades (dict :in r.fade-in-beats :out r.fade-out-beats
                 :in-curve r.fade-in-curve :out-curve r.fade-out-curve
                 :xfade-pre r.xfade-pre :xfade-post r.xfade-post
                 :xfade-next r.xfade-next)
        :dimmed (or dimmed r.muted)
        :color color)
      (audio-regions i))))

(def audio-lane-action (i event)
  (if (view-action? event)
    (view-action event)
    (match event.type
      :select
      (audio-select i event)
      :double-click-item
      (audio-open-editor i event)
      :clear-selection
      (audio-body-press i event)
      :set-cursor
      (do
        (eseq.sequencer/select-track-for-edit (track i))
        (set-cursor (get event :time) i))
      :move-items-absolute
      (audio-move-ghost i event)
      :finish-move-items
      (audio-move-finish i event)
      :slip-item
      (host-command "audio-region-slip"
        (dict :id (get event :id) :delta (get event :delta-beats) :live true))
      :finish-slip-item
      (host-command "audio-region-slip-end" (dict :id (get event :id)))
      :resize-item-absolute
      (audio-resize-ghost i event)
      :finish-resize-items
      (audio-resize-finish i)
      :delete-items
      (audio-delete i (get event :ids))
      ;; The region verbs carry audio (copy keeps each slice's audio).
      :copy-items
      (seq-song-region-copy)
      :paste-items
      (seq-song-region-paste (get event :time))
      :split-items
      (audio-split i (get event :time))
      ;; A fade handle drag: its length or curve, live, one undo step. A
      ;; fade-in dragged left over the region before (or a fade-out right
      ;; over the one after) becomes a crossfade.
      :fade-item
      (host-command "audio-region-fade"
        (dict :id (get event :id) :handle (get event :handle)
          :value (get event :value) :live true))
      ;; The released handle ends the drag's undo step.
      :finish-fade-item
      (host-command "audio-region-fade-end" (dict :id (get event :id)))
      ;; A region sweep still selects time across lanes (region spec 4.2).
      :marquee-select
      (ghost-region! (region-from-event i event) 4 0)
      :finish-marquee-select
      (region-commit (region-from-event i event))
      ;; Background double-clicks create nothing: there is no empty audio.
      _ nil)))

;; ── Audio clip shortcuts & context menu (docs/audio-tracks-daw-parity-spec.md §6) ──

(def selected-audio-ids ()
  (let ((i arr-select.lane))
    (if (and (>= i 0) (audio-track? (track i)))
      (real-region-ids i arr-select.clips)
      '())))

;; Audio regions on lane `i` overlapping `[start, end)`.
(def audio-regions-in-span (i start end)
  (filter |r| (and (> r.end start) (< r.start end)) (audio-regions i)))

;; True when `song.region` is active and covers lane `i` at beat `at`.
(def audio-in-time-selection? (i at)
  (let ((sel song.region))
    (and (not (= sel nil))
         (> sel.end sel.start)
         (lane-in? i (region-lane-a sel) (region-lane-b sel))
         (>= at sel.start)
         (<= at sel.end))))

;; Regions currently targeted by clip-level shortcuts (`0`, `r`): explicit
;; clip selection first, else every audio region covered by `song.region`.
(def selected-audio-regions ()
  (let ((ids (selected-audio-ids))
        (i arr-select.lane))
    (if (not (empty? ids))
      (filter |r| (not (= r nil)) (map |id| (find-audio-region i id) ids))
      (let ((sel song.region))
        (if (and (not (= sel nil)) (> sel.end sel.start))
          (let ((a (region-lane-a sel))
                (b (region-lane-b sel))
                (covered (filter |t| (and (audio-track? t) (lane-in? t.index a b)) (tracks))))
            (reduce |acc t| (append acc (audio-regions-in-span t.index sel.start sel.end)) '() covered))
          '())))))

;; Toggle mute on all selected audio regions (`0` key or context menu). If every
;; selected region is already muted, unmute them all; otherwise mute them all.
(def audio-toggle-mute-selected ()
  (let ((rs (selected-audio-regions)))
    (if (empty? rs)
      false
      (let ((ids (map |r| r.cid rs))
            (all-muted (reduce |acc r| (and acc r.muted) true rs)))
        (host-command "audio-region-set" (dict :ids ids :muted (not all-muted)))
        true))))

;; Toggle reverse on all selected audio regions (`r` key or context menu).
(def audio-toggle-reverse-selected ()
  (let ((rs (selected-audio-regions)))
    (if (empty? rs)
      false
      (let ((ids (map |r| r.cid rs))
            (all-rev (reduce |acc r| (and acc r.reversed) true rs)))
        (host-command "audio-region-set" (dict :ids ids :reversed (not all-rev)))
        true))))

;; Consolidate (`Cmd+J`) selected audio regions or the swept time selection on
;; covered audio tracks into one merged clip.
(def audio-consolidate-selected ()
  (let ((r song.region))
    (if (and (not (= r nil)) (> r.end r.start))
      (let ((a (region-lane-a r))
            (b (region-lane-b r))
            (covered (filter |t| (and (audio-track? t) (lane-in? t.index a b)) (tracks)))
            (idxs (map |t| t.index covered)))
        (if (empty? idxs)
          false
          (do
            (host-command "audio-consolidate" (dict :tracks idxs :start r.start :end r.end))
            true)))
      (let ((ids (selected-audio-ids)))
        (if (empty? ids)
          false
          (do
            (host-command "audio-consolidate" (dict :ids ids))
            true))))))

;; Nudge selected audio regions left (`dir` = -1) or right (`dir` = +1) by
;; `step` beats (default 1/16 beat = 0.25), clamping at beat 0.
(def audio-nudge-selected (dir step)
  (let ((ids (selected-audio-ids))
        (i arr-select.lane))
    (if (empty? ids)
      false
      (let ((span (audio-span i ids))
            (raw (* dir (or step 0.25)))
            (delta (max (- 0 (get span :start)) raw)))
        (unless (= delta 0)
          (host-command "audio-regions-move" (dict :ids ids :delta delta))
          (select-region! (track i) (track i)
            (+ delta (get span :start)) (+ delta (get span :end))))
        true))))

(def begin-audio-rename (r)
  (set! arr-audio-menu.open false)
  (when (not (= r nil))
    (set! arr-audio-rename.cid r.cid)
    (set! arr-audio-rename.draft r.name)
    (set! arr-audio-rename.placeholder r.name)
    (set! arr-audio-rename.open true)))

(def finish-audio-rename (commit)
  (let ((cid arr-audio-rename.cid))
    (when (and commit (>= cid 0))
      (host-command "audio-region-set" (dict :id cid :name arr-audio-rename.draft)))
    (set! arr-audio-rename.open false)
    (set! arr-audio-rename.cid -1)
    (set! arr-audio-rename.draft "")))

(def audio-rename-modal ()
  (let ((open arr-audio-rename.open))
    (modal :key "arr-audio-rename-modal" :is-open open
      :on-close (lambda () (finish-audio-rename false))
      :title "Rename Audio Clip"
      :width-px 460 :height-px 220
      (if open
        (v-stack :width :fill :height :fill :gap 0.6
          (v-stack :width :fill :gap 0.3
            (label "Name" :bg :transparent :font-size 11)
            (text-input :key "arr-audio-rename-input" :width :fill :height 1.35 :font-size 11
              :value arr-audio-rename.draft
              :placeholder arr-audio-rename.placeholder
              :auto-focus true
              :select-all-on-focus true
              :on-change (lambda (v) (set! arr-audio-rename.draft v))
              :on-submit (lambda () (finish-audio-rename true))
              :on-cancel (lambda () (finish-audio-rename false))))
          (label "Leave blank to restore the source file name."
            :key "arr-audio-rename-hint" :bg :transparent :font-size 10.5 :color :dim :flex 1)
          (h-stack :width :fill :gap 0.8 :align :center
            (box :height 0 :flex 1)
            (button "Cancel" :key "arr-audio-rename-cancel" :variant :ghost
              :on-click |event| (finish-audio-rename false))
            (button "Rename" :key "arr-audio-rename-commit"
              :on-click |event| (finish-audio-rename true))))
        (nothing)))))

(def open-audio-menu (i event)
  (set! arr-scene-menu.open false)
  (set! arr-pattern-menu.open false)
  (cancel-placement)
  (let ((t (track i))
        (at (pointer-time event))
        (in-time-sel (audio-in-time-selection? i at))
        (r (first (filter |r| (and (<= r.start at) (> r.end at)) (audio-regions i)))))
    ;; Keep an existing swept time selection or multi-clip selection intact
    ;; when right-clicking inside it; only collapse to the single clicked clip
    ;; when right-clicking outside the active selection.
    (when (and (not (= r nil))
               (not in-time-sel)
               (not (and (= arr-select.lane i) (listed? r.cid arr-select.clips))))
      (audio-select-one i (list r.cid) (dict :time at)))
    (set! arr-audio-menu.track t)
    (set! arr-audio-menu.time at)
    (set! arr-audio-menu.region r)
    (open-menu! arr-audio-menu event)))

(def audio-context-menu ()
  (let ((t arr-audio-menu.track)
        (r arr-audio-menu.region)
        (at arr-audio-menu.time)
        (in-time-sel (and (listed? t (tracks)) (audio-in-time-selection? t.index at)))
        (sel-region song.region))
    (apply menu-of arr-audio-menu
      (if (not (= r nil))
        (let ((ids (if in-time-sel
                     (let ((covered (map |c| c.cid
                                      (audio-regions-in-span t.index sel-region.start sel-region.end))))
                       (if (empty? covered) (list r.cid) covered))
                     (let ((sel (selected-audio-ids)))
                       (if (and (not (empty? sel)) (listed? r.cid sel)) sel (list r.cid)))))
              (can-split (and (> at r.start) (< at r.end))))
          (list
            (menu-item (if r.muted "Unmute" "Mute") :key "arr-audio-menu-mute"
              :shortcut "0"
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (host-command "audio-region-set" (dict :ids ids :muted (not r.muted)))))
            (menu-item "Warp" :key "arr-audio-menu-warp"
              :checked r.warp
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (host-command "audio-region-set" (dict :ids ids :warp (not r.warp)))))
            (menu-item "Reverse" :key "arr-audio-menu-reverse"
              :shortcut "R"
              :checked r.reversed
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (host-command "audio-region-set" (dict :ids ids :reversed (not r.reversed)))))
            (menu-item "Normalize (-0.3 dB)" :key "arr-audio-menu-normalize"
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (host-command "audio-regions-normalize" (dict :ids ids :target-db -0.3))))
            (menu-item "Invert Polarity (Ø)" :key "arr-audio-menu-polarity"
              :checked r.polarity-invert
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (host-command "audio-region-set"
                    (dict :ids ids :polarity-invert (not r.polarity-invert)))))
            (menu-item "Channel Mode" :key "arr-audio-menu-channel-mode"
              (each (list (dict :id "stereo" :label "Stereo")
                          (dict :id "mono" :label "Mono")
                          (dict :id "left" :label "Left")
                          (dict :id "right" :label "Right")
                          (dict :id "swap" :label "Swap L/R")) |entry|
                (menu-item (get entry :label) :key (str "arr-audio-menu-ch-" (get entry :id))
                  :checked (= r.channel-mode (get entry :id))
                  :on-select |event|
                    (do
                      (set! arr-audio-menu.open false)
                      (host-command "audio-region-set"
                        (dict :ids ids :channel-mode (get entry :id)))))))
            (menu-item "Split Here" :key "arr-audio-menu-split"
              :disabled (not can-split)
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (when can-split
                    (host-command "audio-region-split" (dict :id r.cid :beat at)))))
            (menu-item "Consolidate" :key "arr-audio-menu-consolidate"
              :shortcut "Cmd+J"
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (if in-time-sel
                    (audio-consolidate-selected)
                    (host-command "audio-consolidate" (dict :ids ids)))))
            (menu-item "Duplicate" :key "arr-audio-menu-duplicate"
              :shortcut "Cmd+D"
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (host-command "audio-region-duplicate" (dict :id r.cid))))
            (menu-item "Rename…" :key "arr-audio-menu-rename"
              :on-select |event| (begin-audio-rename r))
            (menu-item "Delete" :key "arr-audio-menu-delete"
              :shortcut "Backspace"
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (when (listed? t (tracks))
                    (audio-delete t.index ids))))))
        (append
          (if in-time-sel
            (list
              (menu-item "Consolidate" :key "arr-audio-menu-consolidate"
                :shortcut "Cmd+J"
                :on-select |event|
                  (do
                    (set! arr-audio-menu.open false)
                    (audio-consolidate-selected))))
            '())
          (list
            (menu-item "Paste Here" :key "arr-audio-menu-paste"
              :shortcut "Cmd+V"
              :on-select |event|
                (do
                  (set! arr-audio-menu.open false)
                  (when (listed? t (tracks))
                    (set-cursor at t.index)
                    (seq-song-region-paste at))))))))))

(def track-lane (i t top?)
  (timeline
    :key (str "track-lane-" i)
    ;; Lanes stack flush in a :gap 0 v-stack, so a lane that drew both edges
    ;; would butt its 1 px top against the previous lane's 1 px bottom and
    ;; read as a 2 px seam. Each lane owns only its bottom separator; the
    ;; topmost visible lane adds the top edge back so the block still closes.
    :border-top-color (if top? lane-border-top-color :transparent)
    :border-bottom-color lane-border-bottom-color
    :border-width lane-border-width
    :width 0 :flex 1
    :height (lane-height-for t)
    :collapsed (lane-collapsed? t)
    ;; Vertical scrolling belongs to the enclosing track scroll container;
    ;; horizontal deltas still pan the shared time axis.
    :scroll-passthrough :vertical
    :background-color timeline-background-color
    :title-bar-height clip-title-bar-height
    ;; Title-bar double-click opens an existing clip; background double-click
    ;; uses the timeline's standard :finish-create-item action to create an
    ;; empty take clip.
    :double-click-items true
    :item-label-font-size clip-label-font-size
    :item-tint true
    :item-tint-bright eseq.seq-core-state/arrangement-bright-clips
    :item-corner-radius clip-corner-radius
    :sidebar-width 0
    :header-height 0
    ;; Track lanes draw NO ruler (:header-height 0 gates every bit of ruler
    ;; chrome), but they still need the bar/beat time base: it is what picks
    ;; the zoom-adaptive grid ladder that both the lane's grid lines and the
    ;; :grid snapping (region marquee, clip resize) quantize to. Without it a
    ;; lane falls back to the SECONDS ladder — steps like 5 or 10 beats — so
    ;; its grid lines miss bar lines the ruler above is labelling, and a
    ;; region drag snaps to those same wrong positions.
    :time-ruler (dict :mode :bars-beats :beats-per-bar beats-per-bar)
    :grid-density grid-density
    :fine-grid true
    :focusable true
    :playhead-time #'song.position
    ;; Every fast-changing surface below is bound: the cursor, the live drag
    ;; ghost, the click selection, the sound binding and the region highlight
    ;; update by repainting the lanes, never by rerunning the arrangement
    ;; effect (UI_PERFORMANCE_TUNING.md ownership boundaries). The lanes
    ;; share the fields; :lane-key and the *-lane props pick the lane that
    ;; draws each one.
    :lane-key i
    :cursor-time #'arr-view.cursor-time
    :cursor-lane #'arr-view.cursor-track
    :cursor-marker-visible false
    :cursor-line-visible true
    :cursor-color track-cursor-color
    :cursor-line-width track-cursor-width
    :placement-active (if (= (placement-target-source i) nil) 0 1)
    :placement-item (placement-item i)
    :on-right-click |event| (if (audio-track? t) (open-audio-menu i event) (open-placement-menu i event))
    :drop-types (if (audio-track? t)
                  (list "sample" "transport-scene")
                  (append (list "transport-scene" (str "track-pattern-" t.tid))
                          (lane-sound-drop-types t)))
    :on-drag-over |event| (audio-drag-over i event)
    :drop-ghost-lane #'arr-drop.lane
    :drop-ghost-start #'arr-drop.start
    :drop-ghost-end #'arr-drop.end
    :drop-ghost-sample #'arr-drop.sample
    :drop-ghost-seconds #'arr-drop.seconds
    :drop-ghost-generation #'arr-drop.generation
    :drop-ghost-color (clip-color i)
    :on-drop |event|
      (if (= (get event :drag-type) "sample")
        (audio-drop i event)
        (cond
          ((sound-drop? event)
           (eseq.mixer/drop-on-track (merge event :target (dict :kind "track" :track i))))
          ((= (get (get event :payload) :pattern-id) nil) (drop-scene event))
          (else (drop-track-pattern i event))))
    :items (if (audio-track? t) (audio-items i) (track-items i))
    :selected-id #'arr-select.clip
    :selected-lane #'arr-select.lane
    :bound-id #'arr-lanes.bound-clip
    :bound-lane #'arr-lanes.bound-lane
    :ghost-kind #'arr-drag.ghost
    :ghost-id #'arr-drag.clip
    :ghost-time #'arr-drag.time
    :ghost-region-a #'arr-drag.region-a
    :ghost-region-b #'arr-drag.region-b
    :ghost-lane-a #'arr-drag.lane-a
    :ghost-lane-b #'arr-drag.lane-b
    ;; Region highlight (region spec 4.4): the ghost while a drag is live,
    ;; else the committed region. Empty lanes light up too — the region is a
    ;; rectangle over time, not over clips.
    :region-a #'arr-lanes.region-a
    :region-b #'arr-lanes.region-b
    :region-on #'arr-lanes.region-on
    :region-lane-a #'arr-lanes.region-lane-a
    :region-lane-b #'arr-lanes.region-lane-b
    :selection-rect-style :region
    :view-start #'arr-view.start
    :view-duration #'arr-view.duration
    :zoom-min-duration min-view-duration
    :zoom-max-duration max-view-duration
    :magnify-sensitivity arrangement-pinch-zoom
    :content-length #'arr-view.content-length
    ;; Open-ended: no song-end shade or drag limit. The arrangement runs on
    ;; past it (the loop brace bounds playback, and a clip landing past
    ;; the end extends the song).
    :open-ended true
    :lane-scroll 0
    :snap snap
    ;; Audio regions trim to a 64th of a beat (micro edits at deep zoom);
    ;; pattern clips keep one beat.
    :min-duration (if (audio-track? t) 0.015625 1)
    ;; A background double-click creates an editable take clip. Give that
    ;; discrete gesture a musically useful span instead of falling back to
    ;; the timeline's one-beat resize minimum.
    :create-duration beats-per-bar
    :resize-snap :grid
    :marquee-snap :grid
    :snap-mode :floor
    ;; A title-bar drag snaps the same way an edge drag does (region spec 6.3):
    ;; the zoom-adaptive grid ladder plus neighbouring clip edges.
    :move-snap-mode :alignment-helper
    :resize-snap-mode :alignment-helper
    :scroll-mode :smooth
    :on-focus-key lane-focus-key
    :curve (unless (lane-collapsed? t) (automation-curve t))
    :on-action |event| (lane-event t event
                         |event| (if (audio-track? t) (audio-lane-action i event) (track-action i event)))))

;; ── Rack rows (docs/arrangement-rack-lanes-spec.md §6) ─────────────────────
;; Every group has a row above its first track, to mix and automate its bus;
;; its disclosure collapses its tracks (`g.collapsed`, the sequencer's
;; toggle). A drum rack with a clip bank has a lane of its own there: its
;; rack-lane clips, each playing one rack clip whole. Any other group's lane
;; is an overview of its tracks' clips.

;; Every track heard through group g: its own, and its racks' pads.
(def group-tracks (g)
  (reduce |acc r| (append acc r.tracks) g.tracks g.racks))

(def first-of-tracks (all)
  (let ((t (reduce |acc m| (if (or (= acc nil) (< (track-order m) (track-order acc))) m acc) nil all)))
    (if (= t nil) -1 t.index)))

(def group-first-track (g) (first-of-tracks (group-tracks g)))

;; The groups with a row.
(def arr-groups () (filter |g| (not (empty? (group-tracks g))) (groups)))

(def group? (x) (listed? x (groups)))

;; Whether g is hidden in a collapsed group.
(def group-hidden? (g)
  (let ((p g.parent)) (if p p.collapsed false)))

;; The first and last row keys g's row stands for: its rack row's, its first
;; track's while it hides them, else its tracks' from first to last.
(def group-keys (g)
  (cond
    ((clip-rack? g) (let ((k (rack-row-key g))) (list k k)))
    (g.collapsed (let ((k (track-row-key (group-first-track g)))) (list k k)))
    (else
      (let ((keys (map |t| (track-row-key t.index) (group-tracks g))))
        (list (reduce |acc k| (min acc k) (first keys) keys)
              (reduce |acc k| (max acc k) (first keys) keys))))))

;; Whether region r takes in what g's row stands for, its bus's automation
;; with it.
(def region-covers-group? (r g)
  (cond
    ((clip-rack? g) (listed? g r.racks))
    (g.collapsed (listed? (track (group-first-track g)) r.tracks))
    (else
      (let ((out (filter |t| (not (listed? t r.tracks)) (group-tracks g))))
        (and (< (len out) (len (group-tracks g)))
          (empty? (filter |t| (not t.collapsed) out)))))))

;; Whether group g is a rack with a clip bank, i.e. has a rack lane.
(def clip-rack? (g)
  (and (not (= g nil)) g.rack (not g.legacy) (not (empty? g.clips))))

;; The clip-bearing rack track t is a member of, or nil.
(def track-clip-rack (t)
  (let ((g (when t t.group)))
    (when (clip-rack? g) g)))

;; The index of g's first member in display order (its rack row sits above it).
(def rack-first-member (g) (first-of-tracks g.tracks))

;; The clip-bearing racks with members: the racks with a rack row.
(def clip-racks ()
  (filter |g| (and (clip-rack? g) (not (empty? g.tracks))) (groups)))

(def rack-lane-state (g) (arr-rack-lane g.gid))

;; The arrangement's visible tracks: the collapse-aware order, less those in
;; a collapsed group (its row stands for them).
(def arr-visible-track-indices ()
  (filter |i|
      (let ((t (track i)) (g t.group))
        (not (and g (or g.collapsed (group-hidden? g)))))
    (eseq.track-collapse/visible-track-indices)))

;; The rows of the track list in order: a group's above its first track, even
;; when it is collapsed (`(dict :rack g)` for a rack with a lane of its own,
;; `(dict :group g)` for any other), a rack's below the group it is in, and
;; `(dict :track i)` for each visible track.
(def arr-row-items ()
  (let ((visible (arr-visible-track-indices))
        (heads (map |g| (list (group-first-track g) (if (clip-rack? g) (dict :rack g) (dict :group g)) g)
                 (filter |g| (not (group-hidden? g)) (arr-groups))))
        (outer (filter |h| (let ((g (nth h 2))) (= g.parent nil)) heads))
        (inner (filter |h| (let ((g (nth h 2))) (not (= g.parent nil))) heads))
        (above (lambda (i from) (map |h| (nth h 1) (filter |h| (= (first h) i) from)))))
    (reduce |acc t|
        (append acc (above t.index outer) (above t.index inner)
          (if (listed? t.index visible) (list (dict :track t.index)) '()))
      '()
      (ordered-tracks))))

;; A rack-lane clip's tint: its rack clip's color, else the rack's, lifted
;; like a track clip's.
(def rack-clip-color (g c)
  (scale-rgb (if (= (get c :color) nil) (rgb-list g.color) (get c :color)) 1.15))

;; The rack-lane spans a running capture would write, `(dict :clip c :start
;; :end)` each: a span runs to the next one's start, or to the record head
;; while it is the last, so the rack row grows under the playhead the way the
;; track lanes' provisional launches do. A launch that left the rack silent
;; (no :rack-clip) only ends the span before it.
(def pending-rack-spans (g)
  (filter |span| (not (= (get (get span :clip) :rack-clip) nil))
    (pending-span-items g.pending-arr-clips
      |c end| (dict :clip c :start (get c :start) :end end))))

;; The committed rack-lane clips as spans, in pending-rack-spans' shape.
(def rack-spans (g)
  (map |c| (dict :clip c :start (get c :start) :end (get c :end)) g.arr-clips))

;; A rack-lane span's ring glyph. A committed clip carries its :cycle; a
;; provisional one's span is still growing, so it gives its :length in beats.
(def rack-span-content (span)
  (let ((c (get span :clip)))
    (dict :rings (get c :rings)
      :cycle (get c :cycle)
      :cycle-beats (when (= (get c :cycle) nil) (get c :length))
      :phase (get c :phase))))

;; A rack row's items: one per rack-lane clip, labelled with its rack clip
;; and drawn as a ring summary (one ring per member, a tick per hit) rather
;; than notes. The clip owns no pattern data of its own. Committed clips are
;; addressed by :cid (rack-lane-action); provisional clips of a running
;; capture follow and carry no :cid, so no :id (inert, like every pending
;; item).
(def rack-lane-items (g)
  (map |span|
      (let ((c (get span :clip)))
        (dict
          :id (get c :cid)
          :lane 0
          :start (get span :start)
          :end (get span :end)
          :kind :midi
          :label (get c :name)
          :color (rack-clip-color g c)
          ;; No :cid: a running capture is writing it, so it is what plays.
          :dimmed (and (not (= (get c :cid) nil)) (rack-latched? g))
          :grow (get span :grow)
          :content (rack-span-content span)))
    (append (rack-spans g) (pending-rack-spans g))))

;; What member track i plays under its rack's lane: per rack-lane span (and
;; provisional one), the member's pattern in that rack clip, drawn like a
;; pattern clip from the host's flattened :note-dots. The rack lane owns
;; these spans, and a clip on the member's own lane overrides them (spec
;; §2.1), so the lane's own clips are drawn on top. A committed one carries a
;; string :id ("rack-<cid>-<track>"), which never names a stored clip, so
;; move, resize and delete pass it by, while a click binds its pattern for
;; editing (rack-member-select). A provisional one has no id, like all
;; pending content.
(def rack-member-item (i span member)
  (let ((cid (get (get span :clip) :cid))
        (id (unless (= cid nil) (str "rack-" cid "-" i)))
        (start (get span :start))
        (dots (get member :note-dots)))
    (dict
      :id id
      :selected (and (not (= id nil)) (= id arr-select.rack-item))
      :rack-cid cid
      :pid (get member :pid)
      :offset-steps (get member :offset-steps)
      :lane 0
      :start start
      :end (get span :end)
      :grow (get span :grow)
      :kind :midi
      :label (pattern-label (get member :pid))
      :color (clip-color i)
      :dimmed (and (not (= cid nil)) (lane-latched? i))
      :content (unless (empty? dots)
                 (dict :dots dots
                   :cycle (span-cycle (get member :length) (- (get span :end) start))
                   ;; A growing span has no span yet: the timeline sizes
                   ;; the cycle from beats against the playhead.
                   :cycle-beats (when (get span :grow) (get member :length))
                   :phase (get member :phase))))))

;; Lane i's rack member items for `spans`.
(def rack-member-items-of (i spans)
  (reduce |acc span|
      (append acc
        (map |member| (rack-member-item i span member)
          (filter |member| (= (get member :track) i)
            (get (get span :clip) :members))))
    '()
    spans))

(def rack-member-items (i)
  (let ((g (track-clip-rack (track i))))
    (if (= g nil)
      '()
      (rack-member-items-of i (append (rack-spans g) (pending-rack-spans g))))))

;; Lane i's committed rack member items (the addressable ones).
(def committed-rack-member-items (i)
  (let ((g (track-clip-rack (track i))))
    (if (= g nil) '() (rack-member-items-of i (rack-spans g)))))

;; The committed rack member item of lane i an event's ids name, or nil.
;; Stored clips have numeric ids, so an event naming none of these strings
;; costs nothing.
(def rack-member-hit (i ids)
  (let ((named (filter string? ids)))
    (unless (empty? named)
      (first (filter |item| (listed? (get item :id) named)
               (committed-rack-member-items i))))))

;; The committed rack member item of lane i under beat `at`, or nil.
(def rack-member-at (i at)
  (first (filter |item| (and (<= (get item :start) at) (> (get item :end) at))
           (committed-rack-member-items i))))

;; A click on a rack member item: select the track and bind the member's
;; pattern in that rack clip as its edit focus, like a pattern clip click.
;; Edits change the pattern itself, so every span playing the rack clip
;; changes with it.
(def rack-member-select (i item)
  (eseq.sequencer/select-track-for-edit (track i))
  (set! arr-select.scenes '())
  (set! arr-select.rect nil)
  (clear-region-ghost!)
  (deselect-clips!)
  (set! arr-select.rack-item (get item :id))
  (seq-arrangement-rack-member-bind i (get item :rack-cid))
  (set-cursor (get item :start) i)
  item)

;; Lane i's selected rack member item, or nil.
(def selected-rack-member (i)
  (let ((id arr-select.rack-item))
    (unless (= id nil)
      (first (filter |item| (= (get item :id) id) (committed-rack-member-items i))))))

;; Deleting a rack member item deletes the rack-lane clip it shows: the item
;; is that clip's span seen from one pad, and the rack row owns the span.
(def rack-member-delete (i item)
  (deselect-clips!)
  (release-selection!)
  (rack-edit (dict :type :rack-clip-delete :clip-id (get item :rack-cid))))

;; Copy a rack member item onto the member's own lane as a pattern clip at
;; the same phase: an override (spec §2.1) that wins over the rack lane
;; there and edits like any track clip.
(def make-own-clip (i item)
  (seq-arrangement-clip-create i (get item :start) (get item :end)
    (get item :pid) (get item :offset-steps)))

;; ── Rack-row gestures (spec §5) ────────────────────────────────────────────
;; One rack-lane clip at a time: a click selects it, a title-bar drag moves
;; it (anchor and all, so it plays the same music elsewhere), an edge drag
;; trims or extends it (the anchor stays, so the surviving part keeps its
;; phase), Backspace deletes it, and the context menu changes its rack clip,
;; splits, duplicates or deletes it, or inserts a rack clip on empty lane.

(def rack-lane-key (g) (- -2 g.gid))

;; Rack g's committed rack-lane clip with cid `cid`, or nil.
(def find-rack-clip (g cid)
  (first (filter |c| (= (get c :cid) cid) g.arr-clips)))

(def rack-clip-at (g beat)
  (first (filter |c| (and (<= (get c :start) beat) (> (get c :end) beat)) g.arr-clips)))

(def rack-edit (payload)
  (edit-finish payload))

;; Rack g's row alone over `start`..`end`, as a region.
(def rack-row-region (g start end)
  (let ((k (rack-row-key g)))
    (dict :row-a k :row-b k :start start :end end)))

;; A selected rack-lane clip is also a one-clip region on the rack row (like
;; a track clip, region spec 4.1), so copy, paste, duplicate and region
;; moves have a target; a click on empty lane drops the region.
(def rack-select (g event)
  (let ((c (first (filter |c| (not (= c nil))
                    (map |id| (find-rack-clip g id) (or (get event :ids) '()))))))
    (set! arr-select.scenes '())
    (set! arr-select.rect nil)
    (clear-region-ghost!)
    (deselect-clips!)
    (if (= c nil)
      (release-selection!)
      (do
        (set! song.bound-clip nil)
        (region-commit (rack-row-region g (get c :start) (get c :end)))))
    (set! arr-rack.lane (rack-lane-key g))
    (set! arr-rack.selected (if (= c nil) -1 (get c :cid)))
    (set-cursor (if (= c nil) (get event :time) (get c :start)) -1)))

(def rack-ghost! (g kind cid time)
  (let ((h (rack-lane-state g)))
    (set! h.clip cid)
    (set! h.time time)
    (set! h.ghost kind)))

(def rack-clear-ghost! ()
  (set! arr-rack.drag nil)
  (each (clip-racks) |g|
    (let ((h (rack-lane-state g)))
      (unless (= h.ghost 0) (set! h.ghost 0)))))

;; Does the committed region cover rack g's row and reach beyond clip c —
;; another row, or more time? Then a title-bar drag of c moves the region.
(def rack-drags-region? (g c)
  (let ((r song.region))
    (and (not (= r nil))
      (listed? g r.racks)
      (> (get c :end) r.start)
      (< (get c :start) r.end)
      (or (not (empty? r.tracks))
        (> (len r.racks) 1)
        (< r.start (get c :start))
        (> r.end (get c :end))))))

(def rack-move-ghost (g event)
  (let ((c (find-rack-clip g (get event :anchor-id)))
        (start (max 0 (get event :start))))
    (cond
      ((= c nil)
       (rack-clear-ghost!))
      ((rack-drags-region? g c)
       (let ((delta (ghost-region-move! (get c :start) start)))
         (set! arr-rack.drag (dict :gid g.gid :kind :region-move :delta delta))))
      (else
       (set! arr-rack.drag (dict :gid g.gid :kind :move :cid (get c :cid) :start start))
       (rack-ghost! g 1 (get c :cid) start)))))

(def rack-resize-ghost (g event)
  (let ((c (find-rack-clip g (get event :id)))
        (edge (if (= (get event :edge) :start) :start :end)))
    (if (= c nil)
      (rack-clear-ghost!)
      (do
        (set! arr-rack.drag
          (dict :gid g.gid :kind :resize :cid (get c :cid) :edge edge :time (get event :time)))
        (rack-ghost! g (if (= edge :start) 2 3) (get c :cid) (get event :time))))))

;; The selected rack clip's one-clip region, moved to its new span after an
;; edit (the host keeps the region where it was).
(def rack-region-follow! (g cid start end)
  (when (= arr-rack.selected cid)
    (region-commit (rack-row-region g start end))))

;; Release: commit the live drag when it is this rack's, then drop the ghost.
(def rack-drag-finish (g)
  (let ((drag arr-rack.drag)
        (mine (and drag (= (get drag :gid) g.gid)))
        (c (when (and mine (not (= (get drag :kind) :region-move)))
             (find-rack-clip g (get drag :cid)))))
    (rack-clear-ghost!)
    (when (and mine (= (get drag :kind) :region-move))
      (clear-region-ghost!)
      (unless (= (get drag :delta) 0)
        (edit-finish (dict :type :region-move :delta (get drag :delta)))))
    (unless (= c nil)
      (let ((cid (get c :cid))
            (start (get c :start))
            (end (get c :end)))
        (if (= (get drag :kind) :move)
          (let ((new-start (get drag :start)))
            (unless (= new-start start)
              (rack-edit (dict :type :rack-clip-move :clip-id cid :start new-start))
              (rack-region-follow! g cid new-start (+ new-start (- end start)))))
          (let ((time (get drag :time))
                (new-start (if (= (get drag :edge) :start) (max 0 time) start))
                (new-end (if (= (get drag :edge) :start) end (max 0 time))))
            (unless (and (= new-start start) (= new-end end))
              (if (>= new-start new-end)
                (rack-delete g (list cid))
                (do
                  (rack-edit (dict :type :rack-clip-resize :clip-id cid
                               :start new-start :end new-end))
                  (rack-region-follow! g cid new-start new-end))))))))))

(def rack-delete (g ids)
  ;; The region was the deleted clip's footprint (region spec 4.1).
  (when (listed? arr-rack.selected ids) (drop-region!))
  (set! arr-rack.selected -1)
  (each ids |id|
    (unless (= (find-rack-clip g id) nil)
      (rack-edit (dict :type :rack-clip-delete :clip-id id)))))

(def rack-lane-action (g event)
  (if (view-action? event)
    (view-action event)
    (match event.type
      :select (rack-select g event)
      :clear-selection (rack-select g (dict :ids '() :time (get event :time)))
      :move-items-absolute (rack-move-ghost g event)
      :finish-move-items (rack-drag-finish g)
      :resize-item-absolute (rack-resize-ghost g event)
      :finish-resize-items (rack-drag-finish g)
      :delete-items (rack-delete g (or (get event :ids) '()))
      ;; Region sweep and clipboard (region spec 4.2/5.3): the same region
      ;; primitives as the track lanes, from this rack's row.
      :marquee-select (ghost-region! (region-from-row (rack-row-key g) event) 4 0)
      :finish-marquee-select (region-commit (region-from-row (rack-row-key g) event))
      :copy-items (seq-song-region-copy)
      :paste-items (seq-song-region-paste (get event :time))
      _ nil)))

(def open-rack-menu (g event)
  (set! arr-scene-menu.open false)
  (set! arr-pattern-menu.open false)
  (let ((at (pointer-time event)))
    (set! arr-rack-menu.group g)
    (set! arr-rack-menu.clip (rack-clip-at g at))
    (set! arr-rack-menu.time at)
    (set! arr-rack-menu.snapped (drop-time event))
    (open-menu! arr-rack-menu event)))

(def rack-menu-do (payload)
  (set! arr-rack-menu.open false)
  (rack-edit payload))

;; The beat a split from the menu cuts at: the bar under the pointer, else
;; the pointer itself when that bar line is the clip's own start.
(def rack-split-beat (c)
  (let ((snapped arr-rack-menu.snapped))
    (if (> snapped (get c :start)) snapped arr-rack-menu.time)))

(def rack-context-menu ()
  (let ((g arr-rack-menu.group)
        (c arr-rack-menu.clip)
        (bank (if (= g nil) '() g.clips)))
    (apply menu-of arr-rack-menu
      (if (= c nil)
        (list
          (menu-item "Insert Clip Here" :key "arr-rack-insert" :disabled (empty? bank)
            (each bank |rc|
              (menu-item rc.label :key (str "arr-rack-insert-" rc.cid)
                :on-select |event|
                  (rack-menu-do (dict :type :rack-clip-place :group g.gid
                                  :rack-clip rc.cid :start arr-rack-menu.snapped))))))
        (let ((cid (get c :cid)))
          (list
            (menu-item "Change Clip" :key "arr-rack-change"
              (each bank |rc|
                (menu-item rc.label :key (str "arr-rack-change-" rc.cid)
                  :checked (= rc.cid (get c :rack-clip))
                  :on-select |event|
                    (rack-menu-do (dict :type :rack-clip-set :clip-id cid :rack-clip rc.cid)))))
            (menu-item "Split Here" :key "arr-rack-split"
              :disabled (let ((beat (rack-split-beat c)))
                          (not (and (< (get c :start) beat) (< beat (get c :end)))))
              :on-select |event|
                (rack-menu-do (dict :type :rack-clip-split :clip-id cid
                                :beat (rack-split-beat c))))
            (menu-item "Duplicate" :key "arr-rack-duplicate"
              :on-select |event| (rack-menu-do (dict :type :rack-clip-duplicate :clip-id cid)))
            (menu-item "Delete" :key "arr-rack-delete"
              :on-select |event|
                (do
                  (set! arr-rack-menu.open false)
                  (rack-delete g (list cid))))))))))

(def rack-lane (g top?)
  (let ((h (rack-lane-state g)))
    (timeline
      :key (str "rack-lane-" g.gid)
      :border-top-color (if top? lane-border-top-color :transparent)
      :border-bottom-color lane-border-bottom-color
      :border-width lane-border-width
      :width 0 :flex 1
      :height track-lane-height
      :scroll-passthrough :vertical
      :background-color timeline-background-color
      :title-bar-height clip-title-bar-height
      :item-label-font-size clip-label-font-size
      :item-tint true
      :item-tint-bright eseq.seq-core-state/arrangement-bright-clips
      :item-corner-radius clip-corner-radius
      :sidebar-width 0
      :header-height 0
      :time-ruler (dict :mode :bars-beats :beats-per-bar beats-per-bar)
      :grid-density grid-density
      :fine-grid true
      :focusable true
      :playhead-time #'song.position
      :lane-key (rack-lane-key g)
      :items (rack-lane-items g)
      :selected-id #'arr-rack.selected
      :selected-lane #'arr-rack.lane
      ;; This lane's own ghost and region highlight (arr-rack-lane), so the
      ;; lane-range props name just this lane.
      :ghost-kind #'h.ghost
      :ghost-id #'h.clip
      :ghost-time #'h.time
      :ghost-region-a #'h.ghost-a
      :ghost-region-b #'h.ghost-b
      :ghost-lane-a (rack-lane-key g)
      :ghost-lane-b (rack-lane-key g)
      :region-a #'h.region-a
      :region-b #'h.region-b
      :region-on #'h.region-on
      :region-lane-a (rack-lane-key g)
      :region-lane-b (rack-lane-key g)
      :selection-rect-style :region
      :on-right-click |event| (open-rack-menu g event)
      :view-start #'arr-view.start
      :view-duration #'arr-view.duration
      :zoom-min-duration min-view-duration
      :zoom-max-duration max-view-duration
      :magnify-sensitivity arrangement-pinch-zoom
      :content-length #'arr-view.content-length
      ;; Open-ended: no song-end shade or drag limit. The arrangement runs on
      ;; past it (the loop brace bounds playback, and a clip landing past
      ;; the end extends the song).
      :open-ended true
      :lane-scroll 0
      ;; Snapping as on the track lanes.
      :snap snap
      :min-duration 1
      :resize-snap :grid
      :marquee-snap :grid
      :snap-mode :floor
      :move-snap-mode :alignment-helper
      :resize-snap-mode :alignment-helper
      :scroll-mode :smooth
      :curve (automation-curve g)
      :on-action |event| (lane-event g event |event| (rack-lane-action g event)))))

;; ── Group lanes ──
;; The overview: a thin strip per track of the group, in order, with its
;; clips as plain blocks in its color. Nothing in it is a clip to edit; a
;; sweep selects the group's tracks over that time.
(def group-strips-max 12)

(def group-strip-count (g) (min group-strips-max (len (group-tracks g))))

(def track-spans (t)
  (append
    (map |c| (list c.start c.end) (if (audio-track? t) (or t.audio-regions '()) t.clips))
    (let ((g (track-clip-rack t)))
      (if (= g nil) '() (map |c| (list (get c :start) (get c :end)) g.arr-clips)))))

;; What a running capture is putting on t's lane, from its rack's too.
(def track-pending-items (t)
  (let ((i t.index) (g (track-clip-rack t)))
    (if (audio-track? t)
      (recording-items i)
      (append (if (= g nil) '() (rack-member-items-of i (pending-rack-spans g)))
        (pending-launch-items i)
        (pending-track-items i)))))

;; Clips of a track played over by hand recede as on its own lane, and what
;; is being recorded is drawn over them.
(def group-overview-items (g)
  (let ((members (eseq.drum-rack-v2/group-display-tracks g))
        (strips (group-strip-count g)))
    (reduce |acc k|
        (let ((t (nth members k))
              (strip (floor (/ (* k strips) (len members)))))
          (append acc
            (map |span|
              (dict :lane strip :start (first span) :end (nth span 1)
                :kind :midi :label "" :dimmed (lane-latched? t.index) :color (clip-color t.index))
              (track-spans t))
            (map |item| (merge item :id nil :lane strip :label "" :content nil)
              (track-pending-items t))))
      '()
      (range (len members)))))

;; Its ends are the group's first and last rows as they are drawn, a rack's
;; own row above the rack's tracks.
(def group-region (g event)
  (let ((members (eseq.drum-rack-v2/group-display-tracks g))
        (top (first members))
        (bottom (nth members (- (len members) 1)))
        (rack (track-clip-rack top)))
    (dict :row-a (if (= rack nil) (track-row-key top.index) (rack-row-key rack))
      :row-b (track-row-key (if g.collapsed top.index bottom.index))
      :start (get event :time-a) :end (get event :time-b))))

(def group-lane-action (g event)
  (if (view-action? event)
    (view-action event)
    (match event.type
      :select (rack-select g (dict :ids '() :time (get event :time)))
      :clear-selection (rack-select g (dict :ids '() :time (get event :time)))
      :marquee-select (ghost-region! (group-region g event) 4 0)
      :finish-marquee-select (region-commit (group-region g event))
      :copy-items (seq-song-region-copy)
      :paste-items (seq-song-region-paste (get event :time))
      _ nil)))

(def group-lane (g top?)
  (let ((h (rack-lane-state g))
        (strips (group-strip-count g)))
    (timeline
      :key (str "group-lane-" g.gid)
      :border-top-color (if top? lane-border-top-color :transparent)
      :border-bottom-color lane-border-bottom-color
      :border-width lane-border-width
      :width 0 :flex 1
      :height track-lane-height
      :scroll-passthrough :vertical
      :background-color timeline-background-color
      :lanes (map |k| (dict :id k) (range strips))
      :lane-height (/ track-lane-height strips)
      :item-tint true
      :item-tint-bright eseq.seq-core-state/arrangement-bright-clips
      :sidebar-width 0
      :header-height 0
      :time-ruler (dict :mode :bars-beats :beats-per-bar beats-per-bar)
      :grid-density grid-density
      :fine-grid true
      :focusable true
      :playhead-time #'song.position
      :lane-key (rack-lane-key g)
      :items (group-overview-items g)
      :ghost-kind #'h.ghost
      :ghost-time #'h.time
      :ghost-region-a #'h.ghost-a
      :ghost-region-b #'h.ghost-b
      :ghost-lane-a (rack-lane-key g)
      :ghost-lane-b (rack-lane-key g)
      :region-a #'h.region-a
      :region-b #'h.region-b
      :region-on #'h.region-on
      :region-lane-a (rack-lane-key g)
      :region-lane-b (rack-lane-key g)
      :selection-rect-style :region
      :view-start #'arr-view.start
      :view-duration #'arr-view.duration
      :zoom-min-duration min-view-duration
      :zoom-max-duration max-view-duration
      :magnify-sensitivity arrangement-pinch-zoom
      :content-length #'arr-view.content-length
      :open-ended true
      :lane-scroll 0
      :snap snap
      :resize-snap :grid
      :marquee-snap :grid
      :snap-mode :floor
      :scroll-mode :smooth
      :curve (automation-curve g)
      :on-action |event| (lane-event g event |event| (group-lane-action g event)))))

(def rack-row (g top?)
  (box :width :fill :border-color :bg :border-width 3
    (h-stack :width :fill :align :start :gap 0
      (rack-header g)
      (subtree :key (str "arr-rack-lane-" g.gid)
        (h-stack :width 0 :flex 1 :align :start :gap 0
          (if (clip-rack? g) (rack-lane g top?) (group-lane g top?)))))))

;; ── Buffer composition (spec 4.1) ──────────────────────────────────────────

;; ── Track headers ──────────────────────────────────────────────────────────
;; The arrangement's own (the step sequencer's rows have theirs). The I/O
;; section holds what an audio track records from, whether that input is
;; heard through the track (docs/audio-tracks-spec.md §12) and the track's
;; output. Arming a track opens its input; transport Record in this view then
;; records it onto the lane.

(defcustom arrangement-audio-record-offset-ms 0
  :type :number :min -50 :max 50 :step 0.1
  :doc "Milliseconds a recorded audio take is moved earlier. Takes are placed by the audio device's clock; raise this if your recordings still land late (the converters' own latency), by the amount a loopback recording of a click lands late.")

;; The host places takes, so it has to hear the knob: sent when an input
;; row draws with a value the host has not been told.
(def record-offset-sent nil)
(def sync-record-offset ()
  (unless (= record-offset-sent arrangement-audio-record-offset-ms)
    (set! record-offset-sent arrangement-audio-record-offset-ms)
    (host-command "audio-record-offset" (dict :ms arrangement-audio-record-offset-ms))))

(def no-input-label "No Input")

(def input-options () (or project.audio-input-options '()))

(def set-input! (i label)
  (let ((o (first (filter |o| (= (get o :label) label) (input-options)))))
    (if (= o nil)
      (host-command "audio-track-set-input" (dict :track i))
      (host-command "audio-track-set-input"
        (dict :track i :device (get o :device) :left (get o :left) :right (get o :right))))))

;; One of the header's rows, `n` from the top.
(defmacro header-row (size &rest items)
  `(h-stack :gap 0.25 :align :center :height ,size ,@items))

(def monitor-modes '(("In" "in") ("Auto" "auto") ("Off" "off")))

(def monitor-button (t entry size)
  (let ((label (nth entry 0))
        (mode (nth entry 1))
        (in t.audio-input))
    (eseq.mixer/strip-button label
      (and (not (= in nil)) (= (get in :monitor) mode))
      :key (str "arr-audio-monitor-" t.tid "-" mode)
      :width 2.7 :height (- size 0.1) :font-size 9
      :on-click (lambda (event)
        (unless (= t.audio-input nil)
          (host-command "audio-track-set-monitor" (dict :track t.index :mode mode)))))))

(def input-picker (t)
  (let ((label (if (= t.audio-input nil) nil (get t.audio-input :label))))
    (sync-record-offset)
    (dropdown :key (str "arr-audio-input-" t.tid)
      :width (- header-io-width 0.6) :height 1.0 :font-size 9
      :badge-color :transparent :border-color :transparent
      :corner-radius (eseq.seq-core-state/radius 20)
      :value (or label no-input-label)
      :options (cons no-input-label (map |o| (get o :label) (input-options)))
      :on-change |picked| (set-input! t.index picked))))

(def output-picker (t)
  (dropdown :key (str "arr-output-" t.tid)
    :width (- header-io-width 0.6) :height 1.0 :font-size 9
    :badge-color :transparent :border-color :transparent
    :corner-radius (eseq.seq-core-state/radius 20)
    :value (eseq.mixer/track-output-label t.output)
    :options (eseq.mixer/track-output-options)
    :on-change (lambda (v)
      (let ((b (eseq.mixer/track-output-of v)))
        (when (or b (= v "sends only")) (set! t.output b))))))

;; One row of the I/O section, on the control rows' grid beside it.
(def io-row (size item)
  (box :width (- header-io-width 0.6) :height size :v-align :center item))

;; Indented to the dropdowns' text.
(def all-midi-label ()
  (h-stack :gap 0 :align :center
    (box :width 1.0 :height 1)
    (label "All MIDI" :font-size 9 :color :dim :bg :transparent)))

;; An audio track: input, monitor, output. A MIDI track plays from every MIDI
;; input and has no monitor of its own, so its output moves up a row.
(def io-section (t rows size)
  (let ((audio (audio-track? t))
        ;; A grouped track goes to its group's bus, as in the mixer.
        (output (lambda () (io-row size (if t.group (nothing) (output-picker t))))))
    (v-stack :key (str "arr-io-" t.tid) :width (- header-io-width 0.6) :gap header-row-gap
      (io-row size
        (if audio
          (input-picker t)
          (all-midi-label)))
      (when (> rows 1)
        (if audio
          (io-row size
            (h-stack :gap 0.2 :align :center
              (each monitor-modes |entry| (monitor-button t entry size))
              ;; The level arriving at the input, as a cell that fills.
              (box :key (str "arr-audio-input-meter-" t.tid)
                :width 1.0 :height (- size 0.1)
                :background "arr-value-cell"
                :fill #'t.input-peak)))
          (output)))
      (when (> rows 2)
        (if audio (output) (io-row size (nothing)))))))

;; Pulls the name block toward gray while its track is not heard (as
;; `eseq.view-kit/dimmed`), over a plain background: a mute only repaints.
(defwidget arr-name-dim
  :width 12 :height 3
  :state (track)
  :shader
  (sdf/fill (sdf/rect width height)
    (rgba 0.10 0.10 0.11 (if (= track.audible 1) 0.0 0.66))))

(def name-block (t height &optional (width header-name-width))
  (let ((i t.index))
    (box :key (str "color-badge-" i)
      :width width :height height
      :background-color (color-rgba t.color 1.0)
      :background "arr-name-dim" :track t
      :corner-radius (eseq.seq-core-state/radius header-slab-radius)
      :padding header-slab-pad :v-align :start
      :on-click (lambda (event) (eseq.sequencer/track-click event t))
      (v-stack :gap 0 :width :fill :align :end
      (h-stack :gap 0.2 :align :center :height header-row-height
        (box :key (str "select-" i)
          :width (- width 2.8) :height 1
          :background-color :transparent
          ;; Drag the name onto another row to reorder (eseq-ssd6).
          :drag-type "track-badge"
          :drag-payload (dict :track i)
          :on-click (lambda (event) (eseq.sequencer/track-click event t))
          :on-double-click (lambda (event) (eseq.sequencer/open-piano-roll-for-track t))
          ;; `:muted` is bound to audible (a binding cannot be negated), so
          ;; the heard look is the muted one.
          (badge t.name
            :key (str "track-name-label-" i)
            :icon (eseq.track-collapse/instrument-icon t.instrument-type)
            :font-size 10.5 :width (- width 2.8) :height 1 :padding 0
            :h-align :left
            :background-color :transparent
            :border-color :transparent
            :highlight-color :transparent
            :shadow-color :transparent
            :muted #'t.audible
            :color (rgba 0.80 0.80 0.83 1.0)
            :muted-color :black
            :bg :transparent))
        (lane-collapse-toggle t))
      (automation-menus t height)))))

;; What is in a group stands in from its row, behind a spine in the group's
;; color, so an open group reads as one block.
(def rack-spine-width 0.4)
(def rack-spine-gap 0.3)

;; `(block width)` behind g's spine, or as it is without a g.
(def behind-spine (g key height block)
  (if (= g nil)
    (block header-name-width)
    (h-stack :gap rack-spine-gap :align :center
      (box :key key
        :width rack-spine-width :height height
        :background-color (color-rgba g.color 1.0)
        :corner-radius (eseq.seq-core-state/radius 2))
      (block (- header-name-width rack-spine-width rack-spine-gap)))))

(def member-name-block (t height)
  (behind-spine t.group (str "arr-rack-spine-" t.tid) height
    (lambda (width) (name-block t height width))))

;; Automation is a track's or a group's (its bus's): the host's name for x,
;; and its part of a widget's key.
(def automation-of (x) (if (group? x) (dict :group x.gid) (dict :track x.index)))
(def automation-key (x) (if (group? x) (str "g" x.gid) (str x.tid)))

;; What x's lane shows automation of: a device, and a parameter of it. A dot
;; marks what is automated. "None" gives the lane back to its clips.
(def automation-menu-gap 0.1)

(def automation-menu (key height value options dots on-change)
  (dropdown :key key
    :focusable false
    :width :fill :height height :font-size 9.5
    :badge false
    :corner-radius (eseq.seq-core-state/radius header-slab-radius)
    :bg-color (rgba 0.07 0.07 0.09 0.92) :border-color :transparent
    :text-color (rgba 0.86 0.86 0.88 1.0) :chevron-color (rgba 0.60 0.60 0.64 1.0)
    :value value :options options :dots dots
    :filterable (> (len options) 12)
    :on-change on-change))

(def automation-menus (x height)
  (let ((size (min 1.1 (- (/ (- height (* 2 header-slab-pad) header-row-height) 2) automation-menu-gap))))
    (if (< size 0.8)
      (nothing)
      (subtree :key (str "arr-automation-menus-" (automation-key x))
        (let ((devices (or x.automation-options '()))
              (shown x.automation)
              (device (when shown
                        (first (filter |d| (= (get d :device) (get shown :device)) devices)))))
          (v-stack :gap automation-menu-gap :width :fill
            (automation-menu (str "arr-automation-device-" (automation-key x)) size
              (if device (get device :device) "None")
              (cons "None" (map |d| (get d :device) devices))
              (filter |k| (and (> k 0) (not (empty? (get (nth devices (- k 1)) :automated))))
                (range (+ 1 (len devices))))
              |name| (if (= name "None")
                       (host-command "automation-show" (merge (automation-of x) :open false))
                       (host-command "automation-pick" (merge (automation-of x) :device name))))
            (if device
              (automation-menu (str "arr-automation-param-" (automation-key x)) size
                (get shown :param) (get device :params) (get device :automated)
                |name| (host-command "automation-pick"
                         (merge (automation-of x) :device (get device :device) :param name)))
              (box :width :fill :height size
                :background-color (rgba 0.07 0.07 0.09 0.35)
                :corner-radius (eseq.seq-core-state/radius header-slab-radius)))))))))

;; Arming an audio track with nothing to record shows the I/O section, where
;; its input is picked.
(def toggle-arm! (t)
  (when (and (audio-track? t) (not t.armed) (= t.audio-input nil))
    (set! arr-header.io true))
  (toggle! t.armed))

;; ── Value cells (Ableton's) ──
;; A flat cell holding one centered number and nothing else: drag it, or type
;; into it. `fill` (0..1) tints that much of it from the left; 0 for none.
(def value-cell-width 4.6)

(defwidget arr-value-cell
  :width 4.6 :height 1.1
  :state (fill)
  :shader
  (let ((cell (sdf/rounded-rect width height 0.55))
        (edge (* width (- (* 2.0 (clamp fill 0.0 1.0)) 1.0))))
    (sdf/layer
      (sdf/fill cell (material :color :mixer-control-bg))
      (sdf/fill (max cell (- x edge))
        (material :color (if (> fill 0.001) (rgba 0.20 0.52 0.64 0.95) (rgba 0 0 0 0)))))))

(def value-cell (key value size lo hi fill labels on-change)
  (box :width value-cell-width :height size
    :background "arr-value-cell" :fill fill
    (number-picker :key key :width value-cell-width :height size :font-size 9.5
      :noui true :text-align :center :text-color :fg
      :value value :min lo :max hi :decimals 0 :value-labels labels
      :on-change on-change)))

;; The fader's scale (mixer_volume.rs): 0..1 runs evenly over -60..+6 dB, and
;; its very bottom is silence.
(def fader-min-db -60)
(def fader-db-span 66)

(def fader-cell (key x width size)
  ;; Bound, not read: a moving level only repaints the cell. x is a track or
  ;; a bus.
  (box :width width :height size
    :background "arr-value-cell" :fill #'x.volume
    (number-picker :key key
      :width width :height size :font-size 9.5
      :noui true :text-align :center :text-color :fg
      :value #'x.volume :min 0 :max 1 :decimals 1
      :value-scale fader-db-span :value-offset fader-min-db
      :value-labels '((0 "-inf"))
      :on-change (lambda (v) (set! x.volume v)))))

(def volume-cell (t size)
  (fader-cell (str "track-volume-control-" t.index) t value-cell-width size))

(def pan-cell (t size)
  (value-cell (str "arr-pan-" t.tid) (round (* 50 t.pan)) size -50 50 0 '((0 "C"))
    (lambda (v) (set! t.pan (/ v 50)))))

;; Bus A / Bus B, in that order, as the mixer's strips show.
(def send-cells (t size)
  (each (filter (lambda (s) (or (= s.bus.bid 1) (= s.bus.bid 2))) t.sends) |s|
    (value-cell (str "arr-send-" t.tid "-" s.bus.bid) (round (* 100 s.amount)) size 0 100
      s.amount '((0 "-inf"))
      (lambda (v) (set! s.amount (/ v 100))))))

;; One lane of a slim stereo meter: lit up to `level` from the bottom.
(defmacro meter-lane (level cx)
  `(let ((__y (/ y height))
         (__lit (* height (- 1.0 (* 2.0 (clamp ,level 0.0 1.0)))))
         (__bar (sdf/translate (* ,cx width) 0.0 (sdf/rounded-rect (* 0.40 width) height 0.12))))
     (sdf/layer
       (sdf/fill __bar (material :color (rgba 0.02 0.02 0.03 0.85)))
       (sdf/fill (max __bar (- __lit y))
         (material :color
           (if (< __y -0.76) (rgba 0.95 0.28 0.22 1.0)
             (if (< __y -0.40) (rgba 0.95 0.80 0.25 1.0) (rgba 0.22 0.82 0.40 1.0))))))))

(defwidget arr-level-meter
  :width 0.8 :height 3
  :state (level-l level-r)
  :shader
  (sdf/layer
    (eseq.arrangement/meter-lane level-l -0.55)
    (eseq.arrangement/meter-lane level-r 0.55)))

;; The override tile at a track header's right edge: what the track plays
;; instead of the timeline. Lit in the track's color with the pattern's (or
;; session clip's) number while something overrides the lane, and empty while
;; the track follows the timeline. Stopped, it shows what Play will do. A
;; click takes the pattern off, or brings the scene's back. "A": the track
;; follows the timeline, but a knob set by hand has replaced its automation;
;; a click plays the automation again.
(defwidget arr-override-tile
  :width 2.6 :height 3.25
  :state (lit)
  :shader
  (sdf/fill (sdf/rounded-rect width height 0.25)
    (material :color (rgba 1 1 1 (if hit/hover (if (> lit 0.5) 0.14 0.07) 0.0)))))

(def tile-box (key color lit height text on-click)
  (box :key key :width header-return-width :height height
    :background-color (if lit color :mixer-control-bg)
    :corner-radius (eseq.seq-core-state/radius header-slab-radius)
    :background "arr-override-tile"
    :lit (if lit 1 0)
    :h-align :center :v-align :center
    :on-click on-click
    (label text :font-size 11 :color (if lit :black :dim) :bg :transparent)))

;; The cell of t its scene plays, else the playing one; nil without either.
(def scene-cell (t)
  (or (first (filter |c| c.assigned t.cells))
      (first (filter |c| c.active t.cells))))

(def toggle-override! (t)
  (cond
    ((= t.overriding -2) (set! t.latched false))
    ;; Held: Play leaves the pattern off too.
    ((not (= t.overriding 0)) (set! t.held true))
    (else
      (let ((c (scene-cell t)))
        (when c
          ;; Only the hold kept Play from launching it: Play still will.
          (if (and song.play-launches t.held)
            (set! t.held false)
            (host-command "launch-track-pattern"
              (dict :track t.index :pattern-id c.pid :quantize (eseq.kinds/launch-quantize)))))))))

(def override-tile (t height)
  (subtree :key (str "arr-override-" t.tid)
    (let ((playing t.overriding)
          (lit (not (= playing 0)))
          ;; Launched, waiting for its bar: its number, not lit yet.
          (coming (unless lit (first (filter |c| c.queued t.cells)))))
      (tile-box (str "back-to-song-" t.index) t.color lit height
        (if lit
          (cond ((= playing -2) "A") ((< playing 0) "–") (else (str playing)))
          (if coming (str coming.pid) ""))
        (lambda (event) (toggle-override! t))))))

;; ── Group headers ──
;; A group's tile is its tracks' tiles as one: lit while any of them plays
;; over the timeline, with the number of the rack clip they play. "•": there
;; is no one number for it (a plain group, or tracks that do not all play
;; what the scene's rack clip gives them). A click takes every one off, or
;; brings the scene's patterns in, on this group alone (launching the rack
;; clip itself would relaunch the scene, and every track with it).
(def rack-member-cell (t) (first (filter |c| c.assigned t.cells)))

(def plays-rack-clip? (t)
  (let ((c (rack-member-cell t)))
    (if c (= t.overriding c.pid) (<= t.overriding 0))))

(def overridden-members (g) (filter |t| (not (= t.overriding 0)) (group-tracks g)))

(def toggle-rack-override! (g)
  (let ((lit (overridden-members g)))
    (if (and (empty? lit) (not g.automation-overridden))
      ;; A member the scene leaves silent has nothing to bring in.
      (for-each toggle-override! (filter rack-member-cell (group-tracks g)))
      (do
        (when g.automation-overridden (host-command "automation-release" (automation-of g)))
        (for-each toggle-override! lit)))))

(def rack-tile-text (g)
  (let ((lit (overridden-members g))
        (number (if (clip-rack? g) (str g.rack-clip-number) "•")))
    (cond
      ((empty? lit)
       (cond
         (g.automation-overridden "A")
         ((empty? (filter |t| (not (empty? (filter |c| c.queued t.cells))) (group-tracks g))) "")
         (else number)))
      ((empty? (filter |t| (not (= t.overriding -2)) lit)) "A")
      ((empty? (filter |t| (not (= t.overriding -1)) lit)) "–")
      ((not (empty? (filter |t| (not (plays-rack-clip? t)) (group-tracks g)))) "•")
      ((and (clip-rack? g) (= g.rack-clip-number 0)) "–")
      (else number))))

(def rack-override-tile (g height)
  (subtree :key (str "arr-rack-override-" g.gid)
    (tile-box (str "rack-back-to-song-" g.gid) g.color
      (or g.automation-overridden (not (empty? (overridden-members g)))) height (rack-tile-text g)
      (lambda (event) (toggle-rack-override! g)))))

;; A full-height meter and two columns of cells:
;;   arm  S   number
;;   pan      volume
;;   send A   send B
(def controls-section (t rows size height)
  (let ((i t.index))
    (h-stack :width header-controls-width :gap 0.3 :align :start
      (box :key (str "arr-meter-" t.tid) :width 0.8 :height (- height (* 2 header-pad))
        :background "arr-level-meter"
        :level-l #'t.peak-l
        :level-r #'t.peak-r)
      (v-stack :gap header-row-gap
        (header-row size
          (eseq.mixer/strip-button "R" #'t.armed
            :key (str "arm-" i) :width 2.175 :height size
            :color :black :active-bg eseq.mixer/arm-color
            :on-click (eseq.sequencer/track-toggle-click t (lambda () (toggle-arm! t))))
          (eseq.mixer/strip-button "S" #'t.soloed
            :key (str "solo-" i) :width 2.175 :height size
            :color :sequencer-solo-on-fg :active-bg :sequencer-solo-on-bg
            :on-click (eseq.sequencer/track-toggle-click t (lambda () (toggle! t.soloed))))
          (eseq.mixer/strip-button (str (eseq.kinds/track-number t)) #'t.audible
            :key (str "mute-" i) :width value-cell-width :height size
            :on-click (eseq.sequencer/track-toggle-click t (lambda () (toggle! t.muted)))))
        (when (> rows 1)
          (subtree :key (str "arr-mix-" t.tid)
            (header-row size (pan-cell t size) (volume-cell t size))))
        (when (> rows 2)
          (subtree :key (str "arr-sends-" t.tid)
            (h-stack :gap 0.25 :align :center :height size (send-cells t size))))))))

;; A header's card: `controls`, the `io` section (when shown), then the name
;; slab `name` and `tile`.
(def header-card (key selected height controls io name tile)
  (box :width :fill :height :fill :padding header-inset
    (box :key key
      :width :fill :height :fill
      :selected selected
      :background-color :mixer-strip-bg
      :selected-background-color :mixer-strip-selected-bg
      :border-width 2
      :border-color :mixer-strip-border
      :selected-border-color :mixer-strip-selected-border
      :corner-radius (eseq.seq-core-state/radius header-card-radius)
      (h-stack :width :fill :height :fill :gap 0 :align :start
        (box :width 0 :flex 1 :height :fill :v-align :center
          (h-stack :gap 0 :align :center
            (box :width (+ header-card-pad 0.2) :height 1)
            controls))
        ;; The I/O section: a square, darker panel between the two, from
        ;; the card's top border to its bottom one.
        (when arr-header.io
          (box :width header-io-width :height :fill :v-align :center
            (box :width header-io-width :height (- height (* 2 header-inset) 0.12)
              :background-color (rgba 0 0 0 0.26)
              :h-align :center :v-align :center
              io)))
        (box :width 0.18 :height 1)
        (box :width (+ header-name-width header-return-width 0.55) :height :fill :v-align :center
          (h-stack :gap 0.12 :align :center name tile))))))

;; The color slab and the return tile, a pair like a mixer clip and its
;; launch button: the card's height less a hair all round.
(def header-slab-height (height) (- height (* 2 (+ header-inset 0.12))))

(def header-body (t height)
  (let ((rows (header-rows height))
        (size (header-row-size height rows))
        (slab (header-slab-height height)))
    (header-card (str "arr-header-card-" t.index) (eseq.seq-core-state/track-selected-ref t) height
      (controls-section t rows size height)
      (io-section t rows size)
      (member-name-block t slab)
      (override-tile t slab))))

;; A group mixes through its bus. Its cells sit where a track's do; a bus has
;; no pan, so the fader takes both columns. Only a rack arms (its pads play
;; from the keyboard): a plain group's solo has the row's first half alone.
(def rack-controls (g size height)
  (let ((b g.bus)
        (on-bus (lambda (act) (lambda (event) (eseq.mixer/select-group g) (act)))))
    (h-stack :width header-controls-width :gap 0.3 :align :start
      (box :key (str "arr-rack-meter-" g.gid) :width 0.8 :height (- height (* 2 header-pad))
        :background "arr-level-meter"
        :level-l (if b #'b.peak-l 0)
        :level-r (if b #'b.peak-r 0))
      (v-stack :gap header-row-gap
        (header-row size
          (when g.rack
            (eseq.mixer/strip-button "R" #'g.armed
              :key (str "rack-arm-" g.gid) :width 2.175 :height size
              :color :black :active-bg eseq.mixer/arm-color
              :on-click (on-bus (lambda () (toggle! g.armed)))))
          (when b
            (eseq.mixer/strip-button "S" #'b.soloed
              :key (str "rack-solo-" g.gid) :width (if g.rack 2.175 value-cell-width) :height size
              :color :sequencer-solo-on-fg :active-bg :sequencer-solo-on-bg
              :on-click (on-bus (lambda () (toggle! b.soloed)))))
          ;; Lit while heard, as a track's number is: the colors are swapped,
          ;; since a binding cannot be negated.
          (when b
            (eseq.mixer/strip-button (rack-numbers g) #'b.muted
              :key (str "rack-mute-" g.gid) :width value-cell-width :height size
              :bg :control-on-bg :idle-color :control-on-fg
              :active-bg :mixer-control-bg :color :dim
              :on-click (on-bus (lambda () (toggle! b.muted))))))
        (when b
          (fader-cell (str "rack-volume-control-" g.gid) b
            (+ (* 2 value-cell-width) 0.25) size))))))

;; The members' track numbers, first to last.
(def rack-numbers (g)
  (let ((numbers (map |t| (eseq.kinds/track-number t) (group-tracks g)))
        (lo (reduce |acc n| (min acc n) (first numbers) numbers))
        (hi (reduce |acc n| (max acc n) (first numbers) numbers)))
    (if (= lo hi) (str lo) (str lo "–" hi))))

(def rack-io (g size)
  (v-stack :key (str "arr-rack-io-" g.gid) :width (- header-io-width 0.6) :gap header-row-gap
    (io-row size (if g.rack (all-midi-label) (nothing)))
    (io-row size (rack-output-picker g.bus))))

(def rack-output-picker (b)
  (let ((options (if b b.output-options '())))
    (if (empty? options)
      (nothing)
      (let ((shared (eseq.mixer/shared-bus-names))
            (label-of (lambda (x) (eseq.mixer/bus-output-label x shared))))
        (dropdown :key (str "arr-rack-output-" b.bid)
          :width (- header-io-width 0.6) :height 1.0 :font-size 9
          :badge-color :transparent :border-color :transparent
          :corner-radius (eseq.seq-core-state/radius 20)
          :value (if b.output (label-of b.output) "main")
          :options (map label-of options)
          :on-change (lambda (v)
            (let ((dest (first (filter (lambda (o) (= (label-of o) v)) options))))
              (when dest (set! b.output dest)))))))))

;; The tracks' name block, its chevron folding the group's tracks away.
(def rack-name-block (g height)
  (behind-spine g.parent (str "arr-group-spine-" g.gid) height
    (lambda (width)
      (box :key (str "rack-badge-" g.gid)
        :width width :height height
        :background-color (color-rgba g.color 1.0)
        :corner-radius (eseq.seq-core-state/radius header-slab-radius)
        :padding header-slab-pad :v-align :start
        (v-stack :gap 0 :width :fill :align :end
          (h-stack :gap 0.2 :align :center :height header-row-height
            (badge g.name
              :key (str "rack-name-label-" g.gid)
              :icon (if g.rack :sampler :folder)
              :font-size 10.5 :width (- width 2.8) :height 1 :padding 0
              :h-align :left
              :background-color :transparent
              :border-color :transparent
              :highlight-color :transparent
              :shadow-color :transparent
              :color :black
              :bg :transparent)
            (box :background "arr-lane-chevron"
              :key (str "rack-collapse-" g.gid)
              :width 1.9 :height header-row-height
              :collapsed #'g.collapsed
              :on-click (lambda (event) (toggle! g.collapsed))))
          (automation-menus g height))))))

(def rack-header (g)
  (let ((height track-lane-height)
        (size (header-row-size height 2))
        (slab (header-slab-height height)))
    (box
      :key (str "rack-header-" g.gid)
      :height height :width (header-width)
      :background-color :buffer-bg
      :padding 0
      ;; Reorder (eseq-ssd6): the rack drags as a block; tracks or groups
      ;; dropped on it go where a drop on its grid header would.
      :drag-type (eseq.drum-rack-v2/group-drag-type g)
      :drag-payload (dict :gid g.gid)
      :drop-hover-border-color :mixer-strip-selected-border
      :drop-types eseq.drum-rack-v2/reorder-drag-types
      :drop-meta (dict :kind "group" :gidx g.index)
      :on-drop (lambda (event) (eseq.drum-rack-v2/drop-reorder-on-group event g))
      ;; The rack's bus, as its mixer strip and grid header select it.
      :on-click (lambda (event) (eseq.mixer/select-group g))
      :on-double-click (lambda (event) (eseq.sequencer/show-fx-for-group g))
      :on-right-click (lambda (event) (open-menu! arr-header event))
      (subtree :key (str "arr-rack-header-" g.gid)
        (header-card (str "arr-rack-header-card-" g.gid)
          (if g.bus (eseq.seq-core-state/bus-selected-ref g.bus) false) height
          (rack-controls g size height)
          (rack-io g size)
          (rack-name-block g slab)
          (rack-override-tile g slab))))))

(def header-context-menu ()
  (menu-of arr-header
    (menu-item "I/O" :key "arr-header-menu-io"
      :checked arr-header.io
      :on-select (lambda (event)
        (set! arr-header.open false)
        (toggle! arr-header.io)))))

(def track-header (i prev-t)
  (let ((t (track i))
        (height (lane-height-for t)))
    ;; The header's height is the lane's, read here rather than filled:
    ;; collapsing or resizing a lane must re-lay out the whole row, or the
    ;; header keeps its old cached size beside the resized lane.
    ;; `:overlay true` floats the horizontal separator resize handles flush on
    ;; the bottom (and top, when directly below another track) without stealing
    ;; vertical space from the collapsed strip.
    (box
      :key (str "track-header-" i)
      :height height :width (header-width)
      :overlay true
      ;; Drop a track's name (or a group) here to reorder (eseq-ssd6); the
      ;; name in the header is the drag source.
      :drop-hover-border-color :mixer-strip-selected-border
      ;; Everything else a mixer strip takes lands here too: an instrument,
      ;; preset or sound replaces the track's, an effect joins its chain.
      :drop-types (eseq.drum-rack-v2/with-reorder-drop-types
                    (eseq.drum-rack-v2/track-kit-drop-types t (eseq.mixer/track-drop-types t)))
      :drop-meta (dict :kind "track" :track i)
      :on-drop (lambda (event) (eseq.mixer/drop-on-track event))
      :background-color :buffer-bg
      :on-click (lambda (event) (eseq.sequencer/track-click event t))
      :on-double-click (lambda (event) (eseq.sequencer/open-piano-roll-for-track t))
      :on-right-click (lambda (event) (open-menu! arr-header event))
      (subtree :key (str "arr-track-header-" t.tid)
        (header-body t height))
      (box :width :fill :height :fill :v-align :end
        (lane-resize-handle t 1))
      (if (= prev-t nil)
        (nothing)
        (lane-resize-handle prev-t -1)))))

;; Rows wrap their h-stack in a :width :fill box (the sequencer.lisp track-row
;; idiom): the box stretches to the pane, which gives the inner h-stack a
;; bounded width for flex distribution — without it the row collapses to its
;; fixed content and the flexed lane measures ~zero wide. The row is the
;; header's subtree (the sequencer's header body is a subtree of its own) and
;; the lane a subtree nested in it, so a lane re-render (a clip edit, a
;; recording's growing take) leaves the header alone. A subtree's key names
;; its root widget, so the lane's root is an unkeyed flex row around the
;; `track-lane-<i>` timeline.
(def track-row (i t top? prev-t)
  (box :width :fill :border-color :bg :border-width 3
    (h-stack :width :fill :align :start :gap 0
      (track-header i prev-t)
      (subtree :key (str "arr-lane-" t.tid)
        (h-stack :width 0 :flex 1 :align :start :gap 0
          (track-lane i t top?))))))

;; ── Automation (docs/arrangement-automation-spec.md §6) ──
;; One parameter of a track or group (x) at a time, drawn over its lane: the
;; one picked in its header's menus, or last touched there. The host holds
;; which, and sends what to draw as `x.automation`. While it shows, the lane
;; below the clips' title bars is the curve's.
;; Saved as the tracks' ids and the groups' ids; as the tracks' alone before
;; groups had lanes.
(views/def-saved-state "eseq.arrangement.automation"
  (lambda ()
    (list (map |t| t.tid (filter |t| t.automation-open (tracks)))
          (map |g| g.gid (filter |g| g.automation-open (groups)))))
  (lambda (saved)
    (let ((ids (if (list? saved) saved '()))
          (both (and (= (len ids) 2) (list? (first ids)))))
      (host-command "automation-restore"
        (dict :ids (if both (first ids) ids) :groups (if both (nth ids 1) '()))))))

(def automation-action (x event)
  (cond
    ((view-action? event) (view-action event))
    ((= event.type :select-range)
     (do
       ;; A click sets the cursor, as on an empty lane.
       (if (group? x)
         (rack-select x (dict :ids '() :time (get event :start)))
         (track-clear-selection x.index (dict :time (get event :start))))
       (drop-other-selections!)
       (when (> (get event :end) (get event :start))
         (set! arr-automation.start (get event :start))
         (set! arr-automation.end (get event :end))
         (set! arr-automation.owner (automation-key x)))))
    ((= event.type :delete-range)
     (do
       (set! arr-automation.owner "")
       (host-command "automation-edit"
         (merge (automation-of x) :type :clear
           :start arr-automation.start :end arr-automation.end))))
    ((or (= event.type :add-point) (= event.type :move-point) (= event.type :delete-point))
     (host-command "automation-edit" (if (group? x) (merge event :group x.gid) (merge event :track x.index))))
    (else nil)))

(def automation-event? (event)
  (listed? event.type '(:select-range :delete-range :add-point :move-point :delete-point)))

;; An event of x's lane: the curve's, or `act` on it.
(def lane-event (x event act)
  (if (automation-event? event) (automation-action x event) (act event)))

;; The timeline's :curve for x's lane, nil while it shows none.
(def automation-curve (x)
  (when x.automation-open
    (let ((shown x.automation))
      (when shown
        (dict :spans (get shown :spans)
          :base (get shown :base)
          :min (get shown :min) :max (get shown :max)
          :shape (get shown :shape)
          :choices (get shown :choices)
          :unit (get shown :unit)
          :display-scale (get shown :scale)
          :display-offset (get shown :offset)
          :selection (when (= arr-automation.owner (automation-key x))
                       (list arr-automation.start arr-automation.end)))))))

;; The visible rows, keyed by track or group so a reorder moves them.
(def track-rows ()
  (let ((items (arr-row-items)))
    (each items |item idx|
      (let ((g (or (get item :rack) (get item :group))))
        (if (not (= g nil))
          (subtree :key (str "arr-rack-" g.gid)
            (rack-row g (= idx 0)))
          (let ((i (get item :track))
                (t (track i))
                (prev-item (when (> idx 0) (nth items (- idx 1))))
                (prev-t (when (and prev-item (not (= (get prev-item :track) nil)))
                          (track (get prev-item :track)))))
            (if (= t nil)
              (nothing)
              (subtree :key (str "arr-track-" t.tid)
                (track-row i t (= idx 0) prev-t)))))))))

;; The step tile hides the global status line, so song-primitive rejections
;; (including "song editing is unavailable during arrangement capture")
;; surface here; the strip disappears on the next successful edit.
(def error-banner ()
  (let ((error song.edit-error))
    (if (= error "")
      (box :width 0 :height 0 :bg :transparent)
      (box :width :fill :height 1.5 :padding 0.3
        :background-color (rgba 0.32 0.13 0.12 1.0)
        (label (str "Edit rejected: " error)
          :key "edit-error-label"
          :font-size 10.5 :color (rgba 1.0 0.78 0.72 1.0) :bg :transparent)))))

;; ── Lane sync: the host's song selection -> the lanes' bound fields ────────
;; Reruns cost microseconds (a handful of field writes); the lanes that bind
;; the fields just repaint. Without it every lane subtree would read
;; song.bound-clip / song.region directly and a clip click would rebuild
;; every lane's item list. It lives as an invisible subtree INSIDE the buffer
;; (not a bare top-level effect): subtree reruns ride the widget-flush
;; machinery and cannot disturb the active buffer's layout. The song end
;; (`content-length`, which moves with the playhead past it) syncs from a
;; subtree of its own, so playback reruns only that one.
(def sync-lanes ()
  (sync-placement-target)
  (let ((c song.bound-clip)
        (r song.region)
        (region-on (and (not (= r nil)) (not (empty? r.tracks)))))
    (set! arr-lanes.bound-lane (if (= c nil) -1 c.track.index))
    (set! arr-lanes.bound-clip (if (= c nil) -1 c.cid))
    ;; The host's bound rack member: a selection the host drops (undo, a
    ;; deleted rack clip, a project load) unlights its item too.
    (let ((item song.bound-rack-item))
      (set! arr-select.rack-item (if (= item "") nil item)))
    (when region-on
      (set! arr-lanes.region-lane-a (region-lane-a r))
      (set! arr-lanes.region-lane-b (region-lane-b r))
      (set! arr-lanes.region-a r.start)
      (set! arr-lanes.region-b r.end))
    (set! arr-lanes.region-on region-on)
    (each (arr-groups) |g|
      (let ((h (rack-lane-state g))
            (on (and (not (= r nil)) (region-covers-group? r g))))
        (when on
          (set! h.region-a r.start)
          (set! h.region-b r.end))
        (set! h.region-on on)))))

;; Test/introspection surface: the region rect rack g's lane currently
;; renders (the in-flight ghost wins over the committed region), or nil.
(def rack-lane-region (g)
  (let ((h (rack-lane-state g)))
    (if (>= h.ghost 4)
      (dict :time-a (+ h.ghost-a (if (>= h.ghost 5) h.time 0))
        :time-b (+ h.ghost-b (if (>= h.ghost 5) h.time 0)))
      (when h.region-on (dict :time-a h.region-a :time-b h.region-b)))))

(def new-track-drop-zone ()
  ;; Keep a useful minimum drop target; the adjacent grid absorbs the rest
  ;; of the viewport through the enclosing flex row.
  (box :key "arr-new-track-drop-zone"
    :width :fill :height (* 3 track-lane-height)
    :background-color :buffer-bg
    :drop-hover-background-color :mixer-control-bg
    :border-width 2
    :border-color :mixer-strip-border
    :drop-hover-border-color :mixer-strip-selected-border
    :corner-radius 16
    :padding 0.5
    :align :center
    :drop-types (list "sample" "audio-clip" "audio-region" "instrument" "instrument-preset" "sound")
    :drop-meta (dict :kind "new-sample-track")
    :on-drop |event| (eseq.sequencer/drop-new-track event)
    (label "Drop sounds here to add a track"
      :font-size 9.5
      :color :gray
      :bg :transparent)))

;; Rows stack with :gap 0 so the timeline instances are vertically flush —
;; the pointer is always over a lane, keeping scroll/zoom gestures captured
;; by the timelines instead of leaking to the buffer viewport.
;;
;; The compact placement toolbar shares the pinned scene header. The scene
;; lane (the arrangement's one ruler) sits OUTSIDE the track scroll container
;; so it stays pinned while track rows scroll vertically inside it.
(effect-buffer "*arrangement*"
  (v-stack :padding 0.0 :gap 0.0
    ;; Every root-level read lives inside its own subtree: a whole-list read
    ;; (like the scene lane's content-length-min reduce over every track's
    ;; clips) at the root would turn each song push into a full-buffer rerun
    ;; and defeat the per-track invalidation of the lane subtrees.
    (subtree :key "arr-lane-sync"
      (do (sync-lanes) (nothing)))
    (subtree :key "arr-content-length"
      (do (set! arr-view.content-length (content-length)) (nothing)))
    (subtree :key "arr-loop-sync"
      (do (sync-loop-brace) (nothing)))
    ;; A dragged sample's waveform decoding (eseq-c3jf): one field write
    ;; per decode step, so the drop preview repaints as it fills in.
    (subtree :key "arr-drag-preview-sync"
      (do (set! arr-drop.generation (seq-audio-drag-preview-generation)) (nothing)))
    ;; Reads song.position, so it reruns per playhead push like the
    ;; content-length sync above (one field write; the lanes bind
    ;; arr-view.start with #', so they repaint without rerunning).
    (subtree :key "arr-follow-playhead"
      (do (follow-playhead) (nothing)))
    ;; The "No song yet" banner is gone (empty-arrangement spec 8): the
    ;; arrangement always exists, so there is no mode to explain.
    (subtree :key "arr-scene-context-menu"
      (scene-context-menu))
    (subtree :key "arr-placement-context-menu"
      (pattern-context-menu))
    (subtree :key "arr-rack-context-menu"
      (rack-context-menu))
    (subtree :key "arr-audio-context-menu"
      (audio-context-menu))
    (subtree :key "arr-header-context-menu"
      (header-context-menu))
    (subtree :key "arr-audio-rename-modal"
      (audio-rename-modal))
    (subtree :key "arr-error-banner"
      (error-banner))
    ;; The scene row: empty ruler gutter (with Cmd+P placement hint when active)
    ;; beside the scene lane; the scene bars carry their own names.
    (box :width :fill
      (h-stack :width :fill :align :start :gap 0
        (box :key "scene-header-spacer"
          :width (header-width) :height scene-lane-height
          (v-stack :width :fill :height :fill :align :start :gap 0
            (box :width :fill :height scene-ruler-band-height :v-align :end
              (h-stack :width :fill :align :end :gap 0
                (box :width 0 :flex 1
                  (subtree :key "arr-scene-row-hint"
                    (placement-hint)))
                (arrangement-return-button)))))
        (subtree :key "arr-scene-row-lane"
          (h-stack :width 0 :flex 1 :align :start :gap 0
            (scene-lane)))))
    (scroll :key "track-scroll" :width :fill :flex 1 :edge-fade false
      (v-stack :width :fill :height :fill :gap 0.0
        ;; Recorded scene pushes (eseq-vum0), scrolling with the tracks.
        (subtree :key "arr-push-row"
          (push-row))
        (track-rows)
        ;; New-track drop zone (the *sequencer* buffer's idiom): the mixer is
        ;; hidden by default in this view, so without this there is no place
        ;; to drop a sample / instrument / Sound to add a track.
        (h-stack :key "arr-grid-continuation-row"
          :width :fill :flex 1 :align :stretch :gap 0
          (box :width (header-width) (new-track-drop-zone))
          (continuation-lane "arr-grid-continuation" 0 0))))
    (h-stack :key "arr-bottom-ruler-row" :gap 0 :width :fill :align :start
      (box :width (header-width) :height 1)
      ;; Footer ruler: total height 1 cell, all of it header/ruler, so the
      ;; lane's content rect below the ruler is zero cells tall. The timeline
      ;; widget tolerates that degenerate content rect and simply draws the
      ;; ruler; there are no items or grid rows to lay out underneath it.
      (continuation-lane "arr-bottom-ruler" 1 1))))

;; Arrangement-local keyboard commands belong to the arrangement mode, not
;; the host event loop. Backspace/Delete are the exception: their priority
;; between marquee regions, focused clips, and selected steps stays in Rust.
(def arrangement-place-key ()
  (begin-placement)
  true)

(def arrangement-region-copy-key () (song-region-copy))
(def arrangement-region-paste-key () (song-region-paste))
(def arrangement-region-duplicate-key () (song-region-duplicate))
(def arrangement-previous-scene-key () (jump-scene false) true)
(def arrangement-next-scene-key () (jump-scene true) true)
(def arrangement-audio-mute-key () (audio-toggle-mute-selected))
(def arrangement-audio-reverse-key () (audio-toggle-reverse-selected))
(def arrangement-audio-consolidate-key () (audio-consolidate-selected))
(def arrangement-audio-nudge-left-key () (audio-nudge-selected -1 0.25))
(def arrangement-audio-nudge-right-key () (audio-nudge-selected 1 0.25))

;; Edit > Copy/Paste/Duplicate reach a focused lane first; the lane widget
;; copies selected clips itself but refuses the keys for a swept time region
;; (no clip ids), which then arrive here through its :on-focus-key.
(def lane-focus-key (key text)
  (match key
    "0" (audio-toggle-mute-selected)
    "r" (audio-toggle-reverse-selected)
    "s-j" (audio-consolidate-selected)
    "C-j" (audio-consolidate-selected)
    "," (audio-nudge-selected -1 0.25)
    "." (audio-nudge-selected 1 0.25)
    _ (song-region-key key)))

(define-mode "arrangement-mode" :read-only true :live-keys true
  :inherit "eseq.sequencer-keys/sequencer-keys")
;; Super is the macOS primary modifier; Ctrl is the primary modifier elsewhere.
;; Register both platform spellings so the authored UI remains portable.
(mode-bind-key "arrangement-mode" "s-p" "arrangement-place-key")
(mode-bind-key "arrangement-mode" "C-p" "arrangement-place-key")
(mode-bind-key "arrangement-mode" "s-c" "arrangement-region-copy-key")
(mode-bind-key "arrangement-mode" "C-S-c" "arrangement-region-copy-key")
(mode-bind-key "arrangement-mode" "s-v" "arrangement-region-paste-key")
(mode-bind-key "arrangement-mode" "C-S-v" "arrangement-region-paste-key")
(mode-bind-key "arrangement-mode" "s-d" "arrangement-region-duplicate-key")
(mode-bind-key "arrangement-mode" "C-d" "arrangement-region-duplicate-key")
(mode-bind-key "arrangement-mode" "s-j" "arrangement-audio-consolidate-key")
(mode-bind-key "arrangement-mode" "C-j" "arrangement-audio-consolidate-key")
(mode-bind-key "arrangement-mode" "M-LEFT" "arrangement-previous-scene-key")
(mode-bind-key "arrangement-mode" "M-RIGHT" "arrangement-next-scene-key")
(mode-bind-key "arrangement-mode" "0" "arrangement-audio-mute-key")
(mode-bind-key "arrangement-mode" "r" "arrangement-audio-reverse-key")
(mode-bind-key "arrangement-mode" "," "arrangement-audio-nudge-left-key")
(mode-bind-key "arrangement-mode" "." "arrangement-audio-nudge-right-key")
(set-buffer-mode-for "*arrangement*" "arrangement-mode")
