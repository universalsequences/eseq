;; Instrument panel composition for sampler, rack, modulator, and synth tracks.
(module eseq.effects.instrument-panel)

(import eseq.macro-state :as ms :refer (macro-arm))
(import eseq.effects.devices :as dv)
(import eseq.effects.panel-data :as pd)
(import eseq.view-kit :refer (listed? open-menu! menu-of))
(import eseq.scene-banks :refer (scene-viewed-bank scene-viewed-bank-id scene-viewed-bank-label))
(import eseq.effects.state :as st :refer (effect-mods instrument-view))
(import eseq.effects.add-fx-menu :as afm)
(import eseq.effects.param-controls :as pc)
(import eseq.effects.drag-drop :as dd)
(import eseq.effects.effect-panels :as ep)
(import eseq.effects.panel-frame :as pf)
(import eseq.effects.panel-bodies :as pb)
(import eseq.effects.pad-variants :as pv)
(import eseq.kinds :refer (browser))
(import eseq.effects.track-panels :as tp)
;; Mutual imports with the sampler/modulator panels (this file dispatches to
;; them; sampler-panel routes rack drops back through
;; rack-selected-instrument-drop). Load-once terminates the cycle.
(import eseq.effects.sampler-panel :as sp)
(import eseq.effects.modulator-panel :as mp)
(import eseq.effects.sequencer-panel :as seqp)

(export rack-panel-toggle-slot-list
        preset-menu
        rack-panel-toggle-selected-chain
        rack-panel-toggle-macros
        rack-panel-toggle-seq
        rack-macro-arm
        rack-panel-drop-on-rack
        rack-selected-instrument-drop
        rack-slot-select
        rack-slot-select-delete-target
        rack-slot-set-gain
        rack-slot-set-choke-group-label
        rack-selected-fx-panel
        rack-slot-fx-drop-panel
        rack-slot-track-fx-divider
        instrument-polyphony-control
        instrument-panel)

;; Migration aliases (module spec §10), all identity: every name below keeps
;; its spelling and is reached flat by an unconverted caller —
;; ui/capture-fixtures/rack-macro-mapping-sidebar.lisp (rack-macro-arm) — or
;; by Rust test evals in src/ui/state_values/tests.rs and src/ui/tests.rs
;; (the rack-panel-toggle-*/rack-slot-*/drop entry points).
;; (The buffers.lisp aliases retired with eseq.effects.buffers, which now
;; imports this module.)

;; `sbrowser-drop-sound-on-track` / `sbrowser-enter-preset-save` stay bare:
;; owned by eseq.browser (a UI-root module that must not be imported from
;; library code); reached through its compat aliases.

(def rack-panel-toggle-slot-list (inst)
  (st/rack-panel-set-view (get inst :track-id)
    (not (st/rack-panel-slot-list-open inst))
    (st/rack-panel-macros-open inst) (st/rack-panel-selected-chain-open inst)))

(def rack-panel-toggle-selected-chain (inst)
  (st/rack-panel-set-view (get inst :track-id)
    (st/rack-panel-slot-list-open inst) (st/rack-panel-macros-open inst)
    (not (st/rack-panel-selected-chain-open inst))))

(def rack-panel-toggle-macros (inst)
  (let ((open (not (st/rack-panel-macros-open inst))))
    (st/rack-panel-set-view (get inst :track-id)
      (st/rack-panel-slot-list-open inst) open (st/rack-panel-selected-chain-open inst))
    (if (not open) (ms/rack-clear-mapping-arm) false)))

(def rack-panel-toggle-seq (inst)
  (st/rack-panel-set-seq-open inst (not (st/rack-panel-seq-open inst))))

;; Rack vertical tab button — shares the sidebar icon rail's chip and
;; monochrome stroke tokens (`browser.lisp/icon-tab-button`), sized compactly
;; for the rack rail.
(def rack-view-tab (key icon active on-click)
  (button ""
    :key key
    :debug-name key
    :variant :ghost
    :icon icon
    :active active
    :width 2.85
    :height 1.42
    :font-size 11
    :background-color '(rgba 1 1 1 0.0)
    :active-background-color :buffer-tab-selected-bg
    :border-color '(rgba 1 1 1 0.0)
    :highlight-color '(rgba 1 1 1 0.0)
    :shadow-color '(rgba 0 0 0 0.0)
    :corner-radius 12
    :color :fg-muted
    :active-color :fg
    :on-click on-click))

(def rack-panel-view-toolbar (inst)
  (box :debug-name "rack-view-toolbar"
    :width rack-toolbar-base-w :height 9.9
    :padding 0.16 :h-align :center :v-align :start
    (v-stack :width 2.25 :height :fill :gap 0.26 :align :center
      (box :width 2.25 :height 0.16)
      (rack-view-tab "rack-chain-view-toggle" :piano
        (st/rack-panel-selected-chain-open inst)
        |x y r| (rack-panel-toggle-selected-chain inst))
      (rack-view-tab "rack-slot-list-view-toggle" :list
        (st/rack-panel-slot-list-open inst)
        |x y r| (rack-panel-toggle-slot-list inst))
      (rack-view-tab "rack-macro-view-toggle" :knob
        (st/rack-panel-macros-open inst)
        |x y r| (rack-panel-toggle-macros inst))
      (rack-view-tab "rack-seq-view-toggle" :note-arrow
        (st/rack-panel-seq-open inst)
        |x y r| (rack-panel-toggle-seq inst)))))

(def rack-macro-set (track rm value)
  (host-command (if (seq-has-selection?) "set-rack-macro-plock" "set-rack-macro-value")
    (dict :track track :id rm.index :value value)))

;; Arm rack macro `index` for mapping (its map button), or disarm it when
;; it is the armed one.
(def rack-macro-arm (index)
  (if (= macro-arm.rack-index index)
    (ms/rack-clear-mapping-arm)
    (do
      (ms/clear-mapping-arm)
      (pc/process-map-clear)
      (pc/plock-map-clear!)
      (set! instrument-view.mods-open false)
      (set! effect-mods.open false)
      (set! macro-arm.rack-index index)
      ;; Hook natives register at runtime under flat names; inside a module,
      ;; reach hooks through the data-addressed flat keyspace (spec §10 e).
      (run-hook "macro-mapping-sidebar-open-hook")
      (run-hook "macro-mapping-sidebar-refresh-hook"))))

