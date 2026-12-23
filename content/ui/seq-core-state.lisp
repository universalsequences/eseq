;; Shared UI state + cursor/page primitives. Loads before the render-root files below so their defstates and defs exist when those files compile.
;; Extracted from ui/main.lisp (module-system spec slice S2), converted in S3b.
;;
;; This is the vanilla UI's shared-state hub: ~20 lisp files and several Rust
;; call sites reach its names by their flat spellings. It therefore converts
;; with NO renames and a full set of *identity* compat aliases (the
;; custom-ui-lego precedent). Identity aliases serve both rungs at once — an
;; unconverted vanilla caller matches the alias key flat, and a converted
;; module's bare reference qualifies against itself, misses, and lands on the
;; same alias by base name. Every aliased name here is a function or a
;; `defstate`, both of which are immune to hazard (m): function slots are
;; written once by their `def`, and `defstate` resolves through
;; `state_bindings` (whose keyspace the alias also covers).
;;
;; The one exception is `cursor-step` — see its pin below.
(module eseq.seq-core-state)

(import eseq.kinds :refer (buses tracks selection transport))

(export track-range-in-order
        selected-bus
        selected-bus-name
        seq-has-selected-bus?
        samples-sidebar-visible
        sequencer-panel-visible
        mixer-panel-visible
        mixer-visible-before-arrangement
        lower-panel-visible
        patch-macros-panel-visible
        patcher-mixer-visible
        patcher-lower-visible
        param-mode
        page-size
        cursor-step-value
        set-cursor-step-value
        cursor-num-steps
        current-track-index
        current-step
        page-count
        visible-page
        playhead-page
        page-offset
        cool-off-follow
        bus-highlight
        bus-selected-ref
        group-selected-ref
        track-selected-ref
        mixer-clip-area-height
        mixer-project-clip-area-height
        mixer-meter-section-height
        mixer-project-meter-height
        effective-meter-section-height
        mixer-min-height
        effective-mixer-min-height
        mixer-panel-height
        effective-clip-stop-row-height
        mixer-project-show-clips
        mixer-project-show-devices
        mixer-clips-shown?
        mixer-devices-height
        mixer-project-devices-height
        effective-devices-height
        corner-radius-scale
        radius)


;; Both views select ranges by their rendered order, not storage indices.
(def track-position (order track)
  (reduce |found pos|
    (if (>= found 0) found (if (= (nth order pos) track) pos found))
    -1
    (range 0 (len order))))

(def track-range-in-order (order anchor target)
  (let ((anchor-pos (track-position order anchor))
        (target-pos (track-position order target)))
    (if (or (< anchor-pos 0) (< target-pos 0))
      (list target)
      (reduce |tracks pos|
        (append tracks (list (nth order pos)))
        (list)
        (range (min anchor-pos target-pos) (+ (max anchor-pos target-pos) 1))))))

(defstate selected-bus -1)

(def selected-bus-name ()
  (if (seq-has-selected-bus?)
    (let ((b (nth (buses) selected-bus))) b.name)
    "Bus"))

(def seq-has-selected-bus? ()
  (and (>= selected-bus 0) (< selected-bus (len (buses)))))

(defstate samples-sidebar-visible true)
(defstate sequencer-panel-visible true)
(defstate mixer-panel-visible true)
;; The arrangement view hides the mixer strip by default (it is most of the
;; screen and the arrangement has its own track headers); this remembers the
;; session-view mixer state so returning restores it.
(defstate mixer-visible-before-arrangement true)
(defstate lower-panel-visible true)
(defstate patch-macros-panel-visible true)
;; The patcher's own bottom-bar flags (docs/patcher-workspace-spec.md §2.1):
;; the transport's mixer / lower toggles drive these while a patcher layout is
;; up, so leaving the patcher restores the sequencer's panels untouched.
(defstate patcher-mixer-visible true)
(defstate patcher-lower-visible true)

; 0=vel 1=dur 2=aux_a 3=transpose 4=pan 5=sync 6=delay
(defstate param-mode 0)

(def page-size 16)

;; Step cursor helpers are used by the FX step buffer root, so define them
;; before loading render roots.
;;
;; PINNED to eseq.vanilla (spec §3 escape hatch). `cursor-step` is the one name
;; in this file that is a *mutable plain def* — precisely hazard (m)'s exposure
;; — and it is spelled flat from outside lisp in two ways that an alias cannot
;; cover: production Rust reads it with
;; `rt.global_value("cursor-step")` (src/ui/state_values/param_fields_and_sync.rs:1299),
;; and a Rust test seeds it with a headerless `(def cursor-step N)`
;; (src/ui/host_commands/step_history.rs:1632) — a re-def that would strand any
;; healed module slot on the old cell. Pinning keeps the single flat slot every
;; one of those spellings already resolves to, so nothing outside changes.
(def eseq.vanilla/cursor-step 0)

