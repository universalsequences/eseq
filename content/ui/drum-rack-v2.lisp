;; ui/drum-rack-v2.lisp — Track-group and drum-rack lookups over the group
;; kinds (`(groups)`, `g.tracks`, `g.racks`, `g.clips`, `g.groove`, …).
;;
;; A drum rack is a track group with a pad map (docs/drum-rack-v2-spec.md).
;; Shared group topology here determines nesting and the grid's and mixer's
;; render order; rack-only helpers add the pad geometry and the groove a rack
;; plays. Rendering lives with the widgets it uses — the grid header/member
;; rows and the pad grid in ui/sequencer.lisp, the group strip in
;; ui/mixer.lisp, the groove in ui/rack-groove-buffer.lisp.
;;
;; The track-reorder drop handlers at the end are shared by the grid, mixer
;; and arrangement; they reach the host only when a drop fires.
;;
;; Pure lookups: no state of its own, no buffers, no host calls at import,
;; so the effects manifest (ui/effects/buffers.lisp) can import it on its
;; own (`selected-bus-rack` reads eseq.seq-core-state's selected bus, spelled
;; qualified, when called).

(module eseq.drum-rack-v2)

(import eseq.kinds :refer (track tracks ordered-tracks track-order display-order-published? groups project set-kit-parked!))
(import eseq.bank-power :refer (kit-bank-state bank-power-hint))
(import eseq.view-kit :refer (index-of listed?))
(import eseq.scene-banks :refer (scene-viewed-bank scene-viewed-bank-label
                                 track-used-in-bank? group-used-in-bank? kit-bank-view))

(export rack-of-bus
        selected-bus-rack
        rack-of-track
        render-items
        in-display-order
        reorder-drag-types with-reorder-drop-types reorder-drop? group-display-tracks
        drop-reorder-on-track drop-reorder-on-group group-drag-type
        kit-drop? with-kit-drop-type track-kit-drop-types drop-kit-new-rack drop-kit-on-rack
        shown-members
        bank-members
        bank-racks
        grid-racks
        nearest-shown-track
        visible-track-order
        mixer-visible-track-order
        track-relative
        scene-plays-clip?
        pad-role-options
        note-label
        clamp-pad-note
        clamp-pad-page
        min-grid-pad-note
        max-grid-pad-note
        page-of-note
        cell-note
        pad-map-row-count
        pad-map-row-base
        pad-map-row-on-page?
        playing-groove
        groove-of-track
        groove-off-label
        groove-extract-label
        groove-reserved-labels
        pool-groove-labels
        pool-groove-label
        kit-viewed-state
        kit-off-in-viewed-bank?
        kit-power-hint
        kit-viewed-header
        toggle-kit-in-viewed-bank!
        set-kit-in-viewed-bank!)

;; The drum rack backed by the bus at position `bus-idx` (what a bus-driven
;; surface, the *fx* buffer, asks: "is this selection a kit?"), else nil.
;; Selecting a rack selects its bus (ui/sequencer.lisp, select-group).
(def rack-of-bus (bus-idx)
  (first (filter (lambda (g) (and g.rack g.bus (= g.bus.index bus-idx))) (groups))))

;; The drum rack behind the selected bus, else nil (no bus selected: -1).
(def selected-bus-rack ()
  (rack-of-bus eseq.seq-core-state/selected-bus))

;; The drum rack track t is a member of, else nil.
(def rack-of-track (t)
  (let ((g t.group))
    (when (and g g.rack) g)))