(def rack-macro-control (track rm)
  (let ((id rm.index)
        (armed (= macro-arm.rack-index id))
        (target (dict :track track :target "rack-macro" :param-idx rm.index)))
    (box :key (str "rack-macro-" id) :width 5.55 :height 4.55 :padding 0.18
      :corner-radius 6
      :background-color :instrument-group-bg
      :border-width (if armed 1 0)
      :border-color (if armed :rack-mapping-border :transparent)
      (v-stack :gap 0.10 :align :center
        (subtree :key (str "rack-macro-name-" id)
          (text-input :debug-name (str "rack-macro-name-" id)
            :width 5.0 :height 0.88 :font-size 8.4 :value rm.name
            :on-change (lambda (name) (set! rm.name name))))
        ;; The instrument panel has no subtree of its own, so a by-value
        ;; read here would sit in the *fx* root: the dot and the knob's lock
        ;; state are bound (the menu reads has-locks on the click).
        (let ((knob-box
                (box :debug-name (str "rack-macro-control-" id)
                  :plock-any #'rm.has-locks
                  :automated #'rm.automated
                  :on-right-click (lambda (event) (pc/open-target-plock-menu event target rm.has-locks))
                  (knob-number :debug-name (str "rack-macro-knob-" id)
                    :value #'rm.value :min 0 :max 1 :decimals 2
                    :width 4.8 :height 2.5 :knob-size 1.85 :font-size 8 :label-font-size 8
                    :plock-active #'rm.locked
                    :text-color :fg
                    :plock-default #'rm.base
                    :plock-color-r (pc/param-plock-color-r)
                    :plock-color-g (pc/param-plock-color-g)
                    :plock-color-b (pc/param-plock-color-b)
                    :on-change (lambda (value) (rack-macro-set track rm value))))))
          (if (pc/plock-map-active?)
            (pc/plock-map-box (str "rack-macro-" track "-" id)
              (dict :track track
                    :param (str "rack-macro:macro_" (+ id 1))
                    :display rm.name
                    :min 0 :max 1 :exp false)
              0.04
              (lambda (event) (pc/open-target-plock-menu event target rm.has-locks))
              knob-box)
            knob-box))
        (button (str "map " (len rm.mappings)) :width 4.4 :height 0.72 :font-size 7.5
          :corner-radius 4
          :active (if armed 1 0)
          :background-color :fx-panel-bg
          :active-background-color :rack-mapping-bg
          :border-color :transparent
          :color :dim :active-color :black
          :on-click (lambda (event) (rack-macro-arm id)))))))

