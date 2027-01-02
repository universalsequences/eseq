;; ui/browser.lisp — Sample browser mode for Metal Sequencer
;; C-x s to open, type to filter, Enter to audition, +/= to add track, q to quit
;; Uses tree widget inside scroll container for hierarchical browsing.

(module eseq.browser)
;; Compile-time edge (spec §4): the shared defstate keyspace + compat
;; aliases must exist before this unit's readers compile.
(import eseq.seq-core-state)
;; The views rail: in it the browser is narrow, so its tabs become a row of
;; icons above the search field.
(import eseq.seq-layout :as layout)

;; Host state comes from the kinds (kind-bindings spec §13 stage 8): the
;; sidebar's track, instrument and presets (`browser`), the editor
;; (`editor`), the current track (`selection.track`). The view's own state
;; is the `:key ()` singletons below; the host reaches them through a local
;; (`(let ((v eseq.browser/browser-view)) (set! v.tab "samples"))`) or the
;; exported helpers (`show-loading!`, `clear-editor-name!`,
;; `show-browser-tab!`, `mark-auditioned!`).

(import eseq.track-collapse)
(import eseq.drum-rack-v2)
(import eseq.view-kit :refer (open-menu! menu-of listed? find nothing palette-color-names track-palette))
(import eseq.preview-strip :refer (sync-preview! toggle-preview! preview-strip))
(import eseq.kinds :refer (track tracks scenes groups project selection browser banks
                           instance-row activate-instance-like-bank! purge-unused-instances!))
(import eseq.bank-power :refer (instance-bank-state bank-power-hint))
(import eseq.instance-frame :refer (instance-viewed-state instance-power-menu-label
                                    toggle-instance-in-viewed-bank!))
(import eseq.scene-banks :refer (scene-viewed-bank scene-viewed-bank-id))
(import eseq.effects.pad-variants :as pv)
(import eseq.project-browser :refer (peek-mode? peek-project! peek-open? peek-mode-button peek-panel))
(import eseq.file-dialogs :refer (open-confirm))

(export browser-view
        rail-tab-column
        sample-pick
        sample-preview
        instrument-pick
        editor-draft
        kit-save
        preset-save
        package-menu
        instrument-menu
        project-menu
        package-draft
        instance-rename
        show-loading!
        clear-editor-name!
        show-browser-tab!
        mark-auditioned!
        open-project-save
        open-project-browser
        new-project
        drop-instrument-new-track
        drop-instrument-on-track
        drop-sample-on-track
        drop-sound-on-track
        audio-clip-drag?
        drop-audio-clip-to-sampler
        add-sampler-track
        open-device-picker
        add-rack-track
        add-layer-rack-track
        audition
        select-sample
        pick-sample-category
        select-pack
        toggle-origin
        show-region-parent
        sample-menu
        open-sample-menu
        sample-pack-command
        open-add-to-sample-pack
        add-to-sample-pack
        palette-sample-pack-choices
        sample-collection
        set-menu-sample-collection
        sample-context-menu
        collections-in-use
        collection-panel
        select-collection
        activate-sample
        sample-selected-path
        add-selected-rack-layer
        select-tab
        set-search-filter
        next-tab
        active-tree-key
        list-contains?
        select-audio-effect
        fork-selected-audio-effect
        enter-new-effect-editor
        activate-audio-effect
        select-midi-effect
        activate-midi-effect
        search-header
        create-items
        add-builtin-instrument-track
        select-create-item
        focus-create-item
        fork-selected-instrument
        drop-instrument-on-folder
        drop-audio-effect-on-folder
        enter-kit-save
        drop-preset-on-sounds
        tab-rail
        sample-browser-widget
        active-tab-panel
        tabbed-content
        enter-preset-save
        preset-save-payload
        load-preset
        preview-preset
        end-preset-preview
        browser-preset-items
        browser-loaded-preset
        build-widgets
        refresh-buffer
        stem-jobs-changed
        nest-song-stems
        sample-browser-here
        ;; Packages tab rows (instance-kinds spec §8.3); exported for the
        ;; host-command tests in src/ui/state_values/tests.rs.
        activate-package-item
        set-package-filter
        toggle-package-tag
        clear-package-tags
        open-package-menu
        package-menu-actions
        select-package-menu-action
        set-project-filter
        toggle-project-tag
        clear-project-tags
        toggle-project-star
        open-project-menu
        open-project-tags-palette)

;; ── The lists' look ──
;; Every tree of the browser: tight rows, the theme's zebra stripe, and names
;; a step down from the brightest text so a selected row stands out.
(def browser-row-height 1.25)
(def browser-row-font 12)
(def browser-row-alt :tree-row-alt-bg)
(def browser-row-fg :widget-label-fg)

;; ── State ──

;; The sidebar: the tab it shows, its mode ("audition", or "create-sampler"
;; while a sample picks a new track), the search boxes (the tab's, and
;; the preset list's), and `revision`, which `refresh-buffer` bumps so the
;; trees read from disk (packages, saved instruments) list again.
(def-kind browser-view
  :key ()
  :state ((tab "instruments")
          (mode "audition")
          (search "")
          (preset-search "")
          ;; Each tab's search text, kept while another tab is showing.
          ;; Each entry is {:tab name :search text}.
          (tab-searches (list))
          ;; What the Sounds tab lists: "all", "sounds" or "kits".
          (sound-filter "all")
          ;; Sections of the Sounds tab's "all" list folded shut, by name
          ;; ("kits", "sounds").
          (sound-folds (list))
          ;; The collection the "collection" tab lists, as a track-palette
          ;; color index.
          (collection -1)
          ;; Moves when a row's collection changes (the colors live in the
          ;; host's collections.json): read it to re-list.
          (collections-epoch 0)
          ;; What the Packages tab lists: "all", "modules", "panels" or "packages".
          (package-filter "all")
          ;; Selected tag filters in the Packages tab.
          (package-tags (list))
          ;; Sections of the Packages tab's "all" list folded shut ("modules",
          ;; "panels", "packages").
          (package-folds (list))
          ;; Bumped when the user adds or removes a package/module tag so the
          ;; listing reads `package_tags.json` again.
          (package-tags-epoch 0)
          ;; What the Projects tab lists: "all" or "starred".
          (project-filter "all")
          ;; Selected tag filters in the Projects tab.
          (project-tags (list))
          ;; Bumped when a project's star or tags change so the listing
          ;; reads `project_meta.json` again.
          (projects-meta-epoch 0)
          ;; Panels provider set by ui/main.lisp: (dict :count fn :render fn).
          (packages-panels :any :default nil)
          (revision 0)))