;; Owner-side reader for the mutable global above (module spec §10 hazard m).
;; A converted module's bare `cursor-step` interns its own
;; `<module>/cursor-step` slot; the late-binding heal aliases that slot to this
;; cell on first read, but the very next `(set! cursor-step …)` below is a
;; StoreGlobal that replaces the owner's slot and unlinks the alias, freezing
;; the module's view at whatever the value was when it first read.  Reading
;; through a function is immune: function slots are written once, by their
;; `def`, so the heal never gets unlinked.  ui/sequencer.lisp is the caller.
;; NB: every in-file reference to the pinned global must use the
;; `eseq.vanilla/` spelling — a bare `cursor-step` here would intern this
;; module's own `eseq.seq-core-state/cursor-step`, a different slot.
(def cursor-step-value () eseq.vanilla/cursor-step)

(def set-cursor-step-value (step)
  (set! eseq.vanilla/cursor-step step))

;; The step cursor always tracks the current track's pattern length.  The old
;; bus-gate step sequencer (and its `SEQ.bus-num-steps` reactive list) is gone,
;; so a selected bus/group no longer implies a separate step count.
(def cursor-num-steps ()
  (let ((t selection.track))
    (if t t.num-steps 16)))

;; The current track's position (0 while there is none).
(def current-track-index ()
  (let ((t selection.track))
    (if t t.index 0)))

(def current-step ()
  (mod eseq.vanilla/cursor-step (max 1 (cursor-num-steps))))

(def page-count ()
  (max 1 (floor (/ (+ (cursor-num-steps) (- page-size 1)) page-size))))

;; Private: the app-wide sweep found no caller outside this file, and
;; `current-page` is one of the three names hazard (k) calls out by name as
;; collision-famous. `%` keeps it out of the flat keyspace entirely.
(def current-page ()
  (min (floor (/ (current-step) page-size)) (- (page-count) 1)))

(def visible-page ()
  (if (and transport.playing selection.auto-follow (not (seq-has-selection?)))
    (playhead-page)
    (current-page)))

(def playhead-page ()
  (let ((t selection.track))
    (min (if t (max 0 t.playhead-page) 0)
      (- (page-count) 1))))

(def page-offset ()
  (* (visible-page) page-size))

(def cool-off-follow ()
  (seq-pause-auto-follow))

;; ── Selection-visibility projection (eseq-4jv) ──────────────────────────
;; `selected-bus` is the fx-panel owner discriminant, and it used to be read
;; directly from render bodies all over the UI: the group blocks and the
;; mixer bus strips. A single group selection therefore re-rendered every one
;; of those subtrees before the *fx* panel had even started its (legitimate)
;; owner switch. This one effect is now the only selection-visibility reader
;; of the defstate: it projects "does this bus draw selected?" into a
;; view-local `bus-highlight` per bus (eseq-0l17.77; it was a SEQV float
;; field), and the bus strips and group blocks bind its `selected` (a group
;; through its bus), so a selection change repaints only the affected
;; retained widgets: no subtree re-renders. Track rows bind
;; `track.in-selection` (eseq.kinds). The *fx* buffer root is the intended
;; remaining reader (it must restructure); nothing else should read
;; `selected-bus` in render.
(def-kind bus-highlight
  :key (bus)
  :state ((selected false)))