;; The rack's macros are its instrument device's (rack-macro instances).
(def rack-macro-bank (inst)
  (let ((track (get inst :track))
        (rack (dv/inst-device inst))
        (macros (if rack rack.macros '())))
    (box :debug-name "rack-macro-bank" :width rack-macros-section-w :height 9.9 :padding 0.20
      :background-color :transparent :border-color :transparent
      (v-stack :gap 0.18
        (h-stack :gap 0.18
          (rack-macro-cell track macros 0) (rack-macro-cell track macros 1)
          (rack-macro-cell track macros 2) (rack-macro-cell track macros 3))
        (h-stack :gap 0.18
          (rack-macro-cell track macros 4) (rack-macro-cell track macros 5)
          (rack-macro-cell track macros 6) (rack-macro-cell track macros 7))))))

;; Macro i of the bank, or an empty cell while the rack device is not
;; published.
(def rack-macro-cell (track macros i)
  (let ((rm (nth macros i)))
    (if rm (rack-macro-control track rm) (box :width 5.55 :height 4.55))))

;; ── Drop-to-swap, scoped to the viewed bank (docs/rig-spec.md §4) ──
;;
;; One rule: a drop changes only the viewed bank. An empty row adds a slot
;; that plays in the bank's scenes only; a filled row (or the selected
;; slot's instrument panel) replaces the device for the bank: the host
;; overwrites the slot when no other bank plays it, else inserts the new
;; device right after it and leaves the other banks on the old one. Before
;; the host publishes any bank there is no viewed bank: id 0, which the
;; host reads as the playing scene's.

;; Per-viewer rack panel options: hide the slots the playing scene does not
;; play (default off), so a track that collected devices over a set shows
;; what plays here.
(def-kind rack-panel-options
  :key ()
  :state ((hide-disabled false)))

;; The slot row context menu (its slot), and the slot armed for "Replace in
;; all banks": the next instrument or sample dropped on it overwrites it in
;; every pattern (-1: none armed).
(def-kind rack-slot-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (track -1)
          (slot -1)
          (arm-track -1)
          (arm-slot -1)))

(def rack-slot-armed? (track slot)
  (and (= rack-slot-menu.arm-track track) (= rack-slot-menu.arm-slot slot)))

(def rack-slot-disarm ()
  (set! rack-slot-menu.arm-track -1)
  (set! rack-slot-menu.arm-slot -1))

;; The replace payload's scope: :all-banks when the slot is armed (the arm
;; is used up), else the viewed bank.
(def rack-swap-payload (track slot d)
  (if (rack-slot-armed? track slot)
    (do
      (rack-slot-disarm)
      (merge d :all-banks true))
    (merge d :bank-id (scene-viewed-bank-id))))

(def rack-panel-drop-on-rack (event)
  (let ((payload (get event :payload))
        (target (get event :target)))
    (let ((track (get target :track))
          (path (get payload :path))
          (name (get payload :name))
          (drag-type (get event :drag-type))
          (bank (scene-viewed-bank-id)))
      (if (= drag-type "sample")
        (if path
          (host-command "add-rack-sample-slot"
            (dict :track track :path path :preserve-browser-context true :bank-id bank))
          (status "Drop a sample file, not a folder"))
        (if (eseq.browser/audio-clip-drag? drag-type)
          (eseq.browser/drop-audio-clip-to-sampler payload
            (dict :target "add-rack-slot" :track track :bank-id bank))
          (if (= drag-type "instrument")
            (if name
              (host-command "add-rack-instrument-slot"
                (dict :track track :name name :bank-id bank))
              (status "Drop an instrument, not a folder"))
            (if (= drag-type "instrument-preset")
              (let ((instrument (eseq.browser/preset-payload-instrument payload)))
                (if instrument
                  (host-command "add-rack-instrument-slot"
                    (dict :track track :name instrument :preset (get payload :preset)
                          :bank-id bank))
                  (status "Drop an instrument preset")))
              (status "Drop a sample or instrument"))))))))

(def rack-panel-drop-on-container (event)
  (if (= (get event :drag-type) "sound")
    (eseq.browser/drop-sound-on-track event)
    (rack-panel-drop-on-rack event)))

(def rack-selected-instrument-drop (event)
  (let ((payload (get event :payload))
        (target (get event :target))
        (drag-type (get event :drag-type)))
    (if (= drag-type "sound")
      (eseq.browser/drop-sound-on-track event)
      (let ((track (get target :track))
            (slot (get target :slot)))
        (if (= drag-type "instrument")
          (let ((name (get payload :name)))
            (if name
              (host-command "replace-rack-slot-instrument"
                (rack-swap-payload track slot (dict :track track :slot slot :name name)))
              (status "Drop an instrument, not a folder")))
          ;; A preset of the layer's own instrument only switches its preset;
          ;; the host decides, like it does for a track swap.
          (if (= drag-type "instrument-preset")
            (let ((instrument (eseq.browser/preset-payload-instrument payload)))
              (if instrument
                (host-command "replace-rack-slot-instrument"
                  (pv/with-pad-variant-preset-target
                    (rack-swap-payload track slot
                      (dict :track track :slot slot :name instrument
                            :preset (get payload :preset)))
                    track))
                (status "Drop an instrument preset")))
            ;; A sample onto a sampler slot is content (that pattern's
            ;; sample); onto a synth slot, a new device for the bank.
            (if (= drag-type "sample")
              (let ((path (get payload :path)))
                (if path
                  (host-command "replace-rack-slot-sample"
                    (rack-swap-payload track slot
                      (dict :track track :slot slot :path path
                            :preserve-browser-context true)))
                  (status "Drop a sample file, not a folder")))
              (if (eseq.browser/audio-clip-drag? drag-type)
                (eseq.browser/drop-audio-clip-to-sampler payload
                  (rack-swap-payload track slot
                    (dict :target "replace-rack-slot" :track track :slot slot)))
                (status "Drop a sample or instrument")))))))))

(def rack-slot-select (slot)
  (host-command "select-rack-slot"
    (dict :track (get slot :track) :slot (get slot :idx))))

(def rack-slot-delete-target-payload (slot)
  (dict :track (get slot :track) :slot (get slot :idx)))

(def rack-slot-select-delete-target (slot)
  (do
    (rack-slot-select slot)
    (seq-set-delete-target :rack-slot (rack-slot-delete-target-payload slot))))

;; The rack slot device a rack panel's slot dict stands for, or nil.
(def slot-device (slot)
  (dv/rack-slot-device (get slot :track) (get slot :idx)))

(def rack-slot-set-param-or-plock (slot param default-command v)
  (host-command (if (seq-has-selection?) "set-rack-slot-param-plock" default-command)
    (dict :track (get slot :track)
          :slot (get slot :idx)
          :param param
          :value v)))

(def rack-slot-set-gain (slot v)
  (rack-slot-set-param-or-plock slot "gain" "set-rack-slot-gain" v))

(def rack-slot-set-pan (slot v)
  (rack-slot-set-param-or-plock slot "pan" "set-rack-slot-pan" v))

(def rack-slot-set-base-note (slot v)
  (rack-slot-set-param-or-plock slot "base-note" "set-rack-slot-base-note" v))

(def rack-slot-set-max-polyphony (slot v)
  (rack-slot-set-param-or-plock slot "max-polyphony" "set-rack-slot-max-polyphony" v))

(def rack-slot-set-mute (slot v)
  (rack-slot-set-param-or-plock slot "mute" "set-rack-slot-mute" v))

;; A slot's on/off belongs to the scenes, not the pattern (docs/rig-spec.md
;; §3.2): the toggle switches it for every scene of the viewed bank and
;; leaves the other banks as they are (§4, bank scope).
;; Before the host publishes any bank there is no viewed bank: the host then
;; uses the playing scene's.
(def rack-slot-set-enabled (slot v)
  (let ((b (scene-viewed-bank)))
    (host-command "set-rack-slot-enabled"
      (if b
        (dict :track (get slot :track) :slot (get slot :idx) :value v :bank-id b.bid)
        (dict :track (get slot :track) :slot (get slot :idx) :value v)))))

(def rack-slot-set-solo (slot v)
  (rack-slot-set-param-or-plock slot "solo" "set-rack-slot-solo" v))

(def rack-choke-group-options ()
  (list "Off" "1" "2" "3" "4" "5" "6" "7" "8" "9" "10" "11" "12" "13" "14" "15" "16"))

(def rack-choke-group-label-value (label)
  (if (= label "Off") 0
    (if (= label "1") 1
      (if (= label "2") 2
        (if (= label "3") 3
          (if (= label "4") 4
            (if (= label "5") 5
              (if (= label "6") 6
                (if (= label "7") 7
                  (if (= label "8") 8
                    (if (= label "9") 9
                      (if (= label "10") 10
                        (if (= label "11") 11
                          (if (= label "12") 12
                            (if (= label "13") 13
                              (if (= label "14") 14
                                (if (= label "15") 15 16)))))))))))))))))

(def rack-slot-set-choke-group-label (slot label)
  (host-command "set-rack-slot-choke-group"
    (dict :track (get slot :track)
          :slot (get slot :idx)
          :value (rack-choke-group-label-value label))))

;; A slot row takes effects (its chain) and devices (replace for the bank).
(def rack-slot-row-drop (slot event)
  (let ((drag-type (get event :drag-type)))
    (if (or (= drag-type "sample") (eseq.browser/audio-clip-drag? drag-type)
            (= drag-type "instrument") (= drag-type "instrument-preset") (= drag-type "sound"))
      (rack-selected-instrument-drop event)
      (rack-slot-drop-fx slot event))))