;; The Samples tab: the tag and origin filters, the filter drawers that are
;; open, the list's order ("name", "name-desc", "added", "added-desc": see
;; `SampleSort::parse`), the sample the tree selected and the one last
;; auditioned, and the shown track and sample the filters were last reset
;; for (`sync-track-search`).
(def-kind sample-pick
  :key ()
  :state ((tags '())
          (origins '())
          ;; First-class sample type: "library" ("Sample", default),
          ;; "made/slice" ("Slices", including saved regions), or
          ;; "made/resample" ("Resamples").
          (category "library")
          (drawers '("type" "tags"))
          ;; "list", or a source kind ("record", "pack", "gear") whose
          ;; sources are shown as a grid of covers in place of the list.
          (view "list")
          ;; True while the list is showing an album opened from the covers:
          ;; its header's back arrow then returns to them.
          (from-covers false)
          (sort "name")
          ;; The covers' own order: "year-desc", "year", "added-desc",
          ;; "added", "name" or "name-desc".
          (cover-sort "year-desc")
          (sample "")
          (auditioned "")
          (shown-track track :default nil)
          (shown-sample "")))

;; The preview strip below the samples tree (Ableton-style): the sample the
;; tree cursor last landed on and its waveform-buffer map from
;; `seq-sample-waveform` (false while nothing decodable is focused), cached
;; so the strip's build path never decodes. While `auto` (the headphone
;; toggle) is on, landing on a sample also plays it once. A region (a sample
;; saved from a sampler's range) carries where it came from
;; (`seq-sample-region`); jumping to its parent shows the parent with the
;; region's span highlighted.
(def-kind sample-preview
  :key ()
  :state ((path "")
          (buffer :any :default false)
          (auto false)
          (region :any :default nil)
          ;; What the previewed sample is from (`seq-sample-source`): its
          ;; record, the video it was recorded off, or nil.
          (source :any :default nil)
          (tags :any :default (list))
          (span :any :default nil)))

;; The Instruments and Audio FX tabs: the saved-instrument tier filter, the
;; favorites chip, the instrument and custom effect last highlighted (Fork
;; acts on them: the tree has no context menu, so the action lives in the
;; toolbar, docs/instrument-fork-spec.md §3.5), and the saved instrument
;; being loaded (its row spins).
(def-kind instrument-pick
  :key ()
  :state ((origin "")
          (favorites-only false)
          (favorites-epoch 0)
          (instrument "")
          (audio-effect "")
          (loading "")
          ;; Selected tag filters (all-of; docs/instrument-tags-spec.md) and
          ;; which tag accordions are open ("role", "synthesis",
          ;; "character", "tags").
          (tags '())
          (drawers '("role"))
          ;; Bumped when the user adds or removes an instrument/preset tag
          ;; so the tree and the accordions list again.
          (tags-epoch 0)))

;; The instrument / effect editor's Save-as name.
(def-kind editor-draft
  :key ()
  :state ((name "")))

;; Kit saves are initiated by the drum rack's FX-panel header, but completed
;; here so naming and browser placement are explicit before anything is
;; written. `scenes`: the project scenes whose rack clip travels in the kit,
;; as scene indices (rack-clips spec 7.2; the command's address).
(def-kind kit-save
  :key ()
  :state ((open false)
          (name "")
          (group-id -1)
          (scenes '())))

(def-kind preset-save
  :key ()
  :state (;; The rack slot whose instrument preset is being saved, or -1
          ;; for the selected track's own (or whole-rack) preset.
          (rack-slot -1)))

;; The Packages tree's context menu and the Instruments tree's (the row each
;; was opened on), the inline New Package field, and the inline rename of a
;; kind instance row (instance-kinds spec §8.3; `target` is its instance id,
;; the rename command's address, -1 while none).
(def-kind package-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (item :any :default nil)
          (all-tags :any :default '())))

;; The samples list header's ⋯ menu: what the list is ordered by.
(def-kind sample-sort-menu
  :key ()
  :state ((open false)
          (at :point :default nil)))

;; A sample row's context menu: the row, and the path targeted by the
;; "Add to Sample Pack" command palette stage when opened from the menu.
(def-kind sample-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (item :any :default nil)
          (pack-target "")))

(def-kind preset-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (item :any :default nil)))

(def-kind instrument-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (item :any :default nil)))

(def-kind project-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (item :any :default nil)))

(def-kind package-draft
  :key ()
  :state ((open false)
          (name "")))

(def-kind instance-rename
  :key ()
  :state ((target -1)
          (draft "")))

(def source-buffer "")

;; The saved instrument being loaded: its tree row spins until the host
;; clears it (`(show-loading! "")`).
(def show-loading! (name)
  (set! instrument-pick.loading name))

(def clear-editor-name! ()
  (set! editor-draft.name ""))

;; Shows tab `name`, keeping the searches (`select-tab` clears them).
(def show-browser-tab! (name)
  (set! browser-view.tab name))

;; Marks `path` as the sample the browser itself loaded, so the sidebar's
;; next sync keeps its filters (`sync-track-search`).
(def mark-auditioned! (path)
  (set! sample-pick.auditioned path))

;; The track at position i (a drop target's address), or nil.
(def track-at (i)
  (if (= i nil) nil (if (>= i 0) (track i) nil)))

;; Whether track t plays an instrument of `type` (track.instrument-type).
(def instrument-type? (t type)
  (and t (= t.instrument-type type)))

(def replaceable? (t)
  (and t (eseq.track-collapse/replaceable-type? t.instrument-type)))

(def no-tracks? ()
  (= (len (tracks)) 0))

;; Track t's position (the current track by default), the host commands'
;; address (0 with none).
(def current-index (&optional (t selection.track))
  (if t t.index 0))

(def audition-mode? ()
  (= browser-view.mode "audition"))

(def track-type-mode? ()
  (or (= browser-view.mode "track-type")
    (and (no-tracks?) (= browser-view.mode "audition"))))

(def create-sampler-mode? ()
  (= browser-view.mode "create-sampler"))

(def project-browser-mode? ()
  (= browser-view.mode "project-browser"))

(def create-mode? ()
  (or (track-type-mode?) (create-sampler-mode?)))

(def mode-label ()
  (if (audition-mode?) "audition" "create"))

(def sync-track-search ()
  (let ((track-changed (not (= sample-pick.shown-track browser.track)))
        (sample-changed (not (= sample-pick.shown-sample browser.sample))))
  (if (or track-changed sample-changed)
    (do
      (set! sample-pick.shown-track browser.track)
      (set! sample-pick.shown-sample browser.sample)
      (if (and (audition-mode?) (= browser.instrument-kind "sampler"))
        (do
          (set! sample-pick.sample browser.sample)
          (if (and (or sample-changed track-changed) (= sample-pick.auditioned browser.sample))
            (set! sample-pick.auditioned "")
            (do
              (set! sample-pick.auditioned "")
              (if (= browser-view.tab "samples")
                (set! browser-view.search ""))
              (set! sample-pick.tags
                (if (= browser.sample "")
                  (list)
                  (seq-sample-tags-for-path browser.sample)))))))))))

(def reset-to-audition ()
  (set! browser-view.mode "audition")
  (set! browser-view.search "")
  (set! sample-pick.tags (list)))

(def leave-create-mode ()
  (set! browser-view.mode "audition")
  (set! browser-view.search "")
  (set! sample-pick.tags (list)))

(def open-device-picker ()
  (set! browser-view.search "")
  (set! browser-view.mode "audition")
  (set! browser-view.tab "instruments")
  (if eseq.seq-core-state/samples-sidebar-visible
    nil
    (eseq.seq-panels/seq-toggle-samples-sidebar)))

(def enter-create-track-mode ()
  (set! browser-view.search "")
  (set! browser-view.mode "audition")
  (set! browser-view.tab "instruments"))

(def toggle-create-track-mode ()
  (enter-create-track-mode))

(def enter-create-sampler-mode ()
  (set! browser-view.search "")
  (set! sample-pick.tags (list))
  (set! browser-view.mode "create-sampler")
  (set! browser-view.tab "samples")
  (status "Create sampler track: choose a sample"))

(def open-project-browser ()
  (set! browser-view.search "")
  (set! browser-view.mode "audition")
  (set! browser-view.tab "projects"))

;; Saving a named project writes it directly; an unnamed project opens the
;; File-menu name modal (eseq.file-dialogs) instead of a sidebar mode.
(def open-project-save ()
  (host-command "project-save-open" (dict :mode "save")))

(def new-project ()
  (host-command "new-project" (dict))
  (set! browser-view.search "")
  (set! browser-view.tab "projects")
  (status "New project"))

(def add-instrument-track (name &optional (preset ""))
  (show-loading! name)
  (host-command "add-track-instrument"
    (if (= preset "") (dict :name name) (dict :name name :preset preset)))
  (eseq.seq-panels/seq-show-fx-lower-panel)
  (status (if (= preset "") (str "Loading instrument: " name) (str "Loading preset: " preset))))

;; i: the track's position (a drop target's address). The swap applies to
;; the viewed bank only (:bank-id): when another bank plays the track, the
;; host keeps that bank's device (docs/rig-spec.md §4).
;; `preset` (optional) loads with the instrument; on a track already running
;; the instrument the host only switches the preset.
(def swap-track-instrument (i name preserve-track-selection &optional (preset ""))
  (if (or (= name nil) (= name ""))
    (status "Drop an instrument, not a folder")
    (if (replaceable? (track-at i))
      (do
        (show-loading! name)
        (let ((base (dict :track i :name name
                      :preset preset
                      :preserve-track-selection preserve-track-selection
                      :bank-id (eseq.scene-banks/scene-viewed-bank-id))))
          (host-command "swap-track-instrument"
            (if (and (not (= preset "")) (not preserve-track-selection))
              (pv/with-pad-variant-preset-target base i)
              base)))
        (when (= preset "")
          (eseq.seq-panels/seq-show-fx-lower-panel))
        (status (if (= preset "") (str "Loading instrument swap: " name) (str "Loading preset: " preset))))
      (status "This track cannot load an instrument"))))

(def swap-track-builtin-instrument (i name preserve-track-selection)
  ;; Only the sampler has an in-place conversion. A modulator rewrite would be a
  ;; different engine on a track that may already carry pattern data, and the
  ;; racks are group/slot entities with no single track to become — so a drop
  ;; that visually landed adds the builtin as a new track instead of dead-ending
  ;; (eseq-mj8).
  (if (and (= name "sampler") (replaceable? (track-at i)))
    (do
      (host-command "swap-track-builtin-instrument"
        (dict :track i :name name
          :preserve-track-selection preserve-track-selection
          :bank-id (eseq.scene-banks/scene-viewed-bank-id)))
      (set! browser-view.tab "samples")
      (eseq.seq-panels/seq-show-fx-lower-panel)
      (status "Loading sampler"))
    (add-builtin-instrument-track name)))

;; Every "drop onto the new-track / empty zone" site routes through here so the
;; builtin rows never fall into add-track-instrument, which resolves SAVED
;; instruments by name and would look for a file literally called "modulator".
;; Builtins also skip the loading spinner, which is keyed to saved-instrument
;; loads (eseq-mj8).
(def drop-instrument-new-track (payload)
  (let ((name (get payload :name)))
    (if name
      (if (= (get payload :kind) "builtin-instrument")
        (add-builtin-instrument-track name)
        (add-instrument-track name))
      (status "Drop an instrument, not a folder"))))

(def drop-instrument-on-track (event)
  (let ((payload (get event :payload))
        (target (get event :target)))
    (let ((preserve-track-selection (get target :from-pad)))
      (if (= (get payload :kind) "builtin-instrument")
        (swap-track-builtin-instrument
          (get target :track)
          (get payload :name)
          preserve-track-selection)
        (swap-track-instrument
          (get target :track)
          (get payload :name)
          preserve-track-selection)))))

(def drop-sample-on-track (event)
  (let ((payload (get event :payload))
        (target (get event :target)))
    (let ((path (get payload :path))
          (i (get target :track)))
      (if path
        (if (instrument-type? (track-at i) "custom")
          (host-command "convert-track-to-sampler"
            (dict :track i :path path :preserve-browser-context true
              :preserve-track-selection (get target :from-pad)
              :bank-id (eseq.scene-banks/scene-viewed-bank-id)))
          (host-command "load-sample-into-track"
            (dict :track i :path path :preserve-browser-context true
              :preserve-track-selection (get target :from-pad))))
        (status "Drop a sample file, not a folder")))))

;; Whether `drag-type` is an audio track clip (session clip or arrangement
;; audio region) that dry-resamples into a sampler on drop.
(def audio-clip-drag? (drag-type)
  (or (= drag-type "audio-clip") (= drag-type "audio-region")))

(def drop-audio-clip-to-sampler (payload target-fields)
  (cond
    ((and (map? payload) (number? (get payload :region)))
     (host-command "audio-clip-to-sampler"
       (merge target-fields :region-id (get payload :region))))
    ((and (map? payload) (number? (get payload :track)) (number? (get payload :id)))
     (host-command "audio-clip-to-sampler"
       (merge target-fields :source-track (get payload :track) :clip-id (get payload :id))))
    (else (status "Drop an audio clip"))))

(def drop-sound-on-track (event)
  (let ((drag-type (get event :drag-type)))
    (if (= drag-type "sound")
      (host-command "load-sound-onto-track"
        (dict :track (get (get event :target) :track)
              :path (get (get event :payload) :path)
              :preserve-track-selection (get (get event :target) :from-pad)))
      (if (= drag-type "instrument")
        (drop-instrument-on-track event)
        (if (= drag-type "instrument-preset")
          (drop-preset-on-track event)
          (if (audio-clip-drag? drag-type)
            (let ((target (get event :target)))
              (drop-audio-clip-to-sampler (get event :payload)
                (dict :target "load-track"
                      :track (get target :track)
                      :preserve-track-selection (get target :from-pad)
                      :bank-id (eseq.scene-banks/scene-viewed-bank-id))))
            (drop-sample-on-track event)))))))

;; ── Dragged presets ──
;; A preset row carries its :instrument and :preset (see `seq-preset-tree`), so
;; it drops everywhere an instrument does: onto a track it swaps in that
;; instrument at that preset (or, when the track already runs the instrument,
;; only switches the preset), and onto a new-track zone it adds the instrument
;; at that preset.

;; The dragged row's instrument, or nil when the row names none (a rack
;; track's rack presets are not an instrument's presets).
(def preset-payload-instrument (payload)
  (let ((instrument (get payload :instrument)))
    (if (and instrument (not (= instrument "")) (get payload :preset))
      instrument
      nil)))

;; group-id is nil for a loose track.
(def drop-preset-new-track (payload group-id)
  (let ((instrument (preset-payload-instrument payload)))
    (if instrument
      (do
        (show-loading! instrument)
        (host-command "add-track-instrument"
          (dict :name instrument :preset (get payload :preset) :group-id group-id))
        (eseq.seq-panels/seq-show-fx-lower-panel)
        (status (str "Loading preset: " (get payload :preset))))
      (status "Drop an instrument preset"))))

(def drop-preset-on-track (event)
  (let ((payload (get event :payload))
        (target (get event :target)))
    (let ((instrument (preset-payload-instrument payload))
          (i (get target :track)))
      (if instrument
        (if (replaceable? (track-at i))
          (do
            (show-loading! instrument)
            (let ((base (dict :track i :name instrument :preset (get payload :preset)
                          :preserve-track-selection (get target :from-pad)
                          :bank-id (eseq.scene-banks/scene-viewed-bank-id))))
              (host-command "swap-track-instrument"
                (if (not (get target :from-pad))
                  (pv/with-pad-variant-preset-target base i)
                  base)))
            (status (str "Loading preset: " (get payload :preset))))
          (status "This track cannot load an instrument"))
        (status "Drop an instrument preset")))))

(def activate-instrument (name &optional (preset ""))
  (if (>= (selected-drum-rack-id) 0)
    (status "Saved instruments cannot replace a selected drum rack")
    (if (replaceable? selection.track)
      (swap-track-instrument (current-index) name false preset)
      (do
        (add-instrument-track name preset)
        (status (str "Adding instrument track: " name))))))

(def add-sampler-track ()
  :doc "Add a sampler track."
  :command "Add Sampler Track"
  :pinned true
  :icon :sampler
  :group "Create"
  (host-command "add-track-sampler" (dict))
  (set! browser-view.tab "samples")
  (status "Add sampler track"))

(def add-modulator-track ()
  (host-command "add-track-modulator" (dict))
  (set! browser-view.tab "instruments")
  (status "Add modulator track"))

(def add-rack-track ()
  (let ((path (sample-selected-path)))
    (if (= path "")
      (host-command "add-track-rack" (dict))
      (do
        (set! sample-pick.auditioned path)
        (host-command "add-track-rack" (dict :path path)))))
  (set! browser-view.tab "samples")
  (status "Add drum rack"))

;; True when a rack panel is actually open in the sidebar — the only thing the
;; old `:routing` string ever distinguished now that Broadcast is the sole
;; routing (docs/drum-rack-v2-spec.md).
;; (The sidebar's track is a rack track: browser.instrument-kind reads
;; "instrument" for it, never "rack".)
(def rack-panel-open? ()
  (let ((t browser.track)) (and t t.rack)))

;; A new instrument-rack track, holding the selected sample when there is one.
(def add-new-layer-rack-track ()
  (let ((path (sample-selected-path)))
    (if (= path "")
      (host-command "add-track-layer-rack" (dict))
      (do
        (set! sample-pick.auditioned path)
        (host-command "add-track-layer-rack" (dict :path path)))))
  (set! browser-view.tab "samples")
  (status "Add instrument rack"))

;; The selected sample as a layer of the open rack, else a new rack track.
(def add-layer-rack-track ()
  (let ((path (sample-selected-path)))
    (if (and (rack-panel-open?)
             (not (= path "")))
      (do
        (set! sample-pick.auditioned path)
        (host-command "add-rack-sample-slot"
          (dict :track (current-index) :path path :preserve-browser-context true))
        (status "Add layer"))
      (add-new-layer-rack-track))))

;; ── SDF widgets ──

(defwidget browser-panel-bg
  :width 1 :height 1
  :shader (sdf/layer
            (sdf/fill (sdf/rounded-rect (* width 1) (* height 1) 0.02)
              (material :color :buffer-bg))))

(defwidget browser-pill-btn-bg
  :width 1 :height 1
  :paint-margin 0.3
  :shader
  (sdf/layer
    (sdf/fill (sdf/rounded-rect width height height)
      (material
        :color (rgba 0.00 0.35 0.82 1.0)
        :shadow (shadow :color (rgba 0 0 0 0.42) :blur 0.06 :offset (vec2 0 0.02))))))

(defwidget mag-glass
  :width 2 :height 2
  :paint-margin 0.4
  :shader
  (let (
      (__cx -0.05) (__cy 0.08) (__r 0.5)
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
        (material
          :color :search-icon)))))

;; ── Actions ──

;; The selected rack slot index when the current track is an Instrument Rack
;; whose selected slot is a sampler, else nil.
(def selected-rack-sampler-slot ()
  (let ((t selection.track)
        (slot selection.rack-slot))
    (if (and t t.rack (>= slot 0))
      (let ((rack (first (filter (lambda (d) (= d.slot -1)) t.devices))))
        (let ((sd (if rack (first (filter (lambda (d) (= d.slot slot)) rack.devices)) nil)))
          (if (and sd (= sd.type "sampler")) slot nil)))
      nil)))

(def audition (item)
  (let ((path (get item :path)))
    (if path
      (let ((rack-slot (selected-rack-sampler-slot)))
        (set! sample-pick.auditioned path)
        (if (= rack-slot nil)
          (host-command "audition-sample" (dict :path path))
          (host-command "replace-rack-slot-sample"
            (dict :track (current-index) :slot rack-slot :path path
                  :preserve-browser-context true)))
        (status (str "Audition: " (get item :label))))
      (status (str (get item :label))))))

(def sync-sample-preview (path)
  (if (= path sample-preview.path) nil
    (do
      (set! sample-preview.region (if (= path "") nil (seq-sample-region path)))
      (set! sample-preview.source (if (= path "") nil (seq-sample-source path)))
      (set! sample-preview.tags (if (= path "") (list) (seq-sample-tags-for-path path)))
      (set! sample-preview.span nil)))
  (sync-preview! sample-preview path))

;; Go to the region's parent: the list narrows to just that sample (an
;; "Original" chip, removed like any filter), which is selected and
;; previewed with the region's span marked.
(def show-region-parent ()
  (let ((region sample-preview.region))
    (if (and region (get region :parent-path))
      (let ((path (get region :parent-path)))
        (set! browser-view.search "")
        (set! sample-pick.tags (list))
        (set! sample-pick.origins (list (str "sample/" (get region :parent-hash))))
        (set! sample-pick.sample path)
        (sync-sample-preview path)
        (set! sample-preview.span (list (get region :start) (get region :end))))
      nil)))

;; Narrow the list to everything from one source or capture: `filter` is
;; "source/<uid>" or "capture/<uid>", shown as a chip to remove.
(def show-samples-from (filter)
  (set! browser-view.search "")
  (set! sample-pick.tags (list))
  (set! sample-pick.view "list")
  (set! sample-pick.from-covers false)
  (set! sample-pick.origins (list filter)))

;; ── What the previewed sample is from ──
;; One line under the waveform, always there and always the same height, so
;; stepping through samples never moves the list above it: the record (or the
;; video it was recorded off, or a region's parent), the region's span, and
;; a link to the video. The cover sits at the end of the waveform's own row.

(def preview-source ()
  (let ((found sample-preview.source))
    (if (and found (> (len (get found :sources)) 0)) (nth (get found :sources) 0) nil)))

(def preview-capture ()
  (let ((found sample-preview.source))
    (if found (get found :capture) nil)))

;; "source/<uid>" or "capture/<uid>" for the previewed sample, else nil.
(def preview-source-filter ()
  (let ((source (preview-source)) (capture (preview-capture)))
    (if source (str "source/" (get source :uid))
      (if capture (str "capture/" (get capture :uid)) nil))))

;; The name's click: everything from the same record or video, or (a region
;; from nothing known) its parent.
(def open-preview-source ()
  (let ((filter (preview-source-filter)))
    (if filter (show-samples-from filter) (show-region-parent))))

(def sample-info-line ()
  (let ((source (preview-source))
        (capture (preview-capture))
        (region sample-preview.region))
    (let ((name (if source (get source :line)
                  (if capture (or (get capture :title) (get capture :medium))
                    (if region (get region :parent) ""))))
          (url (if capture (get capture :url) nil)))
      ;; A fixed height whether or not there is anything to say.
      (box :key "sample-info-line" :width :fill :height 0.75 :bg :transparent
        (h-stack :width :fill :gap 0.4 :align :center
          (box :width 0.2 :bg :transparent)
          ;; The name takes the room there is and is cut to it (:truncate):
          ;; a plain label would push the whole browser wider instead.
          (if (= name "") (box :width 0 :flex 1 :bg :transparent)
            (label name
              :key "sample-info-name" :bg :transparent :font-size 10.5 :color :dim :hover-color :fg
              :width 0 :flex 1 :truncate true
              :on-click (lambda (event) (open-preview-source))))
          ;; A region: go to the sample it was cut from, with the cut marked.
          (if (and region (get region :parent-path))
            (label "↖" :key "sample-info-parent" :bg :transparent :font-size 11 :color :dim
              :hover-color :fg :wrap false
              :on-click (lambda (event) (show-region-parent)))
            (box :width 0 :height 0))
          (if url
            (label "↗" :key "sample-info-open" :bg :transparent :font-size 11 :color :dim :hover-color :fg
              :wrap false
              :on-click (lambda (event) (host-command "open-url" (dict :url url))))
            (box :width 0 :height 0))
          (box :width 0.3 :bg :transparent))))))

;; The cover of the previewed sample's record (or its video's thumbnail), the
;; height of the waveform row it ends. Nothing when there is none.
(def sample-preview-cover ()
  (let ((source (preview-source)) (capture (preview-capture)))
    (let ((art (if source (get source :image) (if capture (get capture :image) nil))))
      (if art
        (box :key "sample-preview-cover" :bg :transparent
          :on-click (lambda (event) (open-preview-source))
          (image :key "sample-preview-cover-image" :src art :width 4.0 :aspect 1 :radius 3))
        (box :width 0 :height 0)))))

(def select-sample (item)
  (let ((path (get item :path)))
    (if path
      (do
        (set! sample-menu.pack-target "")
        (set! sample-pick.sample path)
        (sync-sample-preview path))
      (status (str (get item :label))))))

(def toggle-auto-preview ()
  (status (if (toggle-preview! sample-preview) "Sample preview on" "Sample preview off")))

(def selected-drum-rack-id ()
  (let ((g (eseq.drum-rack-v2/selected-bus-rack)))
    (if g g.gid -1)))

(def activate-sample (item)
  (let ((path (get item :path)))
    (if path
      (if (or (create-sampler-mode?) (no-tracks?))
        (add-track item)
        (if (instrument-type? selection.track "empty")
          (host-command "load-sample-into-track"
            (dict :track (current-index) :path path :preserve-browser-context true))
          (if (or (= browser.instrument-kind "sampler")
                  (not (= (selected-rack-sampler-slot) nil)))
            (audition item)
            (status "Drop samples onto a sampler track or the new-track drop zone"))))
      (status "Choose a sample file, not a folder"))))

(def choose-learn-target (item)
  (let ((path (get item :path)))
    (if path
      (do
        (set! sample-pick.sample path)
        (sync-sample-preview path)
        (host-command "set-learn-target"
          (dict :path path :name (get item :label))))
      (status "Choose a sample file, not a folder"))))

(def change-learn-target ()
  (host-command "set-learn-target" (dict :path "")))

(def sample-selected-path ()
  (if (= sample-pick.sample "")
    browser.sample
    sample-pick.sample))

(def add-track (item)
  (let ((path (get item :path)))
    (if path
      (do
        (set! sample-pick.auditioned path)
        (host-command "add-track-sample" (dict :path path))
        (leave-create-mode)
        (status (str "Add track: " (get item :label))))
      (status "Select a sample file, not a folder"))))

(def add-rack-layer (item)
  (let ((path (get item :path)))
    (if path
      (do
        (set! sample-pick.auditioned path)
        (host-command "add-rack-sample-slot"
          (dict :track (current-index) :path path :preserve-browser-context true))
        (status (str "Add layer: " (get item :label))))
      (status "Select a sample file, not a folder"))))

(def add-selected-rack-layer ()
  (add-layer-rack-track))

(def modified-activate-sample (item)
  (if (rack-panel-open?)
    (add-rack-layer item)
    (add-track item)))

(def select-item (item)
  (if (or (create-sampler-mode?) (no-tracks?)
          (and (= browser.instrument-kind "instrument")
               (= (selected-rack-sampler-slot) nil)))
    (add-track item)
    (audition item)))

(def select-tab (name)
  (let ((changed (not (= browser-view.tab name))))
    (if changed
      (do
        ;; Leaving a tab keeps its search; coming back puts it back.
        (let ((others (filter |e| (not (= (get e :tab) browser-view.tab)) browser-view.tab-searches))
              (back (find-by-key browser-view.tab-searches :tab name)))
          (set! browser-view.tab-searches
            (append others (list (dict :tab browser-view.tab :search browser-view.search))))
          (set! browser-view.search (if back (get back :search) "")))))
    (set! browser-view.tab name)
    (if (not (= name "samples"))
      (set! sample-pick.tags (list)))))

(def next-tab-name ()
  (if (= browser-view.tab "instruments") "samples"
    (if (= browser-view.tab "samples") "sounds"
      (if (= browser-view.tab "sounds") "audio-fx"
        (if (= browser-view.tab "audio-fx") "midi-fx"
          (if (= browser-view.tab "midi-fx") "presets"
            (if (= browser-view.tab "presets") "projects"
              (if (= browser-view.tab "projects") "packages"
                (if (= browser-view.tab "packages") "packs"
                  "instruments")))))))))

(def next-tab ()
  (select-tab (next-tab-name)))

;; Hazard (l): this hands a widget key *out* to Rust —
;; `sample_browser_active_tree_key` (src/ui/input.rs) feeds the result straight
;; into `focus_widget_by_stable_key`, an exact match.  Auto-qualification happens
;; on the widget, not on a string this file builds, so the module name has to be
;; written into the value.
(def tree-key (base)
  (str "eseq.browser/" base))

(def active-tree-key ()
  (if (= browser-view.tab "samples") (tree-key "samples-tab-tree")
    (if (= browser-view.tab "packs") (tree-key "packs-tab-tree")
    (if (= browser-view.tab "sounds")
      (tree-key (if (= browser-view.sound-filter "kits") "kits-tab-tree" "sounds-tab-tree"))
    (if (= browser-view.tab "kits") (tree-key "kits-tab-tree")
    (if (= browser-view.tab "instruments") (tree-key "instruments-tab-tree")
      (if (= browser-view.tab "audio-fx") (tree-key "audio-fx-tab-tree")
        (if (= browser-view.tab "midi-fx") (tree-key "midi-fx-tab-tree")
          (if (= browser-view.tab "presets") (tree-key "presets-tab-tree")
            (if (= browser-view.tab "packages")
              (tree-key (if (= browser-view.package-filter "modules")
                          "packages-modules-tree"
                          "packages-tab-tree"))
              (tree-key "projects-tab-tree")))))))))))

;; COMPAT(eseq-0l17): eseq.view-kit/listed? with its arguments swapped,
;; the target of the alias table's `sbrowser-list-contains?`.
(def list-contains? (items value) (listed? value items))

(def list-remove (items value)
  (filter (lambda (item) (not (= item value))) items))

(def toggle-tag (tag)
  (if (listed? tag sample-pick.tags)
    (set! sample-pick.tags (list-remove sample-pick.tags tag))
    (set! sample-pick.tags (append sample-pick.tags (list tag)))))

(def clear-tags ()
  (when (> (len sample-pick.tags) 0)
    (set! sample-pick.tags (list))))

(def pack-origin? (origin)
  (and (string? origin) (string-starts-with? origin "pack/")))

;; Packs are mutually exclusive: picking a pack replaces any active pack
;; filter rather than stacking two `pack/` origins that AND to zero results.
(def select-pack (origin)
  (let ((without-packs (filter (lambda (o) (not (pack-origin? o))) sample-pick.origins)))
    (if (or (= origin nil) (= origin ""))
      (set! sample-pick.origins without-packs)
      (set! sample-pick.origins (append without-packs (list origin))))))

(def toggle-pack (origin)
  (if (listed? origin sample-pick.origins)
    (select-pack nil)
    (select-pack origin)))

(def toggle-origin (origin)
  (if (pack-origin? origin)
    (toggle-pack origin)
    (if (listed? origin sample-pick.origins)
      (set! sample-pick.origins (list-remove sample-pick.origins origin))
      (set! sample-pick.origins (append sample-pick.origins (list origin))))))

(def clear-sample-filters ()
  (set! sample-pick.tags (list))
  (set! sample-pick.origins (list)))

;; Combine explicit origin filters (packs, opened record, parent jump) with the
;; active first-class category ("library" passes no extra origin so hidden
;; slices/resamples/stems stay out of the main Library list).
(def sample-query-origins ()
  (if (or (= sample-pick.category "library") (= sample-pick.category ""))
    sample-pick.origins
    (if (listed? sample-pick.category sample-pick.origins)
      sample-pick.origins
      (append (list sample-pick.category) sample-pick.origins))))

(def pick-sample-category (cat)
  (when (not (= sample-pick.category cat))
    (set! sample-pick.category cat)
    (set! sample-pick.origins (list))
    (set! sample-pick.tags (list))
    (when (not (= cat "library"))
      (set! sample-pick.view "list")
      (set! sample-pick.from-covers false))))

(def promote-menu-sample-to-library ()
  (let ((item sample-menu.item))
    (set! sample-menu.open false)
    (when (and item (get item :path))
      (host-command "sample-promote-to-library" (dict :path (get item :path))))))

(def set-search-filter (value)
  (if (and (= browser-view.tab "samples") (not (= value browser-view.search)))
    (clear-tags))
  (set! browser-view.search value))

(def tag-chip (tag)
  (let ((name (get tag :name))
        (selected (get tag :selected)))
    (button name
      :key (str "sample-tag-" name)
      :debug-name (str "sample-tag-" name)
      :variant :ghost
      :background-color (if selected :cyan :mixer-control-bg)
      :color (if selected :black :widget-label-fg)
      :border-color (if selected :dim :none)
      :height 0.88
      :padding 0.55
      :font-size 11.0
      :corner-radius 10
      :on-click |x y r| (do
        (set! browser-view.search "")
        (toggle-tag name)))))

;; The colored collection a sample is in, as a palette index; -1: none.
(def sample-collection (path)
  (if (and path (not (= path "")))
    (seq-collection-color (str "sample:" path))
    -1))

(def open-sample-menu (event)
  (let ((item (get event :item)))
    (if (and item (get item :path))
      (do
        (set! sample-menu.item item)
        (set! sample-menu.pack-target "")
        (open-menu! sample-menu event))
      nil)))

(def sample-pack-command (command pack)
  (set! sample-menu.open false)
  (host-command command (dict :pack pack :path (get sample-menu.item :path))))

(def sample-pack-target-path ()
  (if (not (= sample-menu.pack-target ""))
    sample-menu.pack-target
    (sample-selected-path)))

(def open-add-to-sample-pack ()
  (let ((item sample-menu.item))
    (set! sample-menu.open false)
    (when (and item (get item :path))
      (set! sample-menu.pack-target (get item :path))
      (command-palette "eseq.browser/add-to-sample-pack"))))

(def palette-sample-pack-choices ()
  (let ((path (sample-pack-target-path)))
    (if (= path "")
      (list)
      (append
        (map (lambda (pack)
               (let ((name (get pack :name))
                     (member (get pack :member)))
                 (if member
                   (dict :label name
                         :value (dict :action "remove" :pack name)
                         :checked true
                         :detail "In pack")
                   (dict :label name
                         :value (dict :action "add" :pack name)))))
             (seq-sample-packs path))
        (list (dict :label "New Pack…"
                    :value (dict :action "new")
                    :icon :plus))))))

(def add-to-sample-pack (choice)
  :doc "Add or remove the current sample from a sample pack, or create a new pack."
  :command "Add to Sample Pack"
  :icon :folder
  :prompt "Sample Pack"
  :choices palette-sample-pack-choices
  (let ((path (sample-pack-target-path))
        (action (if (map? choice) (get choice :action) "add"))
        (pack (if (map? choice) (get choice :pack) choice)))
    (set! sample-menu.pack-target "")
    (if (= path "")
      (status "Choose a sample first")
      (if (= action "new")
        (host-command "sample-pack-new" (dict :path path))
        (if (= action "remove")
          (host-command "sample-pack-remove" (dict :pack pack :path path))
          (host-command "sample-pack-add" (dict :pack pack :path path)))))))

;; Move the sample menu's row to collection `color`; -1 takes it out of its own.
(def set-menu-sample-collection (color)
  (let ((item sample-menu.item))
    (set! sample-menu.open false)
    (when (and item (get item :path))
      (seq-set-collection-color (str "sample:" (get item :path)) color)
      (set! browser-view.collections-epoch (+ browser-view.collections-epoch 1)))))

;; Shared colored-collection items for both preset and sample context menus.
(def collection-menu-items (key-prefix current-color on-pick)
  (let ((palette (track-palette)))
    (append
      (each (range 0 (len palette)) |i|
        (menu-item (nth palette-color-names i)
          :key (str key-prefix "-" i)
          :icon :swatch :icon-color (nth palette i)
          :checked (= current-color i)
          :on-select (lambda (event) (on-pick i))))
      (list
        (menu-separator :key (str key-prefix "-sep"))
        (menu-item "No Collection" :key (str key-prefix "-none")
          :on-select (lambda (event) (on-pick -1)))))))

;; Add to Sample Pack… (opens the command palette on `add-to-sample-pack`),
;; plus Move to Library when viewing derived slices/resamples, then colored collections.
(def sample-context-menu ()
  (let ((item sample-menu.item)
        (derived? (or (= sample-pick.category "made/slice") (= sample-pick.category "made/resample"))))
    browser-view.collections-epoch
    (apply menu-of sample-menu
      (if (and sample-menu.open item)
        (append
          (if derived?
            (list
              (menu-item "Move to Library" :key "sample-menu-promote-library" :icon :waveform
                :on-select (lambda (event) (promote-menu-sample-to-library))))
            (list))
          (list
            (menu-item "Add to Sample Pack…" :key "sample-menu-add-to-pack" :icon :folder
              :on-select (lambda (event) (open-add-to-sample-pack)))
            (menu-separator :key "sample-menu-pack-sep"))
          (stem-menu-items item)
          (collection-menu-items "sample-collection"
            (sample-collection (get item :path))
            set-menu-sample-collection))
        (list)))))

;; ── Songs and stems (spores-spec §3.7) ──
;; The flat list leaves stems out (the "made/stem" filter shows them); a song
;; with stems carries a "stems" tag and opens to its roles, each a sample
;; that drags anywhere. Rows of songs being split say how far along they are.

;; Moved by the host (`poll_stem_jobs`) whenever a stem job moves.
(def-kind stem-jobs-view
  :key ()
  :state ((epoch 0)))

(def stem-jobs-changed ()
  (set! stem-jobs-view.epoch (+ stem-jobs-view.epoch 1)))

(def stem-job-for (jobs path)
  (find |job| (= (get job :path) path) jobs))

(def stem-job-text (job)
  (let ((status (get job :status)))
    (if (= status :running)
      (str "splitting " (round (* 100 (get job :progress))) "%")
      (if (= status :queued) "queued for stems"
        (if (= status :failed) "stems failed" nil)))))

;; `items` (the flat list's rows) with each song's stems nested under it and
;; its job's progress as the row's detail.
(def nest-song-stems (items)
  stem-jobs-view.epoch
  (let ((index (stem-song-index))
        (jobs (stem-jobs)))
    (map |item|
      (let ((path (get item :path)))
        (let ((song (if path (get index path) nil))
              (job (if path (stem-job-for jobs path) nil)))
          (let ((nested (if song
                          (merge item :children (get song :stems) :activate-parent true
                            :auto-expand false :tags (list "stems"))
                          item)))
            (if (and job (stem-job-text job))
              (merge nested :detail (stem-job-text job))
              nested))))
      items)))

(def split-menu-sample (force)
  (let ((path (get sample-menu.item :path)))
    (set! sample-menu.open false)
    (if (stem-split path force)
      (do (stem-jobs-changed) (status "Queued for stem splitting and analysis"))
      (status "Already split (Re-analyse to run it again)"))))

(def choose-menu-stem-set (recipe)
  (let ((path (get sample-menu.item :path)))
    (set! sample-menu.open false)
    (stem-choose-set path recipe)
    (stem-jobs-changed)
    (status (str "Stem set: " recipe))))

(def delete-menu-song (path title)
  (open-confirm
    (str "Delete “" title "” and all its stems from the library? Projects that use them will lose them.")
    (lambda ()
      (let ((removed (stem-delete-song path)))
        (stem-jobs-changed)
        (refresh-buffer)
        (status (str "Deleted " removed " sample" (if (= removed 1) "" "s")))))))

(def stem-menu-items (item)
  stem-jobs-view.epoch
  (let ((path (get item :path))
        (recipes (song-recipes (get item :path))))
    (if (> (len recipes) 0)
      (append
        (list
          (menu-item "Re-analyse" :key "sample-menu-reanalyse" :icon :waveform
            :on-select (lambda (event) (split-menu-sample true))))
        (if (> (len recipes) 1)
          (list
            (apply menu-item
              (append (list "Choose Stem Set" :key "sample-menu-stem-set")
                (each recipes |recipe|
                  (menu-item recipe :key (str "sample-menu-stem-set-" recipe)
                    :checked (= recipe (nth recipes 0))
                    :on-select (lambda (event) (choose-menu-stem-set recipe)))))))
          (list))
        (list
          (menu-item "Delete Song and Stems…" :key "sample-menu-delete-song"
            :on-select (lambda (event)
                         (set! sample-menu.open false)
                         (delete-menu-song path (or (get item :label) "this song"))))
          (menu-separator :key "sample-menu-stems-sep")))
      (if (sample-parent path)
        (list)
        (list
          (menu-item "Split Stems & Analyse" :key "sample-menu-split" :icon :waveform
            :on-select (lambda (event) (split-menu-sample false)))
          (menu-separator :key "sample-menu-stems-sep"))))))

;; The stem recipes of the song at `path`, current first; empty for a sample
;; that is not a split song.
(def song-recipes (path)
  (let ((song (get (stem-song-index) path)))
    (if song (get song :recipes) (list))))

(def search-placeholder ()
  (if (= browser-view.tab "samples") "Search samples..."
    (if (= browser-view.tab "packs") "Search packs..."
    (if (= browser-view.tab "collection") "Search this collection..."
    (if (= browser-view.tab "sounds")
      (if (= browser-view.sound-filter "kits") "Search kits..."
        (if (= browser-view.sound-filter "sounds") "Search sounds..." "Search sounds and kits..."))
    (if (= browser-view.tab "instruments") "Search instruments..."
      (if (= browser-view.tab "audio-fx") "Search audio effects..."
        (if (= browser-view.tab "midi-fx") "Search MIDI effects..."
          (if (= browser-view.tab "presets") "Search presets..."
            (if (= browser-view.tab "packages")
              (if (= browser-view.package-filter "modules") "Search modules..."
                (if (= browser-view.package-filter "panels") "Search panels..."
                  (if (= browser-view.package-filter "packages") "Search packages..."
                    "Search modules, panels, packages...")))
              "Search projects..."))))))))))

(def empty-message (message)
  (box :width :fill :height :fill :padding 1
    (label message
      :font-size 10
      :color :dimmer
      :bg :transparent)))

(def select-audio-effect (item)
  (let ((kind (get item :kind)) (label (get item :label)))
    (do
      ;; Only custom (dsp.lisp-backed) effects can be forked; builtins are Rust.
      (set! instrument-pick.audio-effect
        (if (= kind "custom-audio-effect") (get item :name) ""))
      (if (= kind "header")
        false
        (if (or (= kind "builtin-audio-effect") (= kind "custom-audio-effect"))
          (status (str label))
          (if (= kind "folder")
            (status (str "Folder: " label))
            (status "Choose an effect")))))))

(def drop-audio-effect-on-folder (event)
  (let ((payload (get event :payload))
        (target (get event :target)))
    (let ((name (get payload :name))
          (folder (get target :folder)))
      (if (and (= (get payload :kind) "custom-audio-effect") name folder)
        (do
          (host-command "move-saved-effect" (dict :name name :folder folder))
          (status (str "Move effect to " (get target :label))))
        (if (= (get payload :kind) "builtin-audio-effect")
          (status "Builtin effects cannot be moved into a folder")
          (status "Drop effects onto a folder"))))))

(def fork-selected-audio-effect ()
  (if (= instrument-pick.audio-effect "")
    (status "Select a custom effect to fork")
    (do
      (clear-editor-name!)
      (host-command "enter-fork-effect-editor"
        (dict :source instrument-pick.audio-effect)))))

(def enter-new-effect-editor ()
  :doc "Open the editor on a new custom audio effect."
  :command "Create Effect…"
  :icon :audio-fx
  :group "Create"
  (clear-editor-name!)
  (host-command "enter-new-effect-editor" (dict)))

(def activate-audio-effect (item)
  (let ((kind (get item :kind)) (name (get item :name)))
    (if (= kind "header")
      false
      (if (= kind "builtin-audio-effect")
        (do
          (if (eseq.seq-core-state/seq-has-selected-bus?)
            (host-command "add-builtin-bus-effect" (dict :bus eseq.seq-core-state/selected-bus :name name))
            (host-command "add-builtin-effect" (dict :name name)))
          (eseq.seq-panels/seq-show-fx-lower-panel)
          (status (str "Add built-in effect: " name)))
        (if (= kind "custom-audio-effect")
          (do
            (if (eseq.seq-core-state/seq-has-selected-bus?)
              (host-command "add-bus-effect" (dict :bus eseq.seq-core-state/selected-bus :name name))
              (host-command "add-effect" (dict :name name)))
            (eseq.seq-panels/seq-show-fx-lower-panel)
            (status (str "Add effect: " name)))
          (status "Choose an effect"))))))

(def select-midi-effect (item)
  (let ((kind (get item :kind)) (label (get item :label)))
    (if (= kind "midi-effect")
      (status (str label))
      (status "Choose a MIDI effect"))))

(def activate-midi-effect (item)
  (let ((kind (get item :kind)) (name (get item :name)))
    (if (= kind "midi-effect")
      (do
        (host-command "add-midi-fx" (dict :name name))
        (eseq.seq-panels/seq-show-fx-lower-panel)
        (status (str "Add MIDI FX: " name)))
      (status "Choose a MIDI effect"))))

;; The drum rack slot whose presets the Presets tab shows instead of the
;; track's: the slot selected as the delete target (only that explicit
;; selection opts the browser into a slot's presets), or nil.
(def selected-rack-preset-context ()
  (nth (filter |s| (let ((d s.device)) (and d d.delete-target))
         browser.rack-slots)
       0))

(def browser-preset-items ()
  (let ((s (selected-rack-preset-context)))
    (if s s.presets browser.presets)))

;; The presets the user saved themselves, listed under Library (the rest are
;; Factory).
(def browser-user-preset-items ()
  (let ((s (selected-rack-preset-context)))
    (if s s.user-presets browser.user-presets)))

(def browser-loaded-preset ()
  (let ((s (selected-rack-preset-context)))
    (if (and (pv/pads-authoring-pad)
             (or s (instrument-type? browser.track "custom")))
      ""
      (if s s.preset browser.preset))))

;; The instrument whose presets the list shows, stamped on each row so a dragged
;; preset knows what to load; "" for a rack track's rack presets.
(def browser-preset-instrument ()
  (let ((s (selected-rack-preset-context)))
    (if s
      s.instrument
      (if (instrument-type? browser.track "custom")
        browser.instrument
        ""))))

(def preset-command-payload (name)
  (let ((s (selected-rack-preset-context)))
    (if s
      (pv/with-pad-variant-preset-target
        (dict :name name :track s.device.track.index :rack-slot s.index
          :instrument s.instrument)
        s.device.track.index)
      (if (instrument-type? browser.track "custom")
        (pv/with-pad-variant-preset-target (dict :name name))
        (dict :name name)))))

(def load-preset (name &optional quiet)
  (host-command "load-instrument-preset" (preset-command-payload name))
  (if quiet nil (status (str "Load preset: " name))))

;; Live preset browsing: `preview-preset` auditions a preset without an
;; undo entry (the host checkpoints the sound on the first one);
;; `load-preset` then commits the pick as one undo step, and
;; `end-preset-preview` abandons it, restoring the checkpointed sound.
(def preview-preset (name)
  (host-command "preview-instrument-preset" (preset-command-payload name)))

(def end-preset-preview ()
  (host-command "end-instrument-preset-preview" (dict)))

(def load-project (name)
  (host-command "load-project" (dict :name name))
  (reset-to-audition)
  (status (str "Open project: " name)))

;; ── Search bar widget ──

(def search-header ()
  (box :key "header" :width :fill :height 1.6 :padding 0.15
    (h-stack :width :fill :gap 0.5 :align :center
      (text-input
        :key "search-input"
        :width :fill
        :value browser-view.search
        :placeholder (search-placeholder)
        :clearable true
        :on-change (lambda (v) (set-search-filter v))
        :height 1.5
        :font-size 11
        (mag-glass)))))

(def instrument-header ()
  (box :key "instrument-header" :width :fill :height 1.1 :padding 0.15
    (label (let ((s (selected-rack-preset-context)))
      (if s s.instrument-label
        (if (= browser.instrument-label "") "Instrument" browser.instrument-label)))
      :font-size 12
      :color :fg
      :bg :transparent)))

(def create-header ()
  (box :key "create-header" :width :fill :height 1.1 :padding 0.15
    (label "Create track"
      :font-size 12
      :color :white
      :bg :transparent)))

(def project-header ()
  (box :width :fill :padding 0.25
    (v-stack :width :fill :gap 0.2
      (h-stack :width :fill :gap 0.5 :align :center
        (text-input
          :flex 1
          :value browser-view.search
          :placeholder "Search projects..."
          :clearable true
          :on-change (lambda (v) (set-search-filter v))
          :height 1.5
          :font-size 12
          (mag-glass))
        (box :bg :dark-gray :width 8.2 :height 1.5 :align :center
          (label "projects"
            :font-size 9
            :color :white
            :bg :transparent)))
      (label
        (str "Current project: "
          (if (= project.name "") "none" project.name))
        :font-size 9
        :color :gray
        :bg :transparent))))

;; Saved-instrument tier filter: "" shows the shipped Factory tree, the
;; user's Library and every installed package; "factory", "user" or "pkg"
;; narrows to one. Single-select so a second click on the active chip clears
;; it (instrument-pick.origin).

(def toggle-instrument-origin (origin)
  (set! instrument-pick.origin
    (if (= instrument-pick.origin origin) "" origin)))

(def instrument-origin-chip (origin label)
  (let ((selected (= instrument-pick.origin origin)))
    (button label
      :variant :ghost
      :background-color (if selected
        :mixer-strip-selected-bg
        :mixer-control-bg)
      :color (if selected :fg :gray)
      :border-color (if selected :buffer-bg :none)
      :height 1.0
      :padding 0.8532
      :font-size 12.0
      :corner-radius 24
      :on-click |x y r| (toggle-instrument-origin origin))))

;; Favorites: right-click an instrument row to heart it; the heart chip
;; narrows every section to hearted rows (it combines with the tier chips and
;; the search). The set lives in favorites.json, owned by the host
;; (src/ui/instrument_favorites.rs); `instrument-pick.favorites-epoch` only
;; exists so a toggle re-renders the tree, which reads the file-backed set
;; natively.

(def instrument-favorites-chip ()
  (let ((selected instrument-pick.favorites-only))
    (button "Favorites"
      :key "instrument-favorites-chip"
      :icon :heart
      :icon-color (if selected :red :gray)
      :width 10.5
      :variant :ghost
      :background-color (if selected
        :mixer-strip-selected-bg
        :mixer-control-bg)
      :color (if selected :fg :gray)
      :border-color (if selected :buffer-bg :none)
      :height 1.0
      :font-size 12.0
      :corner-radius 24
      :on-click |x y r| (set! instrument-pick.favorites-only (not instrument-pick.favorites-only)))))

(def instrument-origin-filter-row ()
  (box :key "instrument-origin-filter" :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0.35
    (h-stack :width :fill :gap 0.25 :align :center
      (instrument-origin-chip "factory" "Factory")
      (instrument-origin-chip "user" "Library")
      (instrument-origin-chip "pkg" "Packages"))))

(def create-items ()
  (do
    instrument-pick.favorites-epoch
    instrument-pick.tags-epoch
    ;; Bumped by the host when an instrument/effect folder changes on disk, so
    ;; a folder a coding agent just wrote lists without a restart.
    (seq-saved-instrument-tree browser-view.search browser.engines
      instrument-pick.origin instrument-pick.favorites-only
      browser.library-epoch browser-view.revision instrument-pick.tags)))

(def toggle-instrument-favorite (item)
  (let ((now (seq-toggle-favorite-instrument (get item :favorite-id))))
    (do
      (set! instrument-pick.favorites-epoch (+ instrument-pick.favorites-epoch 1))
      (status (str (if now "Added to favorites: " "Removed from favorites: ")
                   (get item :label))))))

;; Only saved instruments (Factory / Library / package / Engines rows) and
;; their presets have a menu: builtins, headers and folders open none.
(def open-instrument-menu (event)
  (let ((item (get event :item)))
    (if (and (not (= item nil))
             (or (and (= (get item :kind) "instrument") (get item :favorite-id))
                 (= (get item :kind) "instrument-preset")))
      (do
        (set! instrument-menu.item item)
        (open-menu! instrument-menu event))
      nil)))

;; Tags (docs/instrument-tags-spec.md): a menu row is an instrument (tagged by
;; its id) or a preset (by its instrument's id and its name).
(def tag-target-instrument (item)
  (if (= (get item :kind) "instrument-preset") (get item :instrument) (get item :instrument-id)))

(def tag-target-preset (item)
  (if (= (get item :kind) "instrument-preset") (get item :preset) ""))

(def tag-target-label (item)
  (if (= (get item :kind) "instrument-preset") (get item :preset) (get item :label)))

(def item-tags (item)
  (seq-instrument-tags (tag-target-instrument item) (tag-target-preset item)))

(def bump-instrument-tags! ()
  (set! instrument-pick.tags-epoch (+ instrument-pick.tags-epoch 1)))

;; `text` may hold several tags, comma-separated.
(def add-instrument-tags! (item text)
  (let ((tags (filter (lambda (tag) (not (= tag "")))
                (map (lambda (tag) (string-trim tag)) (string-split text ",")))))
    (when (> (len tags) 0)
      (map (lambda (tag)
             (seq-edit-instrument-tag (tag-target-instrument item) (tag-target-preset item) tag true))
           tags)
      (bump-instrument-tags!)
      (status (str "Tagged " (tag-target-label item) ": " (join-tags tags))))))

(def remove-instrument-tag! (item tag)
  (seq-edit-instrument-tag (tag-target-instrument item) (tag-target-preset item) tag false)
  (bump-instrument-tags!)
  (status (str "Removed tag '" tag "' from " (tag-target-label item))))

;; The shared vocabulary, minus what the row already has, offered as
;; one-click picks under the prompt.
(def instrument-tag-suggestions (current)
  (let ((facets (get (seq-instrument-tag-facets (list) "") :facets)))
    (filter (lambda (tag) (not (listed? tag current)))
      (reduce (lambda (acc facet) (append acc (map (lambda (tag) (get tag :name)) (get facet :tags))))
              (list) facets))))

(def prompt-add-instrument-tag (item)
  (let ((info (item-tags item)))
    (let ((current (append (get info :tags) (get info :inherited))))
      (palette-prompt (str "Add Tag to " (tag-target-label item))
        :placeholder "role:bass, character:dark or any word (comma-separated)..."
        :submit-label "Add Tag"
        :on-submit (lambda (text) (add-instrument-tags! item text))
        :actions (map (lambda (tag)
                        (dict :label tag
                              :on-select (lambda () (add-instrument-tags! item tag))))
                   (instrument-tag-suggestions current))))))

(def instrument-context-menu ()
  (let ((item instrument-menu.item))
    (let ((preset? (and item (= (get item :kind) "instrument-preset")))
          (own (if (and item instrument-menu.open) (get (item-tags item) :tags) (list))))
      (apply menu-of instrument-menu
        (append
          (if preset?
            (list)
            (list
              (menu-item
                (if (and item (seq-favorite-instrument? (get item :favorite-id)))
                  "Remove from Favorites"
                  "Add to Favorites")
                :key "instrument-menu-favorite"
                :on-select (lambda (event)
                  (do
                    (set! instrument-menu.open false)
                    (toggle-instrument-favorite item))))
              (menu-separator :key "instrument-menu-sep-tags")))
          (list
            (menu-item "Add Tag…"
              :key "instrument-menu-add-tag"
              :on-select (lambda (event)
                (do
                  (set! instrument-menu.open false)
                  (prompt-add-instrument-tag item)))))
          (map (lambda (tag)
                 (menu-item (str "Remove Tag: " tag)
                   :key (str "instrument-menu-remove-tag-" tag)
                   :on-select (lambda (event)
                     (do
                       (set! instrument-menu.open false)
                       (remove-instrument-tag! item tag)))))
               own))))))

(def enter-new-instrument-editor ()
  :doc "Open the editor on a new custom instrument."
  :command "Create Instrument…"
  :icon :piano
  :group "Create"
  (clear-editor-name!)
  (host-command "enter-new-instrument-editor" (dict)))

(def add-builtin-instrument-track (name)
  (if (or (= name "sampler") (= name "modulator") (= name "rack") (= name "layer-rack"))
    (eseq.seq-panels/seq-show-fx-lower-panel)
    nil)
  (if (= name "sampler")
    (add-sampler-track)
    (if (= name "modulator")
      (add-modulator-track)
      (if (= name "rack")
        (add-rack-track)
        (if (= name "layer-rack")
          (add-new-layer-rack-track)
          (status "Choose an instrument"))))))

(def activate-builtin-instrument (name)
  ;; With a drum rack selected selection.track is whatever was selected
  ;; before the rack, so converting it in place would rewrite an unrelated
  ;; track behind the visible selection: add a new track instead.
  (if (and (= name "sampler")
           (< (selected-drum-rack-id) 0)
           (replaceable? selection.track))
    (swap-track-builtin-instrument (current-index) name false)
    (add-builtin-instrument-track name)))

;; A browser tab's tree as palette choices: every row whose :kind is one of
;; `kinds`, flattened, each labelled with the folder it sits in.
(def palette-tree-entries (items folder kinds)
  (reduce
    (lambda (acc item)
      (if (listed? (get item :kind) kinds)
        (append acc (list (dict :label (get item :label) :value item :detail folder)))
        (let ((children (get item :children)))
          (if children
            (append acc (palette-tree-entries children (get item :label) kinds))
            acc))))
    (list)
    items))

;; The palette's "Add Instrument" choices: the Instruments tab's instruments
;; (factory, library, packages, builtins). The tab's "Engines" section
;; repeats the project's instruments without a folder (under their
;; tier-qualified, versioned engine ids): one also listed in a folder under
;; the same name keeps only that row.
(def palette-instrument-choices ()
  (let ((entries (palette-tree-entries
                   (seq-saved-instrument-tree "" browser.engines "" false
                     browser.library-epoch browser-view.revision)
                   nil
                   (list "instrument" "builtin-instrument"))))
    (filter
      |e| (or (get e :detail)
              (not (find |other| (and (get other :detail) (= (get other :label) (get e :label))) entries)))
      entries)))

;; The second step: an instrument's presets, after a "Default" that loads
;; none. Search lists the Default as the instrument itself, above presets.
(def palette-preset-choices (instrument)
  (append
    (list (dict :label "Default" :value "" :search :parent))
    (if (= (get instrument :kind) "instrument")
      (seq-instrument-preset-names (get instrument :name))
      (list))))

(def add-instrument (instrument preset)
  :doc "Add a new track playing an instrument at one of its presets.
Lists factory, library, package and builtin instruments (sampler, rack,
modulator) from the Instruments tab, then the instrument's presets. Search
finds an instrument by name, then a preset by name inside its instrument."
  :command "Add Instrument"
  :icon :piano
  :pinned true
  :searchable true
  :choices (instrument palette-instrument-choices preset palette-preset-choices)
  (let ((name (get instrument :name)))
    (if (= (get instrument :kind) "builtin-instrument")
      (add-builtin-instrument-track name)
      (add-instrument-track name preset))))

;; The palette's "Add Effect" / "Add MIDI Effect": the Audio FX and MIDI FX
;; tabs' effects, added to the selected track (or bus) as those tabs do.
(def palette-audio-effect-choices ()
  (palette-tree-entries (seq-audio-effect-tree "") nil
    (list "builtin-audio-effect" "custom-audio-effect")))

(def palette-midi-effect-choices ()
  (palette-tree-entries (seq-midi-effect-tree "") nil (list "midi-effect")))

(def add-audio-effect (effect)
  :doc "Add an audio effect to the selected track's chain.
Lists the built-in and custom effects from the Audio FX tab. With a bus
selected, the effect goes on the bus."
  :command "Add Effect"
  :icon :audio-fx
  :pinned true
  :searchable true
  :prompt "Effect"
  :choices palette-audio-effect-choices
  (activate-audio-effect effect))

(def add-midi-effect (effect)
  :doc "Add a MIDI effect to the selected track."
  :command "Add MIDI Effect"
  :icon :midi-fx
  :searchable true
  :prompt "MIDI Effect"
  :choices palette-midi-effect-choices
  (activate-midi-effect effect))

;; The palette's "Load Preset": the selected track's instrument presets,
;; previewed live as the highlight moves.
(def palette-track-presets () (browser-preset-items))
(def palette-track-preset () (browser-loaded-preset))
(def preview-track-preset (name)
  (if (= name "") (end-preset-preview) (preview-preset name)))
(def revert-track-preset () (end-preset-preview))

(def load-track-preset (preset)
  :doc "Load a preset on the selected track's instrument.
Previews each preset as you move through the list; Esc puts the loaded one back."
  :command "Load Preset"
  :icon :preset
  :pinned true
  :prompt "Preset"
  :choices palette-track-presets
  :current palette-track-preset
  :preview preview-track-preset
  :revert revert-track-preset
  (load-preset preset))

(def select-create-item (item)
  (let ((kind (get item :kind)))
    (if (= kind "header")
      false
      (if (= kind "builtin-instrument")
        (activate-builtin-instrument (get item :name))
        (if (= kind "sampler")
          (enter-create-sampler-mode)
          (if (= kind "new-instrument")
            (enter-new-instrument-editor)
            (if (= kind "instrument")
              (activate-instrument (get item :name))
              ;; A preset nested under its instrument: that instrument at
              ;; that preset.
              (if (= kind "instrument-preset")
                (activate-instrument (get item :name) (get item :preset))
                (status "Choose an instrument")))))))))

(def focus-create-item (item)
  (let ((kind (get item :kind)))
    (do
      (set! instrument-pick.instrument
        (if (= kind "instrument") (get item :name) ""))
      (if (= kind "header")
        false
        (if (or (= kind "instrument") (= kind "builtin-instrument") (= kind "instrument-preset"))
          (status (str (get item :label)))
          (if (= kind "folder")
            (status (str "Folder: " (get item :label)))
            (status "Choose an instrument")))))))

(def fork-selected-instrument ()
  (if (= instrument-pick.instrument "")
    (status "Select a saved instrument to fork")
    (do
      (clear-editor-name!)
      (host-command "enter-fork-instrument-editor"
        (dict :source instrument-pick.instrument)))))

(def drop-instrument-on-folder (event)
  (let ((payload (get event :payload))
        (target (get event :target)))
    (let ((name (get payload :name))
          (folder (get target :folder)))
      (if (and (= (get payload :kind) "instrument") name folder)
        (do
          (host-command "move-saved-instrument" (dict :name name :folder folder))
          (status (str "Move instrument to " (get target :label))))
        ;; Builtins are not files on disk, so there is nothing to move.
        (if (= (get payload :kind) "builtin-instrument")
          (status "Builtin instruments cannot be moved into a folder")
          (status "Drop instruments onto a folder"))))))

;; The instrument the selected track plays, as the tree rows' :instrument-id.
;; The tree greys that row (Finder's unfocused selection), leaving blue to
;; mean "Enter loads this". The load itself is announced by the app toast;
;; the row being compiled carries a spinner (:loading-value).
;; Each track's `selected` is bound, so selecting a track repaints the tree
;; instead of rebuilding the library listing around it.
(def track-instrument-marks ()
  (map (lambda (t) (dict :value t.instrument-id :on #'t.selected)) (tracks)))

(def create-picker ()
  (v-stack :key "create-picker-panel" :width :fill :gap 0.5 :flex 1
    (instrument-origin-filter-row)
    (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
      (scroll :key "create-picker-scroll" :width :fill :flex 1
        (tree
          :key "create-picker-tree"
          :width :fill
          :background-color :buffer-bg
          :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
          :items (create-items)
          :expand-all (not (= browser-view.search ""))
          :drag-type "instrument"
          :drop-types (list "instrument")
          :on-drop (lambda (event) (drop-instrument-on-folder event))
          :on-select (lambda (item) (focus-create-item item))
          :on-activate (lambda (item) (select-create-item item))
          :current-key "instrument-id"
          :current-value (track-instrument-marks)
          :loading-value instrument-pick.loading)))))

(def tab-items ()
  (list
    (dict :name "instruments" :label "Instruments" :icon :piano)
    (dict :name "samples" :label "Samples" :icon :waveform)
    ;; Sounds lists the kits too (its filter row).
    (dict :name "sounds" :label "Sounds" :icon :sine)
    (dict :name "audio-fx" :label "Audio FX" :icon :drop)
    (dict :name "midi-fx" :label "MIDI FX" :icon :note-arrow)
    (dict :name "presets" :label "Presets" :icon :dial)
    (dict :name "projects" :label "Projects" :icon :folder)
    (dict :name "packages" :label "Packages" :icon :package)
    (dict :name "packs" :label "Packs" :icon :packs)))

;; A saved Sound or kit (preset-file) as a tree row; a dragged row carries
;; its :path.
;; ── Collections ──
;; A Sound or kit can sit in one colored collection (a track-palette color).
;; The mixer's "Save to Collection" puts a track or drum rack straight into
;; one; a row's right-click menu moves it. Each collection in use is a tab
;; of its own beside the library tabs (`collection-tab-button`), and the
;; Sounds tab shows a row's color as its chip.

;; The collection a saved Sound or kit is in, as a palette index; -1: none.
(def preset-collection (p)
  (seq-collection-color (str p.type ":" p.path)))

;; In the Sounds tab a collected row shows its color where the others show
;; their type's icon. In a collection's own tab the color is the tab, so
;; every row keeps its type icon there.
(def preset-row (palette p)
  (let ((color (preset-collection p))
        (chip (and (>= (preset-collection p) 0) (not (= browser-view.tab "collection")))))
    (dict :kind p.type :label p.name :name p.name :path p.path
          :icon (if chip nil p.icon)
          :swatch (if chip (nth palette color) nil)
          :collection color
          :pads p.pads :author p.author :tags p.tags)))

;; The saved Sounds or kits whose name has the search text and which are in
;; the chosen collection, as tree rows.
(def preset-rows (files)
  (let ((search (string-downcase browser-view.search))
        (wanted (if (= browser-view.tab "collection") browser-view.collection -1))
        (palette (track-palette)))
    browser-view.collections-epoch
    (filter (lambda (row) (or (< wanted 0) (= (get row :collection) wanted)))
      (map (lambda (p) (preset-row palette p))
        (if (= search "")
          files
          (filter |p| (string-contains? (string-downcase p.name) search) files))))))

;; The colors some Sound, kit or sample is in, in palette order.
(def collections-in-use ()
  browser-view.collections-epoch
  (let ((used (append
                (map preset-collection (append browser.sound-presets browser.kit-presets))
                (seq-collection-sample-colors))))
    (filter (lambda (i) (listed? i used)) (range 0 (len palette-color-names)))))

;; Show collection `i`'s tab.
(def select-collection (i)
  (set! browser-view.collection i)
  (select-tab "collection"))

(def visible-collection-samples ()
  browser-view.collections-epoch
  (if (and (= browser-view.tab "collection") (>= browser-view.collection 0))
    (seq-collection-samples browser-view.collection browser-view.search)
    (list)))

(def collection-samples-tree (items)
  (tree :key "collection-samples-tree"
    :width :fill
    :background-color :buffer-bg
    :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
    :items items
    :font-size browser-row-font
    :selected-path (sample-selected-path)
    :expand-all true
    :focusable true
    :drag-type "sample"
    :on-select (lambda (item) (select-sample item))
    :on-cursor-change (lambda (item) (select-sample item))
    :on-activate (lambda (item) (activate-sample item))
    :on-modified-activate (lambda (item) (modified-activate-sample item))
    :on-right-click (lambda (event) (open-sample-menu event))))

;; Everything in the shown collection: its kits, Sounds and samples, a section each.
(def collection-panel ()
  (let ((kits (visible-kits))
        (sounds (visible-sounds))
        (samples (visible-collection-samples)))
    (v-stack :key "collection-panel" :width :fill :gap 0 :flex 1 :shrink 1
      (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
        (if (and (= (len kits) 0) (= (len sounds) 0) (= (len samples) 0))
          (empty-message
            (if (= browser-view.search "")
              "Nothing in this collection."
              "No matching items in this collection."))
          (scroll :key "collection-tab-scroll" :width :fill :flex 1
            (v-stack :width :fill :gap 0
              (if (> (len kits) 0) (sound-section-title "kits" "Kits" (len kits)) (nothing))
              (if (and (> (len kits) 0) (not (sound-section-folded? "kits"))) (kits-tree kits) (nothing))
              (if (> (len sounds) 0) (sound-section-title "sounds" "Sounds" (len sounds)) (nothing))
              (if (and (> (len sounds) 0) (not (sound-section-folded? "sounds"))) (sounds-tree sounds) (nothing))
              (if (> (len samples) 0) (sound-section-title "samples" "Samples" (len samples)) (nothing))
              (if (and (> (len samples) 0) (not (sound-section-folded? "samples"))) (collection-samples-tree samples) (nothing))))))
      (if (> (len samples) 0) (sample-preview-strip) (nothing)))))

(def open-preset-menu (event)
  (let ((item (get event :item)))
    (when (and item (get item :path))
      (set! preset-menu.item item)
      (open-menu! preset-menu event))))

;; Move the menu's row to collection `color`; -1 takes it out of its own.
(def set-menu-preset-collection (color)
  (let ((item preset-menu.item))
    (set! preset-menu.open false)
    (when item
      (seq-set-collection-color (str (get item :kind) ":" (get item :path)) color)
      (set! browser-view.collections-epoch (+ browser-view.collections-epoch 1)))))

;; Rename the menu's row: the command palette as the name prompt. The host
;; renames the file and the name in it, and its color goes along.
(def rename-menu-preset ()
  (let ((item preset-menu.item))
    (set! preset-menu.open false)
    (when item
      (palette-prompt "Rename"
        :placeholder (get item :name)
        :submit-label "Rename"
        :on-submit (lambda (text)
          (when (not (= text ""))
            (host-command "rename-preset"
              (dict :path (get item :path) :kind (get item :kind) :name text))))))))

(def preset-context-menu ()
  (let ((item preset-menu.item))
    (apply menu-of preset-menu
      (if (and preset-menu.open item)
        (append
          (list
            (menu-item "Rename…" :key "preset-rename" :icon :pencil
              :on-select (lambda (event) (rename-menu-preset)))
            (menu-separator :key "preset-rename-sep"))
          (collection-menu-items "preset-collection"
            (get item :collection)
            set-menu-preset-collection))
        (list)))))

(def visible-sounds ()
  (preset-rows browser.sound-presets))

(def load-sound (item)
  (let ((rack-id (selected-drum-rack-id)))
    (if (>= rack-id 0)
      (host-command "audition-sound-on-rack"
        (dict :group-id rack-id :path (get item :path)))
      (if (no-tracks?)
        (status "Create a track before loading a Sound")
        (host-command "load-sound-onto-track"
          (dict :track (current-index) :path (get item :path)))))))

;; The Sounds tab lists saved Sounds and kits, narrowed by its filter row
;; (`browser-view.sound-filter`). They stay two lists: a Sound loads onto a
;; track, a kit replaces or builds a drum rack, and each drags as its own type.
(def sound-filters ()
  (list (dict :name "all" :label "All")
        (dict :name "sounds" :label "Sounds")
        (dict :name "kits" :label "Kits")))

;; Shared macOS Tahoe-style pill segmented control used by Samples, Sounds,
;; and Packages. Each item is `(dict :name :label :flex)` (with `:flex`
;; defaulting to 1). Thin vertical dividers appear only between adjacent
;; unselected segments, never beside the active pill.
(def pill-segmented-control (bar-key item-key-prefix items active-name on-pick &optional (font-size 10.0))
  (let ((count (len items)))
    (let ((children
            (reduce
              (lambda (acc i)
                (let ((item (nth items i))
                      (prev (if (> i 0) (nth items (- i 1)) nil)))
                  (let ((name (get item :name))
                        (lbl (get item :label))
                        (slug (or (get item :slug) (get item :name)))
                        (flex-w (or (get item :flex) 1))
                        (on (= active-name (get item :name)))
                        (prev-on (and prev (= active-name (get prev :name)))))
                    (let ((seg (box :key (str item-key-prefix slug)
                                    :debug-name (str item-key-prefix slug)
                                    :flex flex-w :height :fill :corner-radius :pill
                                    :background-color (if on :button-primary-bg '(rgba 0 0 0 0))
                                    :on-click |x y r| (on-pick name)
                                 (label lbl :font-size font-size :width :fill :height :fill
                                   :h-align :center :v-align :center
                                   :color (if on :button-primary-fg :widget-label-fg) :bg :transparent))))
                      (if (> i 0)
                        (append acc (list
                          (box :width 0.1 :height 0.72
                            :background-color (if (and (not on) (not prev-on))
                                                :button-border
                                                '(rgba 0 0 0 0)))
                          seg))
                        (append acc (list seg)))))))
              (list)
              (range 0 count))))
      (box :key bar-key :width :fill :height 1.25 :corner-radius :pill :padding 0
        :background-color :mixer-strip-bg
        (apply h-stack (append (list :width :fill :height :fill :gap 0 :align :center) children))))))

(def sound-filter-row ()
  (v-stack :width :fill :gap 0
    (box :height 0.5 :width 0)
    (pill-segmented-control "sound-filter-row" "sound-filter-"
      (sound-filters) browser-view.sound-filter
      (lambda (name) (set! browser-view.sound-filter name))
      10.5)
    (box :height 0.15 :width 0)))

(def sound-section-folded? (name) (listed? name browser-view.sound-folds))

;; A section's header: its name and count; click folds it.
(def sound-section-title (name text count)
  (box :key (str "sound-section-" name) :debug-name (str "sound-section-" name)
    :width :fill :height 1.5
    :on-click |x y r| (set! browser-view.sound-folds
                        (if (sound-section-folded? name)
                          (list-remove browser-view.sound-folds name)
                          (append browser-view.sound-folds (list name))))
    ;; A small inset from the list's left edge.
    (h-stack :width :fill :height :fill :gap 0 :align :center
      (box :width 1.0 :height 0)
      (label (str text "  " count)
        :font-size 9 :color :fg-muted :bg :transparent))))

(def sounds-tree (items)
  (tree :key "sounds-tab-tree"
    :width :fill
    :background-color :buffer-bg
    :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
    :items items
    :font-size browser-row-font
    :focusable true
    :drag-type "sound"
    :on-right-click (lambda (event) (open-preset-menu event))
    :on-activate (lambda (item) (load-sound item))))

(def kits-tree (items)
  (tree :key "kits-tab-tree"
    :width :fill
    :background-color :buffer-bg
    :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
    :items items
    :font-size browser-row-font
    :focusable true
    :drag-type "kit"
    :on-right-click (lambda (event) (open-preset-menu event))
    :on-activate (lambda (item) (load-kit item))))

;; The list for `which`: one kind's rows, or under "all" a section each
;; (click a section's header to fold it).
(def sound-library-list (which)
  (let ((sounds (if (= which "kits") (list) (visible-sounds)))
        (kits (if (= which "sounds") (list) (visible-kits))))
    (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
      (if (and (= (len sounds) 0) (= (len kits) 0))
        (empty-message
          (if (= which "kits")
            "No kits yet. Use the save icon in a drum rack's FX-panel header."
            (if (= which "sounds")
              "No Sounds found. Drag an instrument preset onto the Sounds tab to add one."
              "No Sounds or kits found.")))
        (scroll :key "sounds-tab-scroll" :width :fill :flex 1
          (if (= which "all")
            (v-stack :width :fill :gap 0
              (if (> (len kits) 0) (sound-section-title "kits" "Kits" (len kits)) (nothing))
              (if (and (> (len kits) 0) (not (sound-section-folded? "kits"))) (kits-tree kits) (nothing))
              (if (> (len sounds) 0) (sound-section-title "sounds" "Sounds" (len sounds)) (nothing))
              (if (and (> (len sounds) 0) (not (sound-section-folded? "sounds"))) (sounds-tree sounds) (nothing)))
            (if (= which "kits") (kits-tree kits) (sounds-tree sounds))))))))

(def sounds-panel ()
  (if kit-save.open
    (kit-save-panel)
    (v-stack :key "sounds-panel" :width :fill :gap 0.3 :flex 1
      (sound-filter-row)
      (sound-library-list browser-view.sound-filter))))

;; ── Kits (docs/drum-rack-v2-spec.md, "Polish") ──────────────────────────
;; A kit is a drum rack saved as a browser object: group config + one Sound
;; per pad, no patterns. Activating one replaces the selected drum rack's kit;
;; with no rack selected it builds a new rack beside the existing tracks.
;; Dragged, it says which by where it lands (eseq.drum-rack-v2, "Kit drops"):
;; on a drum rack it replaces that rack's kit, anywhere else it adds a rack.

(def visible-kits ()
  (preset-rows browser.kit-presets))

(def load-kit (item)
  (let ((rack-id (selected-drum-rack-id)))
    (if (>= rack-id 0)
      (host-command "load-kit" (dict :path (get item :path) :group-id rack-id))
      (host-command "load-kit" (dict :path (get item :path))))))

(def enter-kit-save (g)
  (set! browser-view.search "")
  (set! browser-view.mode "audition")
  (set! kit-save.group-id g.gid)
  (set! kit-save.name g.name)
  ;; Default: every scene this rack actually plays. A LEGACY rack (no bank)
  ;; answers true for every scene and the export drops the empty ones itself.
  (set! kit-save.scenes
    (map (lambda (s) s.index)
      (filter (lambda (s) (eseq.drum-rack-v2/scene-plays-clip? g s)) (scenes))))
  (set! kit-save.open true)
  ;; Kits live in the Sounds tab.
  (set! browser-view.sound-filter "kits")
  (select-tab "sounds"))

(def kit-scene-selected? (i)
  (listed? i kit-save.scenes))

(def kit-toggle-scene (i)
  (let ((now (if (kit-scene-selected? i)
               (list-remove kit-save.scenes i)
               (append kit-save.scenes (list i)))))
    ;; Keep the selection in scene order: clip 1..n follow the project's scene
    ;; order, not the order the boxes were ticked.
    (set! kit-save.scenes
      (filter (lambda (s) (listed? s now)) (range 0 (len (scenes)))))))

(def exit-kit-save ()
  (set! kit-save.open false)
  (set! kit-save.scenes (list))
  (set! kit-save.group-id -1))

(def save-kit ()
  (if (= (len kit-save.name) 0)
    (status "Enter a kit name")
    (do
      (host-command "save-rack-as-kit"
        (dict :group-id kit-save.group-id
              :name kit-save.name
              :scenes kit-save.scenes
              :overwrite false))
      (exit-kit-save))))

;; One row per project scene. A ticked scene becomes a clip in the kit, named
;; after the scene; untick every scene to save the old kind of kit (pads and
;; bus chain only).
(def kit-scene-row (sc)
  (h-stack :key (str "kit-save-scene-" sc.index) :width :fill :gap 0.5 :align :center
    (toggle :value (kit-scene-selected? sc.index)
      :on-change (lambda (value) (kit-toggle-scene sc.index)))
    (label sc.name
      :font-size 11 :color :white :bg :transparent :flex 1)))

(def kit-scene-checklist ()
  (v-stack :width :fill :gap 0.3 :flex 1
    (label "Scenes to export as clips"
      :key "kit-save-scenes-title"
      :font-size 10 :color :dim :bg :transparent)
    (scroll :key "kit-save-scenes-scroll" :width :fill :flex 1
      (v-stack :width :fill :gap 0.15
        (each (scenes) |sc| (kit-scene-row sc))))))

(def kit-save-panel ()
  (box :key "kit-save-panel" :width :fill :padding 0.5 :flex 1
    (v-stack :width :fill :gap 0.5 :flex 1
      (h-stack :width :fill :gap 0.5 :align :center
        (label "Save Kit" :font-size 12 :color :white :bg :transparent)
        (box :flex 1 :height 0)
        (button "Cancel"
          :key "kit-save-cancel"
          :variant :ghost
          :width 5.5 :height 1.2 :font-size 9
          :on-click |x y r| (exit-kit-save)
          :color :gray))
      (text-input
        :key "kit-save-name"
        :width :fill
        :value kit-save.name
        :placeholder "kit name..."
        :clearable true
        :on-change (lambda (value) (set! kit-save.name value))
        :height 1.5
        :font-size 12)
      (kit-scene-checklist)
      (button "Save Kit"
        :key "kit-save-confirm"
        :variant :primary
        :width 10 :height 1.2 :font-size 11
        :on-click |x y r| (save-kit)
        :color :white))))

;; A browser still on the old "kits" tab name shows the kits list alone.
(def kits-panel ()
  (if kit-save.open
    (kit-save-panel)
    (sound-library-list "kits")))

(def drop-preset-on-sounds (event)
  (if (= (get event :drag-type) "instrument-preset")
    (let ((name (get (get event :payload) :label)))
      (if name
        (host-command "promote-preset-to-sound"
          (dict :track (current-index browser.track) :name name))
        (status "Drop a preset item onto Sounds")))
    false))

(def tab-button (name label icon)
  (button label
    :key (str "tab-" name)
    :variant :ghost
    :icon icon
    :active (= browser-view.tab name)
    :width :fill
    :height 1.45
    :font-size 11.5
    :h-align :left
    :background-color '(rgba 1 1 1 0.0)
    :active-background-color :dark-gray
    :border-color '(rgba 1 1 1 0.0)
    :highlight-color '(rgba 1 1 1 0.0)
    :shadow-color '(rgba 0 0 0 0.0)
    :corner-radius 16
    :drop-types (if (= name "sounds") (list "instrument-preset") (list))
    :drop-meta (dict :kind "browser-tab" :name name)
    :drop-hover-background-color '(rgba 0.15 0.45 0.70 0.28)
    :on-drop (lambda (event) (drop-preset-on-sounds event))
    :on-click |x y r| (select-tab name)
    :color :widget-label-fg
    :active-color :blue))

(def tab-rail ()
  (let ((tabs (tab-items)))
    (box :key "tabs" :width 12.5 :height :fill 
      (h-stack 
        :width :fill
        :gap 0
        :align :start
        (box :width 0.5)
        (v-stack :width 12.0 :gap 0.08
          (box :height 0.5)
          (each (range 0 (len tabs)) |i|
            (let ((tab (nth tabs i)))
              (tab-button
                (get tab :name)
                (get tab :label)
                (get tab :icon)))))))))

;; Fixed single-row tag strip below the preview waveform/info line: always
;; carves out one row so switching samples never shifts layout, and caps wrap
;; to `:max-rows 1` so only tags that fit completely on that row render.
(def sample-preview-tags ()
  (let ((tags sample-preview.tags))
    (box :key "sample-preview-tags" :debug-name "sample-preview-tags"
         :width :fill :height 1.0 :padding-left 0.2 :padding-right 0.2
         :v-align :center :bg :transparent
      (if (and (list? tags) (> (len tags) 0))
        (wrap :width :fill :max-rows 1 :gap 0.25 :align :center
          (each (range 0 (len tags)) |i|
            (let ((tag (nth tags i))
                  (selected (listed? (nth tags i) sample-pick.tags)))
              (button tag
                :key (str "sample-preview-tag-" i "-" tag)
                :debug-name (str "sample-preview-tag-" tag)
                :variant :ghost
                :background-color (if selected
                  :mixer-strip-selected-bg
                  :mixer-control-bg)
                :color (if selected :fg :dim)
                :border-color (if selected :dim :none)
                :height 0.75
                :padding 0.5
                :font-size 10.0
                :corner-radius 5
                :on-click |x y r| (do
                  (set! browser-view.search "")
                  (toggle-tag tag))))))
        (box :width 0 :height 0 :bg :transparent)))))

(def sample-preview-strip ()
  (box :padding 0.2 :background-color :bg :corner-radius 2
    (v-stack :width :fill :gap 0
      (sample-preview-tags)
      (h-stack :width :fill :gap 0.5 :align :center
        (box :width 0 :flex 1 :bg :transparent
          (preview-strip sample-preview "sample-" :transparent (box :height 0)
            (lambda () (toggle-auto-preview))
            :span sample-preview.span))
        (sample-preview-cover))
      (sample-info-line))))

;; ── The samples filters: Ableton-style accordions, results bar, list header ──

(def drawer-open? (name)
  (listed? name sample-pick.drawers))

(def toggle-drawer (name)
  (set! sample-pick.drawers
    (if (drawer-open? name)
      (list-remove sample-pick.drawers name)
      (append sample-pick.drawers (list name)))))

(def sample-accordion-separator ()
  (box :width :fill :height 0.045 :background-color :border-active))

;; Disclosure triangle for accordions, drawn as an SDF (like `sort-arrow`)
;; so its size matches the section label rather than depending on font glyph
;; metrics: pointing down when open = 1, right when open = 0.
(defwidget accordion-arrow
  :width 0.96 :height 0.48
  :paint-margin 0.1
  :state (open)
  :shader
  (sdf/fill
    (let ((a (+ (* open y) (* (- 1.0 open) x)))
          (b (+ (* open x) (* (- 1.0 open) y)))
          (p1a -0.68) (p1b -0.82) (p2a -0.68) (p2b 0.82) (p3a 0.74) (p3b 0.0))
      (let ((d1 (- (* (- p2a p1a) (- b p1b)) (* (- p2b p1b) (- a p1a))))
            (d2 (- (* (- p3a p2a) (- b p2b)) (* (- p3b p2b) (- a p2a))))
            (d3 (- (* (- p1a p3a) (- b p3b)) (* (- p1b p3b) (- a p3a)))))
        (max (max d1 d2) d3)))
    (material :color :dim)))

;; Ableton-style accordion:
;;   SectionName  ▾/▸
;;   contents
;;   separator
;; Closed, `keep-selected-fn` decides which selected chips stay visible so
;; non-default active filters never hide.
(def sample-accordion (name title facets chip keep-selected-fn)
  (let ((open (drawer-open? name)))
    (let ((shown (if open facets (filter keep-selected-fn facets))))
      (v-stack :key (str "sample-drawer-" name) :width :fill :gap 0
        (box :width :fill :padding 0.35 :bg :transparent
          (v-stack :width :fill :gap 0.25
            (box :key (str "sample-drawer-" name "-title")
              :debug-name (str "sample-drawer-" name "-title")
              :width :fill :bg :transparent
              :on-click (lambda (event) (toggle-drawer name))
              (h-stack :width :fill :gap 0.35 :align :center
                (label title
                  :font-size 11.5 :color :widget-label-fg :hover-color :fg :wrap false :bg :transparent)
                (accordion-arrow
                  :key (str "sample-drawer-" name "-arrow")
                  :open (if open 1 0))))
            (when (> (len shown) 0)
              (wrap :width :fill :gap 0.22 :row-gap 0.18 :align :center
                (each (range 0 (len shown)) |i|
                  (chip (nth shown i)))))))
        (sample-accordion-separator)))))

(def sample-filter-count ()
  (+ (len sample-pick.tags) (len sample-pick.origins)))

;; Between the filters and the list while a filter is on: how many, and the
;; one place that clears them all.
;; What the filter is, when it is one filter that has a name of its own (a
;; pack, a record, a video, a region's parent): the list has no other place
;; to say what it has been narrowed to.
(def named-filter (origins packs)
  ;; The Slices/Resamples category rides in the query origins; it is the
  ;; Type pill, not a user filter, so it never names the bar.
  (let ((chosen (filter (lambda (origin) (and (get origin :selected)
                                             (not (= (get origin :name) sample-pick.category))))
                        (append origins packs))))
    (if (and (= (sample-filter-count) 1) (= (len chosen) 1))
      (get (nth chosen 0) :label)
      nil)))

(def sample-results-bar (count origins packs)
  (let ((filters (sample-filter-count))
      (named (named-filter origins packs)))
    (v-stack :width :fill :gap 0
      (box :height 0.08 :width 0)
      (box :key "sample-results-bar" :width :fill :padding 0.25 :corner-radius 10
        :background-color :cyan
        (h-stack :width :fill :gap 0.4 :align :center
          (box :width 0.2)
          (label (str count (if (>= count 2000) "+" "") (if (= count 1) " result" " results"))
            :font-size 10.5 :color :bg :wrap false :bg :transparent)
          (label (or named (str filters (if (= filters 1) " filter" " filters")))
            :key "sample-results-filter"
            :font-size 10.5 :color :black :width 0 :flex 1 :truncate true :bg :transparent)
          (button "Clear"
            :key "sample-filters-clear"
            :variant :ghost
            :height 0.95
            :padding 0.65
            :font-size 10.0
            :corner-radius 14
            :background-color :dropdown-bg
            :border-color :none
            :color :fg
            :on-click |x y r| (clear-sample-filters))))
      (box :height 0.1 :width 0))))

(def sample-sort-by-date? ()
  (or (= sample-pick.sort "added") (= sample-pick.sort "added-desc")))

(def sample-sort-descending? ()
  (or (= sample-pick.sort "name-desc") (= sample-pick.sort "added-desc")))

;; Clicking the column flips its direction.
(def flip-sample-sort ()
  (set! sample-pick.sort
    (if (= sample-pick.sort "name") "name-desc"
      (if (= sample-pick.sort "name-desc") "name"
        (if (= sample-pick.sort "added-desc") "added" "added-desc")))))

(def pick-sample-sort (sort)
  (set! sample-sort-menu.open false)
  (set! sample-pick.sort sort))

;; The covers are ordered by year, by when their samples were added, or by
;; name; each runs both ways.
(def cover-sort-by? (what)
  (or (= sample-pick.cover-sort what) (= sample-pick.cover-sort (str what "-desc"))))

(def cover-sort-label ()
  (if (cover-sort-by? "added") "Date Added"
    (if (cover-sort-by? "name") "Name" "Year")))

(def cover-sort-descending? ()
  (or (= sample-pick.cover-sort "year-desc")
    (or (= sample-pick.cover-sort "added-desc") (= sample-pick.cover-sort "name-desc"))))

(def flip-cover-sort ()
  (let ((what (if (cover-sort-by? "added") "added" (if (cover-sort-by? "name") "name" "year"))))
    (set! sample-pick.cover-sort
      (if (cover-sort-descending?) what (str what "-desc")))))

(def pick-cover-sort (sort)
  (set! sample-sort-menu.open false)
  (set! sample-pick.cover-sort sort))

;; The direction of the order, drawn (a glyph triangle is whatever the font
;; makes of it): pointing down for descending, up for ascending.
(defwidget sort-arrow
  :width 1.05 :height 0.4
  :paint-margin 0.1
  :state (down)
  :shader
  (sdf/fill
    ;; A triangle whose apex is along +a; a is y, flipped for ascending.
    (let ((a (* y (- (* 2.0 down) 1.0)))
          (b x)
          (p1a -0.7) (p1b -0.85) (p2a -0.7) (p2b 0.85) (p3a 0.7) (p3b 0.0))
      (let ((d1 (- (* (- p2a p1a) (- b p1b)) (* (- p2b p1b) (- a p1a))))
            (d2 (- (* (- p3a p2a) (- b p2b)) (* (- p3b p2b) (- a p2a))))
            (d3 (- (* (- p1a p3a) (- b p3b)) (* (- p1b p3b) (- a p3a)))))
        (max (max d1 d2) d3)))
    (material :color :dim)))

;; The list's column header: the order's name and direction (click to flip)
;; and the ⋯ menu that picks what to order by.
;; One airy row on the panel canvas (no heavy dark bar): the list/covers
;; switch, then the sort controls.
(def sample-list-header ()
  (box :key "sample-list-header" :width :fill :bg :transparent
    (h-stack :width :fill :gap 0 :align :center
      (sample-view-switch)
      (if (= sample-pick.view "list")
        (box :key "sample-sort-direction" :width 0 :flex 1 :padding 0.35
          :on-click (lambda (event) (flip-sample-sort))
          (h-stack :width :fill :gap 0 :align :center
            (label (if (sample-sort-by-date?) "Date Added" "Name")
              :font-size 11.0 :color :fg-muted :hover-color :fg :wrap false :bg :transparent)
            (box :width 0 :flex 1)
            (sort-arrow :key "sample-sort-arrow" :down (if (sample-sort-descending?) 1 0))))
        (box :key "cover-sort-direction" :width 0 :flex 1 :padding 0.35
          :on-click (lambda (event) (flip-cover-sort))
          (h-stack :width :fill :gap 0 :align :center
            (label (cover-sort-label)
              :font-size 11.0 :color :fg-muted :hover-color :fg :wrap false :bg :transparent)
            (box :width 0 :flex 1)
            (sort-arrow :key "cover-sort-arrow" :down (if (cover-sort-descending?) 1 0)))))
      (box :key "sample-sort-menu-button" :padding 0.35
        :on-click (lambda (event) (open-menu! sample-sort-menu event))
        (label "•••" :font-size 9 :color :dim :hover-color :fg :wrap false :bg :transparent)))))

(def sample-sort-menu-view ()
  (menu-of sample-sort-menu
    (menu-item "Name" :key "sample-sort-name"
      :checked (not (sample-sort-by-date?))
      :on-select (lambda (e) (pick-sample-sort "name")))
    (menu-item "Date Added" :key "sample-sort-added"
      :checked (sample-sort-by-date?)
      :on-select (lambda (e) (pick-sample-sort "added-desc")))))

;; The same menu while the covers are showing: what they are ordered by.
(def cover-sort-menu-view ()
  (menu-of sample-sort-menu
    (menu-item "Date Added" :key "cover-sort-added"
      :checked (cover-sort-by? "added")
      :on-select (lambda (e) (pick-cover-sort "added-desc")))
    (menu-item "Name" :key "cover-sort-name"
      :checked (cover-sort-by? "name")
      :on-select (lambda (e) (pick-cover-sort "name")))
    (menu-item "Year" :key "cover-sort-year"
      :checked (cover-sort-by? "year")
      :on-select (lambda (e) (pick-cover-sort "year-desc")))))

;; ── Browsing by cover ──
;; The list can give way to a grid of the sources of one kind (records, by
;; their covers). A tile lists that source's samples under a header with its
;; cover; the header's back arrow returns to the grid.

(def pick-sample-view (view)
  (set! sample-pick.view view))

;; The two view icons are drawn from boxes, not glyphs: three bars for the
;; list, four squares for the covers. A unit is about 16 px wide and 35 tall,
;; which is why the heights look small.
(def view-icon-color (selected)
  (if selected :fg :dim))

(def list-view-icon (selected)
  (v-stack :gap 0.1
    (each (range 0 3) |i|
      (box :width 1.05 :height 0.08 :background-color (view-icon-color selected)))))

(def cover-view-icon (selected)
  (v-stack :gap 0.1
    (each (range 0 2) |row|
      (h-stack :gap 0.2
        (each (range 0 2) |col|
          (box :width 0.4 :height 0.2 
            :background-color (view-icon-color selected)))))))

(def sample-view-icon (key view icon)
  (let ((selected (= sample-pick.view view)))
    (box :key key :padding 0.45 :corner-radius :pill
      :width 2.25
      :height 1.0
      :h-align :center
      :v-align :center
      :background-color (if selected :mixer-strip-bg :transparent)
      :on-click (lambda (event) (pick-sample-view view))
      (icon selected))))

;; List or covers: two small icons at the left of the list's header row.
(def sample-view-switch ()
  (h-stack :key "sample-view-switch" :gap 0.1 :align :center
    (box :width 0.2 :bg :transparent)
    (sample-view-icon "sample-view-list" "list" (lambda (selected) (list-view-icon selected)))
    (sample-view-icon "sample-view-covers" "record" (lambda (selected) (cover-view-icon selected)))))

;; A cover's click: that record's samples in the list. The tags stay on, so
;; "breaks" then a cover gives that record's breaks; the search text goes,
;; since it may have matched the record's name and not its samples.
(def open-source-tile (filter)
  (set! browser-view.search "")
  (set! sample-pick.view "list")
  (set! sample-pick.from-covers true)
  (set! sample-pick.origins (list filter)))

;; ── An opened album ──
;; While the list is narrowed to one record (or one video), a header over it
;; shows which: the cover, the name, the year and label. Its arrow goes back,
;; to the covers when the album was opened from them (they keep their scroll
;; position), else to the unfiltered list.

(def source-filter? (origin)
  (or (= (substring origin 0 7) "source/") (= (substring origin 0 8) "capture/")))

;; The source or capture filter in force, or nil.
(def opened-source-filter ()
  (let ((found (filter (lambda (origin) (source-filter? origin)) sample-pick.origins)))
    (if (> (len found) 0) (nth found 0) nil)))

(def close-opened-source ()
  (let ((opened (opened-source-filter)))
    ;; The sample that was being previewed belongs to the album being left:
    ;; it is no longer on screen, so neither is its preview.
    (set! sample-pick.sample "")
    (sync-sample-preview "")
    (set! sample-pick.origins (list-remove sample-pick.origins opened))
    (if sample-pick.from-covers (set! sample-pick.view "record") nil)
    (set! sample-pick.from-covers false)))

(def opened-source-header (filter)
  (let ((source (seq-sample-filter-source filter)))
    (let ((art (if source (get source :image) nil))
          (name (if source (get source :line) "(unknown source)"))
          (meta (if source (get source :meta) "")))
      (box :key "sample-source-header" :width :fill :padding 0.3
        :background-color :mixer-strip-bg
        (h-stack :width :fill :gap 0.5 :align :center
          (box :key "sample-source-back" :padding 0.3 :corner-radius 5 :bg :transparent
            :on-click (lambda (event) (close-opened-source))
            (label "‹" :font-size 18 :color :dim :hover-color :fg :wrap false :bg :transparent))
          (if art
            (image :key "sample-source-header-image" :src art :width 3.6 :aspect 1 :radius 4)
            (box :width 0 :height 0))
          (v-stack :width 0 :flex 1 :gap 0.1
            (label name :key "sample-source-header-name"
              :font-size 12 :color :fg :width :fill :truncate true :bg :transparent)
            (if (= meta "") (box :width 0 :height 0)
              (label meta
                :key "sample-source-header-meta"
                :font-size 10.5 :color :dim :width :fill :truncate true :bg :transparent))))))))

;; A cover and nothing else: the picture is what is recognized. A record with
;; no cover shows its name in the empty square, so it can still be told apart.
(def source-tile (source)
  (let ((key (str "source-tile-" (get source :uid)))
        (art (get source :image)))
    (box :key key :width :fill :bg :transparent
      :on-click |x y r| (open-source-tile (str "source/" (get source :uid)))
      (if art
        (image :key (str key "-image") :src art :width :fill :aspect 1 :radius 4)
        (box :width :fill :height :fill :padding 0.4 :corner-radius 4
          :background-color :mixer-control-bg
          (label (get source :line) :key (str key "-line") :bg :transparent :font-size 11
            :color :dim :width :fill :wrap true))))))

;; The grid for one kind, narrowed like the list: the search field, the tag
;; chips and any other filter leave only the records that have such samples.
;; The covers share the width equally, as many to a row as stay at least
;; :min-item-width wide: one big cover in a narrow sidebar, two once they fit.
(def source-grid (kind)
  (let ((sources (or (seq-sample-sources kind browser-view.search sample-pick.tags sample-pick.origins
                       sample-pick.cover-sort)
                   (list))))
    (if (= (len sources) 0)
      (empty-message "Nothing found.")
      (scroll :key "sample-source-grid-scroll" :width :fill :flex 1
        (box :width :fill :padding 0.3 :bg :transparent
          (responsive-grid :key "sample-source-grid" :min-columns 1 :max-columns 12
            :min-item-width 7.5 :gap 0.3
            ;; Square on screen: a cell is 16 px wide and about 34.7 tall, so
            ;; a row as tall as it is wide in pixels is 0.46 of its width in
            ;; cells.
            :row-aspect 0.46
            (each (range 0 (len sources)) |i|
              (source-tile (nth sources i)))))))))

(def sample-category-key-slug (name)
  (match name
    "made/slice" "slices"
    "made/resample" "resamples"
    _ "library"))

(def sample-type-chip (cat)
  (let ((name (get cat :name))
        (lbl (get cat :label))
        (selected (get cat :selected)))
    (button lbl
      :key (str "sample-category-" (sample-category-key-slug name))
      :debug-name (str "sample-category-" (sample-category-key-slug name))
      :variant :ghost
      :background-color (if selected :cyan :mixer-control-bg)
      :color (if selected :black :widget-label-fg)
      :border-color (if selected :dim :none)
      :height 0.88
      :padding 0.55
      :font-size 11.0
      :corner-radius 10
      :on-click |x y r| (pick-sample-category name))))

(def sample-type-facets (categories)
  (let ((cats (if (and (list? categories) (> (len categories) 0))
                categories
                (list (dict :name "library" :label "Sample" :count 0)
                      (dict :name "made/slice" :label "Slices" :count 0)
                      (dict :name "made/resample" :label "Resamples" :count 0)))))
    (map (lambda (cat)
           (merge cat :selected (= sample-pick.category (get cat :name))))
         cats)))

;; Submit sample search queries outside `samples-panel-with-activation` so
;; typing in the search box only re-renders `browser-search-header` while the
;; worker debounces. `samples-panel-with-activation` reads `(seq-sample-browser)`
;; and only re-renders when `SAMPLE_BROWSER.generation` advances with new results.
(observe
  browser-view.tab
  stem-jobs-view.epoch
  (seq-sample-browser :request
    browser-view.search
    sample-pick.tags
    (sample-query-origins)
    sample-pick.sort))

(def samples-panel-with-activation (tree-key activation)
  browser-view.collections-epoch
  stem-jobs-view.epoch
  (let ((listing (seq-sample-browser)))
      (let ((tags (get listing :tags))
          (origins (get listing :origins))
          (packs (if (get listing :packs) (get listing :packs) (list)))
          (type-facets (sample-type-facets (if (get listing :categories) (get listing :categories) (list))))
          ;; Stems and active stem-job details are attached in Rust inside
          ;; `seq-sample-browser` so `Rc` cell identities stay intact across
          ;; keystrokes and `tree` hits its row cache without re-mapping rows.
          (items (get listing :items))
          (loading (if (get listing :loading) true false))
          (library-cat? (= sample-pick.category "library")))
        ;; :shrink lets the tab column take the search header's height back:
        ;; the panel measures against the column's full height, so without it
        ;; a chip filter tall enough to scroll pushed the preview strip below
        ;; the buffer and made the whole sidebar scroll.
        (v-stack :key "samples-browser-panel" :width :fill :gap 0 :flex 1 :shrink 1
          ;; Both accordions (Type + Tags) live inside 1 single scroll
          ;; container, Ableton-style.
          (box :key "sample-tag-filter" :width :fill :background-color :buffer-bg :shrink 1
            :padding 0.5
            :min-height (if (> (len tags) 0) 3.5 0)
            (scroll :key "sample-tag-filter-scroll" :width :fill :fit-content true
              (v-stack :width :fill :gap 0
                (sample-accordion "type" "Type" type-facets sample-type-chip
                  (lambda (cat) (and (get cat :selected) (not (= (get cat :name) "library")))))
                (when (or library-cat? (> (len tags) 0))
                  (sample-accordion "tags" "Tags" tags tag-chip
                    (lambda (facet) (get facet :selected)))))))
          ;; In both views: the covers are narrowed by the same filters, and
          ;; the bar is the one place that says so and clears them.
          (if (> (sample-filter-count) 0)
            (if (opened-source-filter)
              (opened-source-header (opened-source-filter))
              (sample-results-bar (len items) origins packs)))
          (sample-list-header)
          (box :width :fill :background-color :buffer-bg :padding 0 :flex 1
            ;; With no results only the empty message needs room, so the
            ;; chips can take the rest instead of scrolling.
            :min-height (if (= (len items) 0) 3 10)
            (if (not (= sample-pick.view "list"))
              (source-grid sample-pick.view)
              (if (= (len items) 0)
                (empty-message
                  (if loading
                    "Loading samples..."
                    (if (= sample-pick.category "made/slice")
                      "No slices yet."
                      (if (= sample-pick.category "made/resample")
                        "No resamples yet."
                        "No samples found."))))
                (scroll :key "samples-tab-scroll" :width :fill :flex 1
                  (tree
                    :key tree-key
                    :width :fill
                    :focusable true
                    :background-color :buffer-bg
                    :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
                    :items items
                    :font-size browser-row-font
                    :selected-path (sample-selected-path)
                    :expand-all true
                    :drag-type "sample"
                    :on-select (lambda (item) (select-sample item))
                    :on-cursor-change (lambda (item) (select-sample item))
                    :on-activate activation
                    :on-modified-activate (lambda (item) (modified-activate-sample item))
                    :on-right-click (lambda (event) (open-sample-menu event)))))))
          ;; The preview belongs to the list's selection. The covers have no
          ;; selection, and their room is better spent on covers.
          (if (= sample-pick.view "list") (sample-preview-strip))
          (if (= sample-pick.view "list") (sample-sort-menu-view) (cover-sort-menu-view))))))

;; Dedicated Packs tab (Ableton-style): one collapsible folder per sample pack.
(def packs-panel ()
  browser-view.collections-epoch
  browser-view.revision
  (let ((items (seq-sample-pack-tree browser-view.search)))
    (v-stack :key "packs-browser-panel" :width :fill :gap 0 :flex 1 :shrink 1
      (box :height 0.25 :width 0)
      (box :width :fill :background-color :buffer-bg :padding 0 :flex 1
        (if (= (len items) 0)
          (empty-message
            (if (= browser-view.search "")
              "No sample packs yet. Right-click a sample to add it to a pack."
              "No matching packs or samples."))
          (scroll :key "packs-tab-scroll" :width :fill :flex 1
            (tree
              :key "packs-tab-tree"
              :width :fill
              :focusable true
              :background-color :buffer-bg
              :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
              :items items
              :font-size browser-row-font
              :selected-path (sample-selected-path)
              :expand-all (not (= browser-view.search ""))
              :drag-type "sample"
              :on-select (lambda (item) (select-sample item))
              :on-cursor-change (lambda (item) (select-sample item))
              :on-activate (lambda (item) (activate-sample item))
              :on-modified-activate (lambda (item) (modified-activate-sample item))
              :on-right-click (lambda (event) (open-sample-menu event))))))
      (sample-preview-strip))))

(def samples-panel ()
  (samples-panel-with-activation
    "samples-tab-tree"
    (lambda (item) (activate-sample item))))

;; Embedded patch-learning browser. `samples-only` is an explicit widget mode,
;; not a second browser implementation: search, tag filters, selection,
;; waveform loading, and auto-preview all stay on the same path as the main
;; browser. Tree activation is the double-click/Enter action and chooses the
;; target instead of loading it into a track.
(def learn-target-display-name (target-path target-name)
  (let ((name (if (= target-name "") (path-filename target-path) target-name))
        (max-chars 30))
    (if (> (len name) max-chars)
      (str (substring name 0 (- max-chars 1)) "…")
      name)))

(def sample-browser-widget (samples-only target-path target-name)
  (if samples-only
    (if (= target-path "")
      (v-stack :key "learn-target-picker" :width :fill :height :fill :gap 0.15 :flex 1
        (subtree :key "learn-target-search-header" (search-header))
        (subtree :key "learn-target-samples-panel"
          (samples-panel-with-activation
            "learn-target-samples-tree"
            (lambda (item) (choose-learn-target item))))
        (sample-context-menu))
      (box :key "learn-target-row" :width :fill :height 3.2
        :background-color :buffer-bg :corner-radius 8 :padding 0.35
        (h-stack :width :fill :height :fill :gap 0.5 :align :center
          (v-stack :width 0 :flex 1 :gap 0.2
            (label "LEARN TARGET" :font-size 8 :color :gray :bg :transparent)
            (label (learn-target-display-name target-path target-name)
              :width :fill :font-size 11 :color :white :bg :transparent)
            (if sample-preview.buffer
              (waveform
                :height 1.25
                :header-height 0
                :bg :buffer-bg
                :waveform-color :dim
                :grid-major-color :transparent
                :grid-minor-color :transparent
                :view-start 0
                :view-duration (get sample-preview.buffer :duration)
                :selection-start 0
                :selection-end (get sample-preview.buffer :duration)
                :buffer sample-preview.buffer)
              (box :height 1.25)))
          (button "Change"
            :key "learn-target-change"
            :variant :secondary
            :width 5.5
            :height 1.3
            :font-size 9.5
            :on-click |x y r| (change-learn-target)
            :color :white))))
    (tabbed-content)))

(def instruments-filter-row ()
  (h-stack :key "instruments-filter-row" :width :fill :gap 0.25 :align :center
    (instrument-favorites-chip)))

;; ── The instruments' tag filters: the same Ableton-style accordions as the
;; samples' (docs/instrument-tags-spec.md). Facets come from
;; `seq-instrument-tag-facets`, which counts each tag against the current
;; selection and leaves out tags that would match nothing, so the chips
;; narrow as filters stack.

(def instrument-drawer-open? (name)
  (listed? name instrument-pick.drawers))

(def toggle-instrument-drawer (name)
  (set! instrument-pick.drawers
    (if (instrument-drawer-open? name)
      (list-remove instrument-pick.drawers name)
      (append instrument-pick.drawers (list name)))))

(def toggle-instrument-tag (tag)
  (if (listed? tag instrument-pick.tags)
    (set! instrument-pick.tags (list-remove instrument-pick.tags tag))
    (set! instrument-pick.tags (append instrument-pick.tags (list tag)))))

(def clear-instrument-tags ()
  (set! instrument-pick.tags (list)))

(def instrument-tag-chip (tag)
  (let ((name (get tag :name))
        (selected (get tag :selected)))
    (button (get tag :label)
      :key (str "instrument-tag-" name)
      :debug-name (str "instrument-tag-" name)
      :variant :ghost
      :background-color (if selected :cyan :mixer-control-bg)
      :color (if selected :black :widget-label-fg)
      :border-color (if selected :dim :none)
      :height 0.88
      :padding 0.55
      :font-size 12.0
      :corner-radius 10
      :on-click |x y r| (toggle-instrument-tag name))))

;; The sample accordion's look, on the instruments' own drawer state. Closed,
;; its selected chips stay visible so an active filter never hides.
(def instrument-accordion (facet)
  (let ((name (get facet :name))
        (open (instrument-drawer-open? (get facet :name))))
    (let ((shown (if open (get facet :tags) (filter (lambda (tag) (get tag :selected)) (get facet :tags)))))
      (v-stack :key (str "instrument-drawer-" name) :width :fill :gap 0
        (box :width :fill :padding 0.35 :bg :transparent
          (v-stack :width :fill :gap 0.25
            (box :key (str "instrument-drawer-" name "-title")
              :debug-name (str "instrument-drawer-" name "-title")
              :width :fill :bg :transparent
              :on-click (lambda (event) (toggle-instrument-drawer name))
              (h-stack :width :fill :gap 0.35 :align :center
                (label (get facet :label)
                  :font-size 11.5 :color :widget-label-fg :hover-color :fg :wrap false :bg :transparent)
                (accordion-arrow
                  :key (str "instrument-drawer-" name "-arrow")
                  :open (if open 1 0))))
            (when (> (len shown) 0)
              (wrap :width :fill :gap 0.22 :row-gap 0.18 :align :center
                (each (range 0 (len shown)) |i|
                  (instrument-tag-chip (nth shown i)))))))
        (sample-accordion-separator)))))

(def instrument-results-bar (matches)
  (let ((filters (len instrument-pick.tags)))
    (v-stack :width :fill :gap 0
      (box :height 0.08 :width 0)
      (box :key "instrument-results-bar" :width :fill :padding 0.25 :corner-radius 10
        :background-color :cyan
        (h-stack :width :fill :gap 0.4 :align :center
          (box :width 0.2)
          (label (str matches (if (= matches 1) " sound" " sounds"))
            :font-size 10.5 :color :bg :wrap false :bg :transparent)
          (label (if (= filters 1)
                   (nth instrument-pick.tags 0)
                   (str filters " filters"))
            :key "instrument-results-filter"
            :font-size 10.5 :color :black :width 0 :flex 1 :truncate true :bg :transparent)
          (button "Clear"
            :key "instrument-filters-clear"
            :variant :ghost
            :height 0.95
            :padding 0.65
            :font-size 10.0
            :corner-radius 14
            :background-color :dropdown-bg
            :border-color :none
            :color :fg
            :on-click |x y r| (clear-instrument-tags))))
      (box :height 0.1 :width 0))))

(def instrument-tag-filters ()
  instrument-pick.tags-epoch
  (let ((listing (seq-instrument-tag-facets instrument-pick.tags instrument-pick.origin
                   browser.library-epoch browser-view.revision)))
    (let ((facets (filter (lambda (facet) (> (len (get facet :tags)) 0)) (get listing :facets))))
      (v-stack :key "instrument-tag-filters" :width :fill :gap 0 :shrink 1
        (when (> (len facets) 0)
          (box :key "instrument-tag-filter" :width :fill :background-color :buffer-bg :shrink 1
            :padding 0.5
            (scroll :key "instrument-tag-filter-scroll" :width :fill :fit-content true
              (v-stack :width :fill :gap 0
                (each facets |facet| (instrument-accordion facet))))))
        (when (> (len instrument-pick.tags) 0)
          (instrument-results-bar (get listing :matches)))))))

(def instruments-panel ()
  (let ((items (create-items))
      (tagged (> (len instrument-pick.tags) 0)))
    (v-stack :key "instrument-tab-panel" :width :fill :gap 0.1 :flex 1 :shrink 1
      ;;    (instruments-filter-row)
      (instrument-tag-filters)
      (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
        (if (and instrument-pick.favorites-only (= (len items) 0))
          (empty-message "No favorites yet. Right-click an instrument to add it.")
          (if (and tagged (= (len items) 0))
            (empty-message "No sounds have every selected tag.")
            (scroll 
              :scrollbar :auto
              :key "instruments-tab-scroll" :width :fill :flex 1
              (tree
                :key "instruments-tab-tree"
                :width :fill
                :background-color :buffer-bg
                :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
                :items items
                :font-size browser-row-font
                :expand-all (if (or instrument-pick.favorites-only tagged) true (not (= browser-view.search "")))
                :focusable true
                :drag-type "instrument"
                :drop-types (list "instrument")
                :on-drop (lambda (event) (drop-instrument-on-folder event))
                :on-select (lambda (item) (focus-create-item item))
                :on-activate (lambda (item) (select-create-item item))
                :on-modified-activate (lambda (item) (select-create-item item))
                :on-right-click (lambda (event) (open-instrument-menu event))
                :current-key "instrument-id"
                :current-value (track-instrument-marks)
                :loading-value instrument-pick.loading))))))))

(def audio-fx-toolbar ()
  (box :width :fill :padding 0.25
    (h-stack :width :fill :gap 0.5 :align :center
      (button "+ New Effect"
        :variant :secondary
        :flex 1
        :height 1.3
        :font-size 10.5
        :on-click |x y r| (enter-new-effect-editor)
        :color :white)
      (button
        (if (= instrument-pick.audio-effect "")
          "Fork…"
          (str "Fork " instrument-pick.audio-effect))
        :variant :secondary
        :flex 1
        :height 1.3
        :font-size 10.5
        :on-click |x y r| (fork-selected-audio-effect)
        :color :white))))

(def audio-fx-panel ()
  (let ((items (do browser.library-epoch (seq-audio-effect-tree browser-view.search))))
    (v-stack :key "audio-fx-tab-panel" :width :fill :gap 0.5 :flex 1
      (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
        (if (= (len items) 0)
          (empty-message "No audio effects found.")
          (scroll 
            :scrollbar :auto
            :key "audio-fx-tab-scroll" :width :fill :flex 1
            (tree
              :key "audio-fx-tab-tree"
              :width :fill
              :background-color :buffer-bg
              :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
              :items items
              :expand-all (not (= browser-view.search ""))
              :font-size browser-row-font
              :focusable true
              :drag-type "audio-effect"
              :drop-types (list "audio-effect")
              :on-drop (lambda (event) (drop-audio-effect-on-folder event))
              :on-select (lambda (item) (select-audio-effect item))
              :on-cursor-change (lambda (item) (select-audio-effect item))
              :on-activate (lambda (item) (activate-audio-effect item))
              :on-modified-activate (lambda (item) (activate-audio-effect item)))))))))

(def midi-fx-panel ()
  (let ((items (seq-midi-effect-tree browser-view.search)))
    (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
      (if (= (len items) 0)
        (empty-message "No MIDI effects found.")
        (scroll :key "midi-fx-tab-scroll" :width :fill :flex 1
          (tree
            :key "midi-fx-tab-tree"
            :width :fill
            :background-color :buffer-bg
            :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
            :items items
            :font-size browser-row-font
            :expand-all (not (= browser-view.search ""))
            :focusable true
            :drag-type "midi-effect"
            :on-select (lambda (item) (select-midi-effect item))
            :on-cursor-change (lambda (item) (select-midi-effect item))
            :on-activate (lambda (item) (activate-midi-effect item))
            :on-modified-activate (lambda (item) (activate-midi-effect item))))))))

(def presets-tab-panel ()
  (v-stack :key "presets-tab-panel" :width :fill :gap 0.22 :padding 0.25 :flex 1
    (instrument-header)
    (if (= browser.instrument-kind "instrument")
      (let ((items (seq-preset-tree (browser-preset-items) browser-view.search
                     (browser-preset-instrument) (browser-user-preset-items))))
        (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
          (if (= (len items) 0)
            (empty-message "No presets found.")
            (scroll :key "presets-tab-scroll" :width :fill :flex 1
              (tree
                :key "presets-tab-tree"
                :width :fill
                :background-color :buffer-bg
                :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
                ;; Like the instrument and effect lists, a click only
                ;; selects (so the row can be dragged); double-click or
                ;; Enter loads it onto the current instrument.
                :items items
                :font-size browser-row-font
                :current-key "label"
                :current-value (browser-loaded-preset)
                :expand-all false
                :focusable true
                :drag-type "instrument-preset"
                :on-activate (lambda (item) (load-preset (get item :label))))))))
      (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
        (empty-message "Presets are available for instrument tracks.")))))

;; Rows of the Packages tree (see `seq-package-tree`): "module" rows carry
;; :module plus, when the module defines instance kinds, :kinds (list of
;; {:id :name}) and :instance-count, and expand to one "instance" row per
;; instance (:instance-id :kind-id :owner :owner-rack :registered?). An
;; "orphan" row groups instances whose package is missing (or whose kind
;; lives in project code) at the end of Loaded.
(def package-item-attachable? (item)
  (let ((module (get item :module))
        (kind (get item :kind)))
    (and (not (= module nil))
         (not (= module ""))
         (or (= kind "module") (= kind "package")))))

(def package-item-kinds (item)
  (let ((kinds (get item :kinds)))
    (if (= kinds nil) (list) kinds)))

(def package-item-instance-count (item)
  (let ((count (get item :instance-count)))
    (if (= count nil) 0 count)))

(def instance-item? (item)
  (= (get item :kind) "instance"))

(def join-tags (tags)
  (if (or (= tags nil) (= (len tags) 0))
    ""
    (reduce (lambda (acc tag) (if (= acc "") tag (str acc ", " tag))) "" tags)))

(def package-tags-suffix (item)
  (let ((tags (get item :tags)))
    (if (and tags (> (len tags) 0))
      (str "  [" (join-tags tags) "]")
      "")))

(def describe-package-item (item)
  (let ((kind (get item :kind))
        (label (get item :label))
        (tags-text (package-tags-suffix item)))
    (if (= kind "module")
      (status (str (get item :module)
        (if (get item :attached?) "  (attached to project)" "")
        (if (get item :always?) "  (always loaded)" "")
        (if (> (package-item-instance-count item) 0)
          (str "  " (package-item-instance-count item) " instance"
            (if (= (package-item-instance-count item) 1) "" "s"))
          "")
        tags-text))
      (if (= kind "instance")
        (status (str label ": " (get item :kind-id) " instance, owned by " (get item :owner)
          (if (get item :registered?) "" " (its package is not loaded)")))
        (if (= kind "package")
          (status (str label " " (get item :detail) tags-text))
          (if (= kind "file")
            (status (str label ": no (module ...) header, so it cannot be attached" tags-text))
            (status (str label tags-text))))))))

;; `kind` is one of the row's :kinds. One read off an unattached module's
;; source has no :id yet; the host resolves it by :kind-name after attaching.
;; A project-owned instance plays only in the viewed bank (docs/rig-spec.md
;; §10), so every create names it (:bank-id).
(def new-instance-of (item kind group-id)
  (let ((fields (if (= (get kind :id) nil)
                  (dict :module (get item :module) :kind-name (get kind :name)
                        :bank-id (scene-viewed-bank-id))
                  (dict :module (get item :module) :kind (get kind :id)
                        :bank-id (scene-viewed-bank-id)))))
    (host-command "packages-new-instance"
      (if (< group-id 0) fields (merge fields :group-id group-id)))))

;; Enter or double-click (instance-kinds spec §8.3). An instance row opens
;; its tab (a placeholder row only says why it cannot). A module row: no kinds -> attach it (the host loads the module
;; first, writes the import line once it evaluates, and answers "already
;; attached" for a second press); exactly one kind and no instances ->
;; create the first instance, attaching first. A module row with instances
;; is a parent: its first click already toggled it open or shut, which is
;; the whole gesture. Package and folder rows only toggle.
(def activate-package-item (item)
  (let ((kind (get item :kind)))
    (if (= kind "instance")
      ;; A placeholder (its kind not registered) has no view to open; its
      ;; menu leaves Open out too.
      (if (get item :registered?)
        (host-command "instance-open" (dict :id (get item :instance-id)))
        (status (str (get item :label) ": its package is not loaded, so it has no view to open")))
      (if (= kind "module")
        (if (> (package-item-instance-count item) 0)
          nil
          (if (= (len (package-item-kinds item)) 1)
            (new-instance-of item (nth (package-item-kinds item) 0) -1)
            (host-command "packages-attach" (dict :module (get item :module)))))
        (if (and (= kind "package") (= (get item :children) nil)
                 (package-item-attachable? item))
          ;; A package with no source rows to expand attaches its entry.
          (host-command "packages-attach" (dict :module (get item :module)))
          (if (= kind "file")
            (status "This file has no (module ...) header, so it cannot be attached")
            nil))))))

(def open-package-menu (event &optional (all-tags '()))
  (let ((item (get event :item)))
    (if (and (not (= item nil))
             (not (= (get item :kind) "header"))
             (or (not (= (get item :kind) "folder"))
                 (not (= (get item :tag-key) nil))))
      (do
        (set! package-menu.item item)
        (set! package-menu.all-tags (if all-tags all-tags (list)))
        (open-menu! package-menu event))
      nil)))

;; `icon` is a `button-icon` name or nil; `group` sections the menu, and
;; `package-menu-rows` puts a divider wherever it changes.
(def package-action (id key label icon group)
  (dict :id id :key key :label label :icon icon :group group))

(def rack-groups ()
  (filter |g| g.rack (groups)))

;; A project-owned instance row's bank entries (docs/rig-spec.md §10):
;; "Turn off in bank C" / "Turn on in bank C"; while it is not on in the
;; viewed bank, "Turn on in bank C like bank A" per bank it plays in (its
;; settings from the first scene there that plays it); "Purge unused
;; sequencers…" on a row every scene switches off.
(def instance-bank-actions (item)
  (let ((id (get item :instance-id))
        (viewed (scene-viewed-bank))
        (row (instance-row id)))
    (if (or (= row nil) (not (= (get item :owner-rack) nil)))
      (list)
      (append
        (append
          (list (dict :id :instance-power :key "power"
                      :label (instance-power-menu-label id) :icon :dial :group :bank))
          (if (= (instance-viewed-state id) :on)
            (list)
            (map (lambda (b)
                   (dict :id :instance-recall
                         :key (str "recall-" b.bid)
                         :bank b
                         :label (str "Turn on in bank " (if viewed viewed.label "") " like bank " b.label)
                         :icon nil
                         :group :bank))
              (filter (lambda (b)
                        (and (not (= b viewed))
                             (not (= (instance-bank-state id b) :off))))
                (banks)))))
        (if (get row :unused)
          (list (package-action :purge-unused "purge-unused" "Purge unused sequencers..." nil :delete))
          (list))))))

;; An instance row's detail with its state in the viewed bank when it is not
;; plainly on there ("project · Off in bank C"), so a switched-off sequencer
;; reads as one in the list. Nested rows are annotated too.
(def bank-annotated-items (items)
  (map (lambda (item)
         (let ((children (get item :children))
               (nested (if children (merge item :children (bank-annotated-items children)) item)))
           (if (and (instance-item? nested) (= (get nested :owner-rack) nil))
             (let ((b (scene-viewed-bank))
                   (bank-state (instance-bank-state (get nested :instance-id) b)))
               (if (= bank-state :on)
                 nested
                 (merge nested :detail
                   (str (get nested :detail) " · " (bank-power-hint nil bank-state (if b b.label ""))))))
             nested)))
    items))

;; Instance row: Open, Rename, Duplicate, Move to <rack> per other rack /
;; Give back to project, the bank entries, Delete. A placeholder (kind not
;; loaded) has no view to open and cannot be duplicated until its package
;; comes back.
(def instance-menu-actions (item)
  (let ((owner-rack (get item :owner-rack))
        (live (get item :registered?)))
    (append
      (append
        (if live
          (list (package-action :open "open" "Open" :document :edit)
                (package-action :rename "rename" "Rename" :pencil :edit)
                (package-action :duplicate "duplicate" "Duplicate" nil :edit))
          (list (package-action :rename "rename" "Rename" :pencil :edit)))
        (append
          (map (lambda (g)
                 (dict :id :move-to-rack
                       :key (str "move-" g.gid)
                       :group-id g.gid
                       :label (str "Move to " g.name)
                       :icon nil
                       :group :move))
            (filter |g| (not (= g.gid owner-rack)) (rack-groups)))
          (if (= owner-rack nil)
            (list)
            (list (package-action :give-back "give-back" "Give back to project" nil :move)))))
      (append
        (instance-bank-actions item)
        (list (package-action :delete-instance "delete" "Delete" nil :delete))))))

(def item-tag-actions (item)
  (let ((tag-key (get item :tag-key))
        (tags (let ((t (get item :tags))) (if t t (list)))))
    (if (or (= tag-key nil) (= tag-key ""))
      (list)
      (append
        (map (lambda (tag)
               (dict :id :remove-tag
                     :key (str "tag-" tag)
                     :tag tag
                     :label tag
                     :checked true
                     :icon nil
                     :group :tags))
          tags)
        (list (package-action :add-tag "add-tag" "Add Tag…" :plus :tags))))))

;; Module / package row: `New <kind>` per kind first (attaching first if needed) --
;; the reason a kind module is in the tree -- then Attach/Remove + Always
;; Load, then Tags (current tags checked to remove + Add Tag…), then the
;; source actions, each section divided from the next.
(def module-menu-actions (item)
  (append
    (append
      (append
        (map (lambda (kind)
               (dict :id :new-instance
                     :key (str "new-" (get kind :name))
                     :kind kind
                     :label (str "New " (get kind :name))
                     :icon :plus
                     :group :create))
          (package-item-kinds item))
        (if (package-item-attachable? item)
          (list
            (if (get item :attached?)
              (package-action :detach "detach" "Remove from Project" :unlink :load)
              (package-action :attach "attach" "Attach to Project" :link :load))
            (if (get item :always?)
              (package-action :stop-always "stop-always" "Stop Always Loading" :bookmark :load)
              (package-action :always "always" "Always Load" :bookmark :load)))
          (list)))
      (item-tag-actions item))
    (if (and (not (= (get item :path) nil))
             (not (= (get item :kind) "package"))
             (not (= (get item :kind) "folder")))
      (append
        (list (if (get item :read-only?)
                (package-action :view "view" "View Source" :document :source)
                (package-action :view "view" "Edit Source" :pencil :source)))
        (if (and (get item :read-only?) (package-item-attachable? item))
          (list (package-action :copy "copy" "Copy to Local" :download :source))
          (list)))
      (list))))

(def package-menu-actions ()
  (let ((item package-menu.item))
    (if (= item nil)
      (list)
      (if (instance-item? item)
        (instance-menu-actions item)
        (module-menu-actions item)))))

(def begin-instance-rename (item)
  (do
    (set! instance-rename.draft (get item :label))
    (set! instance-rename.target (get item :instance-id))))

(def cancel-instance-rename ()
  (set! instance-rename.target -1))

(def commit-instance-rename ()
  (if (< instance-rename.target 0)
    nil
    (do
      (if (> (len instance-rename.draft) 0)
        (host-command "instance-rename"
          (dict :id instance-rename.target :label instance-rename.draft))
        nil)
      (set! instance-rename.target -1))))

(def instance-rename-panel ()
  (box :key "instance-rename-panel" :width :fill :padding 0.25
    (v-stack :width :fill :gap 0.4
      (text-input
        :key "instance-rename-name"
        :width :fill
        :value instance-rename.draft
        :placeholder "instance name..."
        :clearable true
        :auto-focus true
        :select-all-on-focus true
        :on-change (lambda (value) (set! instance-rename.draft value))
        :on-submit (lambda () (commit-instance-rename))
        :on-cancel (lambda () (cancel-instance-rename))
        :height 1.5
        :font-size 12)
      (h-stack :width :fill :gap 0.5 :align :center
        (button "Rename"
          :key "instance-rename-confirm"
          :variant :primary
          :flex 1 :height 1.2 :font-size 10
          :on-click |x y r| (commit-instance-rename)
          :color :white)
        (button "Cancel"
          :key "instance-rename-cancel"
          :variant :ghost
          :flex 1 :height 1.2 :font-size 10
          :on-click |x y r| (cancel-instance-rename)
          :color :gray)))))

(def select-instance-menu-action (item action)
  (let ((id (get action :id))
        (instance (get item :instance-id)))
    (if (= id :open)
      (host-command "instance-open" (dict :id instance))
      (if (= id :rename)
        (begin-instance-rename item)
        (if (= id :duplicate)
          (host-command "instance-duplicate" (dict :id instance))
          (if (= id :move-to-rack)
            (host-command "instance-move" (dict :id instance :group-id (get action :group-id)))
            (if (= id :give-back)
              (host-command "instance-move" (dict :id instance :bank-id (scene-viewed-bank-id)))
              (if (= id :delete-instance)
                (host-command "instance-delete" (dict :id instance))
                (if (= id :instance-power)
                  (toggle-instance-in-viewed-bank! instance)
                  (if (= id :instance-recall)
                    (activate-instance-like-bank! instance (scene-viewed-bank) (get action :bank))
                    (if (= id :purge-unused)
                      (purge-unused-instances!)
                      nil)))))))))))

(def apply-package-tag! (item tags-text)
  (let ((tag-key (get item :tag-key))
        (manifest-tags (let ((t (get item :manifest-tags))) (if t t (list)))))
    (when (and tag-key (not (= tags-text "")))
      (let ((added (seq-package-add-tag tag-key tags-text manifest-tags)))
        (when (and added (> (len added) 0))
          (set! browser-view.package-tags-epoch (+ browser-view.package-tags-epoch 1))
          (status (str "Tagged " (get item :label) ": " (join-tags added))))))))

(def remove-package-tag! (item tag)
  (let ((tag-key (get item :tag-key))
        (manifest-tags (let ((t (get item :manifest-tags))) (if t t (list)))))
    (when tag-key
      (when (seq-package-remove-tag tag-key tag manifest-tags)
        (set! browser-view.package-tags-epoch (+ browser-view.package-tags-epoch 1))
        (status (str "Removed tag '" tag "' from " (get item :label)))))))

;; Prompt for a new tag (or comma-separated tags) on `item`, with existing tags
;; not yet on `item` offered below as one-click actions.
(def prompt-add-package-tag (item)
  (let ((current (let ((t (get item :tags))) (if t t (list))))
        (suggestions (filter (lambda (tag) (not (listed? tag current)))
                       package-menu.all-tags)))
    (palette-prompt "Add Tag"
      :placeholder "tag name (or comma-separated)..."
      :submit-label "Add Tag"
      :on-submit (lambda (text) (apply-package-tag! item text))
      :actions (map (lambda (tag)
                      (dict :label tag
                            :on-select (lambda () (apply-package-tag! item tag))))
                 suggestions))))

(def select-module-menu-action (item action)
  (let ((id (get action :id)))
    (if (= id :new-instance)
      (new-instance-of item (get action :kind) -1)
      (if (= id :attach)
        (host-command "packages-attach" (dict :module (get item :module)))
        (if (= id :detach)
          ;; The host asks first when the module's kinds have instances.
          (host-command "packages-detach" (dict :module (get item :module)))
          (if (= id :always)
            (host-command "packages-always-load" (dict :module (get item :module)))
            (if (= id :stop-always)
              (host-command "packages-stop-always-load" (dict :module (get item :module)))
              (if (= id :add-tag)
                (prompt-add-package-tag item)
                (if (= id :remove-tag)
                  (remove-package-tag! item (get action :tag))
                  (if (= id :view)
                    (host-command "packages-open-source"
                      (dict :path (get item :path) :read-only (get item :read-only?)))
                    (if (= id :copy)
                      (host-command "packages-copy-to-local" (dict :path (get item :path)))
                      nil)))))))))))

(def select-package-menu-action (action)
  (let ((item package-menu.item))
    (do
      (set! package-menu.open false)
      (if (instance-item? item)
        (select-instance-menu-action item action)
        (select-module-menu-action item action)))))

;; The menu's rows: the actions with a divider before each one whose
;; :group differs from the action above it.
(def package-menu-rows (actions)
  (reduce
    (lambda (rows action)
      (if (and (> (len rows) 0)
               (not (= (get (nth rows (- (len rows) 1)) :group) (get action :group))))
        (append rows (list (dict :separator? true :key (get action :key)) action))
        (append rows (list action))))
    (list)
    actions))

(def package-context-menu ()
  (apply menu-of package-menu
    (each (package-menu-rows (if package-menu.open (package-menu-actions) (list))) |action|
      (if (get action :separator?)
        (menu-separator :key (str "package-menu-sep-" (get action :key)))
        (menu-item (get action :label)
          :key (str "package-menu-" (get action :key))
          :icon (get action :icon)
          :checked (if (get action :checked) true false)
          :on-select (lambda (event) (select-package-menu-action action)))))))

(def begin-new-package ()
  (do
    (set! package-draft.name "")
    (set! package-draft.open true)))

(def cancel-new-package ()
  (set! package-draft.open false))

(def create-new-package ()
  (if (= (len package-draft.name) 0)
    (status "Type a package name, for example euclid or my.euclid.sparse")
    (do
      (host-command "packages-create" (dict :name package-draft.name))
      (set! package-draft.open false))))

(def package-new-panel ()
  (box :key "package-new-panel" :width :fill :padding 0.25
    (v-stack :width :fill :gap 0.4
      (text-input
        :key "package-new-name"
        :width :fill
        :value package-draft.name
        :placeholder "name (euclid or my.euclid.sparse)..."
        :clearable true
        :auto-focus true
        :on-change (lambda (value) (set! package-draft.name value))
        :on-submit (lambda () (create-new-package))
        :on-cancel (lambda () (cancel-new-package))
        :height 1.5
        :font-size 12)
      (h-stack :width :fill :gap 0.5 :align :center
        (button "Create"
          :key "package-new-confirm"
          :variant :primary
          :flex 1 :height 1.2 :font-size 10
          :on-click |x y r| (create-new-package)
          :color :white)
        (button "Cancel"
          :key "package-new-cancel"
          :variant :ghost
          :flex 1 :height 1.2 :font-size 10
          :on-click |x y r| (cancel-new-package)
          :color :gray)))))

;; Packages tab: high-order filters (All / Modules / Panels / Packages, mirroring
;; the Sounds tab) plus tag filter chips. Modules are flat instantiable kinds
;; (with active instances nested only when present); Panels are draggable view
;; panels from `eseq.views`; Packages are loose/non-module packages (skins,
;; sample packs, scripts, libraries) and local files.

(def package-filters ()
  (list (dict :name "all" :label "All" :flex 0.7)
        (dict :name "modules" :label "Modules" :flex 1.1)
        (dict :name "panels" :label "Panels" :flex 0.95)
        (dict :name "packages" :label "Packages" :flex 1.25)))

(def set-package-filter (name)
  (when (not (= browser-view.package-filter name))
    (set! browser-view.package-filter name)
    (set! browser-view.package-tags (list))))

(def package-filter-row ()
  (v-stack :width :fill :gap 0
    (pill-segmented-control "package-filter-row" "package-filter-"
      (package-filters) browser-view.package-filter
      (lambda (name) (set-package-filter name))
      9.5)
    (box :height 0.12 :width 0)))

(def toggle-package-tag (tag)
  (if (listed? tag browser-view.package-tags)
    (set! browser-view.package-tags (list-remove browser-view.package-tags tag))
    (set! browser-view.package-tags (append browser-view.package-tags (list tag)))))

(def clear-package-tags ()
  (set! browser-view.package-tags (list)))

(def package-tag-chip (tag)
  (let ((name (get tag :name))
        (selected (get tag :selected)))
    (button name
      :key (str "package-tag-" name)
      :debug-name (str "package-tag-" name)
      :variant :ghost
      :background-color (if selected :button-primary-bg :button-ghost-bg)
      :color (if selected :button-primary-fg :fg-muted)
      :border-color :none
      :height 0.92
      :padding 0.65
      :font-size 10.5
      :corner-radius 14
      :on-click |x y r| (toggle-package-tag name))))

(def package-tag-filter-row (tags)
  (if (= (len tags) 0)
    (nothing)
    (box :key "package-tag-filter" :width :fill :padding 0.12 :bg :transparent
      (wrap :width :fill :gap 0.26 :row-gap 0.22 :align :center
        (each (range 0 (len tags)) |i|
          (package-tag-chip (nth tags i)))
        (if (> (len browser-view.package-tags) 0)
          (button "Clear"
            :key "package-tags-clear"
            :debug-name "package-tags-clear"
            :variant :ghost
            :background-color :transparent
            :color :fg-muted
            :border-color :none
            :height 0.92
            :padding 0.45
            :font-size 10.0
            :corner-radius 14
            :on-click |x y r| (clear-package-tags))
          (nothing))))))

(def package-section-folded? (name) (listed? name browser-view.package-folds))

(def package-section-title (name text count)
  (box :key (str "package-section-" name) :debug-name (str "package-section-" name)
    :width :fill :height 1.5
    :on-click |x y r| (set! browser-view.package-folds
                        (if (package-section-folded? name)
                          (list-remove browser-view.package-folds name)
                          (append browser-view.package-folds (list name))))
    (h-stack :width :fill :height :fill :gap 0 :align :center
      (box :width 0.8 :height 0)
      (label (str text "  " count)
        :font-size 9 :color :fg-muted :bg :transparent))))

(def package-items-tree (key items all-tags)
  (tree
    :key key
    :width :fill
    :background-color :buffer-bg
    :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
    :items items
    :font-size browser-row-font
    :expand-all (or (not (= browser-view.search "")) (> (len browser-view.package-tags) 0))
    :focusable true
    ;; A module row with instances is a parent; its double-click
    ;; still reaches `activate-package-item` (spec §8.3).
    :activate-parents true
    :on-select (lambda (item) (describe-package-item item))
    :on-cursor-change (lambda (item) (describe-package-item item))
    :on-activate (lambda (item) (activate-package-item item))
    :on-right-click (lambda (event) (open-package-menu event all-tags))))

(def packages-panel-count (search)
  (let ((panels browser-view.packages-panels))
    (if panels ((get panels :count) search) 0)))

(def packages-panel-rows (search)
  (let ((panels browser-view.packages-panels))
    (if panels ((get panels :render) search) (nothing))))

(def packages-tab-panel ()
  (do
    browser-view.revision
    browser-view.package-tags-epoch
    (let ((which browser-view.package-filter)
          (has-tags (> (len browser-view.package-tags) 0))
          (listing (seq-package-browser browser-view.search project.instances which browser-view.package-tags)))
      (let ((modules (bank-annotated-items (or (get listing :modules) (list))))
            (module-count (or (get listing :module-count) 0))
            (packages (bank-annotated-items (or (get listing :packages) (list))))
            (package-count (or (get listing :package-count) 0))
            (tags (or (get listing :tags) (list)))
            (all-tags (or (get listing :all-tags) (list)))
            ;; Panels carry no tags, so hide them while tag chips are active in All.
            (panel-count (if (and (= which "all") has-tags) 0 (packages-panel-count browser-view.search))))
        (v-stack :key "packages-tab-panel" :width :fill :gap 0.25 :flex 1
          (if package-draft.open
            (package-new-panel)
            (box :width :fill :height 0))
          (if (>= instance-rename.target 0)
            (instance-rename-panel)
            (box :width :fill :height 0))
          (package-filter-row)
          (package-tag-filter-row tags)
          (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
            (scroll :key "packages-tab-scroll" :width :fill :flex 1
              (if (= which "modules")
                (if (= (len modules) 0)
                  (empty-message (if has-tags "No modules match these tags." "No modules found."))
                  (package-items-tree "packages-modules-tree" modules all-tags))
                (if (= which "panels")
                  (if (= panel-count 0)
                    (empty-message "No panels found.")
                    (packages-panel-rows browser-view.search))
                  (if (= which "packages")
                    (if (= (len packages) 0)
                      (empty-message (if has-tags "No packages match these tags." "No packages found."))
                      (package-items-tree "packages-tab-tree" packages all-tags))
                    ;; "all": collapsible sections matching the filter bar order.
                    (if (and (= (len modules) 0) (= panel-count 0) (= (len packages) 0))
                      (empty-message (if has-tags "Nothing matches these tags." "Nothing found."))
                      (v-stack :key "packages-tab-list" :width :fill :gap 0
                        (if (> (len modules) 0) (package-section-title "modules" "Modules" module-count) (nothing))
                        (if (and (> (len modules) 0) (not (package-section-folded? "modules")))
                          (package-items-tree "packages-modules-tree" modules all-tags)
                          (nothing))
                        (if (> panel-count 0) (package-section-title "panels" "Panels" panel-count) (nothing))
                        (if (and (> panel-count 0) (not (package-section-folded? "panels")))
                          (packages-panel-rows browser-view.search)
                          (nothing))
                        (if (> (len packages) 0) (package-section-title "packages" "Packages" package-count) (nothing))
                        (if (and (> (len packages) 0) (not (package-section-folded? "packages")))
                          (package-items-tree "packages-tab-tree" packages all-tags)
                          (nothing))))))))))))))

;; A project row opens the project, or, with Peek on, shows it read-only
;; for controlled import (docs/rig-spec.md §8, `eseq.project-browser`).
(def activate-project-row (item)
  (if (peek-mode?)
    (peek-project! (get item :label))
    (load-project (get item :label))))

(def project-filters ()
  (list (dict :name "all" :label "All" :flex 1)
        (dict :name "starred" :label "Starred" :flex 1)))

(def set-project-filter (name)
  (when (not (= browser-view.project-filter name))
    (set! browser-view.project-filter name)))

(def project-filter-row ()
  (v-stack :width :fill :gap 0 :padding 0.5
    (pill-segmented-control "project-filter-row" "project-filter-"
      (project-filters) browser-view.project-filter
      (lambda (name) (set-project-filter name))
      9.5)
    (box :height 0.12 :width 0)))

(def toggle-project-tag (tag)
  (if (listed? tag browser-view.project-tags)
    (set! browser-view.project-tags (list-remove browser-view.project-tags tag))
    (set! browser-view.project-tags (append browser-view.project-tags (list tag)))))

(def clear-project-tags ()
  (set! browser-view.project-tags (list)))

(def project-tag-chip (tag)
  (let ((name (get tag :name))
        (selected (get tag :selected)))
    (button name
      :key (str "project-tag-" name)
      :debug-name (str "project-tag-" name)
      :variant :ghost
      :background-color (if selected :button-primary-bg :button-ghost-bg)
      :color (if selected :button-primary-fg :fg-muted)
      :border-color :none
      :height 0.92
      :padding 0.65
      :font-size 10.5
      :corner-radius 14
      :on-click |x y r| (toggle-project-tag name))))

(def project-tag-filter-row (tags)
  (if (= (len tags) 0)
    (nothing)
    (box :key "project-tag-filter" :width :fill :padding 0.12 :bg :transparent
      (wrap :width :fill :gap 0.26 :row-gap 0.22 :align :center
        (each (range 0 (len tags)) |i|
          (project-tag-chip (nth tags i)))
        (if (> (len browser-view.project-tags) 0)
          (button "Clear"
            :key "project-tags-clear"
            :debug-name "project-tags-clear"
            :variant :ghost
            :background-color :transparent
            :color :fg-muted
            :border-color :none
            :height 0.92
            :padding 0.45
            :font-size 10.0
            :corner-radius 14
            :on-click |x y r| (clear-project-tags))
          (nothing))))))

(def toggle-project-star (name)
  (when (and (string? name) (not (= name "")))
    (let ((now (seq-project-toggle-star name)))
      (set! browser-view.projects-meta-epoch (+ browser-view.projects-meta-epoch 1))
      (status (str (if now "Starred " "Unstarred ") name)))))

(def apply-project-tags! (name tags-text)
  (when (and (string? name) (not (= name "")) (not (= tags-text "")))
    (let ((added (seq-project-add-tags name tags-text)))
      (when (and added (> (len added) 0))
        (set! browser-view.projects-meta-epoch (+ browser-view.projects-meta-epoch 1))
        (status (str "Tagged " name ": " (join-tags added)))))))

(def remove-project-tag! (name tag)
  (when (and (string? name) (not (= name "")))
    (when (seq-project-remove-tag name tag)
      (set! browser-view.projects-meta-epoch (+ browser-view.projects-meta-epoch 1))
      (status (str "Removed tag '" tag "' from " name)))))

;; Edit tags for `name` in the command palette: type new (or comma-separated)
;; tags and press Enter to add, or select any listed tag to remove/add it.
;; Stays open after each edit so multiple tags can be managed in one flow;
;; Esc, clicking outside, or Enter on an empty field closes it.
(def open-project-tags-palette (name)
  (when (and (string? name) (not (= name "")))
    (let ((current (or (seq-project-tags name) (list)))
          (all-tags (or (seq-project-all-tags) (list))))
      (let ((suggestions (filter (lambda (tag) (not (listed? tag current))) all-tags)))
        (let ((remove-actions
                (map (lambda (tag)
                       (dict :label tag
                             :checked true
                             :detail "Remove"
                             :on-select (lambda ()
                                          (remove-project-tag! name tag)
                                          (open-project-tags-palette name))))
                     current))
              (add-actions
                (map (lambda (tag)
                       (dict :label tag
                             :checked false
                             :detail "Add"
                             :on-select (lambda ()
                                          (apply-project-tags! name tag)
                                          (open-project-tags-palette name))))
                     suggestions)))
          (palette-prompt "Edit Tags"
            :placeholder (str "Add tag for " name " (comma-separated)...")
            :submit-label "Add Tag"
            :on-submit (lambda (text)
                         (when (not (= text ""))
                           (apply-project-tags! name text)
                           (open-project-tags-palette name)))
            :actions (append remove-actions add-actions)))))))

(def open-project-menu (event)
  (let ((item (get event :item)))
    (when (and (not (= item nil)) (get item :label))
      (set! project-menu.item item)
      (open-menu! project-menu event))))

(def project-context-menu ()
  (let ((name (if project-menu.item (get project-menu.item :label) "")))
    (let ((starred (and (not (= name "")) (seq-project-starred? name))))
      (menu-of project-menu
        (menu-item (if starred "Unstar Project" "Star Project")
          :key "project-menu-star"
          :icon :star
          :on-select (lambda (event)
                       (set! project-menu.open false)
                       (toggle-project-star name)))
        (menu-item "Edit Tags…"
          :key "project-menu-edit-tags"
          :icon :pencil
          :on-select (lambda (event)
                       (set! project-menu.open false)
                       (open-project-tags-palette name)))))))

(def projects-list-panel ()
  (do
    browser-view.projects-meta-epoch
    (let ((starred-only (= browser-view.project-filter "starred"))
          (has-tags (> (len browser-view.project-tags) 0))
          (listing (seq-project-browser browser-view.search
                     (= browser-view.project-filter "starred")
                     browser-view.project-tags)))
      (let ((items (or (get listing :items) (list)))
            (tags (or (get listing :tags) (list))))
        (v-stack :key "projects-tab-panel" :width :fill :gap 0.35 :flex 1
          ;(box :width :fill :padding 0.25
          ;  (h-stack :width :fill :gap 0.5 :align :center
          ;    (button "New Project"
          ;      :key "project-new-button"
          ;      :variant :secondary
          ;      :flex 1
          ;      :height 1.3
          ;      :font-size 10.5
          ;      :on-click |x y r| (new-project)
          ;      :color :white)
          ;    (peek-mode-button)))
          (project-filter-row)
          (project-tag-filter-row tags)
          (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
            (if (= (len items) 0)
              (empty-message
                (if (and starred-only has-tags)
                  "No starred projects match these tags."
                  (if starred-only
                    "No starred projects yet. Right-click a project to star it."
                    (if has-tags
                      "No projects match these tags."
                      "No projects found."))))
              (scroll :key "projects-tab-scroll" :width :fill :flex 1
                (tree
                  :key "projects-tab-tree"
                  :width :fill
                  :background-color :buffer-bg
                  :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
                  :items items
                  :font-size browser-row-font
                  :selected-label project.name
                  :detail-yields true
                  :expand-all false
                  :focusable true
                  :on-select (lambda (item) (activate-project-row item))
                  :on-activate (lambda (item) (activate-project-row item))
                  :on-right-click (lambda (event) (open-project-menu event)))))))))))

(def projects-tab-panel ()
  (if (peek-open?)
    (peek-panel)
    (projects-list-panel)))

(def active-tab-panel ()
  (if (= browser-view.tab "samples") (samples-panel)
    (if (= browser-view.tab "packs") (packs-panel)
    (if (= browser-view.tab "collection") (collection-panel)
    (if (= browser-view.tab "sounds") (sounds-panel)
    (if (= browser-view.tab "kits") (kits-panel)
    (if (= browser-view.tab "instruments") (instruments-panel)
      (if (= browser-view.tab "audio-fx") (audio-fx-panel)
        (if (= browser-view.tab "midi-fx") (midi-fx-panel)
          (if (= browser-view.tab "presets") (presets-tab-panel)
            (if (= browser-view.tab "packages") (packages-tab-panel)
              (projects-tab-panel))))))))))))

(def rail-tab-selected-bg :buffer-tab-selected-bg)

;; One library tab of the rail's column: an icon, on a lighter chip while
;; its tab shows.
(def icon-tab-button (name label icon)
  (button ""
    :key (str "icon-tab-" name)
    :variant :ghost
    :icon icon
    :active (= browser-view.tab name)
    :width :fill
    :height 1.4
    :font-size 13
    :background-color '(rgba 1 1 1 0.0)
    :active-background-color rail-tab-selected-bg
    :border-color '(rgba 1 1 1 0.0)
    :highlight-color '(rgba 1 1 1 0.0)
    :shadow-color '(rgba 0 0 0 0.0)
    :corner-radius 8
    :drop-types (if (= name "sounds") (list "instrument-preset") (list))
    :drop-meta (dict :kind "browser-tab" :name name)
    :drop-hover-background-color '(rgba 0.15 0.45 0.70 0.28)
    :on-drop (lambda (event) (drop-preset-on-sounds event))
    :on-click |x y r| (select-tab name)
    :color :fg-muted
    :active-color :fg))

;; The rail's tabs after "views", in order. Kits, presets and MIDI FX stay
;; in the wide browser: presets are also on the instrument panel and in the
;; command menu.
(def rail-tab-names
  (list "instruments" "samples" "sounds" "audio-fx" "projects" "packages" "packs"))

(def rail-tabs ()
  (let ((all (tab-items)))
    (map (lambda (name) (find-by-key all :name name)) rail-tab-names)))

;; A collection's tab: its color, on the selected chip while it shows.
(def collection-tab-button (i color)
  (let ((on (and (= browser-view.tab "collection") (= browser-view.collection i))))
    (box :key (str "collection-tab-" i) :debug-name (str "collection-tab-" i)
      :width :fill :height 1.35 :corner-radius 8
      :background-color (if on rail-tab-selected-bg '(rgba 0 0 0 0))
      :on-click |x y r| (select-collection i)
      (v-stack :width :fill :height :fill :gap 0
        (box :width 0 :height 0 :flex 1)
        (h-stack :width :fill :gap 0
          (box :width 0 :height 0 :flex 1)
          (box :width 1.4 :height 0.62 :corner-radius :pill :background-color color)
          (box :width 0 :height 0 :flex 1))
        (box :width 0 :height 0 :flex 1)))))

;; The rail's tabs, a column down the browser's left edge: the library tabs,
;; then one per collection in use (the views are a section of their own above
;; the browser, ui/views.lisp).
(def rail-tab-column ()
  (let ((tabs (rail-tabs))
      (used (collections-in-use))
      (palette (track-palette)))
    (box :key "icon-tabs" :width 3.8 :height :fill :padding 0
      (scroll :key "icon-tabs-scroll" :width :fill :height :fill :scrollbar :auto
        (v-stack :key "icon-tabs-column" :width 3.0 :gap 0.28
          (box :height 0.2)
          (each (range 0 (len tabs)) |i|
            (let ((tab (nth tabs i)))
              (box :width 3
              (icon-tab-button (get tab :name) (get tab :label) (get tab :icon)))))
          (if (> (len used) 0)
            (v-stack (box :height 0.35)
              (box :key "collection-tabs-rule" :width :fill :height 0.06
                :background-color :mixer-strip-selected-bg)
              (nothing)))
          (each used |i| (collection-tab-button i (nth palette i))))))))

;; Full-bleed 1px hairline across the flush sidebar (Logic-style).
(def sidebar-hairline (key)
  (box :key key :width :fill :height 0.045 :background-color :border-active))

;; The search field across the top, a full-bleed hairline under it, and below
;; that the icon rail beside the active tab panel.
(def narrow-tabbed-content ()
  (v-stack :key "tabbed-browser-column" :width :fill :height :fill :gap 0 :flex 1
    (box :height 0.2 :width 0)
    (h-stack :key "narrow-search-row" :width :fill :gap 0 :align :center
      (box :width 0.45 :height 0)
      (box :width 0 :flex 1 :padding 0
        (subtree :key "browser-search-header" (search-header)))
      (box :width 0.25 :height 0))
    (box :height 0.25 :width 0)
    (sidebar-hairline "sidebar-search-separator")
    ;; What is left under the search field (a :fill height here would be
    ;; the whole column, overflowing the buffer by it).
    (h-stack :key "tabbed-browser-row" :width :fill :height 0 :gap 0.3 :flex 1 :align :stretch
      (box :width 0.55 :height 0)
      (rail-tab-column)
      (box :key "active-tab-panel" :width 0 :flex 1 :height :fill :padding 0
        (subtree :key "browser-active-tab-panel"
          (v-stack :key "active-tab-column" :width :fill :height :fill :gap 0.15
            (active-tab-panel))))
      ;(box :width 0.5 :height 0)
      )))

(def tabbed-content ()
  (if layout/views-rail
    (narrow-tabbed-content)
    (wide-tabbed-content)))

(def wide-tabbed-content ()
  (v-stack :key "tabbed-browser-column" :width :fill :height :fill :gap 0.15 :flex 1
    (subtree :key "browser-search-header" (search-header))
    (h-stack :key "tabbed-content" :width :fill :gap 0.5 :flex 1 :align :stretch 
      (tab-rail)
      (box
        :width 0.2
        :height :fill
        :background-color :bg
        )
      (box
        :key "active-tab-panel" :width 0 :flex 1 :padding 0 :height :fill
        (subtree :key "browser-active-tab-panel"
          (v-stack
            :key "active-tab-column" :width :fill :height :fill :gap 0.15 :flex 1
            (active-tab-panel)))))))

(def main-panel ()
  (v-stack :key "tabbed-browser" :width :fill :height :fill :gap 0.45 :flex 1
    (tabbed-content)))

(def preset-search-bar ()
  (box :key "preset-search-bar" :width :fill :height 1.8 :padding 0.15
    (h-stack :width :fill :gap 0.5 :align :center
      (text-input
        :flex 1
        :value browser-view.preset-search
        :placeholder "Search presets..."
        :clearable true
        :on-change (lambda (v) (set! browser-view.preset-search v))
        :height 1.5
        :font-size 12
        (mag-glass)))))

(def presets-panel ()
  (v-stack :key "preset-list-panel" :width :fill :gap 0.22 :flex 1
    (instrument-header)
    (preset-search-bar)
    (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
      (scroll :key "preset-list-scroll" :width :fill :flex 1
        (tree
          :key "preset-list-tree"
          :width :fill
          :background-color :buffer-bg
          :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
          :items (seq-preset-tree (browser-preset-items) browser-view.preset-search
                   (browser-preset-instrument))
          :current-key "label"
          :current-value (browser-loaded-preset)
          :expand-all false
          :focusable true
          :drag-type "instrument-preset"
          :on-activate (lambda (item) (load-preset (get item :label))))))))

(def projects-panel ()
  (let ((items (seq-project-tree browser-view.search)))
    (box :width :fill :background-color :buffer-bg :corner-radius 8 :padding 0 :flex 1
      (if (= (len items) 0)
        (box :padding 1
          (label "No projects found."
            :font-size 10
            :color :gray
            :bg :transparent))
        (scroll :key "project-list-scroll" :width :fill :flex 1
          (tree
            :key "project-list-tree"
            :width :fill
            :background-color :buffer-bg
            :row-height browser-row-height :row-bg-alt browser-row-alt :file-color browser-row-fg
            :items items
            :selected-label project.name
            :expand-all false
            :on-select (lambda (item) (load-project (get item :label)))
            :on-activate (lambda (item) (load-project (get item :label)))))))))

;; ── Preset save sidebar ──

;; The preset an Overwrite would replace: the target slot's, else the track's.
(def preset-save-loaded ()
  (if (< preset-save.rack-slot 0)
    browser.preset
    (let ((s (nth (filter |s| (= s.index preset-save.rack-slot) browser.rack-slots) 0)))
      (if s s.preset ""))))

(def preset-save-payload (name overwrite)
  (if (< preset-save.rack-slot 0)
    (dict :name name :overwrite overwrite)
    (dict :name name :overwrite overwrite :rack-slot preset-save.rack-slot)))

;; Save Preset: the command palette as the name prompt. Its Save row saves
;; a new preset under the typed name; with a preset loaded, the row under it
;; overwrites that one.
(def enter-preset-save (&optional (rack-slot -1))
  (set! preset-save.rack-slot rack-slot)
  (let ((loaded (preset-save-loaded)))
    (palette-prompt "Save Preset"
      :placeholder "Preset name"
      :submit-label "Save"
      :on-submit (lambda (text)
        (if (= text "")
          (status "Enter a preset name")
          (host-command "save-preset" (preset-save-payload text false))))
      :actions (if (= loaded "")
                 (list)
                 (list (dict :label (str "Overwrite " loaded)
                             :on-select (lambda ()
                               (if (< rack-slot 0)
                                 (host-command "overwrite-preset" (dict))
                                 (host-command "save-preset" (preset-save-payload loaded true))))))))))

;; ── Build widgets ──

;; The patch editor's save / run mode / leave controls are its toolbar's
;; (ui/patch-toolbar.lisp), so the browser is the browser while it is open.
(def build-widgets ()
  (list (tabbed-content)))

;; Not in the render: it reads the current track, so each selection would
;; re-render the whole browser.
(observe (sync-track-search))

;; ── Reactive rendering (like ui/main.lisp) ──

(def root-widget ()
  (do
    browser-view.revision
      (v-stack :width :fill :height :fill
        :gap (if layout/views-rail 0 0.4)
        :padding (if layout/views-rail 0 0.15)
        (build-widgets)
        (package-context-menu)
        (preset-context-menu)
        (sample-context-menu)
        (instrument-context-menu)
        (project-context-menu))))

;; Host commands call this after the files behind a tree change. It re-runs
;; the `effect-buffer` below rather than rendering the tree a second way: a
;; `render-widget-to-buffer` render gives every widget a different identity,
;; so the next reactive render (opening a context menu, say) dropped the
;; trees' open folders and scrolled them back to the top.
(def refresh-buffer ()
  (set! browser-view.revision (+ browser-view.revision 1)))

;; Widget-only buffer: take the shared sequencer keymap (was an implicit host default).
(set-buffer-mode-for "*samples*" "eseq.sequencer-keys/sequencer-keys")
(effect-buffer "*samples*"
  (root-widget))

;; ── Entry point: just switch to the buffer ──

(def sample-browser-here ()
  (set! source-buffer (current-buffer-name))
  (set! browser-view.search "")
  (set! browser-view.mode "audition")
  (set! browser-view.tab
    (if (and (= browser.instrument-kind "instrument")
             (= (selected-rack-sampler-slot) nil))
      "presets" "samples"))
  (switch-to-buffer "*samples*"))

(bind-key "C-x s" "sample-browser-here")
