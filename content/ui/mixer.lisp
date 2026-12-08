;; ui/mixer.lisp — Horizontal DAW-style mixer.
;; Renders to *mixer* buffer. Loaded by ui/main.lisp.
;;
;; Host state comes from eseq.kinds (docs/kind-bindings-spec.md): tracks,
;; buses, groups, sends, mod routes, pattern cells and rack clips are
;; instances. A field read by value (`t.name`) re-renders its subtree; a `#'`
;; binding (`#'t.volume` on a fader, `#'t.peak-l` on a meter, `#'t.soloed` on
;; a button) only repaints. Meters, faders, knobs, mute/solo/arm and the
;; selection highlights are all bindings, so playback and mixing never
;; re-render a strip. The menu, the renames, the selection anchor and a mod
;; cable being drawn are this view's own state: `:key ()` singletons below.
;;
;; A binding cannot be negated, so the strips light while a track is heard:
;; `:muted #'t.audible` selects the plain look, and the props without the
;; `muted-` prefix carry the silenced (muted or soloed away) look.

(module eseq.mixer)
;; Compile-time edge (spec §4): the shared defstate keyspace + compat
;; aliases must exist before this unit's readers compile.
(import eseq.seq-core-state)
(import eseq.materials)

;; Names other code calls by spelling: `seq-ctrl-g` is the global Ctrl+G /
;; Cmd+G dispatcher and `seq-duplicate` the mixer's Cmd+D one
;; src/ui/input.rs evals by name.

(import eseq.track-collapse)
(import eseq.drum-rack-v2)
(import eseq.bank-power :refer (bank-power-toggle))
;; Read-only: the step-tab registry names the `(load …)` a script came from.
(import eseq.seq-step-tabs)
(import eseq.effects.drag-drop :as effect-dd)
(import eseq.effects.param-controls :as pc)
(import eseq.gestures :refer (drag-gesture))
;; Shared scene-bank view state: the clip grid below shows only the bank the
;; transport strip is viewing (scene-banks spec 10.1).
(import eseq.scene-banks :refer (scene-viewed-bank scene-viewed-bank-id scene-viewed-bank-label clip-in-viewed-bank?
                                 bank-tracks))
(import eseq.view-kit :refer (open-menu! menu-of nothing listed? index-of prop-if bare-text palette-color-names
                              rgb-part color-rgba track-color-part find))
(import eseq.kinds :refer (track tracks buses groups routes graphs selection master project song
                           delete-rack-clip!
                           mod-in-level mod-out-signal launch-cell! stop-track-cell! launch-rack-clip! silence-rack! save-rack-clip-as!
                           convert-rack-to-clips!))

(export render-order
        render-item
        group-container
        bus-strip
        select-group
        display-buses
        group-bus?
        main-bus
        select-track
        select-track-delete-target
        drop-sample-on-track
        drop-sample-new-track
        drop-on-track
        drop-effect-on-bus
        launch-track-pattern
        select-prev-channel
        select-next-channel
        delete-selected-track
        handle-key
        drop-on-group-header
        patch-mixer-strip
        seq-ctrl-g
        seq-duplicate
        clip-area-height
        meter-section-height
        strip-height
        grouped-strip-height
        collapsed-strip-height
        bus-strip-height
        group-bus-strip-height
        drop-zone-height
        clip-growth-spacer
        viewed-bank-track-pattern-cells
        track-pattern-grid
        mixer-body
        track-meter-control
        bus-meter-control
        bus-output-dropdown
        bus-output-picker
        track-output-picker
        select-bus
        activate-track-control
        clear-delete-target
        track-context-menu
        clip-pad-context-menu
        clip-pad-menu
        audio-clip-context-menu
        audio-clip-menu
        audio-clip-menu-action
        audio-slot-rows
        copy-audio-clip
        paste-audio-clip
        duplicate-audio-clip
        delete-audio-clip
        bake-audio-clip
        bake-audio-clip-dry
        resample-pick
        start-group-resample-pick!
        cancel-group-resample-pick!
        pick-group-resample-slot!
        open-audio-clip-menu
        rename-audio-clip
        clip-pad-menu-action
        delete-track-pattern-cell
        bus-meter
        track-meter
        mod-port-row
        bus-mod-port-row
        strip-menu
        strip-rename
        mod-patch
        kit-power-action
        parked-kit-strip)

;; Strip heights derive from the shared clip-area knob
;; (eseq.seq-core-state/mixer-clip-area-height) so a package can grow the
;; whole mixer by one `setopt`. Each is a function, so a package can also
;; `override` one strip kind independently. The constants are the stock
;; 13.8-cell strip minus its 4.0-cell clip area, and the historical offsets
;; of the other strip kinds from it.
;; While the strips' internal divider is dragged, the meter-section height it
;; previews (see `strip-resize-divider`), else the effective project/custom knob.
(def-kind clip-area-view
  :key ()
  :state ((drag :number :default nil)))

(def-kind meter-section-view
  :key ()
  :state ((drag :number :default nil)))

(def clip-area-height ()
  (or clip-area-view.drag (eseq.seq-core-state/effective-clip-area-height)))

(def meter-section-height ()
  (or meter-section-view.drag (eseq.seq-core-state/effective-meter-section-height)))

;; The clip-stop bar under the clip area; 0 in compact mode.
(def clip-stop-row-height ()
  (eseq.seq-core-state/effective-clip-stop-row-height))

;; Compact mode (eseq.seq-core-state/mixer-show-clip-grid off): no clip grid,
;; and the bus/group strips drop the spacers that kept them level with the
;; taller track strips.
(def compact? ()
  (not eseq.seq-core-state/mixer-show-clip-grid))

;; Strip widths (cells), customize-tier knobs.
(defcustom track-strip-width 12.9
  :type :number :min 11 :max 24 :step 0.1
  :doc "Width (cells) of a track strip in the mixer.")

(defcustom bus-strip-width 10.3
  :type :number :min 9 :max 20 :step 0.1
  :doc "Width (cells) of a bus strip in the mixer.")

;; How far the mixer's modulation cables sag, as a multiple of the stock
;; hang (1) the lane patchbay keeps: dense projects let them drop below the
;; name labels so those stay readable and clickable. The standalone patch
;; editor has its own cables and ignores it.
(defcustom mixer-cable-hang 2.5
  :type :number :min 1 :max 6 :step 0.1
  :doc "How low the mixer's modulation cables hang (1 = stock; higher clears the track names).")

;; The mixer's unselected modulation cables' opacity (1 = solid): dense
;; projects let the strips show through. A selected cable stays solid.
(defcustom mixer-cable-opacity 0.7
  :type :number :min 0.1 :max 1 :step 0.05
  :doc "Opacity of the mixer's modulation cables (1 = solid); the selected cable stays solid.")

(def strip-height ()
  (+ 9.8 (clip-area-height) (clip-stop-row-height)))

;; Grouped strips drop the output dropdown, so they are shorter.
(def grouped-strip-height ()
  (- (strip-height) 1.3))

(def collapsed-strip-height ()
  (- (strip-height) 1.65))

(def bus-strip-height ()
  (strip-height))

(def group-bus-strip-height ()
  (- (strip-height) 0.05))

(def drop-zone-height ()
  (strip-height))

;; Bus and group strips have no clip area, so they absorb the clip-area
;; growth past the stock 4.0 cells, and the clip-stop bar, with a spacer
;; above their meter row; that keeps their meters, buttons and labels level
;; with the track strips'. `gap` is the caller's v-stack gap, which the
;; spacer's own slot adds. Compact mode has neither, so inserts nothing.
(def clip-growth-spacer (&key (gap 0.25))
  (let ((extra (- (+ (clip-area-height) (clip-stop-row-height)) 4.0 gap)))
    (if (> extra 0)
      (box :width :fill :height extra :bg :transparent)
      nil)))

;; ── A mixer panel's own style ──
;; The factory *mixer* draws its strips at the fixed heights above. A mixer
;; panel of its own (the `mixer` kind, alez.mixer) passes the strip functions
;; a style `mx` instead, a dict:
;;   :clips    whether each strip shows its clip pads
;;   :devices  whether it shows its device chain (under the clips, with both)
;;   :pop-device  called with a device double-clicked in that chain
;; A styled strip fills the height it is given: it is the compact strip (no
;; clip grid, its fixed spacers) with one slot that takes whatever height is
;; left, where the clip grid would be. Every strip kind has that slot in the
;; same place, so meters, buttons and labels stay level at any height. The
;; slot holds the strip's clip pads or its devices. nil is the factory look.
(def compact-in? (mx) (if mx true (compact?)))

(def strip-height-in (mx stock) :fill)

;; The slot of a styled strip that takes a share of the height left over
;; when clips or devices are shown. :shrink is what makes a v-stack take its
;; overflow out of it: content that fills measures as tall as the whole strip,
;; and the fixed controls and meter under it must keep their room.
(def fill-slot (&rest body)
  (apply box (append (list :width :fill :flex 1.3 :shrink 1 :bg :transparent) body)))

(def mx-clips? (mx) (if (and mx (get mx :clips)) true false))
(def mx-devices? (mx) (if (and mx (get mx :devices)) true false))
(def mx-has-slot? (mx) (or (mx-clips? mx) (mx-devices? mx)))

;; ── View state ──

;; The strip context menu: where it opened and its target, a track or a
;; group (the other one nil).
(def-kind strip-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (track track :default nil)
          (group group :default nil)))

;; The inline rename in progress: the track or group being renamed (nil when
;; none is) and the draft.
(def-kind strip-rename
  :key ()
  :state ((track track :default nil)
          (group group :default nil)
          (draft "")))

;; The stable end of a Finder-style range selection (shift-click). Cmd-click
;; leaves it alone; a plain selection starts a new range.
(def-kind strip-select
  :key ()
  :state ((anchor track :default nil)))

;; A mod cable being drawn: the track whose OUT port was pressed (and which
;; of its outputs, from 0), nil when none is.
(def-kind mod-patch
  :key ()
  :state ((source track :default nil)
          (output 0)))

;; Data, rather than menu-specific control flow, is the extension seam for
;; Duplicate/Delete/Group/color actions added later.
(def track-menu-actions
  (list (dict :id :rename :label "Rename" :icon :pencil)
        (dict :id :duplicate :label "Duplicate" :icon :clips)))

;; A "Color" submenu: one row per palette color, its swatch drawn in the
;; color and the target's `current` color checked.
(def color-menu-action (current)
  (let ((palette (seq-track-palette)))
    (dict :id :color-menu :label "Color" :icon :swatch :icon-color current
          :children
          (map (lambda (i)
                 (let ((c (nth palette i)))
                   (dict :id :set-color :key (str "-" i) :color i
                         :label (nth palette-color-names i)
                         :icon :swatch :icon-color c
                         :checked (= c current))))
               (range 0 (len palette))))))

;; "Save to Collection…" in two steps of the command palette: pick a color,
;; then name it. Saving puts the target as it stands (a track as a Sound, a
;; drum rack as a kit) into that color's collection of the browser; an empty
;; name field saves it under its own name.
(def collect-menu-action
  (dict :id :collect :label "Save to Collection…" :icon :save))

(def save-to-collection (t g name color)
  (if g
    (host-command "save-rack-as-kit"
      (dict :group-id g.gid :name name :scenes (list) :overwrite false :color color))
    (host-command "save-track-to-collection"
      (dict :track t.index :name name :color color))))

(def collection-name-prompt (t g color)
  (let ((own (if g g.name t.name)))
    (palette-prompt (str "Save to " (nth palette-color-names color))
      :placeholder own
      :submit-label "Save"
      :on-submit (lambda (text) (save-to-collection t g (if (= text "") own text) color)))))

(def save-to-collection-prompt (t g)
  (palette-prompt "Save to Collection"
    :placeholder "Choose a color"
    :choices (let ((palette (seq-track-palette)))
               (map (lambda (i) (dict :label (nth palette-color-names i) :value i
                                      :swatch (nth palette i)))
                    (range 0 (len palette-color-names))))
    :on-submit (lambda (text color) (collection-name-prompt t g color))))

(def group-menu-actions
  (list
    (dict :id :rename :label "Rename" :icon :pencil)
    (dict :id :convert-drum-rack :label "Convert to Drum Rack" :icon :sampler)
    (dict :id :ungroup :label "Ungroup" :icon :ungroup)))

;; A rack's menu also offers the sequencers it could own: every kind
;; instance, whatever its kind (graph, generator, ...), plus LEGACY plain
;; graph scripts, which are not instances. One that merely routes to tracks
;; inside the rack is still project-owned; "Attach … to rack" hands it to the
;; rack (routes become rack members, and the pair travels together into
;; kits), and "Detach …" gives it back (docs/rack-clips-and-break-kits-spec.md
;; §5.1, docs/instance-kinds-spec.md §5). An instance shows its label; a
;; legacy script its published name.
(def sequencer-owner-action (id name label owned)
  (if owned
    (dict :id :detach-sequencer
          :key (str "detach-" id)
          :sequencer-id id
          :sequencer-name name
          :label (str "Detach " label)
          :icon :unlink)
    (dict :id :move-sequencer-into-rack
          :key (str "attach-" id)
          :sequencer-id id
          :sequencer-name name
          :label (str "Attach " label " to rack")
          :icon :link)))

(def rack-group-menu-actions (g)
  (append
    (append
      (list
        (dict :id :rename :label "Rename" :icon :pencil))
      ;; Rack clips (docs/rack-clips-and-break-kits-spec.md §6.3). A LEGACY
      ;; rack (no bank) is offered the one-shot conversion; a rack that already
      ;; has clips saves a new one here and deletes from the row's [-] button.
      (if (has-clips? g)
        (list (dict :id :save-rack-clip :label "Save clip as..." :icon :save))
        (list (dict :id :convert-to-clips :label "Convert to clips" :icon :clips))))
    (append
      ;; Only what the project already has: a new module is made from the
      ;; views strip's + (or the Packages tab) and attached here.
      (append
        (map
          (lambda (inst)
            (let ((id (get inst :id))
                  (rack (get inst :owner-rack)))
              (sequencer-owner-action id (get inst :label) (get inst :label) (= rack g.gid))))
          (filter
            (lambda (inst)
              (let ((rack (get inst :owner-rack)))
                (or (= rack nil) (= rack g.gid))))
            project.instances))
        (map
          (lambda (gr) (sequencer-owner-action gr.gid gr.name gr.name (= gr.owner g)))
          (filter
            (lambda (gr)
              (and (not (instance-ref gr.gid)) (or (= gr.owner nil) (= gr.owner g))))
            (graphs)))))
    (list
      ;; Break kits (docs/rack-clips-and-break-kits-spec.md 7.2): the kit save
      ;; panel, which carries a scene checklist for the clip bank.
      (dict :id :export-kit :label "Export as kit..." :icon :export)
      ;; Kits on/off per bank (docs/rig-spec.md §6): the viewed bank's.
      (kit-power-action g)
      (dict :id :ungroup :label "Ungroup" :icon :ungroup))))

;; "Turn kit off in bank C" while it plays in any scene of the viewed bank
;; (a mixed bank too), "Turn kit on in bank C" while every scene has it off.
(def kit-power-action (g)
  (let ((off (eseq.drum-rack-v2/kit-off-in-viewed-bank? g))
        (bank (scene-viewed-bank-label)))
    (dict :id (if off :kit-on :kit-off)
          :label (str "Turn kit " (if off "on" "off") " in bank " bank)
          :icon :dial)))

;; The path a project-owned script was loaded from, per the step-tab registry;
;; "" when unknown (the moved instance then does not come back by itself on
;; project open). The host turns it into `(import …)` for package modules or
;; `(load …)` for plain files.
(def sequencer-source-path (name)
  (let ((hits (filter
                (lambda (tab)
                  (= (eseq.seq-step-tabs/seq-step-tab-sequencer-name tab) name))
                eseq.seq-step-tabs/seq-registered-step-tabs)))
    (if (> (len hits) 0)
      (eseq.seq-step-tabs/seq-step-tab-source-path (nth hits 0))
      "")))

;; ── Colors ──

(def track-rgba (t muted alpha)
  (rgba (track-color-part t 0 muted) (track-color-part t 1 muted) (track-color-part t 2 muted)
        alpha))

(def arm-color (rgba 0.95 0.20 0.18 1.0))

;; ── Selection ──

(def clear-delete-target ()
  (seq-clear-delete-target))

(def reveal-track (t)
  (host-command "reveal-sequencer-track" (dict :track t.index)))

(def select-track (t)
  (set! strip-select.anchor t)
  (set! eseq.seq-core-state/selected-bus -1)
  (clear-delete-target)
  (set! selection.track t)
  (reveal-track t))

;; The label's plain click also arms the track as the delete target (alone).
(def select-track-delete-target (t)
  (select-track t)
  (seq-set-delete-target :mixer-track (dict :track t.index)))

(def activate-track-control ()
  (set! eseq.seq-core-state/selected-bus -1)
  (clear-delete-target))

;; The platform selection gesture toggles membership: Command-click on macOS,
;; Alt-click on Linux. Rust supplies the semantic field so this behavior does
;; not depend on window-manager ownership of Super.
(def multi-select-click? (event)
  event.additive-selection)

(def toggle-track-select (t)
  (set! eseq.seq-core-state/selected-bus -1)
  (seq-toggle-track-selected t.index)
  (reveal-track t))

;; Track indices from `anchor` to `target` (tracks) in the mixer's visible
;; order.
(def visual-track-range (anchor target)
  (map (lambda (t) t.index)
    (eseq.seq-core-state/track-range-in-order
      (eseq.drum-rack-v2/mixer-visible-track-order) anchor target)))

;; A held anchor whose track is gone falls back to the current track.
(def range-track-select (t)
  (let ((held strip-select.anchor)
        (anchor (if (listed? held (tracks)) held (or selection.track t))))
    (set! strip-select.anchor anchor)
    (set! eseq.seq-core-state/selected-bus -1)
    (seq-select-tracks (visual-track-range anchor t) t.index)
    (reveal-track t)))

;; Shift-click = replace with the anchored range; cmd-click = toggle
;; membership without moving the range anchor; a plain click calls `plain`
;; on t (`select-track` on a strip; on its label `select-track-delete-target`,
;; which also arms the delete target that shift- and cmd-clicks clear).
(def track-click (event t plain)
  (if event.shift
    (range-track-select t)
    (if (multi-select-click? event)
      (toggle-track-select t)
      (plain t))))