(def rack-slot-drop-fx (slot event)
  (let ((payload (get event :payload)))
    ;; An effect already in a chain moves (a track effect of this track
    ;; comes in with its settings); a library effect is added fresh.
    (if (or (= (get payload :kind) "rack-effect-instance")
            (and (= (get payload :kind) "audio-effect-instance")
                 (= (get payload :track) (get slot :track))))
      (dd/drop-existing-effect payload
        (dict :chain "append"
              :track (get slot :track)
              :rack-slot (get slot :idx)))
      (host-command "add-rack-slot-effect"
        (dict :track (get slot :track)
              :rack-slot (get slot :idx)
              :name (get payload :name)
              :builtin (get payload :builtin))))))

;; Slot controls are separate from instrument params, but use the same macro
;; dot: a macro of the rack mapped onto the control (the slot device's
;; strip-macros), as their p-lock dot reads its strip-locks.
(def rack-slot-param-wrapper (inst slot sd param body)
  (let ((target (nth (filter |target| (= (get target :name) param)
                      (get slot :param-targets)) 0))
        (has-locks (listed? param sd.strip-locks))
        (inner
          (box :key (str "rack-slot-control-" (get slot :track) "-" (get slot :idx) "-" param)
            :debug-name (str "rack-slot-control-" (get slot :idx) "-" param)
            :background-color :transparent
            :macro-owned (if (listed? param sd.strip-macros) 1 0)
            :plock-any (if has-locks 1 0)
            :on-right-click (lambda (event) (pc/open-target-plock-menu event target has-locks))
            body)))
    (if (pc/plock-map-active?)
      (pc/plock-map-box (str "rack-slot-" (get slot :track) "-" (get slot :idx) "-" param)
        (dict :track (get slot :track)
              :param (str "rack" (+ (get slot :idx) 1) ":" param)
              :display (str "slot " (+ (get slot :idx) 1) " " param)
              :min 0 :max 1 :exp false)
        0.0
        (lambda (event) (pc/open-target-plock-menu event target has-locks))
        inner)
      inner)))

;; The toolbar's width, then what an open list and an open macro bank add: the
;; section, its divider and the content row's gaps.
(def rack-toolbar-base-w 3.05)
(def rack-section-chrome-w 0.6)
(def rack-list-section-w 23.15)
(def rack-list-panel-w (+ rack-list-section-w rack-section-chrome-w))
(def rack-macros-section-w 23.4)
(def rack-macros-panel-w (+ rack-macros-section-w rack-section-chrome-w))

;; Shared column geometry for the rack chain header and slot strips so
;; controls align cleanly without repeating per-row labels.
(def rack-col-idx-w 1.15)
(def rack-col-banks-w 1.2)
(def rack-col-gain-w 3.95)
(def rack-col-note-w 2.15)
(def rack-col-pan-w 2.55)
(def rack-col-btn-w 1.42)
(def rack-row-gap 0.14)

(def rack-chain-header ()
  (box :debug-name "rack-chain-header" :width :fill :height 0.68 :padding 0.08
    (h-stack :width :fill :height :fill :gap rack-row-gap :align :center
      (box :width rack-col-idx-w)
      (label "layer" :flex 1 :font-size 7.6 :color :dimmer :bg :transparent)
      (box :width rack-col-banks-w)
      (label "vol" :width rack-col-gain-w :h-align :center :font-size 7.6 :color :dimmer :bg :transparent)
      (label "note" :width rack-col-note-w :h-align :center :font-size 7.6 :color :dimmer :bg :transparent)
      (label "pan" :width rack-col-pan-w :h-align :center :font-size 7.6 :color :dimmer :bg :transparent)
      (box :width rack-col-btn-w)
      (box :width rack-col-btn-w))))

;; A rack slot's row: its strip, read from the slot device (an empty row
;; while the device is not published).
(def rack-slot-row (inst slot)
  (let ((sd (slot-device slot)))
    (if sd
      (rack-slot-strip inst slot sd)
      (box :key (str "rack-slot-row-" (get slot :idx)) :width :fill :height 1.16))))