;; The highlight a bus strip binds: `:selected (bus-selected-ref b)`. A bus
;; dropped under a render (its constructor answers nil) draws unselected.
(def bus-selected-ref (b)
  (let ((h (bus-highlight b)))
    (if h #'h.selected false)))

;; A group draws selected while its bus does; a group without a bus never.
(def group-selected-ref (g)
  (let ((b g.bus))
    (if b (bus-selected-ref b) false)))

;; A track draws selected (its mixer strip, its sequencer row, its
;; arrangement lane) only while a track owns the selection: with a bus or
;; group selected (the *fx* panel shows its effects) none does, though the
;; current track is still the one keys act on.
(def-kind track-highlight
  :key (track)
  :state ((selected false)))

(def track-selected-ref (t)
  (let ((h (track-highlight t)))
    (if h #'h.selected false)))

;; A named effect-buffer returning nil is inert (the *plock-sync* precedent):
;; it owns the churn-prone reads so no visible surface has to.
(effect-buffer "*sel-sync*"
  (let ((bus-active (seq-has-selected-bus?)))
    (for-each
      (lambda (b)
        (let ((h (bus-highlight b))
              (lit (and bus-active (= selected-bus b.index))))
          ;; Reading h.selected makes the write rerun this effect once more;
          ;; that rerun finds every field current and writes nothing.
          (when (and h (not (= h.selected lit))) (set! h.selected lit))))
      (buses))
    (for-each
      (lambda (t)
        (let ((h (track-highlight t))
              (lit (and (not bus-active) t.in-selection)))
          (when (and h (not (= h.selected lit))) (set! h.selected lit))))
      (tracks))
    nil))

;; Mixer sizing knob (content-tiers spec: customize tier). Every strip in
;; *mixer* — track, grouped track, collapsed track, bus, group bus — and the
;; *mixer* tile itself derive their heights from this one number, so a
;; package that replaces the clip area (e.g. an Ableton-style clip list)
;; grows the whole mixer with `(setopt eseq.seq-core-state/mixer-clip-area-height 9)`.
;; It lives here rather than in eseq.mixer because eseq.seq-layout must read
;; it too and neither module imports the other.
(defcustom mixer-clip-area-height 4.0
  :type :number :min 2 :max 12 :step 0.5
  :doc "Height (cells) of the clip area at the top of each mixer track strip; strips and the mixer panel grow with it.")

;; Read by the arrangement and by the View menu, which loads before it.
(defcustom arrangement-bright-clips false
  :type :bool
  :doc "Draw arrangement clips in their full track color with dark names and notes, instead of a deep tint with bright ones.")

;; Compact mode: hide the clip launch grid entirely. Strips lose the whole
;; clip area and the *mixer* tile shrinks with them.
(defcustom mixer-show-clip-grid true
  :type :bool
  :doc "Show the pattern clip launch grid at the top of each mixer track strip; off gives a compact mixer.")

;; The clip area the strips actually reserve: the knob's height, or nothing
;; in compact mode. eseq.mixer and eseq.seq-layout both read this one.
;; The clip area height the open project set by dragging the mixer strips'
;; sends divider (nil: it set none, the knob above holds). The project keeps
;; it (eseq.views saves it with the project).
(defstate mixer-project-clip-area-height nil)

;; What the open project's *mixer* shows above its strips' controls, from its
;; right-click menu (eseq.views saves both with the project). Clips: nil
;; means the project set nothing and the knob above holds. Devices: each
;; strip's device chain (under the clips, with both).
(defstate mixer-project-show-clips nil)
(defstate mixer-project-show-devices false)

;; With clips and devices both shown, the devices' share of each strip
;; (cells) under the clips; dragging the line between them sets the
;; project's own (nil: it set none, the knob holds).
(defcustom mixer-devices-height 5.6
  :type :number :min 1.4 :max 40 :step 0.1
  :doc "Height (cells) of the device list under the clips in the mixer when both are shown.")

(defstate mixer-project-devices-height nil)

(def effective-devices-height ()
  (or mixer-project-devices-height mixer-devices-height))

(def mixer-clips-shown? ()
  (if (= mixer-project-show-clips nil) mixer-show-clip-grid mixer-project-show-clips))

;; Preferred height (cells) of the mixer's bottom meter/controls section below
;; the internal clips+sends / meter separator. Dragging the internal separator
;; updates `mixer-project-meter-height` without ever resizing the outer *mixer*
;; tile.
(defcustom mixer-meter-section-height 5.4
  :type :number :min 2.2 :max 24 :step 0.2
  :doc "Preferred height (cells) of the mixer strip meter section below the clips/sends separator.")

(defstate mixer-project-meter-height nil)

(def effective-meter-section-height ()
  (or mixer-project-meter-height mixer-meter-section-height))

;; Minimum height (cells) of the *mixer* tile itself: enough to show two full
;; clip rows, the clip-stop bar, and the track badge when clips are shown
;; (including tile/frame border + padding; 3.2 in compact mode without clips).
(def mixer-min-height 5.1)

(def effective-mixer-min-height ()
  (if (mixer-clips-shown?) mixer-min-height 3.2))

(def effective-clip-area-height ()
  (if (mixer-clips-shown?)
    (or mixer-project-clip-area-height mixer-clip-area-height)
    0))

;; The clip-stop bar under the clip area (one clip-grid row, the Ableton
;; clip-stop row): shown with the grid, nothing in compact mode.
(def effective-clip-stop-row-height ()
  (if (mixer-clips-shown?) 1.0 0))

;; Read by the host's file watcher each frame (eseq-aj2t). Changes made
;; while it is off are not replayed: switching it back on rescans
;; instruments and effects; package and init.lisp edits load on their next
;; save or at the next launch.
(defcustom reload-lisp-on-change true
  :type :bool
  :doc "Reload instruments, effects, packages and init.lisp automatically when their files change on disk. Turn off to freeze your setup, for example during a live set.")

;; Rounded-corner scale for the sequencer and mixer chrome: 1 is the stock
;; look, 0 squares every corner. `radius` is the multiplier every
;; `:corner-radius` / `:border-radius` literal in those views goes through.
(defcustom corner-radius-scale 1.5
  :type :number :min 0 :max 2 :step 0.05
  :doc "Rounded-corner amount for the sequencer and mixer chrome: 0 is square, larger rounds more.")

(def radius (r)
  (* r corner-radius-scale))

;; The *mixer* tile height eseq.seq-layout pins: a 13.8-cell strip plus the
;; buffer's own padding/border was 14.5 with the stock 4.0 clip area.
(def mixer-panel-height ()
  (+ 10.5 (effective-clip-area-height) (effective-clip-stop-row-height)))