(def select-bus (b)
  (seq-clear-selection)
  (seq-clear-delete-target)
  (set! eseq.seq-core-state/selected-bus b.index))

;; ── Drops ──
;; Drop events carry the host's drop meta: a track or bus by index, the
;; address the add/drop host commands take.

(def drop-sample-on-track (event)
  (clear-delete-target)
  (let ((t (track event.target.track)))
    (if event.payload.path
      ;; An audio track takes the sample as a region at the arrangement
      ;; cursor (docs/audio-tracks-spec.md §7.1); other tracks load it.
      (if (and t (= t.instrument-type "audio"))
        (host-command "audio-regions-drop" (dict :track t.index :path event.payload.path))
        (eseq.browser/drop-sample-on-track event))
      (status "Drop a sample file, not a folder"))))

(def drop-sample-new-track (event)
  (if (= event.drag-type "track-badge")
    (drop-track-out-of-group event)
    (let ((payload event.payload)
          (path payload.path))
      (clear-delete-target)
      (match event.drag-type
        "kit" (eseq.drum-rack-v2/drop-kit-new-rack event)
        "sound"
        (if path
          (host-command "add-track-from-sound" (dict :path path))
          (status "Drop a Sound item, not a folder"))
        "instrument" (eseq.browser/drop-instrument-new-track payload)
        "instrument-preset" (eseq.browser/drop-preset-new-track payload nil)
        _
        (if path
          (host-command "add-track-sample" (dict :path path :preserve-browser-context true))
          (status "Drop a sample file, not a folder"))))))

;; Drag a track badge onto a group container -> add it to that group (first
;; when it is already a member); a group dropped there moves its block to
;; that group's place (eseq-ssd6).
;; A kit dropped on a drum rack's container replaces that rack's kit.
(def drop-track-into-group (event g)
  (clear-delete-target)
  (if (and (= event.drag-type "effect-instance") g.bus)
    (do
      (select-group g)
      (effect-dd/drop-existing-effect event.payload
        (dict :chain "append" :track -1 :bus g.bus.index :slot -1)))
    (if (eseq.drum-rack-v2/kit-drop? event)
      (eseq.drum-rack-v2/drop-kit-on-rack event g)
      (eseq.drum-rack-v2/drop-reorder-on-group event g))))

;; Drag a track badge onto the "Drop samples here" zone -> remove it from its group.
(def drop-track-out-of-group (event)
  (let ((trk event.payload.track))
    (clear-delete-target)
    (if (>= trk 0)
      (host-command "remove-track-from-group" (dict :track trk))
      false)))

(def drop-effect-on-track (event)
  (let ((kind event.payload.kind)
        (name event.payload.name)
        (i event.target.track)
        (t (track i)))
    (when t (select-track t))
    (match kind
      "builtin-audio-effect" (host-command "add-builtin-effect-to-track" (dict :track i :name name))
      "custom-audio-effect" (host-command "add-effect-to-track" (dict :track i :name name))
      "midi-effect" (host-command "add-midi-fx-to-track" (dict :track i :name name))
      _ (status "Drop an audio or MIDI effect"))))

(def drop-on-track (event)
  (if (eseq.drum-rack-v2/reorder-drop? event)
    (do
      (clear-delete-target)
      (eseq.drum-rack-v2/drop-reorder-on-track event (track event.target.track)))
    (drop-resource-on-track event)))

;; A kit cannot replace a track: dropped on one, it adds a new drum rack.
(def drop-resource-on-track (event)
  (match event.drag-type
    "kit" (eseq.drum-rack-v2/drop-kit-new-rack event)
    "sound" (eseq.browser/drop-sound-on-track event)
    "instrument" (eseq.browser/drop-sound-on-track event)
    "instrument-preset" (eseq.browser/drop-sound-on-track event)
    "sample" (drop-sample-on-track event)
    "effect-instance"
    (effect-dd/drop-existing-effect event.payload
      (dict :chain "append" :track event.target.track :bus -1 :slot -1))
    "audio-effect" (drop-effect-on-track event)
    "midi-effect" (drop-effect-on-track event)
    _ (status "Unsupported drop")))

(def track-drop-types (t)
  (cond
    ;; An audio track's strip takes no sample: its clip slots do (as in
    ;; Ableton, a sample dropped on the strip is refused until it is over a
    ;; slot), and the arrangement's lanes take one as a region.
    ((= t.instrument-type "audio")
     (list "audio-effect" "midi-effect" "effect-instance"))
    (else (track-drop-types-of t))))

(def track-drop-types-of (t)
  (if (eseq.track-collapse/replaceable-type? t.instrument-type)
    (list "sample" "instrument" "instrument-preset" "sound" "audio-effect" "midi-effect"
      "effect-instance")
    (list "sample" "audio-effect" "midi-effect" "effect-instance")))

(def drop-effect-on-bus (event)
  (let ((i event.target.bus)
        (b (nth (buses) i)))
    (when b (select-bus b))
    (if (= event.drag-type "effect-instance")
      (effect-dd/drop-existing-effect event.payload
        (dict :chain "append" :track -1 :bus i :slot -1))
      (let ((kind event.payload.kind)
            (name event.payload.name))
        (match kind
          "builtin-audio-effect" (host-command "add-builtin-bus-effect" (dict :bus i :name name))
          "custom-audio-effect" (host-command "add-bus-effect" (dict :bus i :name name))
          _ (status "Drop an audio effect on a bus"))))))

;; ── Mod routes ──
;; Port props speak the host's patch-cable addresses: track positions, bus
;; ids and inputs 0-3 (route.input is 1-4). A cable's source end is a
;; `source key`, track * 4 + output (outputs from 0; route.output is 1-4),
;; so each of a track's mod outputs is its own cable end.

(def track-mod-output? (t)
  (or (= t.instrument-type "modulator") t.mod-output))

(def source-key (track-index output) (+ (* track-index 4) output))
(def key-track (key) (floor (/ key 4)))
(def key-output (key) (- key (* (key-track key) 4)))
;; An unset output (0) is the first.
(def route-source-key (r) (source-key r.source.index (max 0 (- r.output 1))))

;; Output ports the strip shows (one inactive port when it has none), and
;; the inputs left beside them. A Modulator has no voice modulators to feed,
;; but its inputs still take trigger/velocity/duration/note roles.
(def mod-out-count (t) (max 1 (or t.mod-outputs 0)))
(def mod-in-count (t) (if t.module 4 (min 4 (- 5 (mod-out-count t)))))

(def route-into? (r dest input)
  (and (= r.input (+ input 1))
       (if r.dest (= r.dest dest) (= r.dest-bus dest))))

;; Source keys of the routes into `dest` (a track or a bus) at `input`; only
;; the selected ones with `selected`.
(def route-sources (dest input selected)
  (map route-source-key
    (filter (lambda (r) (and (route-into? r dest input) (or (not selected) r.selected)))
      (routes))))

;; The route from source key `key` into a track position / bus id, if any.
(def route-at (key dest-kind dest input)
  (first
    (filter
      (lambda (r)
        (and (= (route-source-key r) key)
             (= r.input (+ input 1))
             (if (= dest-kind "bus")
               (and r.dest-bus (= r.dest-bus.bid dest))
               (and r.dest (= r.dest.index dest)))))
      (routes))))

;; Only a connected OUT port lights with its signal.
(def mod-out-connected? (t output)
  (> (len (filter (lambda (r) (and (= r.source t) (= (max 1 r.output) (+ output 1)))) (routes))) 0))

(def mod-out-port-level (t output)
  (if (mod-out-connected? t output) (mod-out-signal t (+ output 1)) 0))