;; The delete-target highlight is bound (a box's :selected, a label's
;; :active).
(def rack-slot-strip (inst slot sd)
  (let ((selected (get slot :selected))
        (armed (rack-slot-armed? (get slot :track) (get slot :idx)))
        (delete-target #'sd.delete-target)
        (muted sd.muted-display)
        (soloed sd.soloed-display))
    (box :key (str "rack-slot-row-" (get slot :idx))
      :width :fill
      :height 1.16
      :padding 0.08
      :selected delete-target
      :background-color (if selected :instrument-group-bg :transparent)
      :selected-background-color :fx-panel-header-selected-bg
      :border-width (if selected 0.5 0)
      :border-color (if selected :mixer-strip-border :transparent)
      :selected-border-color :mixer-strip-selected-border
      :corner-radius 5
      :drop-types (list "audio-effect" "sample" "audio-clip" "audio-region" "instrument" "instrument-preset")
      :drop-meta (dict :kind "rack-slot-fx"
        :track (get slot :track)
        :rack-slot (get slot :idx)
        :slot (get slot :idx))
      :drop-hover-border-color :mixer-strip-selected-border
      :on-drop (lambda (event) (rack-slot-row-drop slot event))
      :on-click |x y r| (rack-slot-select slot)
      :on-right-click (lambda (event) (open-rack-slot-menu event slot))
      (h-stack :width :fill :height :fill :gap rack-row-gap :align :center
        ;; The slot number doubles as the live-set enable toggle (eseq-bw9v):
        ;; a disabled slot gets no triggers and runs no DSP, so a set can park
        ;; one instrument per bank without paying for the parked ones.
        (button (str (+ (get slot :idx) 1))
          :width rack-col-idx-w :height 0.88 :padding 0 :font-size 8.8
          :corner-radius 3
          :border-color :transparent
          :background-color (if (get slot :enabled) :transparent :fx-panel-header-bg)
          :color (if (get slot :enabled) (if selected :fg :dim) :dimmer)
          :on-click |x y r| (rack-slot-set-enabled slot (not (get slot :enabled))))
        (box :key (str "rack-slot-label-" (get slot :idx))
          :flex 1 :height :fill :padding 0 :v-align :center
          :selected delete-target
          :background-color :transparent
          :selected-background-color :fx-panel-header-selected-bg
          :corner-radius 3
          :on-click |x y r| (rack-slot-select-delete-target slot)
          (label (get slot :display-name)
            :width :fill
            :font-size 9.4
            :color (if (get slot :enabled) (if selected :fg :dim) :dimmer)
            :v-align :center
            :truncate true
            :active delete-target
            :active-color :white
            :bg :transparent))
        ;; The banks that play this slot (recall: its power toggle turns it
        ;; on here); "all banks" while armed for a replace in all banks.
        (box :key (str "rack-slot-banks-" (get slot :idx))
          :debug-name (str "rack-slot-banks-" (get slot :idx))
          :width rack-col-banks-w :height :fill :padding 0 :v-align :center :h-align :center
          (if armed
            (label "all" :font-size 7.4 :color :yellow :bg :transparent)
            (rack-slot-bank-letters sd)))
        (rack-slot-param-wrapper inst slot sd "gain"
          (number-picker :value #'sd.gain-display
            :min (get slot :gain-min) :max (get slot :gain-max) :decimals 2
            :mode :slider :font-size 8.4
            :text-align :center :text-color :fg :edit-color :yellow
            :background-color (if selected :fx-panel-bg :fx-panel-header-bg)
            :border-width 0 :border-color :transparent
            :corner-radius 4
            :width rack-col-gain-w :height 0.78
            :on-change (lambda (v) (rack-slot-set-gain slot v))))
        (rack-slot-param-wrapper inst slot sd "base-note"
          (number-picker :value #'sd.base-note-display
            :min (get slot :base-note-min) :max (get slot :base-note-max) :decimals 0
            :noui true :font-size 8.6
            :text-align :center :text-color :dim :edit-color :yellow
            :width rack-col-note-w :height 0.86
            :on-change (lambda (v) (rack-slot-set-base-note slot v))))
        (rack-slot-param-wrapper inst slot sd "pan"
          (number-picker :value #'sd.pan-display
            :min (get slot :pan-min) :max (get slot :pan-max) :decimals 2
            :noui true :font-size 8.6
            :text-align :center :text-color :dim :edit-color :yellow
            :width rack-col-pan-w :height 0.86
            :on-change (lambda (v) (rack-slot-set-pan slot v))))
        (rack-slot-param-wrapper inst slot sd "mute"
          (button "M"
            :width rack-col-btn-w :height 0.82 :padding 0 :font-size 8.2
            :corner-radius 3
            :border-color :transparent
            :background-color (if muted :control-on-bg (if selected :fx-panel-bg :fx-panel-header-bg))
            :color (if muted :control-on-fg :dim)
            :on-click |x y r| (rack-slot-set-mute slot (not muted))))
        (rack-slot-param-wrapper inst slot sd "solo"
          (button "S"
            :width rack-col-btn-w :height 0.82 :padding 0 :font-size 8.2
            :corner-radius 3
            :border-color :transparent
            :background-color (if soloed :control-on-bg (if selected :fx-panel-bg :fx-panel-header-bg))
            :color (if soloed :control-on-fg :dim)
            :on-click |x y r| (rack-slot-set-solo slot (not soloed))))))))

;; A bank's letter (its label before the name: "A — Verse" shows A).
(def bank-letter (b) (first (string-split b.label " ")))

;; The slot device's banks as small letters; "-" when no scene plays it.
(def rack-slot-bank-letters (sd)
  (let ((banks sd.banks))
    (if (= (len banks) 0)
      (label "-" :font-size 7.5 :color :dim :bg :transparent)
      (h-stack :gap 0.15 :align :center
        (each banks |b i|
          (label (bank-letter b) :font-size 7.5 :color :dim :bg :transparent))))))

(def open-rack-slot-menu (event slot)
  (set! rack-slot-menu.track (get slot :track))
  (set! rack-slot-menu.slot (get slot :idx))
  (open-menu! rack-slot-menu event))

(def rack-slot-menu-close () (set! rack-slot-menu.open false))

(def rack-slot-use-only-here ()
  (let ((track rack-slot-menu.track)
        (slot rack-slot-menu.slot))
    (rack-slot-menu-close)
    (host-command "use-rack-slot-only-in-bank"
      (dict :track track :slot slot :bank-id (scene-viewed-bank-id)))))

(def rack-slot-arm-all-banks ()
  (let ((track rack-slot-menu.track)
        (slot rack-slot-menu.slot))
    (rack-slot-menu-close)
    (if (rack-slot-armed? track slot)
      (do (rack-slot-disarm) (status "Replace in all banks cancelled"))
      (do
        (set! rack-slot-menu.arm-track track)
        (set! rack-slot-menu.arm-slot slot)
        (status (str "Drop an instrument or sample on layer " (+ slot 1)
                     " to replace it in all banks"))))))

;; The slot row menu. "Replace in all banks" is the only gesture here that
;; touches other banks, and says so.
(def rack-slot-context-menu ()
  (let ((label (scene-viewed-bank-label))
        (armed (rack-slot-armed? rack-slot-menu.track rack-slot-menu.slot)))
    (menu-of rack-slot-menu
      (menu-item (if (= label "") "Use only this in this bank" (str "Use only this in bank " label))
        :key "rack-slot-menu-use-only"
        :on-select (lambda (e) (rack-slot-use-only-here)))
      (menu-item (if armed "Cancel replace in all banks" "Replace in all banks…")
        :key "rack-slot-menu-all-banks"
        :on-select (lambda (e) (rack-slot-arm-all-banks))))))

(def rack-hide-disabled-label ()
  (if rack-panel-options.hide-disabled "Show disabled slots" "Hide disabled slots"))

(def rack-purge-label "Purge unused slots…")

;; The rack header's ••• menu: the rack-wide copy, hide disabled slots, and
;; purge (the host names the slots it would delete in a confirmation).
(def rack-actions-menu (inst)
  (pf/rack-header-actions-menu inst
    (list (rack-hide-disabled-label) rack-purge-label)
    (lambda (item)
      (if (= item rack-purge-label)
        (host-command "confirm-purge-unused-rack-slots" (dict :track (get inst :track)))
        (set! rack-panel-options.hide-disabled
          (not rack-panel-options.hide-disabled))))))

;; The slots the list shows: every slot, or with "hide disabled slots" on,
;; the ones the playing scene plays.
(def rack-shown-slots (inst)
  (if rack-panel-options.hide-disabled
    (filter (lambda (slot) (get slot :enabled)) (get inst :slots))
    (get inst :slots)))

(def rack-empty-selected-panel (inst)
  (box :debug-name "rack-empty-selected-panel"
       :width 34
       :height st/fx-fixed-panel-height
       :background (pf/panel-surface)
       :color :instrument-panel-bg
       :header :fx-panel-header-bg
       :selected-header :fx-panel-header-selected-bg
       :padding 0
       :selected 0
       :h-align :center
       :v-align :center
       :drop-types (list "sample" "audio-clip" "audio-region" "instrument" "instrument-preset" "sound")
       :drop-meta (dict :track (get inst :track))
       :drop-hover-border-color :mixer-strip-selected-border
       :on-drop (lambda (event) (rack-panel-drop-on-container event))
    (label "Drop an Instrument or Sample"
      :font-size 11 :color :dim :bg :transparent)))

(def rack-selected-instrument-panel (inst)
  (let ((selected (get inst :selected-instrument)))
    (if selected
      (h-stack :gap 1 :height st/fx-fixed-panel-height :align :stretch
        (instrument-panel selected)
        (pf/device-output-meter (get selected :meter)))
      (rack-empty-selected-panel inst))))

(def rack-selected-fx-panel (inst)
  (let ((slot-idx (get inst :selected-slot)))
    (if (< slot-idx 0)
      (box :width 0 :height 0)
      ;; The selected slot's running effects, each panel's dict built in its
      ;; own subtree (eseq.effects.panel-data), as a bus effect's.
      (subtree :key (str "rack-selected-fx-" (get inst :track) "-" slot-idx)
        (let ((effects (pd/rack-slot-effect-devices
                         (dv/rack-slot-device (get inst :track) slot-idx))))
          (if (= (len effects) 0)
            (box :width 0 :height 0)
            (h-stack :debug-name "rack-slot-fx-panel"
                     :height st/fx-fixed-panel-height :gap 1 :align :stretch
              (each effects |d fx-idx|
                (h-stack :gap 1 :height st/fx-fixed-panel-height :align :stretch
                  (subtree :key (str "rack-slot-fx-" d.slot "-" d.name)
                    (let ((fx (pd/fx-panel-of d)))
                      (ep/fx-panel (get fx :name) (get fx :params) fx)))
                  (pf/device-output-meter d.meter))))))))))

(def rack-slot-fx-drop-panel (inst)
  (let ((slot-idx (get inst :selected-slot)))
    (if (< slot-idx 0)
      (box :width 0 :height 0)
      (let ((slot (nth (get inst :slots) slot-idx))
            (target (dict :chain "rack"
                          :track (get inst :track)
                          :bus -1
                          :rack-slot (get slot :idx))))
        (h-stack :debug-name "rack-slot-fx-drop-group" :omit-in-preview true
                 :gap 0.35 :height st/fx-fixed-panel-height :align :stretch
          (afm/add-fx-button
            :key (str "fx-add-rack-slot-button-" (get slot :idx))
            :debug-name "fx-add-rack-slot-button"
            :target target)
          (box :debug-name "rack-slot-fx-drop-panel" :part "fx/drop-zone"
               :background-color :fx-panel-bg
               :corner-radius 10
               :border-color :mixer-strip-border
               :border-width 2
               :drop-types (list "audio-effect" "effect-instance")
               :drop-meta (dict :kind "rack-slot-fx"
                                :chain "append"
                                :track (get inst :track)
                                :rack-slot (get slot :idx))
               :drop-hover-border-color :mixer-strip-selected-border
               :drop-hover-background-color :mixer-control-bg
               :on-drop (lambda (event) (rack-slot-drop-fx slot event))
               :height st/fx-fixed-panel-height
               :width 18
               :padding 0
               :h-align :center
               :v-align :center
            (v-stack :gap 0.35 :align :center
              (label "Slot FX" :font-size 9 :color :blue :bg :transparent)
              (label "Drop Audio Effect Here"
                :width 30 :font-size 12 :h-align :center
                :color :dim :bg :transparent))))))))

(def rack-slot-track-fx-divider ()
  (v-stack :debug-name "rack-slot-track-fx-divider"
           :width 1.2 :height st/fx-fixed-panel-height :gap 0 :align :center
    (box :width 0.08 :flex 1 :background-color :mixer-strip-border)))

;; The rack panel shows its full header (name, actions, presets) only while
;; it has a body to title: the slot list or the macro bank. With both hidden
;; it is the narrow toolbar strip, whether or not the selected slot's
;; instrument shows beside it.
(def rack-panel-expanded? (inst)
  (or (st/rack-panel-macros-open inst) (st/rack-panel-slot-list-open inst)))

;; The rack's on/off dot. A rack has no enable of its own: it reads on while
;; any slot plays, and a click switches every slot of the viewed bank off, or
;; (from all-off) every slot on, as one undo step.
(def rack-any-slot-enabled? (inst)
  (> (len (filter (lambda (slot) (get slot :enabled)) (get inst :slots))) 0))

(def rack-set-enabled (inst v)
  (let ((b (scene-viewed-bank)))
    (host-command "set-rack-enabled"
      (if b
        (dict :track (get inst :track) :value v :bank-id b.bid)
        (dict :track (get inst :track) :value v)))))

(def rack-enabled-toggle (inst)
  (let ((on (rack-any-slot-enabled? inst)))
    (box :debug-name "rack-enabled-toggle"
      :width 1.55 :height 0.99 :v-align :center :h-align :center :padding 0
      (fx-enabled-dot
        :key (str "rack-enabled-dot-" (get inst :track))
        :active (if on 1 0)
        :on-click |x y r| (rack-set-enabled inst (not on))))))

(def rack-panel (inst)
  (let ((expanded (rack-panel-expanded? inst))
        (macros-open (st/rack-panel-macros-open inst))
        (slots-open (st/rack-panel-slot-list-open inst)))
    (box
      (v-stack :debug-name "rack-panel-vstack" :gap 0 :height :fill
        (box :debug-name "rack-header-box" :height 1 :padding 0 :v-align :center :h-align :start :width :fill
          (if expanded
            (h-stack :debug-name "rack-header-row" :gap 0.5 :align :center :width :fill
              (pf/fx-panel-header-leading-spacer)
              (h-stack :debug-name "rack-expanded-header-content" :gap 0.5 :align :center :flex 1
                (rack-enabled-toggle inst)
                (label (get inst :display-name)
                  :flex 1
                  :truncate true
                  :v-align :center
                  :font-size 11 :color :fg :bg :transparent))
              (rack-actions-menu inst)
              (box :debug-name "rack-preset-button" :padding 0 :align :center
                (preset-menu (str "rack-preset-menu-" (get inst :track)) nil false))
              (box :width 0.4))
            (box :debug-name "rack-compact-header-content"
              :width :fill :height 0.99 :padding 0 :h-align :center :v-align :center
              (rack-enabled-toggle inst))))
        (pf/fx-panel-body "rack-content-box"
          (h-stack :debug-name "rack-content-row" :gap 0.14
            :width :fill :align :stretch
            (rack-panel-view-toolbar inst)
            (if expanded
              (box :width 0.04 :height 9.9 :background-color :mixer-strip-border)
              (box :width 0 :height 0))
            (if macros-open (rack-macro-bank inst) (box :width 0 :height 0))
            (if (and macros-open slots-open)
              (box :width 0.04 :height 9.9 :background-color :mixer-strip-border)
              (box :width 0 :height 0))
            (if slots-open
              (box :width rack-list-section-w :height 9.9 :padding 0.20
                :background-color :transparent
                (let ((shown (rack-shown-slots inst)))
                  (v-stack :debug-name "rack-chain-list" :gap 0.08 :height :fill :width :fill
                    (rack-slot-context-menu)
                    (if (> (len shown) 0)
                      (v-stack :width :fill :flex 1 :gap 0.08
                        (rack-chain-header)
                        (box :width :fill :height 0.03 :background-color :mixer-strip-border)
                        (scroll :key (str "rack-chain-scroll-" (get inst :track))
                          :width :fill :flex 1
                          :edge-fade-color :instrument-panel-bg
                          (v-stack :width :fill :gap 0.12
                            (each shown |slot idx|
                              (rack-slot-row inst slot)))))
                      (box :width :fill :flex 1 :h-align :center :v-align :center
                        (label "Drop instrument or sample"
                          :font-size 9.5 :color :dimmer :bg :transparent))))))
              (box :width 0 :height 0)))))
      :key (str "rack-panel-" (get inst :track)) :debug-name "rack-panel"
      :hover-info (pf/fx-latency-hover-info 0 0)
      :drop-types (list "sample" "audio-clip" "audio-region" "instrument" "instrument-preset" "sound")
      :drop-meta (dict :track (get inst :track))
      :drop-hover-border-color :mixer-strip-selected-border
      :on-drop (lambda (event) (rack-panel-drop-on-container event))
      :background (pf/panel-surface)
      :color :instrument-panel-bg
      :header :fx-panel-header-bg
      :selected-header :fx-panel-header-selected-bg
      :padding 0
      :width (max rack-toolbar-base-w
                  (+ rack-toolbar-base-w
                     (if slots-open rack-list-panel-w 0)
                     (if macros-open rack-macros-panel-w 0)))
      :height st/fx-fixed-panel-height
      :selected 0)))

(def rack-instrument-panel-row (inst)
  (h-stack :debug-name "rack-instrument-panel-row"
           :gap 0
           :height st/fx-fixed-panel-height
           :align :stretch
    (seqp/sequencer-devices-strip (get inst :track) (st/rack-panel-seq-open inst) true 0.2)
    (rack-panel inst)
    (if (st/rack-panel-selected-chain-open inst)
      (h-stack :gap 0 :height st/fx-fixed-panel-height :align :stretch
        (box :width 1.0 :height 0)
        (rack-selected-instrument-panel inst))
      (box :width 0 :height 0))))

(def instrument-polyphony-control ()
  (button (if (tp/poly?) "poly" "mono")
    :debug-name "instrument-polyphony" :width 4 :height 0.8 :padding 0
    :font-size 9 :color :fg :background-color :transparent :border-color :transparent
    :on-click |x y r| (tp/toggle-polyphony)
    :on-right-click (lambda (event) (tp/open-polyphony-menu event))))

;; Host-owned pitch reference is available on every custom instrument page,
;; including selected rack-slot instruments, independently of the authored UI.
(def instrument-base-note-control (inst)
  (let ((p (find-by-key (get inst :synth) :control "base-note")))
    (if p
      (pc/instrument-param-mod-wrapper p
        (str "instrument-header-base-note-" (get inst :track) "-" (get inst :rack-slot))
        (h-stack :gap 0.3 :height 0.7 :align :center
          (label "Base note" :height 0.7 :v-align :center :font-size 8 :color :dim :bg :transparent)
          (number-picker :debug-name "instrument-base-note" :width 3.5 :height 0.7
            :noui true :font-size 9 :decimals 0 :step 1
            :value (pc/fx-param-value p) :min (get p :min) :max (get p :max)
            :text-color :dim
            :plock-active (pc/param-plock-active-prop false p)
            :plock-color-r (pc/param-plock-color-r)
            :plock-color-g (pc/param-plock-color-g)
            :plock-color-b (pc/param-plock-color-b)
            :on-change (lambda (v) (pc/fx-set-instrument-value p v)))))
      (box :width 0 :height 0))))

;; A program script's draft track (src/ui/host_commands/drafts.rs runs it as
;; `draft/<instrument name>`). It has no saved instrument to hold presets, so
;; its header saves the instrument itself instead.
(def draft? (inst)
  (string-starts-with? (str (get inst :name)) "draft/"))