;; ── Render order ────────────────────────────────────────────────────────
;; Rows follow the display order (`(ordered-tracks)`, t.order), which the user
;; reorders by dragging (eseq-ssd6); track indices never move with it. Every
;; top-level group collapses its member run into one item anchored at its
;; first member in that order, so regular groups and drum racks use the same
;; nested block model. Unanchored groups (an empty, lazy drum rack) follow the
;; tracks. A group drawn inside another's block (a rack in a plain group,
;; `g.parent`) is its parent's to draw. The host keeps the order structural
;; (a group's tracks contiguous), so this reads the same as it draws.

;; Tracks ts in display order; as given while the host has published no
;; order (a rack's g.tracks are then in pad order, the legacy draw order).
(def in-display-order (ts) (eseq.kinds/in-display-order ts))

;; The first display position among tracks, or -1 for none.
(def lowest-index (ts)
  (reduce |acc t| (let ((o (track-order t))) (if (or (< acc 0) (< o acc)) o acc)) -1 ts))

;; Where a group sits in track order: its lowest member, or that of a rack
;; drawn inside it; -1 before it claims a track.
(def group-anchor (g)
  (reduce |acc child|
    (let ((a (lowest-index child.tracks)))
      (if (< acc 0) a (if (< a 0) acc (min a acc))))
    (lowest-index g.tracks)
    g.racks))

;; The top-level rows in order: `(dict :kind "track" :track t :viewed b)`
;; for a loose track, `(dict :kind "group" :group g :viewed b)` for a
;; top-level group, `b` the viewed bank read once for the whole render. The
;; grid leaves collapsed loose tracks out; the mixer (`collapsed-tracks`
;; true) draws them as narrow badges. Both leave out what the viewed bank
;; does not use (docs/rig-spec.md §9; eseq.scene-banks); the grid also
;; leaves out a kit the bank switches off (grid-group?).
(def render-items (collapsed-tracks)
  (render-items-in collapsed-tracks (scene-viewed-bank)))

;; render-items over bank `viewed`; nil keeps everything (the structural
;; order: the eseq.scene-banks predicates read a nil bank as "every track").
(def render-items-in (collapsed-tracks viewed)
  (let ((top (filter (lambda (g)
                       (and (not g.parent)
                            (if collapsed-tracks (group-used-in-bank? g viewed) (grid-group? g viewed))))
                     (groups)))
        (anchored (map (lambda (g) (dict :group g :anchor (group-anchor g))) top))
        (group-item (lambda (ga) (dict :kind "group" :group (get ga :group) :viewed viewed))))
    (append
      (reduce |acc t|
        (let ((hit (first (filter (lambda (ga) (= (get ga :anchor) (track-order t))) anchored))))
          (if hit
            (append acc (list (group-item hit)))
            ;; A voice pool's tracks are hidden: combos play on them
            ;; (docs/voice-pool-spec.md).
            (if (or t.group t.pool-voice (and t.collapsed (not collapsed-tracks))
                    (not (track-used-in-bank? t viewed)))
              acc
              (append acc (list (dict :kind "track" :track t :viewed viewed))))))
        (list)
        (ordered-tracks))
      (map group-item (filter (lambda (ga) (< (get ga :anchor) 0)) anchored)))))

;; Group g's member tracks bank `viewed` uses (a kit's pads all or none:
;; they follow the kit), and the child racks it shows.
;; In display order (a rack's g.tracks are in pad order).
(def bank-members (g viewed)
  (if g.rack
    (if (= (kit-bank-view g viewed) :shown) (in-display-order g.tracks) (list))
    (filter (lambda (m) (track-used-in-bank? m viewed)) (in-display-order g.tracks))))

(def bank-racks (g viewed)
  (filter (lambda (r) (group-used-in-bank? r viewed)) g.racks))

;; Whether the grid shows group g in bank `viewed`: as group-used-in-bank?,
;; minus a kit the bank switches off. Only the mixer keeps that kit (its
;; dimmed strip is the way back on, docs/rig-spec.md §6).
(def grid-group? (g viewed)
  (if g.rack (= (kit-bank-view g viewed) :shown) (group-used-in-bank? g viewed)))

;; The child racks of g the grid shows in bank `viewed`.
(def grid-racks (g viewed)
  (filter (lambda (r) (grid-group? r viewed)) g.racks))

;; Group g's member tracks the grid shows in bank `viewed`: collapsed ones
;; hide exactly as loose ones do, and so do those the bank does not use.
(def shown-members (g viewed)
  (filter (lambda (m) (not m.collapsed)) (bank-members g viewed)))

;; Group g's track rows in the order its block draws them in bank `viewed`
;; (nil: every row): its members, then each rack drawn inside it.
;; `collapse`: :rows hides collapsed groups and collapsed tracks (the
;; grid), :groups collapsed groups only (the mixer, which draws a collapsed
;; track as a badge), :none neither (where a hidden selection sits).
(def group-track-order (g viewed collapse)
  (if (and g.collapsed (not (= collapse :none)))
    (list)
    (reduce |acc child|
      (append acc (group-track-order child viewed collapse))
      (if (= collapse :rows) (shown-members g viewed) (bank-members g viewed))
      (if (= collapse :rows) (grid-racks g viewed) (bank-racks g viewed)))))

;; The track rows of render items `items` (their own :viewed bank), in
;; order, under `collapse` (see group-track-order).
(def flatten-track-order (items collapse)
  (reduce |acc item|
    (append acc
      (if (= (get item :kind) "group")
        (group-track-order (get item :group) (get item :viewed) collapse)
        (list (get item :track))))
    (list)
    items))

;; The grid's selectable track rows in their rendered order (the shift-click
;; range, the UP / DOWN keys). Group headers and buses are deliberately
;; absent: they retain their click-only selection path.
(def visible-track-order ()
  (flatten-track-order (render-items false) :rows))

;; The mixer's: individually collapsed tracks still draw (as narrow badges);
;; only a collapsed group removes tracks from its visible order.
(def mixer-visible-track-order ()
  (flatten-track-order (render-items true) :groups))

;; Every track row in structural order, collapsed and bank-hidden ones
;; included.
(def structural-track-order ()
  (flatten-track-order (render-items-in true nil) :none))

;; The first row of `shown` met stepping the structural order from track t
;; by each of `offsets` in turn, or nil: t's neighbour when t itself is
;; hidden. `wrap` steps past either end round to the other; without it
;; those offsets are skipped.
(def nearest-in-order (shown t offsets &key (wrap false))
  (let ((structural (structural-track-order))
        (size (len structural))
        (from (index-of structural t)))
    (when (>= from 0)
      (reduce |found offset|
        (or found
            (let ((at (if wrap (mod (+ from offset size) size) (+ from offset))))
              (when (and (>= at 0) (< at size))
                (let ((candidate (nth structural at)))
                  (when (listed? candidate shown) candidate)))))
        nil
        offsets))))

;; The visible track `delta` rows from track t, wrapping, or nil when no row
;; is visible. When t is hidden, walk from its position in the structural row
;; order until a visible row is found: collapsed groups, collapsed loose
;; tracks and nested racks need no ordering of their own.
(def track-relative (t delta)
  (let ((visible (visible-track-order))
        (shown (len visible)))
    (if (empty? visible)
      nil
      (let ((at (index-of visible t)))
        (if (>= at 0)
          (nth visible (mod (+ at delta shown) shown))
          (nearest-in-order visible t
            (map (lambda (distance) (* delta distance)) (range 1 (+ (len (tracks)) 1)))
            :wrap true))))))

;; The track nearest t in structural order that the viewed bank uses (the
;; next one first on a tie; collapsed rows count), t itself when the bank
;; uses it, nil when it uses none: where the selection goes when the viewed
;; bank hides t.
(def nearest-shown-track (t)
  (let ((shown (flatten-track-order (render-items true) :none)))
    (if (listed? t shown)
      t
      (or (nearest-in-order shown t
            (reduce |acc distance| (append acc (list distance (- 0 distance)))
              (list) (range 1 (+ (len (tracks)) 1))))
          (first shown)))))

;; ── Rack clips (docs/rack-clips-and-break-kits-spec.md §2-§4, §6) ────────
;; Whether rack g plays something in scene s: a clip of its bank names the
;; scene. A LEGACY rack (no bank, `g.legacy`, §4.3) keeps its members in the
;; project scenes, so it plays in every one (the kit export drops the scenes
;; it finds empty).
(def scene-plays-clip? (g s)
  (or g.legacy
      (reduce |found rc| (or found (listed? s rc.scenes)) false g.clips)))

;; ── Pad roles (docs/rack-groove-spec.md, "Pad roles") ──────────────────
;; The role menu's entries: eseq.kinds' `pad-role-options` (the `PadRole::ALL`
;; keys, in menu order) with their labels; a test keeps the two in sync.
(def pad-role-options ()
  (list
    (dict :key "kick" :label "Kick")
    (dict :key "snare" :label "Snare")
    (dict :key "rim" :label "Rim")
    (dict :key "clap" :label "Clap")
    (dict :key "closed-hat" :label "Closed Hat")
    (dict :key "pedal-hat" :label "Pedal Hat")
    (dict :key "open-hat" :label "Open Hat")
    (dict :key "tom-low" :label "Low Tom")
    (dict :key "tom-mid" :label "Mid Tom")
    (dict :key "tom-high" :label "High Tom")
    (dict :key "crash" :label "Crash")
    (dict :key "ride" :label "Ride")
    (dict :key "shaker" :label "Shaker")
    (dict :key "perc" :label "Perc")))

;; ── Pad grid geometry (docs/drum-rack-v2-spec.md, "UI") ─────────────────
;; The 4x4 pad grid is NOT a window onto the pad list: a cell IS a fixed pad
;; note, and a pad renders at the cell its `p.note` names (empty everywhere
;; else). A page shows sixteen consecutive notes with the LOWEST bottom-left,
;; ascending left-to-right then bottom-to-top, the way a drum rack reads
;; everywhere else. Pages are octave-aligned — page k starts at note 12k — so
;; the bottom-left cell of every page is a C; the price is a four-note overlap
;; between adjacent pages, which is exactly what a plain 16-note stride cannot
;; buy. Pages are clamped to the host's pad-note domain, C1 (page -3) up to
;; D#8 (page 3), so no cell ever names a note no pad could be placed on.

(def note-names '("C" "C#" "D" "D#" "E" "F" "F#" "G" "G#" "A" "A#" "B"))

;; Pages -3..3, mirroring DRUM_RACK_FIRST_PAD_NOTE/DRUM_RACK_LAST_PAD_NOTE: the
;; bottom page starts at C1 (-36), the drum rack's home octave, and the top one
;; spans C8..D#8 (36..51). C4 — transpose 0 — therefore sits in the MIDDLE of
;; the pad space, where a drum rack's notes actually live, instead of at its
;; floor.
(def min-pad-page () -3)
(def max-pad-page () 3)

(def clamp-pad-page (page)
  (max (min-pad-page) (min (max-pad-page) page)))

;; Lowest note of a page — always a C.
(def pad-page-base (page)
  (* 12 (clamp-pad-page page)))

;; The notes the grid can name: the bottom page's C (C1) up to the top page's
;; top-right cell (D#8). This is the host's pad-note domain (`p.note`'s range,
;; DRUM_RACK_FIRST_PAD_NOTE..DRUM_RACK_LAST_PAD_NOTE), so nothing can be
;; placed where no page could render it.
(def min-grid-pad-note ()
  (* 12 (min-pad-page)))

(def max-grid-pad-note ()
  (+ (* 12 (max-pad-page)) 15))

(def clamp-pad-note (note)
  (max (min-grid-pad-note) (min (max-grid-pad-note) note)))

;; Note name as the host writes pad labels (`p.label`). A pad note is a
;; TRANSPOSE, the same one the step sequencer and piano roll speak, so 0 is C4
;; and notes below middle C are negative — hence the euclidean remainder
;; rather than a bare `mod`, which would index the name table backwards.
(def note-label (note)
  (let ((n (clamp-pad-note note)))
    (str (nth note-names (mod (+ (mod n 12) 12) 12)) (+ 4 (floor (/ n 12))))))

;; The page a note is drawn on. Overlap means a note can also appear in the
;; top row of the page below; this names the canonical one.
(def page-of-note (note)
  (clamp-pad-page (floor (/ (clamp-pad-note note) 12))))

;; Cell -> note, a pure function of (page, cell). Cell 0 is the TOP-left cell
;; of the rendered grid, so row 0 carries the page's highest four notes.
(def cell-note (page cell)
  (+ (pad-page-base page)
    (+ (* 4 (- 3 (floor (/ cell 4)))) (mod cell 4))))

;; ── Octave overview geometry (eseq-4b5.15) ──────────────────────────────
;; The mini-map beside the pad grid lays the WHOLE grid-addressable note range
;; out four notes to a row — the same four-wide reading order the pads use —
;; with the lowest notes at the bottom. It is a second view of the page state
;; above, never a second state: which rows light up is derived from the page
;; the grid is already showing.

;; Rows of four covering the whole pad-note domain (C1..D#8): 22 rows, so every
;; cell of the map names a note some page can actually render, C1 is the bottom
;; row and C4 lands on the middle one.
(def pad-map-row-count ()
  (floor (/ (+ (- (max-grid-pad-note) (min-grid-pad-note)) 1) 4)))

;; Lowest note of a map row. Row 0 renders at the TOP and carries the highest
;; four notes, matching the grid's bottom-up reading.
(def pad-map-row-base (row)
  (+ (min-grid-pad-note) (* 4 (- (- (pad-map-row-count) 1) row))))

;; Whether a map row's four notes fall inside a page's sixteen-note window —
;; what draws the highlighted block.
(def pad-map-row-on-page? (row page)
  (let ((base (pad-map-row-base row))
      (page-base (pad-page-base page)))
    (and (>= base page-base) (< base (+ page-base 16)))))

;; ── Rack grooves (docs/rack-groove-spec.md, "UI") ───────────────────────
;; A groove is an extracted feel, applied wherever a trig aimed at a pad
;; becomes a sample time. Grooves live in the project groove pool
;; (`project.groove-pool`); a rack's groove (`g.groove`, a clip's own
;; `rc.groove`) points at one. The view is the *groove* buffer
;; (ui/rack-groove-buffer.lisp).

;; The groove rack g plays now: the playing clip's own when it has one, else
;; the rack's.
(def playing-groove (g)
  (let ((rc g.rack-clip))
    (or (and rc rc.groove) g.groove)))

;; The groove member track t plays through: its rack's, or nil when t is
;; loose or its rack plays straight (no groove picked, or its switch off).
;; The scheduler replaces the track's swing with it.
(def groove-of-track (t)
  (let ((g (rack-of-track t)))
    (when g
      (let ((gr (playing-groove g)))
        (when (and gr gr.pool-groove gr.enabled) gr)))))

;; The groove picker's fixed rows: no groove, the section headers and the
;; footer's action (ui/rack-groove-buffer.lisp).
(def groove-off-label "No groove")
(def groove-extract-label "Extract from this rack’s clip…")
(def groove-reserved-labels
  (list groove-off-label "This project" "Factory" "Library" groove-extract-label))

;; The picker labels of the pool's grooves, in pool order. Labels are unique,
;; so a picked label names one groove: a pool groove's own name unless it is
;; empty, taken by an earlier one or spelled like a fixed row, else its name
;; and id. The library's rows follow the pool's, so these never depend on them.
(def pool-groove-labels ()
  (reduce |labels pg|
    (append labels
      (list
        (if (or (empty? pg.name) (listed? pg.name labels)
                (listed? pg.name groove-reserved-labels))
          (str pg.name " #" pg.groove-id)
          pg.name)))
    (list)
    project.groove-pool))

;; Pool groove pg's picker label ("" when it is not in the pool).
(def pool-groove-label (pg)
  (let ((at (index-of project.groove-pool pg)))
    (if (< at 0) "" (nth (pool-groove-labels) at))))

;; ── Kits on/off per bank (docs/rig-spec.md §6) ──
;; A kit plays in a scene when the scene points at one of its clips and does
;; not switch it off. The drum rack panel's power toggle and the mixer's
;; group menu write every scene of the VIEWED bank; before the host has
;; published a bank there is none, and the playing scene's decides.

;; Kit g in the viewed bank: :on, :off or :mixed (eseq.bank-power; with no
;; bank published yet, the playing scene's decides).
(def kit-viewed-state (g)
  (kit-bank-state g (scene-viewed-bank)))

;; Whether drum rack g is off in every scene of the viewed bank.
(def kit-off-in-viewed-bank? (g)
  (and g.rack (= (kit-viewed-state g) :off)))

;; "Kit on in bank C" / "Kit off in bank C" (eseq.bank-power's hint).
(def kit-power-hint (kit-state bank-label)
  (bank-power-hint "Kit" kit-state bank-label))

;; The drum rack header's view of kit g, read once per render: the viewed
;; bank is looked up once. (dict :state kit-state :hint text)
(def kit-viewed-header (g)
  (let ((b (scene-viewed-bank))
        (kit-state (kit-bank-state g b)))
    ;; b's label, as scene-viewed-bank-label reads it (b is in hand).
    (dict :state kit-state :hint (kit-power-hint kit-state (if b b.label "")))))

;; Switch kit g on (`on` true) or off in every scene of the viewed bank.
(def set-kit-in-viewed-bank! (g on)
  (set-kit-parked! g (scene-viewed-bank) (not on)))

;; The power toggle: on or mixed turns the whole bank off; off turns it on.
(def toggle-kit-in-viewed-bank! (g)
  (set-kit-in-viewed-bank! g (= (kit-viewed-state g) :off)))

;; ── Track reorder (eseq-ssd6) ────────────────────────────────────────────
;; A track's name (the grid and arrangement header) and its mixer label drag
;; as "track-badge"; a top-level group's header drags as "track-group".
;; Dropped on a track row, a track takes that row's place in the display
;; order (after it moving down, before it moving up) and joins its group, or
;; leaves its own when the row is loose; a group block moves to the place of
;; the row's top-level block. Dropped on a group header, a track joins the
;; group last (or goes first when it is already in it) and a group block
;; moves to that group's place. Track indices never change: only the order
;; the grid, mixer and arrangement draw, and group membership.
(def reorder-drag-types (list "track-badge" "track-group"))

(def reorder-drop? (event)
  (listed? (get event :drag-type) reorder-drag-types))

;; Track t's drop types plus the reorder ones.
(def with-reorder-drop-types (types)
  (append types reorder-drag-types))

;; Group g's tracks, its child racks' included, in display order.
(def group-display-tracks (g)
  (in-display-order
    (reduce |acc r| (append acc r.tracks) g.tracks g.racks)))

;; ── Kit drops ───────────────────────────────────────────────────────────
;; A kit dragged from the browser ("kit", its payload the file's :path) says
;; what it will do by where it lands. On a drum rack (its block in the grid,
;; its container in the mixer, its pad grid) it replaces that rack's kit. On
;; a new-track zone or on a track outside any rack it adds a new drum rack:
;; a kit cannot replace a track. A rack's own member rows take no kit, so a
;; drop over one reaches the rack around it.
(def kit-drop? (event)
  (= (get event :drag-type) "kit"))

(def with-kit-drop-type (types)
  (append types (list "kit")))

;; Track t's drop types plus the kit, unless t is a rack's member.
(def track-kit-drop-types (t types)
  (if (rack-of-track t) types (with-kit-drop-type types)))

(def drop-kit-new-rack (event)
  (let ((path (get (get event :payload) :path)))
    (if path
      (host-command "load-kit" (dict :path path))
      (status "Drop a kit, not a folder"))))

(def drop-kit-on-rack (event g)
  (let ((path (get (get event :payload) :path)))
    (if path
      (host-command "load-kit" (dict :path path :group-id g.gid))
      (status "Drop a kit, not a folder"))))

(def drop-reorder-on-track (event t)
  (let ((payload (get event :payload)))
    (match (get event :drag-type)
      "track-badge"
      (let ((source (get payload :track)))
        (unless (or (= source nil) (= source t.index))
          (host-command "move-track" (dict :track source :target t.index))))
      "track-group"
      (host-command "move-group" (dict :gid (get payload :gid) :target t.index))
      _ nil)))

(def drop-reorder-on-group (event g)
  (let ((payload (get event :payload)))
    (match (get event :drag-type)
      "track-badge"
      (let ((source (track (get payload :track))))
        (when source
          (if (listed? source g.tracks)
            (let ((lead (first (group-display-tracks g))))
              (unless (or (= lead nil) (= lead source))
                (host-command "move-track" (dict :track source.index :target lead.index))))
            (host-command "move-track-to-group" (dict :track source.index :gidx g.index)))))
      "track-group"
      (let ((lead (first (group-display-tracks g))))
        (unless (or (= lead nil) (= (get payload :gid) g.gid))
          (host-command "move-group" (dict :gid (get payload :gid) :target lead.index))))
      _ nil)))

;; A group header's drag type: "track-group" for a top-level group, nil
;; (no drag source) for a nested rack, which moves with the group around it.
(def group-drag-type (g)
  (if g.parent nil "track-group"))