;; "out" for a single output, "out 2" (and its declared name) for the rest.
(def mod-out-label (t output)
  (let ((name (nth (or t.mod-output-names '()) output)))
    (str (if (> (mod-out-count t) 1) (str "out " (+ output 1)) "out")
         (if (and name (not (= name ""))) (str " (" name ")") ""))))

(def select-mod-route (key dest-kind dest input)
  (let ((r (route-at key dest-kind dest input)))
    (when r
      (set! r.selected true)
      (status (if (= dest-kind "bus")
        (str "Selected mod route: track " (+ (key-track key) 1) " " (mod-out-label r.source (key-output key)) " -> group Ext" (+ input 1))
        (str "Selected mod route: track " (+ (key-track key) 1) " " (mod-out-label r.source (key-output key)) " -> track " (+ dest 1) " Ext" (+ input 1)))))))

(def mod-out-click (t output)
  (clear-delete-target)
  (if (track-mod-output? t)
    (do
      (set! mod-patch.source t)
      (set! mod-patch.output output)
      (status (str "Mod " (mod-out-label t output) ": track " (eseq.kinds/track-number t))))
    (status "This track has no mod output")))

(def cancel-mod-draw ()
  (set! mod-patch.source nil)
  true)

(def connect-mod-route (key dest-kind dest input)
  (clear-delete-target)
  (if (and (= dest-kind "track") (= (key-track key) dest))
    (status "Mod self-routes are not allowed")
    (if (route-at key dest-kind dest input)
      (status "Mod route already connected")
      (host-command "set-mod-route"
        (dict :source (key-track key) :output (key-output key)
              :dest-kind dest-kind :dest dest :input input)))))

;; Release over an input port while a cable is drawn.
(def mod-in-click (dest-kind dest input)
  (let ((source mod-patch.source))
    (if (and source (listed? source (tracks)))
      (do
        (connect-mod-route (source-key source.index mod-patch.output) dest-kind dest input)
        (set! mod-patch.source nil))
      false)))

(defwidget mixer-v2-mod-port
  :width 1.55 :height 1.55
  :paint-margin 0.12
  :state (active pending output selected level)
  :shader
  ;; `level` is the live mod signal at this port (0..1, bound to the port's
  ;; kind field at meter rate). It lights the port like a VCV Rack jack LED:
  ;; the dark centre fills with the ring colour and the ring itself
  ;; brightens a little.
  (let ((outer (if active
          (if selected
            :mod-port-selected
            (if output
              (if pending :mod-port-pending :mod-port-output)
              :mod-port-input))
          :mod-port-inactive))
      (inner (if active
          (if output :mod-port-output-inner :mod-port-input-inner)
          :mod-port-inactive-inner))
      (glow (* 0.9 (clamp level 0.0 1.0)))
      (ring-lift (* 0.3 glow)))
    (sdf/layer
      (sdf/fill (sdf/circle 0.82)
        (material :color (+ (* outer (rgba (- 1.0 ring-lift) (- 1.0 ring-lift) (- 1.0 ring-lift) 1.0))
                            (rgba ring-lift ring-lift ring-lift 0.0))))
      (sdf/fill (sdf/circle 0.43)
        (material :color (+ (* inner (rgba (- 1.0 glow) (- 1.0 glow) (- 1.0 glow) 1.0))
                            (* outer (rgba glow glow glow 0.0))))))))

;; ── Clip grid ──

;; Launch cell c on its track, with the transport's launch quantization:
;; the host assigns the cell now and defers the audible launch to the
;; boundary. The cell becomes the delete target at once, so BS or clone
;; right after the click act on it.
(def launch-track-pattern (c)
  (activate-track-control)
  (set! selection.track c.track)
  (let ((t c.track))
    (if (and t (= t.instrument-type "audio"))
      (launch-audio-clip! t c)
      (launch-cell! c)))
  (set! c.selected true))

;; Audio clip cell c of track t launches where it sits: unlike a pattern it
;; never moves into the current scene's row (`launch-cell!` would put it
;; there). A stopped transport starts with it and the clip opens in the Clip
;; View, as clicking a clip's launch button does in Ableton
;; (docs/audio-session-clips-spec.md §7.1).
(def launch-audio-clip! (t c)
  (let ((tr eseq.kinds/transport))
    (let ((q tr.launch-quantize))
      (host-command "launch-track-pattern"
        (dict :track t.index :pattern-id c.pid :quantize (if (or (= q nil) (= q "")) "1/16" q))))
    (unless tr.playing (set! tr.playing true))
    ;; Selected, not opened: a launch keeps the FX panel up.
    (eseq.audio-clip/show-clip! c false)))

;; Cells of `t` in the viewed scene bank (spec 10.1). A bank holds at most
;; 24 scenes, so at most 24 referenced clips per track — the grid's 6x4
;; capacity — plus any orphan clips no scene references yet.
(def viewed-bank-track-pattern-cells (t)
  (let ((viewed (scene-viewed-bank)))
    (filter (lambda (c) (clip-in-viewed-bank? c viewed)) t.cells)))

;; Clip launch cells scale with the strip width: the 6x4 grid was sized for
;; the stock 12.9-cell strip (six 2.0-cell columns), so a narrower strip
;; shrinks the cells instead of spilling them past the strip's edge.
(def clip-cell-scale ()
  (/ track-strip-width 12.9))

;; Character budget for a name that fit `base` characters at the stock strip
;; width; narrower strips truncate harder, wider ones show more.
(def name-chars (base)
  (max 3 (floor (* base (clip-cell-scale)))))

;; Its own subtree: a launch, a clone or a bank switch re-renders the grid
;; alone. The clip-stop bar under it is a subtree of its own too.
(def track-pattern-grid (t)
  (v-stack :gap 0 :width :fill
    (subtree :key (str "mixer-v2-track-pattern-grid-" t.index)
      (track-pattern-cell-grid t))
    (subtree :key (str "mixer-v2-track-clip-stop-" t.index)
      (track-clip-stop-bar t))))

;; ── A panel strip's filling slot ──
;; See "A mixer panel's own style". With :clips, the same pad grid the
;; factory strip has, as tall as the slot, over the clip-stop bar; with
;; neither, empty. With :devices: the channel's chain, a pill
;; each, the instrument first. A click selects
;; the channel and turns the device panel to that device.
(def device-row-chars 13)
(def device-row-height 1.08)

;; A device's slot, after a channel strip's inserts: a low rounded tile in
;; the theme's :button-primary-bg, a touch lighter at the top; kind 3
;; (bypassed) is :button-secondary-bg. Instruments and effects look alike:
;; the instrument is told apart by its own slot above the effects.
(defwidget device-pill-bg
  :width 1 :height 1
  :state (kind)
  :paint-margin 0.08
  :shader
  (let ((__base (if (= kind 3) :button-secondary-bg :button-primary-bg))
        (__deep (mix __base (rgba 0.0 0.0 0.0 1.0) (if (= kind 3) 0.10 0.30)))
        (__lit (mix __base (rgba 0.0 0.0 0.0 1.0) (if (= kind 3) 0.0 0.16)))
        (__up (- 1.0 (/ (+ y height) (* 2.0 height)))))
    (sdf/paint (sdf/rounded-rect width height 0.38) (mix __deep __lit __up))))

(def device-pill-kind (d)
  (if (not d.enabled) 3 (if (= d.role "instrument") 1 2)))

(def device-pill (key d on-open on-pop &optional (drag-payload nil))
  (let ((base (list
                :key (str key "-dev-" d.did)
                :debug-name "mixer-device-row"
                :width :fill :height device-row-height :padding 0.07
                :on-click (lambda (event) (on-open d))
                :on-double-click (lambda (event) (when on-pop (on-pop d)))))
        (drag (if drag-payload
                (list :drag-type "effect-instance" :drag-payload drag-payload)
                (list)))
        (child (box :width :fill :height (- device-row-height 0.14)
                 :background "device-pill-bg" :kind (device-pill-kind d)
                 (apply label (substring (if (= d.role "instrument") d.name d.display-name) 0 (name-chars device-row-chars))
                   :key (str key "-dev-label-" d.did)
                   :width :fill :font-size 9 :h-align :center :v-align :center
                   :color (if d.enabled :button-primary-fg :dim)
                   bare-text))))
    (apply box (append base drag (list child)))))

;; The recessed well a strip's slots sit in.
(def device-well-color '(rgba 0 0 0 0.2))

;; The instrument in a slot of its own, then the effects in a well that
;; takes the rest of the height (and scrolls past it).
;; `on-pop` (nil: nothing) is called with the device a row is double-clicked
;; on: the style's :pop-device, a panel giving the device a tile of its own.
(def device-list (key devices on-open on-pop &optional (drag-for nil))
  (let ((instruments (filter (lambda (d) (= d.role "instrument")) devices))
        (effects (filter (lambda (d) (not (= d.role "instrument"))) devices)))
    (v-stack :key (str key "-devices") :gap 0.3 :width :fill :height :fill
      (box :height 0.05)
      (if (> (len instruments) 0)
        (box :key (str key "-instrument-well") :width :fill :padding 0.14
          :corner-radius (eseq.seq-core-state/radius 10) :background-color device-well-color
          (v-stack :gap 0 :width :fill
            (each instruments |d| (device-pill key d on-open on-pop))))
        nil)
      (box :key (str key "-effect-well") :width :fill :flex 1 :shrink 1 :padding 0.14
        :align :top
        :corner-radius (eseq.seq-core-state/radius 10) :background-color device-well-color
        (scroll :key (str key "-device-scroll") :width :fill :height :fill
          (v-stack :gap 0 :width :fill
            (each effects |d|
              (device-pill key d on-open on-pop
                (if drag-for (drag-for d) nil)))))))))

(def track-device-drag-payload (t d)
  (cond
    ((and (= d.role "effect") (>= d.slot 0))
     (dict :kind "audio-effect-instance" :chain "audio"
           :track t.index :rack-slot -1 :bus -1 :slot d.slot :name d.display-name))
    ((and (= d.role "midi-fx") (>= d.slot 0))
     (dict :kind "midi-effect-instance" :chain "midi"
           :track t.index :rack-slot -1 :bus -1 :slot d.slot :name d.display-name))
    (else nil)))

(def bus-device-drag-payload (b d)
  (if (>= d.slot 0)
    (dict :kind "bus-effect-instance" :chain "bus"
          :track -1 :rack-slot -1 :bus b.index :slot d.slot :name d.display-name)
    nil))

(def open-track-device (t d)
  (select-track t)
  (reveal-widget "*fx*" (if (>= d.slot 0) (str "audio-fx-panel-" d.slot "-") "")))

(def open-bus-device (b d)
  (select-bus b)
  (reveal-widget "*fx*" (str "bus-fx-panel-" b.index "-" d.slot "-")))

(def track-device-list (t mx)
  (subtree :key (str "mixer-track-devices-" t.index)
    (device-list (str "mixer-track-" t.index) t.devices
      (lambda (d) (open-track-device t d))
      (get mx :pop-device)
      (lambda (d) (track-device-drag-payload t d)))))

(def bus-device-list (b mx)
  (subtree :key (str "mixer-bus-devices-" b.index)
    (device-list (str "mixer-bus-" b.index) b.devices
      (lambda (d) (open-bus-device b d))
      (get mx :pop-device)
      (lambda (d) (bus-device-drag-payload b d)))))

;; The clip pads' height where a slot holds the devices under them.
(def stacked-clips-height 4.0)

;; With both, the clips stand over the devices: the pads at a fixed height,
;; the chain taking the rest. With neither, nothing is inserted so the meter
;; row below takes the strip's full added height.
(def track-fill-slot (t mx)
  (let ((clips (mx-clips? mx))
        (devices (mx-devices? mx)))
    (if clips
      (v-stack :gap 0 :width :fill :flex 1.3 :shrink 1
        (if devices
          (subtree :key (str "mixer-v2-track-pattern-grid-" t.index)
            (track-pattern-cell-grid t stacked-clips-height))
          (box :width :fill :flex 1 :shrink 1 :bg :transparent
            (subtree :key (str "mixer-v2-track-pattern-grid-" t.index)
              (track-pattern-cell-grid t :fill))))
        (subtree :key (str "mixer-v2-track-clip-stop-" t.index)
          (track-clip-stop-bar t 1.0))
        (if devices (box :width :fill :height 0.2) nil)
        (if devices (box :width :fill :flex 1 :shrink 1 :bg :transparent (track-device-list t mx)) nil))
      (if devices
        (fill-slot (track-device-list t mx))
        nil))))

;; ── Clip stop ──

;; The clip-stop glyph: a filled square half the button's height, lit
;; while there is something to stop, faded into the button otherwise.
(defwidget mixer-clip-stop-glyph
  :width 1.9 :height 0.95
  :paint-margin 0.05
  :state (enabled)
  :shader
  (sdf/fill (sdf/rounded-rect (* height 0.5) (* height 0.5) 0.04)
    (material :color (if (> enabled 0.5)
        :icon-fg
        ;; Inert: the glyph barely lifts off the button.
        (mix :mixer-control-bg :icon-fg 0.25)))))

;; The clip-stop bar's surface: the clip area's :buffer-bg pulled a little
;; toward the strip's own :mixer-strip-bg, so the bar reads as a separate
;; bottom bar under the grid without a new colour.
(defwidget mixer-clip-stop-bar-bg
  :width 1 :height 1
  :shader
  (sdf/fill (sdf/rounded-rect width height 0)
    (material :color (mix :buffer-bg :mixer-strip-bg 0.5))))

;; The bar under a clip area holding its stop button (Ableton's clip-stop
;; row). The button is a clip cell in width and sits in the grid's first
;; column: the bar lays out the clip grid's own six columns, the rest empty.
;; Its height is a clip cell's capped at the bar's: a wide strip grows the
;; cells (`clip-cell-scale` up to ~1.86) but the bar stays one cell tall.
;; `enabled` (a bool, or a binding such as #'t.clip-playing so a launch
;; repaints the glyph without re-rendering) dims the button while false;
;; `on-stop` checks the live state itself, so a dimmed button is inert.
;; `status` (optional): a function of the row height drawing what sits
;; beside the button (an audio track's clip progress); else the grid's
;; empty columns.
(def clip-stop-bar (key enabled on-stop &optional (rows nil) (status nil))
  (let ((k (clip-cell-scale))
        ;; `rows`: a styled strip's bar, shown whatever the factory mixer does.
        (bar (if rows rows (clip-stop-row-height)))
        (row (min (* 1.0 k) bar))
        (h (* 0.95 row))
        (button (box :key key
                  :debug-name "mixer-clip-stop"
                  :width (* 1.90 k) :height h
                  :corner-radius (eseq.seq-core-state/radius 4)
                  :background-color :mixer-control-bg
                  :on-click (lambda (event) (on-stop))
                  (mixer-clip-stop-glyph :width (* 1.90 k) :height h :enabled enabled))))
    (box :width :fill :height bar :align :top
      :bg :transparent :background "mixer-clip-stop-bar-bg"
      (if status
        (h-stack :width :fill :height row :gap (* 0.1 k) :align :center
          button
          (box :width 0 :flex 1 :height h (status h)))
        (grid :cols 6 :col-width (* 2.0 k) :row-height row :align :center
          button
          (each (range 0 5) |i|
            (box :key (str key "-pad-" i) :width (* 1.90 k) :height h)))))))

;; Stop track t: empty its cell in the current scene and silence it, at the
;; launch quantize boundary. Lit while the track plays a clip
;; (`t.clip-playing`: a cell is `active`, its effective pattern with a session
;; override included and not silenced), whatever the current scene assigns.
;; Bound, so a launch repaints it without re-rendering the bar.
(def track-clip-stop-bar (t &optional (rows nil))
  (clip-stop-bar (str "track-clip-stop-" t.index)
    #'t.clip-playing
    (lambda ()
      (when t.clip-playing
        (activate-track-control)
        (stop-track-cell! t)))
    rows
    (when (= t.instrument-type "audio")
      (lambda (h)
        ;; Its own subtree: t.session-progress (once a pass)
        ;; re-renders it alone.
        (subtree :key (str "mixer-clip-progress-" t.index)
          (audio-clip-progress t h))))))

;; ── An audio track's clip progress ──
;; Ableton's track status in the clip-stop row while a clip plays: the
;; passes through its loop so far (the one playing counted), a pie of this
;; pass, and a pass's length in bars (bars.beats when it is not whole). A
;; clip that does not loop shows the pie and its length only.
(defwidget clip-progress-pie
  :width 1 :height 1
  :state (phase cr cg cb)
  :shader
  (let ((r (length (vec2 x y)))
        (aa (max (fwidth r) 0.0015))
        ;; Clockwise from 12 o'clock, 0..1.
        (turn (/ (mod (+ (atan2 x (* -1.0 y)) 6.2831853) 6.2831853) 6.2831853))
        (turn-aa (/ aa (max (* r 6.2831853) 0.01)))
        (disc (smoothstep aa (* -1.0 aa) (- r 0.8)))
        (wedge (* (if (> phase 0.0) 1.0 0.0)
                  (- 1.0 (smoothstep (- phase turn-aa) (+ phase turn-aa) turn))))
        (lit (rgba cr cg cb 1))
        (dim (rgba (* cr 0.35) (* cg 0.35) (* cb 0.35) 1))
        (colour (mix dim lit wedge)))
    (mix (rgba 0 0 0 0) colour disc)))

;; A pass of `beats` beats (rounded to whole beats, 4 a bar) as bars, or
;; bars.beats when it is not whole.
(def clip-progress-length (beats)
  (let ((whole (round beats))
        (bars (floor (/ whole 4)))
        (rest (- whole (* bars 4))))
    (if (= rest 0) (str bars) (str bars "." rest))))

(def audio-clip-progress (t h)
  (let ((p t.session-progress)
        (k (clip-cell-scale))
        (c (clip-pad-rgb t.color 1.0 0.2)))
    (if p
      (h-stack :width :fill :height h :gap (* 0.3 k) :align :center
        (box :width 0 :flex 1 :height h)
        (if p.looping
          (label (str (+ p.passes 1)) :height h :v-align :center :font-size (* 10.5 k)
            :bg :transparent :color :fg)
          nil)
        ;; Bound: the pie turns without re-rendering the row.
        (clip-progress-pie :width (* 1.6 k) :height (* 0.8 h)
          :phase #'t.session-phase :cr (nth c 0) :cg (nth c 1) :cb (nth c 2))
        (label (clip-progress-length p.beats) :height h :v-align :center :font-size (* 10.5 k)
          :bg :transparent :color :fg)
        (box :width 0 :flex 1 :height h))
      (box :width :fill :height h))))

;; ── Clip pads ──
;; A clip's launch pad, flat like the transport's scene pads: its colour
;; (cr cg cb) pulled down at rest and at full strength (ar ag ab) while it
;; plays, drawn a little inside its cell (the cell keeps the grid's size, so
;; the stop button under a column lines up with it). That is the only mark a pad carries: the delete target (the pad
;; last clicked) is not drawn, since it is the pad that then plays.
(defwidget clip-pad-bg
  :width 1 :height 1
  :state (active cr cg cb ar ag ab)
  :paint-margin 0.1
  :shader
  (let ((rest (rgba cr cg cb 1)))
    (sdf/fill (sdf/rounded-rect (* 0.92 width) (* 0.82 height) 0.18)
      (material :color
        (if (> active 0)
          (rgba ar ag ab 1)
          (if hit/hover (+ rest (rgba 0.12 0.12 0.12 0)) rest))))))

;; A queued clip's pad: pulsing between the two until its launch lands.
(defwidget clip-pad-queued-bg
  :width 1 :height 1
  :state (active cr cg cb ar ag ab)
  :paint-margin 0.1
  :animates true
  :shader
  (let ((pulse (+ 0.5 (* 0.5 (cos (* itime 5.4))))))
    (sdf/fill (sdf/rounded-rect (* 0.92 width) (* 0.82 height) 0.18)
      (material :color (mix (rgba cr cg cb 1) (rgba ar ag ab 1) pulse)))))

;; Color c as (r g b) scaled by `k` and lifted toward white by `lift`.
(def clip-pad-rgb (c k lift)
  (map (lambda (i) (+ (* k (rgb-part c i) (- 1 lift)) lift)) (range 3)))

;; The pad props of a clip of color c: `active` binds its playing look.
(def clip-pad-props (c active queued)
  (let ((rest (clip-pad-rgb c 0.5 0.0))
        (lit (clip-pad-rgb c 1.0 0.45)))
    (list
      :background (if queued "clip-pad-queued-bg" "clip-pad-bg")
      :active active
      :cr (nth rest 0) :cg (nth rest 1) :cb (nth rest 2)
      :ar (nth lit 0) :ag (nth lit 1) :ab (nth lit 2))))

;; A pad's right-click menu: on track clip `cell` or rack clip `clip` (the
;; other one nil). Delete lives here; a pad draws no delete target.
(def-kind clip-pad-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (cell cell :default nil)
          (clip rack-clip :default nil)))

(def open-clip-pad-menu (event c rc)
  (set! clip-pad-menu.cell c)
  (set! clip-pad-menu.clip rc)
  (open-menu! clip-pad-menu event))

;; The menu's action on its clip, while that clip still exists.
(def clip-pad-menu-action (on-cell on-clip)
  (lambda (event)
    (let ((c clip-pad-menu.cell)
          (rc clip-pad-menu.clip))
      (set! clip-pad-menu.open false)
      (if rc
        (when (and rc.group (listed? rc rc.group.clips)) (on-clip rc))
        (when (and c c.track (listed? c c.track.cells)) (on-cell c))))))

(def delete-track-pattern-cell (c)
  (host-command "delete-track-pattern" (dict :track c.track.index :pattern-id c.pid)))

(def copy-track-pattern-cell (c)
  (host-command "song-region-copy" (dict :track c.track.index :pattern-id c.pid)))

(def copy-rack-clip! (rc)
  (host-command "song-region-copy" (dict :rack-group-id rc.group.id :rack-clip-id rc.id)))

;; Mounted once per mixer buffer, beside the strip menu.
(def clip-pad-context-menu ()
  ;; Its own subtree, its items built only while open: opening it re-renders
  ;; no strip.
  (subtree :key "mixer-clip-pad-menu"
    (apply menu-of clip-pad-menu
      (if clip-pad-menu.open
        (list
          (menu-item "Launch" :key "clip-pad-menu-launch"
            :on-select (clip-pad-menu-action launch-track-pattern launch-rack-clip!))
          (menu-item "Copy" :key "clip-pad-menu-copy"
            :on-select (clip-pad-menu-action copy-track-pattern-cell copy-rack-clip!))
          (menu-separator :key "clip-pad-menu-sep")
          (menu-item "Delete" :key "clip-pad-menu-delete"
            :on-select (clip-pad-menu-action delete-track-pattern-cell delete-rack-clip!)))
        (list)))))

(def track-pattern-cell-grid (t &optional (height nil))
  (if (= t.instrument-type "audio")
    (audio-clip-slot-list t height)
    (pattern-cell-grid t height)))

;; ── Audio tracks: Ableton's clip slot list ──
;; A column of slot rows filling the list's height and more: row N is the
;; one scene N launches, but a row needs no scene (the viewed bank's scenes
;; first; past the project's last scene the rows go on, always one past the
;; last clip). A clip's slot is a launch square and its name in the clip's
;; colour; an empty slot is a plain cell (the stop button lives under the
;; list). A sample dropped on a slot becomes a clip there, replacing the
;; slot's clip; a clip's name drags it to another slot of any audio track,
;; swapping with the clip there. Right-click: rename, duplicate, copy,
;; paste, delete (docs/audio-session-clips-spec.md §7.2).

(def audio-slot-height 1.3125)
;; What a slot takes: a browser sample, or a clip dragged by its name.
(def audio-clip-drag-type "audio-clip")
(def audio-slot-drop-types (list "sample" audio-clip-drag-type))

;; Track t's session clips (maps from t.audio-session).
(def audio-session-clips (t)
  (let ((s t.audio-session)) (if (map? s) (or (get s :clips) (list)) (list))))

;; Whether clip `id` of track t is the selected clip: the host keeps one
;; across the tracks (Ableton's), which the Clip View shows. Clicking,
;; launching, dropping or moving a clip selects it; clicking an empty slot
;; selects none.
(def audio-clip-selected? (t id)
  (let ((s t.audio-session)) (and (map? s) (= (get s :shown) id))))

(def deselect-audio-clips! (t) (audio-clip-select! t.index nil))

;; A dropped browser item's name: its label, else its file name.
(def dropped-sample-name (payload path)
  (let ((label (or (get payload :label) (get payload :name))))
    (if (and (string? label) (> (len label) 0))
      label
      (let ((parts (string-split path "/")))
        (first (string-split (nth parts (- (len parts) 1)) "."))))))

(def dropped-sample-path (event)
  (let ((payload event.payload))
    (if (map? payload) (get payload :path) nil)))

;; A sample dropped on slot `row` (a scene index, nil for no scene) of
;; audio track t, whose clip there (or nil) it replaces.
(def drop-sample-in-clip-slot (t row old event)
  (clear-delete-target)
  (let ((path (dropped-sample-path event)))
    (if (not (string? path))
      (status "Drop a sample file, not a folder")
      (let ((name (dropped-sample-name event.payload path)))
        ;; Onto a clip: it takes the sample in place, so a playing (or
        ;; armed) clip keeps playing, now the new sample.
        (if old
          (do (host-command "audio-clip-replace-source"
                (dict :track t.index :id old.id :source path :name name))
              (audio-clip-select! t.index old.id))
          (audio-clip-select! t.index
            (if (= row nil)
              (audio-clip-create t.index path :name name :guess-tempo true)
              (audio-clip-create t.index path :name name :scene row :guess-tempo true))))))))

;; A clip dragged by its name (payload :track, :id) onto slot `row` of
;; audio track t (nil: below the slots, no scene).
(def move-dropped-clip (t row event)
  (let ((p event.payload))
    (when (and (map? p) (number? (get p :track)) (number? (get p :id)))
      (host-command "audio-clip-move"
        (dict :track (get p :track) :id (get p :id) :to-track t.index :scene row)))))

;; What lands on slot `row` of track t: a dragged clip moves there, a sample
;; becomes a clip there (replacing `old`, the slot's clip or nil).
(def drop-in-clip-slot (t row old event)
  (if (= event.drag-type audio-clip-drag-type)
    (do (clear-delete-target) (move-dropped-clip t row event))
    (drop-sample-in-clip-slot t row old event)))

(def audio-slot-rgba (t level a)
  (let ((c (clip-pad-rgb t.color level 0.2)))
    (list 'rgba (nth c 0) (nth c 1) (nth c 2) a)))

(def audio-slot-key (t row clip)
  (str "audio-clip-slot-" t.index "-" (if (= row nil) (str "x" clip.id) row)))

(def audio-slot-drop-props (t row clip &optional (hover 0.22))
  (list :drop-types audio-slot-drop-types
        :drop-hover-background-color (list 'rgba 1 1 1 hover)
        :drop-hover-border-color :fg
        :on-drop (lambda (event) (drop-in-clip-slot t row clip event))))

(def-kind resample-pick
  :key ()
  :state ((active false)
          (group-id -1)
          (group-name "")
          (cycles 1)
          (preroll true)))

(def start-group-resample-pick! (g)
  (set! eseq.seq-core-state/mixer-show-clip-grid true)
  (set! resample-pick.group-id g.gid)
  (set! resample-pick.group-name (or g.name (str "Group " g.gid)))
  (set! resample-pick.cycles 1)
  (set! resample-pick.preroll true)
  (set! resample-pick.active true)
  (status (str "Click any audio track clip slot to resample " resample-pick.group-name)))

(def cancel-group-resample-pick! ()
  (set! resample-pick.active false)
  (set! resample-pick.group-id -1))

(def pick-group-resample-slot! (t row)
  (let ((gid resample-pick.group-id)
        (cycles resample-pick.cycles)
        (preroll resample-pick.preroll))
    (cancel-group-resample-pick!)
    (when (>= gid 0)
      (host-command "group-resample-into-clip"
        (dict :group-id gid :target-track t.index :scene row :cycles cycles :preroll preroll)))))

(def group-resample-pick-banner ()
  (box :key "mixer-resample-pick-banner" :width :fill :height 1.7
    :background-color '(rgba 0.10 0.30 0.38 0.85)
    (h-stack :width :fill :height :fill :gap 0.6 :align :center
      (box :width 0.4 :height 0)
      (label (str "RESAMPLE " resample-pick.group-name " → Click any audio clip slot")
        :key "mixer-resample-pick-label" :font-size 10
        :color '(rgba 0.45 0.94 1.0 1) :bg :transparent)
      (each '(1 2 4) |n|
        (button (str n "×")
          :key (str "mixer-resample-cycles-" n)
          :width 3.0 :height 1.1 :font-size 9.5
          :active (= resample-pick.cycles n)
          :active-background-color '(rgba 0.22 0.82 0.95 1)
          :active-color :black
          :on-click (lambda (ev) (set! resample-pick.cycles n))))
      (button "Preroll"
        :key "mixer-resample-preroll"
        :width 5.4 :height 1.1 :font-size 9.5
        :active resample-pick.preroll
        :active-background-color '(rgba 0.22 0.82 0.95 1)
        :active-color :black
        :on-click (lambda (ev) (set! resample-pick.preroll (not resample-pick.preroll))))
      (box :flex 1 :height 0)
      (button "Cancel" :key "mixer-resample-cancel" :width 5.4 :height 1.1 :font-size 9.5
        :on-click (lambda (ev) (cancel-group-resample-pick!)))
      (box :width 0.4 :height 0))))

(def audio-empty-slot (t row k)
  (let ((picking resample-pick.active))
    (apply box
      (append
        (list :key (audio-slot-key t row nil)
          :width :fill :height (* audio-slot-height k)
          :background-color (if picking '(rgba 0.18 0.78 0.92 0.24) '(rgba 1 1 1 0.07))
          :border-color (if picking '(rgba 0.30 0.88 1.0 0.85) :none)
          :style mixer-slot-style
          :on-click (lambda (event)
            (if picking
              (pick-group-resample-slot! t row)
              (deselect-audio-clips! t)))
          :on-right-click (lambda (event)
            (if picking
              (cancel-group-resample-pick!)
              (open-audio-clip-menu event t row nil))))
        (audio-slot-drop-props t row nil)))))

(def audio-clip-slot (t row clip k)
  (let ((cell (first (filter |x| (= x.pid clip.id) t.cells)))
      (playing (and cell cell.active))
      (queued (and cell cell.queued))
      (shown (audio-clip-selected? t clip.id))
      (picking resample-pick.active)
      (h (* audio-slot-height k))
      (title (audio-clip-title clip))
      (key (audio-slot-key t row clip))
      (colour (audio-slot-rgba t 1 1)))
    ;; A clip's cells sit inside a thin frame (an h-stack draws no border):
    ;; a muted shade of its colour, the selected-device blue on the selected
    ;; clip (the one the Clip View shows). Always there, so selecting
    ;; shifts nothing.
    (apply box
      (append
        (list :key key
          :width :fill :height h
          :padding 0.12
          :corner-radius 16
          :background-color (cond (picking '(rgba 0.24 0.86 1.0 0.95))
            (shown :fx-panel-header-selected-bg)
            (else (audio-slot-rgba t 0.45 1)))
          :on-right-click (lambda (event)
            (if picking
              (cancel-group-resample-pick!)
              (open-audio-clip-menu event t row clip))))
        (audio-slot-drop-props t row clip)
        (list
          (h-stack :width :fill :height :fill :gap 0
            ;; The launch square: the clip's colour (the selected blue when
            ;; the clip is selected), black with a green ▶ while it plays
            ;; (half black, pale ▶ while queued).
            (box :key (str key "-launch")
              :width (* 2.3 k) :height :fill
              :corner-radius 16
              :background-color (cond (playing '(rgba 0 0 0 1))
                (queued '(rgba 0 0 0 0.5))
                (shown :fx-panel-header-selected-bg)
                (else colour))
              :style mixer-slot-style
              :on-click (lambda (event)
                (if picking
                  (pick-group-resample-slot! t row)
                  (when cell (launch-track-pattern cell))))
              (label "▶" :width :fill :height :fill :h-align :center :v-align :center
                :font-size (* 10.8 k) :bg :transparent
                :color (cond (playing '(rgba 0.45 1 0.35 1))
                  (queued '(rgba 0.45 1 0.35 0.55))
                  (else '(rgba 0 0 0 0.75)))))
            ;; The name: a click selects it (the Clip View shows it if it is
            ;; up), a double-click opens it there; dragging it moves the clip
            ;; to another slot.
            (box :key (str key "-name")
              :width 0 :flex 1 :height :fill
              :corner-radius 16
              :drag-type audio-clip-drag-type :drag-modifier :none
              :drag-payload (dict :track t.index :id clip.id :label title)
              :background-color colour
              :style mixer-slot-style
              :on-click (lambda (event)
                (if picking
                  (pick-group-resample-slot! t row)
                  (do
                    (activate-track-control)
                    (set! selection.track t)
                    (when cell (eseq.audio-clip/show-clip! cell false)))))
              ;; Its clicks already selected it: only open the panel.
              :on-double-click (lambda (event)
                (when (and (not picking) cell (not (= eseq.seq-step-tabs/lower-panel-buffer "*piano-roll*")))
                  (eseq.seq-panels/seq-open-piano-roll-bottom-for-track t.index)))
              (h-stack :width :fill :height :fill :gap 0 :align :center
                ;; Air between the launch square and the name.
                (box :width (* 0.8 k) :height :fill)
                ;; :width 0 :flex 1: the label takes the room left and fades
                ;; out at its edge rather than being clipped by the cell.
                (label title :truncate true :width 0 :flex 1 :height :fill :v-align :center
                  :font-size (* 10.5 k) :bg :transparent
                  :color '(rgba 0 0 0 0.88))
                (box :width (* 0.4 k) :height :fill)))))))))

(def mixer-slot-style
  (ui/style :hover (dict :brightness 1.18 :transition (dict :brightness 0.06 :ease :smoothstep))))

(def audio-slot-gap 0.07)

;; The audio tracks' slot rows (one list for all, so their shared scroll
;; keeps row N level across the mixer): the viewed bank's scene rows, then
;; (when the bank is the project's last) rows past the last scene, enough
;; to fill `height` cells and to leave one empty row under every track's
;; last clip.
(def audio-slot-rows (height k)
  (let ((bank (scene-viewed-bank))
        (scene-total (len (eseq.kinds/scenes)))
        (used (reduce |m t| (max m (audio-slots-used t)) 0
                (filter |t| (= t.instrument-type "audio") (eseq.kinds/tracks)))))
    (let ((bank-rows (if bank (map |s| s.index bank.scenes) (range 0 scene-total)))
          (fill (ceil (/ height (* (+ audio-slot-height audio-slot-gap) k)))))
      ;; A bank's rows are consecutive scenes: its last row ends it.
      (let ((last-bank? (or (= (len bank-rows) 0)
                            (= (+ (nth bank-rows (- (len bank-rows) 1)) 1) scene-total))))
        (if last-bank?
          (append bank-rows
            (range scene-total (max scene-total
                                    (+ scene-total (- fill (len bank-rows)))
                                    (+ used 1))))
          bank-rows)))))

;; One past track t's highest occupied slot row (0: none).
(def audio-slots-used (t)
  (reduce |m c| (if (number? (get c :scene)) (max m (+ (get c :scene) 1)) m) 0
    (audio-session-clips t)))

(def audio-clip-slot-list (t height)
  (let ((clips (audio-session-clips t))
      (h (if height height (clip-area-height)))
      (rows-h (if (number? h) h (max 24.0 (or (tile-rows "*mixer*") 24.0))))
      (loose (filter |c| (= (get c :scene) nil) clips))
      (k (clip-cell-scale)))
    (let ((rows (audio-slot-rows rows-h k)))
      (box :width :fill :height h :align :top
        ;; One scroll group: the audio tracks' slot lists scroll together, a
        ;; row per slot across the mixer, as Ableton's session columns do.
        (scroll :key (str "audio-clip-slots-" t.index) :scroll-group "mixer-audio-clip-slots"
          :width :fill :height :fill :edge-fade false :scrollbar :auto
          (v-stack :gap (* audio-slot-gap k) :width :fill
            (each rows |row|
              (let ((clip (first (filter |c| (= (get c :scene) row) clips))))
                (if clip (audio-clip-slot t row clip k) (audio-empty-slot t row k))))
            (each loose |c| (audio-clip-slot t nil c k))))))))

;; ── The clip slots' right-click menu ──
;; On a clip: Rename… (the command palette), Duplicate (into the slot under
;; it, the clips below moving down one), Copy, Paste (over it) and Delete;
;; on an empty slot, Paste. The host keeps the copied clip, so it pastes
;; into any audio track, after the original is gone.

(def-kind audio-clip-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (track track :default nil)
          (row :number :default nil)
          (clip :any :default nil)))

(def open-audio-clip-menu (event t row clip)
  (set! audio-clip-menu.track t)
  (set! audio-clip-menu.row row)
  (set! audio-clip-menu.clip clip)
  (open-menu! audio-clip-menu event))

;; The menu's action on its track, row and clip (closing it first).
(def audio-clip-menu-action (f)
  (lambda (event)
    (let ((t audio-clip-menu.track) (row audio-clip-menu.row) (clip audio-clip-menu.clip))
      (set! audio-clip-menu.open false)
      (when t (f t row clip)))))

(def audio-clip-title (clip)
  (if (and (string? clip.name) (> (len clip.name) 0)) clip.name clip.source))

(def rename-audio-clip (t row clip)
  (palette-prompt "Rename Clip"
    :placeholder (audio-clip-title clip)
    :submit-label "Rename"
    :on-submit (lambda (text)
      (when (not (= text ""))
        (audio-clip-set! t.index clip.id :name text)))))

(def audio-clip-command (name t clip)
  (host-command name (dict :track t.index :id clip.id)))

;; The menu's items, each on (t row clip):
(def duplicate-audio-clip (t row clip) (audio-clip-command "audio-clip-duplicate" t clip))
(def copy-audio-clip (t row clip) (audio-clip-command "audio-clip-copy" t clip))
(def delete-audio-clip (t row clip) (audio-clip-delete! t.index clip.id))
(def bake-audio-clip (t row clip)
  (host-command "audio-clip-bake" (dict :track t.index :id clip.id :with-fx true)))
(def bake-audio-clip-dry (t row clip)
  (host-command "audio-clip-bake" (dict :track t.index :id clip.id :with-fx false)))
;; Paste into the slot, replacing its clip (an unplaced clip has no slot:
;; it is deleted for the pasted one, which is unplaced too). The host says
;; so when nothing was copied.
(def paste-audio-clip (t row clip)
  (do (when (and clip (= row nil)) (audio-clip-delete! t.index clip.id))
      (host-command "audio-clip-paste" (dict :track t.index :scene row))))

(def audio-clip-context-menu ()
  (subtree :key "mixer-audio-clip-menu"
    ;; menu-of's body, wider (menu-of takes no :width).
    (context-menu :is-open audio-clip-menu.open
      :anchor audio-clip-menu.at
      :width 18
      :on-close (lambda () (set! audio-clip-menu.open false))
      (if (not audio-clip-menu.open)
        (list)
        (let ((item (lambda (label key f)
                      (menu-item label :key (str "audio-clip-menu-" key)
                        :on-select (audio-clip-menu-action f))))
              (paste-item (lambda ()
                            (menu-item "Paste" :key "audio-clip-menu-paste"
                              :on-select (audio-clip-menu-action paste-audio-clip)))))
          (if audio-clip-menu.clip
            (list
              (item "Rename…" "rename" rename-audio-clip)
              (item "Duplicate" "duplicate" duplicate-audio-clip)
              (menu-separator :key "audio-clip-menu-sep-0")
              (item "Bake to Next Slot" "bake" bake-audio-clip)
              (item "Bake Dry to Next Slot" "bake-dry" bake-audio-clip-dry)
              (menu-separator :key "audio-clip-menu-sep-1")
              (item "Copy" "copy" copy-audio-clip)
              (paste-item)
              (menu-separator :key "audio-clip-menu-sep-2")
              (item "Delete" "delete" delete-audio-clip))
            (list (paste-item))))))))

(def pattern-cell-grid (t height)
  (let ((cells (viewed-bank-track-pattern-cells t))
        (k (clip-cell-scale)))
    (box :width :fill :height (if height height (clip-area-height)) :align :top
      ;; The pattern grids scroll together, like the audio tracks' slot
      ;; lists (a grid row is no scene row, so a group of their own), with
      ;; the scrollbar shown only while scrolling.
      (scroll :key (str "pattern-cell-grid-" t.index) :scroll-group "mixer-pattern-cell-grids"
        :width :fill :height :fill :scrollbar :auto
      (grid :cols 6 :col-width (* 2.0 k) :row-height (* 1.0 k) :align :center
        (each cells |cell|
          (apply box
            (append
              (list
                :key (str "track-pattern-cell-" t.index "-" cell.pid)
                :drag-type (str "track-pattern-" t.tid)
                :drag-modifier :none
                :drag-payload (dict :track t.index :track-id t.tid :pattern-id cell.pid)
                :width (* 1.90 k) :height (* 0.95 k)
                :on-click (lambda (event) (launch-track-pattern cell))
                :on-right-click (lambda (event) (open-clip-pad-menu event cell nil)))
              (clip-pad-props t.color #'cell.active cell.queued)))))))))


;; ── Mod ports ──

(def mod-output-style
  (ui/style
    :hover (dict
      :brightness 1.45
      :transition (dict :brightness 0.08 :ease :smoothstep))))

;; An input port of `dest` (a track or a bus) at `input` (0-3). `props` are
;; the host's patch address for the port.
(def mod-in-port (dest dest-kind address input &rest props)
  (let ((selected (route-sources dest input true)))
    (apply mixer-v2-mod-port
      (append props
        (list :patch-port true
              :direction :in
              :cable-hang mixer-cable-hang
              :cable-opacity mixer-cable-opacity
              :input input
              :connected-sources (route-sources dest input false)
              :selected-sources selected
              :active true
              :pending false
              :output false
              :selected (> (len selected) 0)
              :level (mod-in-level dest (+ input 1))
              :on-patch-drop (lambda (source to input)
                (connect-mod-route source dest-kind address input)
                (set! mod-patch.source nil))
              :on-cable-click (lambda (source to input)
                (select-mod-route source dest-kind address input))
              :on-click |x y r| (mod-in-click dest-kind address input)
              :on-mouse-up |x y r| (mod-in-click dest-kind address input))))))

;; Height of the mod-port row across tracks, buses, and group headers. Includes
;; subtle vertical breathing room below the jacks so they never hug the colored
;; track badge underneath.
(def mod-port-row-height 0.72)

;; The port rows are their own subtrees: a route patched or a cable drawn
;; re-renders the rows alone.
(def mod-port-row (t)
  (subtree :key (str "mixer-v2-mod-port-row-" t.index)
    (track-mod-ports t)))

(def track-mod-ports (t)
  (box :height mod-port-row-height :width :fill
    (v-stack :gap 0 :width :fill :height :fill :align :center
      (box :height 0.06)
      (box :height 0.46 :width :fill
        (h-stack :key (str "mod-ports-" t.index)
          :width 9.8 :height 0.1 :gap 0.42 :align :center
          (each (range 0 (mod-out-count t)) |output|
            (mixer-v2-mod-port
              :key (if (= output 0) (str "mod-out-" t.index) (str "mod-out-" t.index "-" output))
              :patch-port true
              :direction :out
              :cable-hang mixer-cable-hang
              :track t.index
              :source (source-key t.index output)
              :active (track-mod-output? t)
              :pending (and (= mod-patch.source t) (= mod-patch.output output))
              :output true
              :selected false
              :level (mod-out-port-level t output)
              :style (if (track-mod-output? t) mod-output-style nil)
              :on-click |x y r| (mod-out-click t output)
              :on-mouse-down |x y r| (mod-out-click t output)
              :on-patch-cancel (lambda (source) (cancel-mod-draw))
              :on-patch-miss (lambda () (clear-delete-target))))
          ;; Outputs left of the rule, inputs right of it.
          (box :key (str "mod-port-divider-" t.index)
            :width 0.08 :height 0.28 :background-color :dim)
          (each (range 0 (mod-in-count t)) |input|
            (mod-in-port t "track" t.index input
              :key (str "mod-in-" t.index "-" input)
              :track t.index))))
      (box :height 0.20))))

(def bus-mod-port-row (b)
  (subtree :key (str "mixer-v2-bus-mod-port-row-" b.bid)
    (bus-mod-ports b)))

(def bus-mod-ports (b)
  (box :height mod-port-row-height :width :fill
    (v-stack :gap 0 :width :fill :height :fill :align :center
      (box :height 0.06)
      (box :height 0.46 :width :fill
        (h-stack :key (str "bus-mod-ports-" b.bid)
          :width 7.1 :height 0.05 :gap 0.42 :align :center
          (each (range 0 4) |input|
            (mod-in-port b "bus" b.bid input
              :key (str "bus-mod-in-" b.bid "-" input)
              :dest-kind "bus"
              :dest b.bid))))
      (box :height 0.20))))

;; ── Faders and meters ──

;; Minimum meter height in rows: a fader's compact travel. When a mixer tile
;; grows taller, the meter and fader grow with it via :height :fill.
(def fader-rows 4.55)
(def fader-width 5.10)
(def compact-fader-width 3.75)

;; NOTE: never branch on `value` (e.g. `(if value ...)` or `prop-if`): `value`
;; is a reactive binding (`#'t.volume`), and testing a binding in `if` reads
;; its live float value — so a volume of 0.0 (-inf) would be falsy, drop
;; `:value`, and shift the meter. Always pass `:value` unconditionally here.
(def meter-display (level-l level-r value &optional (width fader-width) (height :fill))
  (box :height height :padding 0.2
    (mixer-meter
      :value value
      :level-l level-l
      :level-r level-r
      :width width
      :height height
      :label-color :fg-muted)
    ))

(def track-meter (t &optional (height :fill) (width fader-width))
  (subtree :key (str "mixer-v2-track-meter-" t.index)
    (meter-display #'t.peak-l #'t.peak-r #'t.volume width height)))

;; The main mix (the graph output, bus id 0) meters the master output.
(def main-bus? (b) (= b.bid 0))

(def bus-meter (b &optional (height :fill) (width fader-width))
  (subtree :key (str "mixer-v2-bus-meter-" b.index)
    (if (main-bus? b)
      (meter-display #'master.peak-l #'master.peak-r #'b.volume width height)
      (meter-display #'b.peak-l #'b.peak-r #'b.volume width height))))

;; One fader: the Ableton-style volume handle and stereo meter as a single
;; control. A click focuses it (the corner marks show the region that takes
;; the pointer) and never moves the level; a drag hides the pointer and
;; nudges the level 1:1 with the rendered meter height (Shift held at the
;; press: a quarter of that). (level) is the level now, (set v) writes it,
;; (press) runs on the press.
(def meter-fader (key value level set press meter &optional (height :fill) (width fader-width))
  (apply box :key key :width width :height height
    :focusable true :focus-decoration :corners :hidden-drag true
    (append
      (drag-gesture
        :begin (lambda (e)
                 (do (press)
                     (dict :level (level)
                           :scale (if e.shift 0.25 1.0)
                           :span (max 1.0 (or e.height fader-rows)))))
        :move (lambda (e start rows cols)
                (set (clamp (- (get start :level)
                               (/ (* rows (get start :scale)) (get start :span)))
                            0.0 1.0))))
      (list meter))))

(def track-meter-control (t &optional (height :fill) (width fader-width))
  (meter-fader (str "track-fader-" t.index) #'t.volume
    (lambda () t.volume)
    (lambda (v) (set! t.volume v))
    (lambda () (clear-delete-target))
    (track-meter t height width)
    height
    width))

(def bus-meter-control (b is-group &optional (mx nil))
  (meter-fader (str "bus-fader-" b.bid) #'b.volume
    (lambda () b.volume)
    (lambda (v) (set! b.volume v))
    (lambda () (select-bus b))
    (bus-meter b :fill fader-width)
    :fill
    fader-width))

;; ── Track strips ──

(def send-label (name)
  (if (= name "Bus A")
    "A"
    (if (= name "Bus B")
      "B"
      (substring name 0 3))))

;; A send as the p-lock menu and the process mapping address it.
(def send-target (s)
  (dict :bus-id s.bus.bid :bus-idx s.bus.index :name s.bus.name))

;; The knob shows the displayed level (a p-lock's at the selected or playing
;; step); turning it is the legacy send edit, which p-locks the selected
;; steps of the current track and sets the base elsewhere.
(def send-knob (t s)
  (let ((bus-idx s.bus.index)
        (key (str "track-" t.index "-send-" bus-idx))
        (has-locks s.has-locks)
        (target (dict :track t.index :target "bus-send" :param-idx bus-idx)))
    (box :debug-name (str key "-plock")
      :plock-any (if has-locks 1 0)
      :on-right-click (lambda (event) (pc/open-host-plock-menu event "mixer" target has-locks))
      (pc/process-send-map-wrapper t.index (send-target s) key
      (knob-number :label (send-label s.bus.name)
        :key key
        :value #'s.display
        :plock-active #'s.locked
        :plock-default #'s.amount
        :plock-color-r (pc/param-plock-color-r)
        :plock-color-g (pc/param-plock-color-g)
        :plock-color-b (pc/param-plock-color-b)
        ;; A process OUT port writing this send: its last value as the
        ;; amber knob dot (same read-only overlay as instrument params).
        :process-value (if s.process-mapped #'s.process-value false)
        :min 0 :max 1 :decimals 2
        :show-value false
        :font-size 9 :label-font-size 7.5
        :text-color :dim :label-color :dim
        :width 5.0 :height 1.98 :knob-size 2.0
        :on-change (lambda (v)
          (clear-delete-target)
          (host-command "set-track-bus-send"
            (dict :track t.index :bus bus-idx :amount v))))))))

;; ── Outputs ──

(def main-bus () (first (filter main-bus? (buses))))

;; The output dropdown's labels: "main" for the main mix, "sends only" for
;; none, else the bus name.
(def track-output-label (b)
  (if b (if (main-bus? b) "main" b.name) "sends only"))

(def track-output-options ()
  (append (list "main" "sends only")
    (map track-output-label
      (filter (lambda (b) (not (main-bus? b))) (project-output-options)))))

(def project-output-options () project.output-options)

(def track-output-of (label)
  (if (= label "sends only")
    nil
    (first (filter (lambda (b) (= (track-output-label b) label)) (project-output-options)))))

(def track-output-dropdown (t)
  (subtree :key (str "mixer-v2-track-output-sub-" t.index)
    (track-output-picker t)))

;; The picker itself, outside its subtree: the subtree redraws by calling
;; this, so a package restyles the picker by overriding it (an :around on
;; track-output-dropdown would only see the first draw).
(def track-output-picker (t)
  (box :width :fill :h-align :center (dropdown :value (track-output-label t.output)
      :key (str "track-output-" t.index)
      :part "mixer/output-picker" :track t
      :badge-color :transparent
      :border-color :transparent
      :options (track-output-options)
      :on-change (lambda (v)
        (clear-delete-target)
        (let ((b (track-output-of v)))
          (when (or b (= v "sends only")) (set! t.output b))))
      :width (* track-strip-width 0.8) :height 0.98 :font-size 10
      :corner-radius (eseq.seq-core-state/radius 20))))

;; The bus names more than one bus has (read once per dropdown).
(def shared-bus-names ()
  (let ((names (map (lambda (x) x.name) (buses))))
    (filter (lambda (n) (> (len (filter (lambda (m) (= m n)) names)) 1)) names)))

;; A bus as its output dropdown names it: "main" for the main mix, and the
;; id after a name that is "main" or in `shared` (shared-bus-names).
(def bus-output-label (b shared)
  (if (main-bus? b)
    "main"
    (if (or (= b.name "main") (listed? b.name shared))
      (str b.name " (" b.bid ")")
      b.name)))

(def bus-output-dropdown (b)
  (subtree :key (str "mixer-bus-output-" (if b b.index -1))
    (bus-output-picker b)))

;; The picker itself, outside its subtree (see track-output-picker); a
;; spacer when the bus has nowhere to route.
(def bus-output-picker (b)
  (let ((options (if b b.output-options (list)))
      (shared (if (> (len options) 0) (shared-bus-names) (list)))
      (label-of (lambda (x) (bus-output-label x shared))))
    (if (> (len options) 0)
      (box  :h-align :center :width :fill 
        (dropdown :key (str "bus-output-" b.index)
          :part "mixer/output-picker" :bus b
          :value (if b.output (label-of b.output) "main")
          :options (map label-of options)
          :width 8.5 :height 0.98 :font-size 10
          :badge-color :transparent
          :border-color :transparent
          :corner-radius (eseq.seq-core-state/radius 30)
          :on-change (lambda (label)
            (let ((dest (first (filter (lambda (o) (= (label-of o) label)) options))))
              (when dest (set! b.output dest)))))
        )
      (box :height 0.98 :width :fill))))

;; Height of a mixer strip's bottom color band in design pixels: spans the
;; 0.88-cell label row plus its bottom padding so the icon and name sit
;; centered in the band with a clean horizontal split below the mod ports.
(def mixer-strip-footer-height 36)

;; Bottom color band for a mixer strip (tracks, groups, and buses), clipped by
;; `box_widget.rs` (`box_mask`) to the strip's own inner rounded-rect so it
;; meets the border and corners flush at any corner-radius or strip height.
;; Above the split line it is transparent, leaving the strip's themed
;; background untouched.
(defwidget mixer-strip-footer
  :width 1 :height 1
  :state (footer-audible footer-selected
          footer-r footer-g footer-b
          footer-muted-r footer-muted-g footer-muted-b
          band-h)
  :shader
  (let ((band-top (- height (* band-h design-px)))
        (aa (max (* 0.5 (fwidth y)) 0.0005))
        (band (smoothstep (- band-top aa) (+ band-top aa) y))
        (colour (if (> footer-selected 0.5)
                  :fx-panel-header-selected-bg
                  (if (> footer-audible 0.5)
                    (rgba footer-r footer-g footer-b 1.0)
                    (rgba footer-muted-r footer-muted-g footer-muted-b 1.0)))))
    (mix (rgba 0 0 0 0) colour band)))

;; A track's strip frame, `width` by `height`: lit while the track is in
;; the selection, in the silenced look while it is not heard, with the bottom
;; band colored in the track's color (dimmed while silent, or the delete
;; target color while armed). `props` are more props (a list), `body` the content.
(def track-frame (t width height border radius props &rest body)
  (apply box
    (append
      (list :width width :height height
            :selected (eseq.seq-core-state/track-selected-ref t)
            :muted #'t.audible
            :background-color :mixer-strip-muted-bg
            :selected-background-color :mixer-strip-selected-bg
            :muted-background-color :mixer-strip-bg
            :background "mixer-strip-footer"
            :footer-audible #'t.audible
            :footer-selected #'t.delete-target
            :footer (track-rgba t false 1.0)
            :footer-muted (track-rgba t true 1.0)
            :band-h mixer-strip-footer-height
            :border-width border
            :corner-radius (eseq.seq-core-state/radius radius)
            :border-color :mixer-strip-border
            :selected-border-color :mixer-strip-selected-border
            :muted-border-color :mixer-strip-border
            :padding 0.20)
      props
      body)))

;; A mixer strip's drop target and pointer gestures (full or collapsed).
(def track-strip-props (t)
  (list :key (str "mixer-strip-drop-" t.index)
        :drop-hover-border-color :mixer-strip-selected-border
        ;; Plus the reorder drags (eseq-ssd6): a label or group dropped here.
        :drop-types (eseq.drum-rack-v2/with-reorder-drop-types
                      (eseq.drum-rack-v2/track-kit-drop-types t (track-drop-types t)))
        :drop-meta (dict :kind "track" :track t.index)
        :on-drop (lambda (event) (drop-on-track event))
        :on-click (lambda (event) (track-click event t select-track))
        :on-right-click (lambda (event) (open-strip-menu event t nil))))

;; Subtle horizontal divider separating the Sends band from the Mixer
;; (pan / mute / solo / arm + meter) section, Ableton Live style.
(def strip-section-divider ()
  (box :width :fill :height 0.06 :background-color :mixer-strip-border))

;; ── Ableton-style internal separator & progressive hiding ──
;;
;; Dragging the internal separator reallocates vertical room *inside* the
;; strips between the clips+sends region above and the meter+controls region
;; below by adjusting `meter-section-height`. It NEVER resizes the outer
;; *mixer* tile.
;;
;; As either the internal separator or the outer *mixer* pane shrinks,
;; elements hide progressively (Ableton Live style):
;;   1. Visible clip rows reduce (via scroll inside the flex clip area)
;;   2. Sends band disappears
;;   3. Output routing dropdown disappears
;;   4. Mod input/output ports disappear
;;   5. Inside the meter section:
;;        a. Pan knob disappears (< `pan-min-meter-h`)
;;        b. Mute/Solo/Arm buttons shrink & meter switches to 0/24/48
;;           (< `full-buttons-min-meter-h`)
;;   6. Meter section and divider disappear (< `meter-section-min-strip-h`),
;;      leaving a tiny sliver of clips + clip-stop bar + track badge.

(def meter-section-min 2.15)
(def meter-section-max 24.0)
(def pan-min-meter-h 4.85)
(def full-buttons-min-meter-h 3.05)

;; Grouped member strips sit inside `live-group-container`'s top/bottom spacers
;; (~0.8 cells shorter), so their thresholds shift down to hide in lockstep
;; with loose tracks, group headers, and buses.
(def group-strip-inset 0.8)
(def strip-thresh (base in-group?) (if in-group? (max 0 (- base group-strip-inset)) base))

;; Effective baseline meter height used to compute when outer-pane chrome hides:
;; if the user shrank the meter via the internal separator, sends/output/mod-ports
;; stay visible down to correspondingly shorter pane heights.
(def effective-meter-budget ()
  (clamp (meter-section-height) meter-section-min 5.4))

(def sends-min-strip-h (clips?)
  (+ (if clips? 7.2 4.6) (effective-meter-budget)))

(def output-min-strip-h (clips?)
  (+ (if clips? 5.1 2.6) (effective-meter-budget)))

(def mod-ports-min-strip-h (clips?)
  (+ (if clips? 4.1 1.6) (effective-meter-budget)))

(def meter-section-min-strip-h (clips?)
  (if clips? 5.6 3.4))

;; A tile's visible height in rows, nil while it is not shown.
(def tile-rows (buffer)
  (let ((info (tile-scroll-info buffer)))
    (if (and info (get info :mounted)) (get info :viewport-height) nil)))

;; Maximum meter-section height that still leaves room inside the *mixer* tile
;; for the minimal clip sliver, clip-stop bar, divider, and track badge.
(def meter-section-room-max ()
  (let ((mixer (tile-rows "*mixer*")))
    (if (= mixer nil)
      meter-section-max
      (let ((reserve (if (compact?) 2.2 4.0)))
        (clamp (/ (floor (* 10 (- mixer reserve))) 10) meter-section-min meter-section-max)))))

(def preview-meter-section! (h)
  (let ((h (clamp (/ (round (* h 10)) 10) meter-section-min (meter-section-room-max))))
    (unless (= h (meter-section-height))
      (set! meter-section-view.drag h))))

(def commit-meter-section! ()
  (let ((h meter-section-view.drag))
    (set! meter-section-view.drag nil)
    (when (and h (not (= h (eseq.seq-core-state/effective-meter-section-height))))
      (set! eseq.seq-core-state/mixer-project-meter-height h))))

;; A strip's internal separator (key: its widget key). In the factory mixer
;; with clips shown, dragging it up grows the meter section (shrinking clips)
;; and dragging it down shrinks the meter section all the way down to a tiny
;; meter + shrunken mute/solo/arm (growing clips), without ever resizing the
;; *mixer* tile.
(def strip-resize-divider (key mx &optional (in-group? false))
  (let ((clips? (if mx (mx-clips? mx) (not (compact?)))))
    (if (or mx (compact?))
      (box :width :fill :height 0.06
        :min-container-height (strip-thresh (sends-min-strip-h clips?) in-group?)
        (strip-section-divider))
      (apply box
        (append
          (list :key key :width :fill :height 0.3 :v-align :center :cursor :ns-resize
                :min-container-height (strip-thresh (meter-section-min-strip-h true) in-group?))
          (drag-gesture
            :begin (lambda (e)
                     (clamp (min (meter-section-height) (meter-section-room-max))
                       meter-section-min meter-section-max))
            :move (lambda (e start rows cols) (preview-meter-section! (- start rows)))
            :end (lambda (e start) (commit-meter-section!)))
          (list (strip-section-divider)))))))

(def meter-section-props (mx clips? in-group?)
  (let ((min-show (strip-thresh (meter-section-min-strip-h clips?) in-group?)))
    (if (and (not mx) clips?)
      (list :width :fill :height (meter-section-height) :shrink 1 :min-height meter-section-min
            :min-container-height min-show)
      (list :width :fill :flex 1 :shrink 1 :min-height meter-section-min
            :min-container-height min-show))))

;; Height reserved for the Sends band across tracks, groups, and buses so
;; every channel's mixer section and meter start on the exact same row.
(def sends-section-height 1.98)

;; Track sends row (Bus A / Bus B side-by-side in their own full-width band).
(def track-sends-section (t &optional (min-h 0))
  (box :width :fill :height sends-section-height :h-align :center :v-align :center
    :min-container-height min-h
    (h-stack :gap 0.2 :align :center
      ;; Stable identities keep only Bus A / Bus B here even when
      ;; other buses are created or the bus list is reordered.
      (each (filter (lambda (s) (or (= s.bus.bid 1) (= s.bus.bid 2))) t.sends) |s|
        (send-knob t s)))))

;; A track strip: output + optional clips, dedicated Sends section, then the
;; Ableton-style Mixer section (bottom-anchored pan / # / S / R on the left,
;; full-height stereo meter + fader on the right), followed by mod ports and
;; the track label. Everything that changes while mixing or playing is a
;; binding, so only the label, the clip grid and the mod ports ever re-render.
(def track-strip (t &optional (mx nil))
  (let ((clips? (if mx (mx-clips? mx) (not (compact?))))
        (in-group? (if t.group true false)))
    (track-frame t track-strip-width
      (strip-height-in mx (if t.group (grouped-strip-height) (strip-height))) 2 12
      (track-strip-props t)
      (v-stack :gap 0.08 :width :fill :height :fill
        ;; Grouped tracks drop the output dropdown (their output is the group
        ;; bus); the container provides the color above.
        (if t.group
          nil
          (box :width :fill :min-container-height (strip-thresh (output-min-strip-h clips?) false)
            (track-output-dropdown t)))
        (if mx
          (track-fill-slot t mx)
          (if (compact?)
            nil
            (box :width :fill :flex 1 :shrink 1 :min-height 1.0 :bg :transparent
              (subtree :key (str "mixer-v2-track-pattern-grid-" t.index)
                (track-pattern-cell-grid t :fill)))))
        (if (or mx (compact?))
          nil
          (subtree :key (str "mixer-v2-track-clip-stop-" t.index)
            (track-clip-stop-bar t 0.95)))
        (track-sends-section t (strip-thresh (sends-min-strip-h clips?) in-group?))
        (strip-resize-divider (str "mixer-clip-split-" t.index) mx in-group?)
        (apply box
          (append
            (meter-section-props mx clips? in-group?)
            (list
              (h-stack :gap 0 :align :stretch :width :fill :height :fill
                (v-stack :gap 0.08 :align :left :justify :end :height :fill :width 5.4
                  (knob-number :label "pan"
                    :key (str "track-pan-" t.index)
                    :min-container-height pan-min-meter-h
                    :value #'t.pan
                    :min -1 :max 1 :origin 0 :decimals 2
                    :font-size 8 :label-font-size 8
                    :text-color :dim :label-color :dim
                    :width 5.4 :height 2.05 :knob-size 2.0
                    :on-change (lambda (v)
                      (clear-delete-target)
                      (set! t.pan v)))
                  (h-stack :gap 0 :min-container-height full-buttons-min-meter-h
                    (box :width 0.4)
                    (v-stack
                      (subtree :key (str "mixer-v2-strip-buttons-" t.index)
                        (strip-buttons-vertical t))))
                  (h-stack :gap 0 :max-container-height full-buttons-min-meter-h
                    (box :width 0.4)
                    (v-stack
                      (subtree :key (str "mixer-v2-strip-buttons-compact-" t.index)
                        (strip-buttons-compact t)))))
                (box :flex 1 :height 1)
                (track-meter-control t)))))
        (box :width :fill :min-container-height (strip-thresh (mod-ports-min-strip-h clips?) in-group?)
          (mod-port-row t))
        (subtree :key (str "mixer-v2-strip-label-" t.index)
          (strip-label t))))))

;; A strip button: `active` binds its lit state; `bg` and `idle-color` are
;; its unlit look, `active-bg` and `color` its lit one.
(def strip-button (text active &key (key nil) (width 2.1) (height 1.0) (font-size 10)
                   (color :control-on-fg) (active-bg :control-on-bg)
                   (bg :mixer-control-bg) (idle-color :dim) (on-click nil))
  (apply button text
    (append (prop-if :key key)
      (list :width width :height height :padding 0 :font-size font-size
            :border-color :transparent
            :active active
            :background-color bg
            :active-background-color active-bg
            :color idle-color
            :active-color color
            :on-click on-click))))

;; Mute, solo and arm as stacked squares beside the meter (Ableton style).
(def strip-buttons-vertical (t)
  (v-stack :gap 0.08 :align :center
    (strip-button (str (eseq.kinds/track-number t)) #'t.audible
      :width 3.0 :height 1.2 :font-size 9
      :on-click (lambda (event) (activate-track-control) (toggle! t.muted)))
    (strip-button "S" #'t.soloed
      :width 3.0 :height 0.8 :font-size 8.5
      :on-click (lambda (event) (activate-track-control) (toggle! t.soloed)))
    (strip-button "R" #'t.armed 
      :width 3.0 
      :height 0.8 :font-size 8.5
      :color :black :active-bg arm-color
      :on-click (lambda (event) (activate-track-control) (toggle! t.armed)))))

;; Compact mute/solo/arm stack shown when the meter section is shrunk below
;; `full-buttons-min-meter-h` (Ableton compact mixer look).
(def strip-buttons-compact (t)
  (v-stack :gap 0.06 :align :center
    (strip-button (str (eseq.kinds/track-number t)) #'t.audible
      :width 3.0 :height 0.68 :font-size 7.5
      :on-click (lambda (event) (activate-track-control) (toggle! t.muted)))
    (strip-button "S" #'t.soloed
      :width 3.0 :height 0.58 :font-size 7.2
      :on-click (lambda (event) (activate-track-control) (toggle! t.soloed)))
    (strip-button "R" #'t.armed
      :width 3.0 :height 0.58 :font-size 7.2
      :color :black :active-bg arm-color
      :on-click (lambda (event) (activate-track-control) (toggle! t.armed)))))

;; Horizontal variant kept for the compact patch-editor strip.
(def strip-buttons (t)
  (h-stack :gap 0.35
    (strip-button (str (eseq.kinds/track-number t)) #'t.audible
      :on-click (lambda (event) (activate-track-control) (toggle! t.muted)))
    (strip-button "S" #'t.soloed
      :on-click (lambda (event) (activate-track-control) (toggle! t.soloed)))
    (strip-button "R" #'t.armed :color :black :active-bg arm-color
      :on-click (lambda (event) (activate-track-control) (toggle! t.armed)))))

;; ── Module strips ──

;; A module makes no audio, only mod outputs (`t.module`: a modulator, or a
;; patch whose every out is `@modulator`). Its strip trades the output,
;; sends, pan and meter for labeled jacks, like a VCV Rack panel: inputs in
;; a row, outputs in a dark inset below them. Labels come from the patch:
;; the `@name` of the slot it reads with `(ext N)`, and each `@modulator`
;; output's `@name`.

(def module-jack-width 2.35)

(def module-label-text (text) (substring text 0 7))

;; Ext input i's label: its name, else its role when it does more than
;; modulate, else ext1-4.
(def module-in-label (t input)
  (let ((name (nth (or t.ext-input-names '()) input))
        (role (nth (or t.mod-roles '()) input)))
    (if (and name (not (= name "")))
      name
      (if (and role (not (= role "modulator")))
        role
        (str "ext" (+ input 1))))))

(def module-out-label (t output)
  (let ((name (nth (or t.mod-output-names '()) output)))
    (if (and name (not (= name "")))
      name
      (if (> (mod-out-count t) 1) (str "out" (+ output 1)) "out"))))

;; A jack with its label above it.
(def module-jack (text port)
  (v-stack :align :center :gap 0.06 :width module-jack-width
    (label (module-label-text text)
      :font-size 7 :color :dim :bg :transparent
      :h-align :center :v-align :center
      :width module-jack-width :height 0.48)
    port))

(def module-out-port (t output &key (key-suffix "") (height 0.88))
  (mixer-v2-mod-port
    :key (str (if (= output 0) (str "mod-out-" t.index) (str "mod-out-" t.index "-" output)) key-suffix)
    :width 1.55 :height height
    :patch-port true
    :direction :out
    :cable-hang mixer-cable-hang
    :track t.index
    :source (source-key t.index output)
    :active true
    :pending (and (= mod-patch.source t) (= mod-patch.output output))
    :output true
    :selected false
    :level (mod-out-port-level t output)
    :style mod-output-style
    :on-click |x y r| (mod-out-click t output)
    :on-mouse-down |x y r| (mod-out-click t output)
    :on-patch-cancel (lambda (source) (cancel-mod-draw))
    :on-patch-miss (lambda () (clear-delete-target))))

;; Its own subtree, like the plain strip's port row: a patch or a rename of
;; a port re-renders the jacks alone.
(def module-jacks (t)
  (subtree :key (str "mixer-v2-module-jacks-" t.index)
    (v-stack :gap 0.16 :align :center :width :fill
      (h-stack :key (str "module-ins-" t.index) :gap 0.15 :align :center
        (each (range 0 4) |input|
          (module-jack (module-in-label t input)
            (mod-in-port t "track" t.index input
              :key (str "mod-in-" t.index "-" input)
              :width 1.55 :height 0.88
              :track t.index))))
      (box :key (str "module-outs-" t.index)
        :width :fill :padding 0.14
        :background-color :mixer-control-bg
        :corner-radius (eseq.seq-core-state/radius 10)
        (h-stack :gap 0.2 :align :center :width :fill
          (box :flex 1 :height 0.1)
          (each (range 0 (mod-out-count t)) |output|
            (module-jack (module-out-label t output) (module-out-port t output)))
          (box :flex 1 :height 0.1))))))

;; Compact jacks (no text labels) when the module's body is shrunk to medium height.
(def module-jacks-compact (t)
  (subtree :key (str "mixer-v2-module-jacks-compact-" t.index)
    (v-stack :gap 0.10 :align :center :width :fill
      (h-stack :key (str "module-ins-compact-" t.index) :gap 0.28 :align :center
        (each (range 0 4) |input|
          (mod-in-port t "track" t.index input
            :key (str "mod-in-" t.index "-" input "-c")
            :width 1.45 :height 0.72
            :track t.index)))
      (box :key (str "module-outs-compact-" t.index)
        :width :fill :padding 0.10
        :background-color :mixer-control-bg
        :corner-radius (eseq.seq-core-state/radius 8)
        (h-stack :gap 0.25 :align :center :width :fill
          (box :flex 1 :height 0.1)
          (each (range 0 (mod-out-count t)) |output|
            (module-out-port t output :key-suffix "-c" :height 0.72))
          (box :flex 1 :height 0.1))))))

;; Single-row jack bar for tiny module height (matches compact track strips).
(def module-jacks-tiny (t)
  (subtree :key (str "mixer-v2-module-jacks-tiny-" t.index)
    (box :height 0.54 :width :fill
      (h-stack :key (str "module-ports-tiny-" t.index)
        :width 9.8 :height 0.1 :gap 0.42 :align :center
        (each (range 0 (mod-out-count t)) |output|
          (module-out-port t output :key-suffix "-t" :height 0.54))
        (box :key (str "module-port-divider-tiny-" t.index)
          :width 0.08 :height 0.28 :background-color :dim)
        (each (range 0 (min 4 (- 5 (mod-out-count t)))) |input|
          (mod-in-port t "track" t.index input
            :key (str "mod-in-" t.index "-" input "-t")
            :width 1.35 :height 0.54
            :track t.index))))))

;; A module has no audio, so mute (an audio-path gate) and solo do nothing
;; useful on it; record arm still plays notes into its pattern.
(def module-strip-buttons (t)
  (h-stack :gap 0.35
    (strip-button (str (eseq.kinds/track-number t)) true :height 0.85 :font-size 9)
    (strip-button "R" #'t.armed :height 0.85 :font-size 8.5 :color :black :active-bg arm-color
      :on-click (lambda (event) (activate-track-control) (toggle! t.armed)))))

(def module-strip-buttons-compact (t)
  (h-stack :gap 0.3
    (strip-button (str (eseq.kinds/track-number t)) true :height 0.68 :font-size 7.5)
    (strip-button "R" #'t.armed :height 0.68 :font-size 7.2 :color :black :active-bg arm-color
      :on-click (lambda (event) (activate-track-control) (toggle! t.armed)))))

(def module-full-jacks-min-h 4.35)

(def module-strip (t &optional (mx nil))
  (let ((clips? (if mx (mx-clips? mx) (not (compact?))))
        (in-group? (if t.group true false)))
    (track-frame t track-strip-width
      (strip-height-in mx (if t.group (grouped-strip-height) (strip-height))) 2 12
      (track-strip-props t)
      (v-stack :gap 0.08 :width :fill :height :fill
        ;; Holds the output dropdown's place: the clip grid stays level with
        ;; the other strips'.
        (if t.group
          (if mx (box :height 0.001) nil)
          (box :width :fill :height 0.98 :bg :transparent
            :min-container-height (strip-thresh (output-min-strip-h clips?) false)))
        (if mx
          (or (track-fill-slot t mx) (fill-slot))
          (if (compact?)
            nil
            (box :width :fill :flex 1 :shrink 1 :min-height 1.0 :bg :transparent
              (subtree :key (str "mixer-v2-track-pattern-grid-" t.index)
                (track-pattern-cell-grid t :fill)))))
        (if (or mx (compact?))
          nil
          (subtree :key (str "mixer-v2-track-clip-stop-" t.index)
            (track-clip-stop-bar t 0.95)))
        ;; Matches the Sends band + internal separator so modulator strips align
        ;; level with audio/MIDI tracks and resize cleanly via the separator too.
        (box :width :fill :height sends-section-height :bg :transparent
          :min-container-height (strip-thresh (sends-min-strip-h clips?) in-group?))
        (strip-resize-divider (str "mixer-clip-split-" t.index) mx in-group?)
        (apply box
          (append
            (meter-section-props mx clips? in-group?)
            (list
              (v-stack :gap 0.14 :align :center :justify :end :width :fill :height :fill
                ;; Full labeled jacks + buttons when the body has room (>= 4.35 rows).
                (v-stack :gap 0.14 :align :center :width :fill
                  :min-container-height module-full-jacks-min-h
                  (module-jacks t)
                  (subtree :key (str "mixer-v2-strip-buttons-" t.index)
                    (module-strip-buttons t)))
                ;; Medium compact jacks (unlabeled ins + out inset + compact buttons).
                (v-stack :gap 0.10 :align :center :width :fill
                  :min-container-height full-buttons-min-meter-h
                  :max-container-height module-full-jacks-min-h
                  (module-jacks-compact t)
                  (subtree :key (str "mixer-v2-strip-buttons-med-" t.index)
                    (module-strip-buttons-compact t)))
                ;; Tiny compact mode (matches compact M/S/R + 0/24/48 meter height).
                (v-stack :gap 0.14 :align :center :width :fill
                  :max-container-height full-buttons-min-meter-h
                  (subtree :key (str "mixer-v2-strip-buttons-compact-" t.index)
                    (module-strip-buttons-compact t))
                  (module-jacks-tiny t))))))
        (box :width :fill :height mod-port-row-height
          :min-container-height (strip-thresh (mod-ports-min-strip-h clips?) in-group?))
        (subtree :key (str "mixer-v2-strip-label-" t.index)
          (strip-label t))))))

;; ── Menus and renames ──

;; The strip menu of track t or group g (the other one nil).
(def open-strip-menu (event t g)
  (set! strip-menu.track t)
  (set! strip-menu.group g)
  (open-menu! strip-menu event))

;; End the rename of track t or group g (the other one nil), when it is the
;; one in progress; `commit` sends the draft to a target still listed.
(def finish-rename (t g commit)
  (when (and (= strip-rename.track t) (= strip-rename.group g))
    (when commit
      (if g
        (when (listed? g (groups))
          (host-command "rename-group" (dict :group-id g.gid :name strip-rename.draft)))
        (when (listed? t (tracks))
          (host-command "rename-track" (dict :track t.index :name strip-rename.draft)))))
    (set! strip-rename.track nil)
    (set! strip-rename.group nil)
    (set! strip-rename.draft "")))

;; Rename track t or group g (the other one nil). A rename in progress
;; commits first: its input only blurs after this rebuild, too late for the
;; draft it held.
(def begin-rename (t g)
  (set! strip-menu.open false)
  (when (or strip-rename.track strip-rename.group)
    (finish-rename strip-rename.track strip-rename.group true))
  (set! strip-rename.draft (if g g.name t.name))
  (set! strip-rename.track t)
  (set! strip-rename.group g))

(def bounce-payload (t g mute-source pre-fx)
  (let ((base (if g
                (dict :group-id g.gid :mute-source mute-source)
                (dict :track t.index :mute-source mute-source :pre-fx pre-fx)))
        (r song.region))
    (if (and (not (= r nil)) (> r.end r.start))
      (merge base :start r.start :end r.end)
      base)))

(def track-context-menu-actions ()
  (let ((g strip-menu.group)
        (t strip-menu.track))
    (if g
      (if (listed? g (groups))
        (append
          (if g.rack (rack-group-menu-actions g) group-menu-actions)
          (list
            (dict :id :resample-into-clip :label "Resample into Clip…" :icon :export)
            (dict :id :bounce-to-audio :label "Bounce Group to Audio" :icon :export)
            (dict :id :bounce-to-audio-mute :label "Bounce Group & Mute" :icon :export))
          (if g.rack (list collect-menu-action) (list))
          (list (color-menu-action g.color)))
        (list))
      (if (and t (listed? t (tracks)))
        (append
          track-menu-actions
          (list
            (dict :id :bounce-to-audio :label "Bounce to Audio Track" :icon :export)
            (dict :id :bounce-to-audio-mute :label "Bounce to Audio & Mute" :icon :export)
            (dict :id :bounce-to-audio-prefx :label "Bounce Pre-FX to Audio" :icon :export))
          (list collect-menu-action (color-menu-action t.color))
          (if t.group
            (list (dict :id :ungroup-track :label "Ungroup track" :icon :ungroup))
            (list))
          (if (and (>= (len selection.tracks) 2) (listed? t selection.tracks))
            (list (dict :id :group :label "Group Tracks" :icon :folder))
            (list)))
        (list)))))

;; Every action closes the menu; the target is checked to be still listed
;; when the menu built the action list.
(def select-track-menu-action (action)
  (let ((g strip-menu.group)
        (t strip-menu.track))
    (set! strip-menu.open false)
    (match (get action :id)
      :rename (begin-rename t g)
      :duplicate (duplicate-track t)
      :resample-into-clip (when g (start-group-resample-pick! g))
      :bounce-to-audio (host-command "bounce-to-audio" (bounce-payload t g false false))
      :bounce-to-audio-mute (host-command "bounce-to-audio" (bounce-payload t g true false))
      :bounce-to-audio-prefx (host-command "bounce-to-audio" (bounce-payload t g false true))
      :set-color
      (if g
        (host-command "set-group-color" (dict :group-id g.gid :color (get action :color)))
        (host-command "set-track-color" (dict :track t.index :color (get action :color))))
      :convert-drum-rack (host-command "convert-group-to-drum-rack" (dict :group-id g.gid))
      :group (group-selected)
      :ungroup-track (host-command "remove-track-from-group" (dict :track t.index))
      :ungroup (host-command "ungroup-tracks" (dict :group-id g.gid))
      :export-kit (eseq.browser/enter-kit-save g)
      :collect (save-to-collection-prompt t g)
      :move-sequencer-into-rack
      (host-command "move-sequencer-into-rack"
        (dict :group-id g.gid
              :sequencer-id (get action :sequencer-id)
              :source-path (sequencer-source-path (get action :sequencer-name))))
      :detach-sequencer
      (host-command "detach-rack-sequencer"
        (dict :group-id g.gid :sequencer-id (get action :sequencer-id)))
      :convert-to-clips (convert-rack-to-clips! g)
      :save-rack-clip (save-rack-clip-as! g "")
      :kit-on (eseq.drum-rack-v2/set-kit-in-viewed-bank! g true)
      :kit-off (eseq.drum-rack-v2/set-kit-in-viewed-bank! g false)
      _ nil)))

;; `extra`, when given, returns menu items to add after the strip's own (a
;; mixer panel's settings).
(def track-context-menu (&optional (extra nil))
  ;; Build the items only while the menu is open: a closed menu must not
  ;; pay for its rows on every mixer render.
  (apply menu-of strip-menu
    (if strip-menu.open
      (append
        (each (track-menu-rows (track-context-menu-actions) nil) |row| row)
        (if extra (cons (menu-separator :key "strip-menu-extra-sep") (extra)) (list)))
      (list))))

;; The menu's sections, in the order the actions list them: naming and
;; clips, the modules a rack could own, its kit, grouping, colour. A rule
;; goes between two sections, so related rows read as one block.
(def track-menu-sections
  (list (list :bounce-to-audio :bounce-to-audio-mute :bounce-to-audio-prefx)
        (list :move-sequencer-into-rack :detach-sequencer)
        (list :export-kit :kit-on :kit-off)
        (list :ungroup :ungroup-track :group)
        (list :collect :color-menu)))

(def track-menu-section (id)
  ;; From 1: 0 is falsy, and `previous` is nil before the first row.
  (let ((hit (filter (lambda (i) (> (len (filter (lambda (x) (= x id)) (nth track-menu-sections i))) 0))
                     (range 0 (len track-menu-sections)))))
    (if (> (len hit) 0) (+ 2 (first hit)) 1)))

;; The actions as menu rows, a separator where the section changes.
(def track-menu-rows (actions previous)
  (if (= (len actions) 0)
    (list)
    (let ((action (first actions))
          (section (track-menu-section (get action :id))))
      (append
        (if (and previous (not (= previous section)))
          (list (menu-separator :key (str "track-menu-sep-" section)))
          (list))
        (list (track-menu-item action))
        (track-menu-rows (rest actions) section)))))

;; An action's menu row; one with `:children` opens them as a submenu.
(def track-menu-item (action)
  (let ((key (str "track-menu-" (get action :id) (or (get action :key) "")))
        (children (get action :children)))
    (if children
      (apply menu-item (get action :label)
        :key key :icon (get action :icon) :icon-color (get action :icon-color)
        (each children |child| (track-menu-item child)))
      (apply menu-item (get action :label)
        (append
          (list :key key
                :icon (get action :icon)
                :on-select (lambda (event) (select-track-menu-action action)))
          (prop-if :icon-color (get action :icon-color))
          (if (= (get action :id) :set-color) (list :checked (get action :checked)) (list)))))))

(def rename-input (key width font-size on-done)
  (text-input
    :key key
    :width width :height 1.0 :font-size font-size
    :value strip-rename.draft
    :auto-focus true
    :select-all-on-focus true
    :on-change (lambda (name) (set! strip-rename.draft name))
    :on-submit (lambda () (on-done true))
    :on-cancel (lambda () (on-done false))
    :on-blur (lambda () (on-done true))))

(def track-rename-input (t key-prefix width font-size)
  (rename-input (str key-prefix t.index) width font-size
    (lambda (commit) (finish-rename t nil commit))))

(def group-rename-input (g)
  (rename-input (str "group-rename-input-" g.gid) 6.8 9
    (lambda (commit) (finish-rename nil g commit))))

;; The track's name badge over its color; it lights white as the delete
;; target and dims while the track is silent.

(def track-badge (t text key &key (width 3.65) (font-size 9) (h-align :center)
    (v-align nil))
  (apply badge text
    (append
      (prop-if :v-align v-align)
      (list :key key
        :icon (eseq.track-collapse/instrument-icon t.instrument-type)
        :width width
        :height 1.0
        :padding 0
        :font-size font-size
        :h-align h-align
        :muted #'t.audible
        :color :dim
        :muted-color :black
        :active #'t.delete-target
        :active-color :black)
      bare-text)))

;; The label hit box sits transparently over the strip frame's colored bottom
;; band (`mixer-strip-footer`), owning clicks, double-clicks and drag gestures.
(def track-label-box (t key width &rest body)
  (apply box
    (append
      (list :key key
            :width width :height 0.88
            :padding 0
            :background-color :transparent
            :on-click (lambda (event) (track-click event t select-track-delete-target))
            :on-double-click (lambda (event) (open-fx-for-track t)))
      body)))

;; A mixer badge's double-click: the track's devices (its FX) in the lower
;; panel, every time (the sequencer's track headers toggle FX <-> editor).
(def open-fx-for-track (t)
  (seq-clear-delete-target)
  (eseq.sequencer/select-track-for-edit t)
  (if (= t.instrument-type "empty")
    (eseq.browser/open-device-picker)
    (eseq.seq-panels/seq-show-fx-lower-panel)))

;; Renames rebuild the label; mute/solo and selection only repaint bindings.
(def strip-label (t)
  (track-label-box t (str "track-label-" t.index) :fill
    :drag-type "track-badge"
    :drag-payload (dict :track t.index)
    (if (= strip-rename.track t)
      (track-rename-input t "track-rename-input-" (* 9.8 (clip-cell-scale)) 10)
      (track-badge t t.name (str "track-label-content-" t.index)
        :width (* 9.8 (clip-cell-scale)) :font-size 10 :h-align :left :v-align :center))))

;; A collapsed strip's label: the track's number and the start of its name.
(def collapsed-label (t)
  (str (eseq.kinds/track-number t) " " (substring t.name 0 3)))

(def track-collapsed-strip (t &optional (mx nil))
  (let ((clips? (if mx (mx-clips? mx) (not (compact?))))
        (in-group? (if t.group true false)))
    (track-frame t 4.7 (strip-height-in mx (collapsed-strip-height)) 2 10 (track-strip-props t)
      (v-stack :gap 0.08 :align :center :height :fill
        ;; Output dropdown + sends band spacers keep the collapsed strip's meter
        ;; level with full strips' meters at any height.
        (if t.group
          nil
          (box :width :fill :height 0.98 :bg :transparent
            :min-container-height (strip-thresh (output-min-strip-h clips?) false)))
        (if mx
          (if (mx-has-slot? mx) (fill-slot) nil)
          (if (compact?)
            nil
            (box :width :fill :flex 1 :shrink 1 :min-height 1.0 :bg :transparent)))
        (if (or mx (compact?))
          nil
          (box :width :fill :height 0.95 :bg :transparent))
        (box :width :fill :height sends-section-height :bg :transparent
          :min-container-height (strip-thresh (sends-min-strip-h clips?) in-group?))
        (strip-resize-divider (str "mixer-clip-split-" t.index) mx in-group?)
        (apply box
          (append
            (if (and (not mx) clips?)
              (list :width compact-fader-width :height (meter-section-height) :shrink 1 :min-height meter-section-min
                    :min-container-height (strip-thresh (meter-section-min-strip-h true) in-group?))
              (list :width compact-fader-width :flex 1 :shrink 1 :min-height meter-section-min
                    :min-container-height (strip-thresh (meter-section-min-strip-h clips?) in-group?)))
            (list (track-meter-control t :fill compact-fader-width))))
        (box :width 3.65 :height mod-port-row-height :h-align :center :v-align :center
          :min-container-height (strip-thresh (mod-ports-min-strip-h clips?) in-group?)
          (strip-button "M" #'t.muted :key (str "track-collapsed-mute-" t.index) :width 3.65 :height 0.62 :font-size 8.5
            :on-click (lambda (event) (activate-track-control) (toggle! t.muted))))
        (track-label-box t (str "track-collapsed-label-" t.index) 3.65
          :drag-type "track-badge"
          :drag-payload (dict :track t.index)
          (if (= strip-rename.track t)
            (track-rename-input t "track-collapsed-rename-input-" 3.65 9)
            (track-badge t (collapsed-label t)
              (str "track-collapsed-label-content-" t.index))))))))

;; ── Buses ──

(def bus-label (b)
  (if (main-bus? b) "Main" b.name))

(def bus-mute-label (b)
  (if (main-bus? b)
    "M"
    (match b.index
      1 "A"
      2 "B"
      _ (str b.index))))

;; The buses in display order: the main mix last.
(def display-buses ()
  (let ((all (buses)))
    (append (filter (lambda (b) (not (main-bus? b))) all) (filter main-bus? all))))

;; The tracks the viewed bank uses, then the buses, as LEFT / RIGHT walk
;; them.
(def channels ()
  (append (bank-tracks (scene-viewed-bank) (list)) (display-buses)))

(def current-channel ()
  (let ((bi eseq.seq-core-state/selected-bus)
        (all (buses)))
    (if (and (>= bi 0) (< bi (len all)))
      (nth all bi)
      (let ((shown (bank-tracks (scene-viewed-bank) (list))))
        (or (first (filter (lambda (t) t.in-selection) shown)) (first shown))))))

(def select-channel (delta)
  (let ((all (channels))
        (at (index-of all (current-channel)))
        (target (nth all (min (max (+ (max at 0) delta) 0) (- (max (len all) 1) 1))))
        (bus? (listed? target (buses))))
    (when target
      (clear-delete-target)
      (if bus?
        (do
          (seq-clear-selection)
          (set! eseq.seq-core-state/selected-bus target.index))
        (do
          (set! eseq.seq-core-state/selected-bus -1)
          (set! selection.track target)))))
  true)

(def select-prev-channel () (select-channel -1))

(def select-next-channel () (select-channel 1))

(def delete-selected-track ()
  (seq-delete-active-target))

;; BS/Delete: an armed delete target (an explicit click on a strip's delete
;; badge) wins; with nothing armed the handler declines the key so the
;; inherited sequencer keymap deletes the selected steps instead.
(def delete-key ()
  (if (seq-delete-active-target) true false))

(def handle-key (key text)
  (match key
    "ESC" (if resample-pick.active (do (cancel-group-resample-pick!) true) false)
    "LEFT" (select-prev-channel)
    "RIGHT" (select-next-channel)
    "BS" (delete-key)
    "Delete" (delete-key)
    _ false))

(def bus-strip (b &optional (mx nil))
  (let ((clips? (if mx (mx-clips? mx) (not (compact?)))))
    (box :key (str "bus-strip-" b.index)
      :width bus-strip-width :height (strip-height-in mx (bus-strip-height))
      ;; Bound selection state (eseq-4jv): a raw `selected-bus` read here
      ;; re-rendered every bus strip on each selection.
      :selected (eseq.seq-core-state/bus-selected-ref b)
      :muted #'b.muted
      :background-color :mixer-strip-bg
      :selected-background-color :mixer-strip-selected-bg
      :muted-background-color :mixer-strip-muted-bg
      :background "mixer-strip-footer"
      :footer-audible 1
      :footer-selected 0
      :footer :mixer-label-bg
      :footer-muted :mixer-label-bg
      :band-h mixer-strip-footer-height
      :border-width 2
      :corner-radius (eseq.seq-core-state/radius 16)
      :border-color :mixer-strip-border
      :selected-border-color :mixer-strip-selected-border
      :drop-hover-border-color :mixer-strip-selected-border
      :padding 0.20
      :drop-types (list "audio-effect" "effect-instance")
      :drop-meta (dict :kind "bus" :bus b.index)
      :on-drop (lambda (event) (drop-effect-on-bus event))
      :on-click (lambda (event) (select-bus b))
      :on-double-click (lambda (event) (show-fx-for-bus b))
      (v-stack :gap 0.08 :width :fill :height :fill
        (box :width :fill :min-container-height (output-min-strip-h clips?)
          (bus-output-dropdown b))
        (if mx
          (if (mx-devices? mx)
            (fill-slot (bus-device-list b mx))
            (if (mx-has-slot? mx) (fill-slot) nil))
          (if (compact?)
            nil
            (box :width :fill :flex 1 :shrink 1 :min-height 1.0 :bg :transparent)))
        (if (or mx (compact?))
          nil
          (box :width :fill :height 0.95 :bg :transparent))
        ;; Matches the track strips' Sends band so bus meters align level with tracks.
        (box :width :fill :height sends-section-height :bg :transparent
          :min-container-height (sends-min-strip-h clips?))
        (strip-resize-divider (str "mixer-clip-split-bus-" b.index) mx false)
        (apply box
          (append
            (meter-section-props mx clips? false)
            (list
              (h-stack :gap 0 :width :fill :height :fill :align :stretch
                (v-stack :gap 0.08 :align :center :justify :end :height :fill :width 3.0
                  (box :width :fill :min-container-height full-buttons-min-meter-h
                    (bus-buttons-vertical b nil))
                  (box :width :fill :max-container-height full-buttons-min-meter-h
                    (bus-buttons-compact b nil)))
                (box :flex 1 :height 1)
                (bus-meter-control b false mx)))))
        ;; Mix/Main is the graph output and has no external modulation inputs.
        ;; Every other bus has the same four backend inputs used by group buses.
        (box :width :fill :min-container-height (mod-ports-min-strip-h clips?)
          (if (main-bus? b)
            (box :height mod-port-row-height)
            (bus-mod-port-row b)))
        (button (bus-label b)
          :part "mixer/bus-name" :bus b
          :width :fill :height 0.88 :padding 0 :font-size 10
          :background-color :transparent
          :border-color :transparent
          :highlight-color :transparent
          :shadow-color :transparent
          :color :fg
          :on-click (lambda (event) (select-bus b))
          :on-double-click (lambda (event) (show-fx-for-bus b)))))))

;; Bus b's devices in the lower panel (its FX), every time.
(def show-fx-for-bus (b)
  (select-bus b)
  (eseq.seq-panels/seq-show-fx-lower-panel))

;; Mute and solo (and rack arm) as stacked squares beside the bus meter.
(def bus-buttons-vertical (b g)
  (let ((select-strip (lambda () (if g (select-group g) (select-bus b)))))
    (v-stack :gap 0.08 :align :center
      (strip-button (if g "M" (bus-mute-label b)) #'b.muted
        :key (if g (str "group-mute-" g.gid) nil)
        :width 3.0 :height 0.8 :font-size 9
        :bg :control-on-bg :active-bg :mixer-control-bg
        :idle-color :control-on-fg :color :dim
        :on-click (lambda (event) (select-strip) (toggle! b.muted)))
      (strip-button "S" #'b.soloed :key (if g (str "group-solo-" g.gid) nil)
        :width 3.0 :height 0.80 :font-size 8.5
        :on-click (lambda (event) (select-strip) (toggle! b.soloed)))
      (if (and g g.rack)
        (strip-button "R" #'g.armed :key (str "group-arm-" g.gid)
          :width 3.0 :height 0.8 :font-size 8.5
          :color :black :active-bg arm-color
          :on-click (lambda (event) (select-strip) (toggle! g.armed)))
        (nothing)))))

(def bus-buttons-compact (b g)
  (let ((select-strip (lambda () (if g (select-group g) (select-bus b)))))
    (v-stack :gap 0.06 :align :center
      (strip-button (if g "M" (bus-mute-label b)) #'b.muted
        :key (if g (str "group-mute-compact-" g.gid) nil)
        :width 3.0 :height 0.68 :font-size 7.5
        :bg :control-on-bg :active-bg :mixer-control-bg
        :idle-color :control-on-fg :color :dim
        :on-click (lambda (event) (select-strip) (toggle! b.muted)))
      (strip-button "S" #'b.soloed :key (if g (str "group-solo-compact-" g.gid) nil)
        :width 3.0 :height 0.58 :font-size 7.2
        :on-click (lambda (event) (select-strip) (toggle! b.soloed)))
      (if (and g g.rack)
        (strip-button "R" #'g.armed :key (str "group-arm-compact-" g.gid)
          :width 3.0 :height 0.58 :font-size 7.2
          :color :black :active-bg arm-color
          :on-click (lambda (event) (select-strip) (toggle! g.armed)))
        (nothing)))))

;; Mute and solo of bus b (a group's, with `g`). Mute is lit while the bus
;; passes audio, matching the track strips.
(def bus-buttons (b g)
  (let ((select-strip (lambda () (if g (select-group g) (select-bus b)))))
    (h-stack :gap 0.35
      (strip-button (if g "M" (bus-mute-label b)) #'b.muted
        :key (if g (str "group-mute-" g.gid) nil)
        :bg :control-on-bg :active-bg :mixer-control-bg
        :idle-color :control-on-fg :color :dim
        :on-click (lambda (event) (select-strip) (toggle! b.muted)))
      (strip-button "S" #'b.soloed :key (if g (str "group-solo-" g.gid) nil)
        :on-click (lambda (event) (select-strip) (toggle! b.soloed)))
      (if g
        ;; A rack owns a pad-play arm; a plain group is no input target.
        (if g.rack
          (strip-button "R" #'g.armed :key (str "group-arm-" g.gid) :color :black
            :active-bg arm-color
            :on-click (lambda (event) (select-strip) (toggle! g.armed)))
          (nothing))
        (box :width 2.1 :height 1.0)))))

;; --- Track groups -------------------------------------------------------

(def has-clips? (g)
  (> (len g.clips) 0))

;; Whether bus b backs a group (hidden from the ordinary bus list).
(def group-bus? (b)
  (> (len (filter (lambda (g) (= g.bus b)) (groups))) 0))

;; The flat mixer render-item list (eseq.drum-rack-v2's group topology):
;; loose tracks, collapsed ones included (as narrow badges), and top-level
;; group containers, each anchored at its lowest member position (visual
;; contiguity without reindexing the track list). A group that has claimed no
;; track yet (an empty rack: its pads are lazy) follows the tracks — the grid
;; does the same; a rack drawn inside a plain group is its container's.
(def render-order () (eseq.drum-rack-v2/render-items true))

(def select-group (g)
  (when g.bus (select-bus g.bus)))

(def select-group-delete-target (g)
  (select-group g)
  (set! g.delete-target true))

;; Sized so column + the v-stack gap + the meter box equal the spacer-plus-
;; 8.1 meter box a clipless group strip has: the meters stay level. Past the
;; visible rows the list scrolls, following the playing clip the way the
;; session-view package follows a track's effective clip: only a changed row
;; scrolls, so a manual scroll in between holds. A launch re-renders this
;; column alone (the follow row); the play glyphs only repaint.
;; The clip column and its stop bar: stop silences the rack in the current
;; scene (its clip pointer cleared), at the launch quantize boundary; dimmed
;; while the current scene plays no clip of it.
;; `height` (a styled strip with its devices under the clips): the pads at
;; that height instead of filling.
(def rack-clip-area (g &optional (mx nil) (height nil))
  (v-stack :gap 0 :width :fill :height (if (and mx (not height)) :fill nil)
    (if mx
      (if height
        (box :width :fill :height height (rack-clip-column g mx))
        (fill-slot (rack-clip-column g mx)))
      (rack-clip-column g))
    (subtree :key (str "mixer-rack-clip-stop-" g.gid)
      (clip-stop-bar (str "rack-clip-stop-" g.gid) (not (= g.rack-clip nil))
        (lambda ()
          (when g.rack-clip
            (activate-track-control)
            (silence-rack! g)))
        (if mx 1.0 nil)))))

(def rack-clip-cols 4)

;; The rack's clips, as pads the size of its members' clip pads.
(def rack-clip-column (g &optional (mx nil))
  (subtree :key (str "rack-clip-column-sub-" g.gid)
    (let ((playing g.rack-clip)
          (k (clip-cell-scale)))
      (box :key (str "rack-clip-column-" g.gid)
        :width :fill :height (if mx :fill (- (clip-area-height) 0.1)) :align :top :padding 0.15
        (scroll :key (str "rack-clip-scroll-" g.gid) :width :fill :height :fill
          :center-row (if playing (* (floor (/ playing.index rack-clip-cols)) k) -1)
          :center-span k
          (grid :cols rack-clip-cols :col-width (* 2.0 k) :row-height (* 1.0 k) :align :center
            (each g.clips |rc|
              (apply box
                (append
                  (list
                    :key (str "mixer-rack-clip-" g.gid "-" rc.cid)
                    :debug-name "mixer-rack-clip-cell"
                    :width (* 1.90 k) :height (* 0.95 k)
                    :on-click (lambda (event) (launch-rack-clip! rc))
                    :on-right-click (lambda (event) (open-clip-pad-menu event nil rc)))
                  (clip-pad-props g.color #'rc.active false))))))))))

;; The group's own channel slot (collapse toggle + name) shown at the left of
;; the container, over the container color. It matches a bus strip's width so
;; the full rack mute/solo/arm row has room without crowding the container.
;; Meter, fader, mute and solo are the group's bus; selecting or dragging
;; them selects that bus. With the clip column above, the meter gives up the
;; spacer that kept it level.
;; The slot's v-stack gap, which its clip-growth spacer must know.
(def group-header-slot-gap 0.175)

(def group-header-slot (g &optional (mx nil))
  (let ((b g.bus)
      (bus-idx (if b b.index -1))
      (clips? (if mx (mx-clips? mx) (not (compact?))))
      ;; Compact mode has no clip area for the column to stand in; a styled
      ;; strip shows it in its filling slot.
      (show-clips (and clips? (has-clips? g))))
    (box :key (str "group-bus-strip-" bus-idx)
      :width 10.2 :height (strip-height-in mx (group-bus-strip-height))
      :padding 0
      :background-color :transparent
      ;; A click anywhere off its controls selects the group and shows its
      ;; devices (its bus FX), like its badge's double-click.
      :on-click (lambda (event) (eseq.sequencer/show-fx-for-group g))
      :drop-hover-border-color :mixer-strip-selected-border
      :drop-types (if b
        (list "sample" "instrument" "instrument-preset" "audio-effect" "effect-instance")
        (list))
      :drop-meta (dict :kind "bus" :bus bus-idx)
      :on-drop (lambda (event) (drop-on-group-header event g))
      (v-stack :gap 0.08 :width :fill :align :center :height :fill
        (box :width :fill :min-container-height (output-min-strip-h clips?)
          (bus-output-dropdown b))
        ;; Where a plain track strip shows its pattern grid, a clip-bearing
        ;; rack shows its clip run vertically (§6.2). Everything else keeps the
        ;; flexible spacer that levels the meters.
        (if mx
          (if (and b (mx-devices? mx))
            (if show-clips
              (v-stack :gap 0.2 :width :fill :flex 1.3 :shrink 1
                (rack-clip-area g mx stacked-clips-height)
                (box :width :fill :flex 1 :shrink 1 :bg :transparent (bus-device-list b mx)))
              (fill-slot (bus-device-list b mx)))
            (if show-clips
              (fill-slot (rack-clip-area g mx))
              (if (mx-has-slot? mx) (fill-slot) nil)))
          (if show-clips
            (box :width :fill :flex 1 :shrink 1 :min-height 1.0 :bg :transparent
              (rack-clip-column g true))
            (if (compact?)
              nil
              (box :width :fill :flex 1 :shrink 1 :min-height 1.0 :bg :transparent))))
        (if (or mx (compact?))
          nil
          (if show-clips
            (subtree :key (str "mixer-rack-clip-stop-" g.gid)
              (clip-stop-bar (str "rack-clip-stop-" g.gid) (not (= g.rack-clip nil))
                (lambda ()
                  (when g.rack-clip
                    (activate-track-control)
                    (silence-rack! g)))
                0.95))
            (box :width :fill :height 0.95 :bg :transparent)))
        (box :width :fill :height sends-section-height :bg :transparent
          :min-container-height (sends-min-strip-h clips?))
        (strip-resize-divider (str "mixer-clip-split-group-" g.gid) mx false)
        (if b
          (apply box
            (append
              (meter-section-props mx clips? false)
              (list
                (h-stack :gap 0 :width :fill :height :fill :align :stretch
                  (v-stack :gap 0.08 :align :center :justify :end :height :fill :width 3.0
                    (box :width :fill :min-container-height full-buttons-min-meter-h
                      (bus-buttons-vertical b g))
                    (box :width :fill :max-container-height full-buttons-min-meter-h
                      (bus-buttons-compact b g)))
                  (box :flex 1 :height 1)
                  (bus-meter-control b true mx)))))
          (apply box (meter-section-props mx clips? false)))
        (box :width :fill :min-container-height (mod-ports-min-strip-h clips?)
          (if b (bus-mod-port-row b) (box :height mod-port-row-height)))
        (box :width :fill :height 0.88 :padding 0
          :background-color :transparent
          :key (str "group-badge-" g.gid)
          ;; Drag a top-level group's badge to move its block (eseq-ssd6).
          :drag-type (eseq.drum-rack-v2/group-drag-type g)
          :drag-payload (dict :gid g.gid)
          :on-click (lambda (event) (select-group-delete-target g))
          :on-double-click (lambda (event) (eseq.sequencer/show-fx-for-group g))
          :on-right-click (lambda (event) (open-strip-menu event nil g))
          (h-stack :gap 0.2 :align :center
            (box :width 0.15)
            (box :background "disclosure-button"
              :width 1.4 :height 0.7
              :collapsed g.collapsed
              :stroke-width 0.1
              :surface-alpha 0.35
              :col 0.1
              :on-click (lambda (event)
                (select-group g)
                (toggle! g.collapsed)))
            (box :width 0.05)
            (if (= strip-rename.group g)
              (group-rename-input g)
              (apply label (substring g.name 0 (name-chars 10))
                :key (str "group-name-label-" g.gid)
                :font-size 11
                :height 0.75
                :v-align :center
                :h-align :center
                :color :black
                bare-text))))))))

(def drop-new-track-into-group (event g)
  (let ((payload event.payload)
        (path payload.path)
        (name payload.name))
    (select-group g)
    (match event.drag-type
      "instrument-preset" (eseq.browser/drop-preset-new-track payload g.gid)
      ;; The builtin add-track host commands take no :group-id (a rack even
      ;; creates its own group), so a builtin dropped on a group header is
      ;; refused rather than silently landing outside the group (eseq-mj8).
      "instrument"
      (if (= payload.kind "builtin-instrument")
        (status "Builtin instruments cannot be added inside a group")
        (if name
          (do
            (eseq.browser/show-loading! name)
            (host-command "add-track-instrument" (dict :name name :group-id g.gid)))
          (status "Drop an instrument, not a folder")))
      _
      (if path
        (host-command "add-track-sample"
          (dict :path path :group-id g.gid :preserve-browser-context true))
        (status "Drop a sample file, not a folder")))))

(def drop-on-group-header (event g)
  (if (or (= event.drag-type "audio-effect") (= event.drag-type "effect-instance"))
    (drop-effect-on-bus event)
    (drop-new-track-into-group event g)))

(def track-strip-of (t &optional (mx nil))
  (if t.collapsed
    (track-collapsed-strip t mx)
    (if t.module (module-strip t mx) (track-strip t mx))))

;; A group rendered as a real container: a colored box wrapping the group's
;; channel slot and its member strips, with a top spacer so the color shows
;; above the contained tracks.
;; A kit the viewed bank switches off (docs/rig-spec.md §6): its pads leave
;; the bank's mixer (eseq-ka5t.10) but the kit stays, a dimmed, collapsed
;; strip, so the way back on is always visible: its power dot turns the kit
;; back on in the viewed bank. A click elsewhere selects the kit and shows
;; its drum rack in *fx*; its menu has "Turn kit on in bank C".
(def parked-kit-strip (g &optional (mx nil))
  (box :key (str "parked-kit-strip-" g.gid)
    :debug-name "parked-kit-strip"
    :width 4.7 :height (strip-height-in mx (group-bus-strip-height))
    :corner-radius (eseq.seq-core-state/radius 16)
    :padding 0.3
    :background-color (color-rgba g.color 0.22)
    :border-width 2
    :border-color :mixer-strip-border
    :on-click (lambda (event) (eseq.sequencer/show-fx-for-group g))
    :on-right-click (lambda (event) (open-strip-menu event nil g))
    (v-stack :gap 0.4 :align :center
      (box :width 0 :height 0.4)
      (bank-power-toggle (str "parked-kit-power-" g.gid) :off
        (lambda () (eseq.drum-rack-v2/set-kit-in-viewed-bank! g true)))
      (apply label (substring g.name 0 6)
        :key (str "parked-kit-name-" g.gid)
        :font-size 9 :h-align :center :v-align :center
        :color :dim
        bare-text)
      (apply label "off"
        :key (str "parked-kit-off-" g.gid)
        :font-size 8 :h-align :center :v-align :center
        :color :dim
        bare-text))))

(def group-container (g viewed &optional (mx nil))
  (if (eseq.drum-rack-v2/kit-off-in-viewed-bank? g)
    (parked-kit-strip g mx)
    (live-group-container g viewed mx)))

(def live-group-container (g viewed &optional (mx nil))
  (let ((c g.color))
    (box
      :height :fill
      :corner-radius (eseq.seq-core-state/radius 8)
      :padding 0.22
      ;; Selection is a bound state, not a computed color (eseq-4jv): the
      ;; selected look keeps a constant border width so it never relayouts.
      :selected (eseq.seq-core-state/group-selected-ref g)
      :background-color :mixer-strip-bg
      :selected-background-color :mixer-strip-selected-bg
      :background "mixer-strip-footer"
      :footer-audible 1
      :footer-selected #'g.delete-target
      :footer c
      :footer-muted c
      :band-h mixer-strip-footer-height
      :border-width 2
      :border-color :mixer-strip-border
      :selected-border-color :mixer-strip-selected-border
      :drop-hover-border-color :mixer-strip-selected-border
      :drop-types (let ((base (if g.rack
                                (eseq.drum-rack-v2/with-kit-drop-type eseq.drum-rack-v2/reorder-drag-types)
                                eseq.drum-rack-v2/reorder-drag-types)))
                    (if g.bus (append base (list "effect-instance")) base))
      :drop-meta (dict :kind "group" :gidx g.index)
      :on-drop (lambda (event) (drop-track-into-group event g))
      :on-click (lambda (event) (select-group g))
      (h-stack :gap 0.0 :align :stretch :height :fill
        (group-header-slot g mx)
        (if g.collapsed
          (nothing)
          (v-stack :gap 0.0 :height :fill
            (box :width :fill :height 0.44 :bg :transparent)
            (h-stack :gap 0.1 :align :stretch :flex 1 :shrink 1
              ;; Only what the viewed bank uses (docs/rig-spec.md §9).
              (each (eseq.drum-rack-v2/bank-members g viewed) |t|
                (subtree :key (str "mixer-v2-track-" t.index)
                  (track-strip-of t mx)))
              ;; Child racks draw as their own container inside this block —
              ;; collapsed, that is a single header strip; expanded, the rack
              ;; header plus its members (docs/drum-rack-v2-spec.md).
              (each (eseq.drum-rack-v2/bank-racks g viewed) |child|
                (subtree :key (str "mixer-v2-group-" child.gid)
                  (group-container child viewed mx))))
            ;; Breathing room between member strips and the container's
            ;; colored floor bar (`mixer-group-footer`).
            (box :width :fill :height 0.16 :bg :transparent)))))))

(def render-item (item &optional (mx nil))
  (let ((g (get item :group))
        (t (get item :track)))
    (if g
      (subtree :key (str "mixer-v2-group-" g.gid)
        (group-container g (get item :viewed) mx))
      (subtree :key (str "mixer-v2-track-" t.index)
        (track-strip-of t mx)))))

(def sample-drop-zone ()
  (box :key "sample-drop-zone" :part "mixer/drop-zone"
    :width 11.8 :height :fill
    :background-color :buffer-bg
    :drop-hover-background-color :mixer-control-bg
    :border-width 2
    :border-color :mixer-strip-border
    :drop-hover-border-color :mixer-strip-selected-border
    :corner-radius (eseq.seq-core-state/radius 16)
    :padding 0.5
    :align :center
    :drop-types (list "sample" "instrument" "instrument-preset" "sound" "kit" "track-badge")
    :drop-meta (dict :kind "new-sample-track")
    :on-drop (lambda (event) (drop-sample-new-track event))
    (label "Drop sounds here"
      :font-size 9.5
      :color :gray
      :bg :transparent)))

;; ── Patch-editor mixer slot ──
;; One compact channel strip for the current track: volume/meter,
;; mute/solo/arm, and the name badge. No clip grid, output routing,
;; sends, or mod ports — those stay in the full *mixer* buffer.

;; What the poly / voices controls edit: on a drum rack the selected slot
;; (its playback polyphony is per slot), else the track.
(def rack-slot-device (t)
  (let ((rack (first t.devices))
        (slot selection.rack-slot))
    (if (and t.rack rack (>= slot 0)) (nth rack.devices slot) nil)))

(def voices-of (t)
  (let ((d (rack-slot-device t)))
    (if d d.voices t.max-polyphony)))

(def poly-of? (t)
  (let ((d (rack-slot-device t)))
    (if d (> d.voices 1) t.poly)))

(def set-voices! (t v)
  (eseq.seq-core-state/cool-off-follow)
  (let ((d (rack-slot-device t)))
    (if d (set! d.voices v) (set! t.max-polyphony v))))

(def toggle-poly! (t)
  (eseq.seq-core-state/cool-off-follow)
  (let ((d (rack-slot-device t)))
    (if d
      (set! d.voices (if (> d.voices 1) 1 6))
      (toggle! t.poly))))

(def patch-mixer-strip (t)
  (track-frame t 10.0 10.7 2 16 (list)
    (v-stack :gap 0.35 :align :right
      ;; poly/voices — the same track settings the *track* buffer's parameter
      ;; panel edits, surfaced here so a patch can be auditioned in mono
      ;; without leaving the patch editor.
      (subtree :key (str "patch-mixer-strip-poly-" t.index)
        (let ((poly (poly-of? t)))
          (box :width :fill :height 3
            (h-stack :gap 0.7 :align :center
              (v-stack :align :center :gap 0.34
                (label "poly" :font-size 8 :color :dim :bg :transparent)
                (button (if poly "ON" "OFF") :width 3.2 :height 1.3
                  :background-color (if poly :control-on-bg :poly-off-bg)
                  :border-color :none
                  :font-size 11
                  :color (if poly :control-on-fg :poly-off-fg)
                  :on-click |x y r| (toggle-poly! t)))
              (v-stack :align :center :gap 0.5
                (label "voices" :font-size 8 :color :dim :bg :transparent)
                (number-picker :value (voices-of t) :min 1 :max 16 :decimals 0
                  :noui false :font-size 8 :text-color :white
                  :background-color :mixer-strip-bg
                  :border-color :none
                  :on-change (lambda (v) (set-voices! t v))
                  :width 3.4 :height 1.15))))))
      (h-stack
        (box :width 3.5)
        (track-meter-control t fader-rows compact-fader-width))
      (subtree :key (str "patch-mixer-strip-buttons-" t.index)
        (h-stack
          (strip-buttons t)))
      (subtree :key (str "patch-mixer-strip-label-" t.index)
        (strip-label t)))))

;; The patch mixer has no keys of its own; it takes the shared sequencer keymap.
(set-buffer-mode-for "*patch-mixer*" "eseq.sequencer-keys/sequencer-keys")
(effect-buffer "*patch-mixer*"
  (box :padding 0.2
    (let ((t selection.track))
      (subtree :key (str "patch-mixer-track-" (if t t.index -1))
        (when t (patch-mixer-strip t))))
    (track-context-menu)))

;; The *mixer* buffer keeps its name (the host keys delete-target routing on
;; it) but its whole body is one overridable
;; function, so a package can replace the strip-per-track view with its own
;; (e.g. a grid of compact channels) via (override eseq.mixer/mixer-body …).
(def mixer-body ()
  (v-stack :width :fill :height :fill :gap 0
    (when resample-pick.active
      (group-resample-pick-banner))
    (h-stack :padding 0.2 :gap 1.5 :flex 1 :shrink 1 :width :fill :height :fill :align :stretch
      (h-stack :gap 0.2 :height :fill :align :stretch
        (each (render-order) |item|
          (render-item item)))
      (sample-drop-zone)
      (h-stack :gap 0.5 :height :fill :align :stretch
        (each (display-buses) |b|
          (subtree :key (str "mixer-v2-bus-" b.index)
            (if (group-bus? b)
              (nothing)
              (bus-strip b))))
        (track-context-menu)
        (clip-pad-context-menu)
        (audio-clip-context-menu)
        (subtree :key "mixer-param-plock-menu" (pc/param-plock-context-menu "mixer"))))))

(effect-buffer "*mixer*"
  (mixer-body))

;; Append a copy of track t (its Sound, every scene's lane, mixer and
;; links), in its group, as one undo step.
(def duplicate-track (t)
  (host-command "duplicate-track" (dict :track t.index)))

;; Cmd+D / Ctrl+D in the mixer: a track armed by its label duplicates;
;; otherwise the armed track pattern clones.
(def seq-duplicate ()
  (let ((armed (find (lambda (t) (seq-delete-target? :mixer-track (dict :track t.index)))
                     (tracks))))
    (if armed
      (duplicate-track armed)
      (seq-clone-active-track-pattern))))

;; Ctrl+G / Cmd+G — fold the multi-selected tracks into a new group.
(def group-selected ()
  (host-command "group-selected-tracks" (dict))
  true)

;; Global grouping dispatcher. Multi-selection is shared across the sequencer
;; UI, so both shortcuts work from any tile that accepts global UI shortcuts.
(def seq-ctrl-g ()
  (if (>= (len selection.tracks) 2)
    (group-selected)
    (status "Select 2+ tracks to group")))

(define-mode "seq-mixer-mode" :read-only true :live-keys true :on-key "handle-key"
  :inherit "eseq.sequencer-keys/sequencer-keys")
(def paste-effect ()
  (seq-paste-effect))
(def copy-selected-clip ()
  (let ((t (current-track)))
    (when t
      (if (= t.instrument-type "audio")
        (let ((shown (and (map? t.audio-session) (get t.audio-session :shown))))
          (when (and shown (> shown 0))
            (host-command "audio-clip-copy" (dict :track t.index :id shown))))
        (let ((active (find (lambda (c) c.active) t.cells)))
          (when active
            (copy-track-pattern-cell active)))))))
(mode-bind-key "seq-mixer-mode" "LEFT" "select-prev-channel")
(mode-bind-key "seq-mixer-mode" "RIGHT" "select-next-channel")
(mode-bind-key "seq-mixer-mode" "s-c" "copy-selected-clip")
(mode-bind-key "seq-mixer-mode" "s-v" "paste-effect")
(mode-bind-key "seq-mixer-mode" "C-S-v" "paste-effect")
(set-buffer-mode-for "*mixer*" "seq-mixer-mode")