(def draft-save-button (inst)
  (button "Save instrument"
    :debug-name "draft-save-button"
    :height 0.9 :padding 0.4 :font-size 10
    :on-click |x y r| (host-command "draft-save-open" (dict :track (get inst :track)))))

;; The header's preset menu: a waveform icon button opening onto the
;; presets of THIS panel's instrument (filter by typing). A rack slot's
;; panel lists and loads that slot instrument's presets, never the rack's.
;; Up/Down audition each preset live without touching undo; Esc or a click
;; away puts the sound back as it was, and a pick keeps it as one undo step.
;; "Save Preset…" at the bottom saves the current sound. Whole-rack presets
;; rebuild the rack, so the rack header's menu does not preview.
(def preset-menu-save "Save Preset…")

;; What the menu targets: nil for the track (or whole rack), else the slot's
;; `browser.rack-slots` entry.
(def preset-menu-slot (rack-slot)
  (if (= rack-slot nil)
    nil
    (nth (filter |s| (= s.index rack-slot) browser.rack-slots) 0)))

(def preset-menu-payload (slot name &optional (allow-pad true))
  (if slot
    (let ((base (dict :name name :track slot.device.track.index :rack-slot slot.index
                  :instrument slot.instrument)))
      (if allow-pad
        (pv/with-pad-variant-preset-target base slot.device.track.index)
        base))
    (if allow-pad
      (pv/with-pad-variant-preset-target (dict :name name))
      (dict :name name))))

(def preset-menu (key rack-slot previews)
  (let ((slot (preset-menu-slot rack-slot))
        ;; A slot the browser does not list (yet) shows no presets rather
        ;; than falling back to the rack's.
        (for-slot (not (= rack-slot nil)))
        (loaded (if (and previews (pv/pads-authoring-pad))
                  ""
                  (if slot slot.preset (if for-slot "" browser.preset)))))
    ;; An icon button (no selection text); the menu checks the loaded preset.
    (menu-button :key key
      :debug-name "preset-menu"
      :icon :waveform
      :value (if (= loaded nil) "" loaded)
      :options (if slot slot.presets (if for-slot (list) browser.presets))
      :filterable true
      :filter-placeholder "Filter presets…"
      :footer preset-menu-save
      :bg-color :mixer-strip-bg
      :menu-min-width 26
      :width 2.2 :height 0.9 :font-size 10
      :on-highlight (if previews
                      (lambda (name)
                        (host-command "preview-instrument-preset" (preset-menu-payload slot name previews)))
                      nil)
      :on-cancel (if previews
                   (lambda () (host-command "end-instrument-preset-preview" (dict)))
                   nil)
      :on-change (lambda (name)
        (if (= name preset-menu-save)
          (do
            (if previews (host-command "end-instrument-preset-preview" (dict)) nil)
            (eseq.browser/enter-preset-save (if slot slot.index -1)))
          (host-command "load-instrument-preset" (preset-menu-payload slot name previews)))))))

(def instrument-panel (inst)
  (if (= (get inst :type) "sampler")
    (sp/sampler-panel inst)
    (if (= (get inst :type) "rack")
      (rack-instrument-panel-row inst)
      (if (= (get inst :type) "modulator")
        (mp/modulator-panel inst)
        (box
          (v-stack :debug-name "instrument-panel-vstack" :gap 0 :height :fill
            (box :debug-name "instrument-header-box" :height 1.0 :padding 0 :v-align :center :h-align :start :width :fill
              (h-stack :debug-name "instrument-header-row" :gap 0.6 :align :center :width :fill
                (pf/fx-panel-header-leading-spacer)
                (ep/enabled-toggle (ep/enabled-param (get inst :synth)) false "instrument-enabled")
                (h-stack :v-align :center  :gap 1 :padding 0.1
                  (label (substring (get inst :display-name) 0 24)
                    :width 7
                    :truncate true
                    :v-align :baseline
                    :font-size 11  :color :fg :bg :transparent)
                  (ep/instrument-synth-button)
                  (ep/instrument-mods-toggle-button)
                  (ep/instrument-keys-button)
                  (ep/instrument-pads-button)
                  )
                (box :flex 1 :height 0.15)
                (ep/instrument-sound-binding-badge inst)
                (instrument-base-note-control inst)
                (instrument-polyphony-control)
                (pf/instrument-header-actions-menu inst)
                (if (draft? inst)
                  (draft-save-button inst)
                  (box :debug-name "instrument-preset-button" :padding 0.0 :align :center
                    (preset-menu
                      (str "instrument-preset-menu-" (get inst :track) "-" (get inst :rack-slot))
                      (get inst :rack-slot) true)))
                (box :width 0.5)
                ))
            (pf/fx-panel-body "instrument-content-box"
              (pb/instrument-synth-panel-body inst)))
          :key (if (= (get inst :rack-slot) nil)
            (str "instrument-panel-" (get inst :track))
            (str "rack-instrument-panel-" (get inst :track) "-" (get inst :rack-slot)))
          :debug-name "instrument-panel"
          :part "instrument/panel" :device (get inst :display-name)
          :hover-info (pf/fx-latency-hover-info 0 0)
          :background (pf/panel-surface)
          :color :instrument-panel-bg
          :header :fx-panel-header-bg
          :selected-header :fx-panel-header-selected-bg
          :drop-types (list "sample" "audio-clip" "audio-region" "instrument" "instrument-preset" "sound")
          ;; Rack-slot instruments reuse this panel renderer, but the rack owns
          ;; their drop semantics.
          :drop-meta (if (= (get inst :rack-slot) nil)
            (dict :kind "instrument-panel" :track (get inst :track))
            (dict :kind "rack-selected-instrument"
              :track (get inst :rack-track)
              :slot (get inst :rack-slot)))
          :drop-hover-border-color :mixer-strip-selected-border
          :on-drop (lambda (event)
            (if (= (get inst :rack-slot) nil)
              (eseq.browser/drop-sound-on-track event)
              (rack-selected-instrument-drop event)))
          :padding 0
          :height st/fx-fixed-panel-height
          :selected 0)))))
