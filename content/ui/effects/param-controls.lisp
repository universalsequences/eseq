;; Parameter value routing, modulation targeting, and wrappers.
;;
;; A control draws one param dict of a panel (an instrument's, or an effect's
;; `fx` dict's): its layout comes from the dict, everything it shows from the
;; eseq.kinds param the dict stands for (eseq.effects.devices/param-of; spec
;; docs/kind-bindings-spec.md §13.1). A widget prop gets a `#'` binding
;; (`#'prm.value`, the knob repaints), a decision a value (`prm.locked`, the
;; control re-renders). Every value is in display units, so a % param reads
;; 0-100; the legacy effect commands the controls send keep their stored
;; units (eseq.effects.devices/param-stored-value converts).
;;
;; The p-lock menu, the process-map arm and the p-lock accent color are this
;; module's view state: `:key ()` singletons below.
(module eseq.effects.param-controls)

(import eseq.kinds :refer (selection macros explorer))
(import eseq.macro-state :as ms :refer (macro-arm rack-armed?))
(import eseq.effects.state :refer (instrument-view key-lock-view effect-mods))
(import eseq.effects.pad-variants :as pv)
(import eseq.effects.panel-frame :as pf)
(import eseq.effects.devices :as dv)
(import eseq.view-kit :refer (open-menu! rgb-part))

(export instrument-rack-target?
        param-owner-fx
        with-param-owners
        fx-address
        process-map
        process-map-active?
        process-map-port-active?
        process-map-arm-port
        process-map-clear
        process-param-bindable?
        process-send-bindable?
        process-bind-send-target
        process-send-map-wrapper
        plock-map
        plock-map-active?
        plock-map-armed-for?
        plock-map-arm!
        plock-map-toggle-arm!
        plock-map-clear!
        plock-map-mapped?
        plock-map-toggle!
        plock-map-structure-key
        plock-map-target-spec
        plock-map-box
        param-macro-mapping-active?
        param-macro-structure-key
        explorer-map-active?
        explorer-map-structure-key
        explorer-param-tagged?
        instrument-key-lock-has-selection?
        instrument-key-lock-authoring-active?
        instrument-param-base-value
        param-base-value
        fx-set-instrument-value
        fx-set-instrument-option
        custom-ui-option-index
        fx-set-effect-value
        fx-set-effect-stored-value
        effect-param-updates
        fx-toggle-instrument-value
        fx-toggle-effect-value
        fx-param-value
        effect-mods-active?
        effect-mods-track
        fx-has-modulators?
        param-mods-open?
        fx-param-value-for
        fx-param-numeric-value-for
        fx-param-text-value-for
        param-option-index
        param-option-label
        param-plock-active?
        param-plock-context-menu
        param-plock-menu-in
        open-target-plock-menu
        open-host-plock-menu
        param-plock-default
        param-plock-color-r
        param-plock-color-g
        param-plock-color-b
        param-control-min
        param-control-max
        param-control-unit
        percent-scale
        param-set-option
        param-set-control-value
        param-mod-wrapper
        fx-param-numeric-value
        fx-param-on?
        fx-param-on-for?
        instrument-mod-selected-slot
        param-mod-targets
        mod-target-source-slot
        mod-target-depth
        mod-target-depth-idx
        param-knob-mod-slot-prop
        param-knob-mod-depth-prop
        param-base-value-prop
        param-mod-offset
        param-mod-offset-for
        param-effective-value
        param-effective-ratio
        param-mod-scale
        param-mod-scale-for
        param-process-value
        param-process-value-for
        param-process-clamped
        param-process-clamped-for
        param-process-mapped?
        param-process-mapped-for?
        param-plock-active-prop
        param-knob-text-color
        param-base-min-prop
        param-base-max-prop
        param-selected-mod-slot-prop
        param-control-key-mode
        instrument-param-knob-mod-slot-prop
        instrument-param-knob-mod-depth-prop
        instrument-param-base-value-prop
        instrument-param-base-min-prop
        instrument-param-base-max-prop
        instrument-selected-mod-slot-prop
        instrument-param-control-key-mode
        instrument-param-control-min
        instrument-param-control-max
        instrument-set-param-control-value
        instrument-param-mod-wrapper)

;; Migration aliases (module spec §10). This is the most-depended-on file in
;; effects/: the effect panels (plus Rust test harnesses in
;; src/ui/state_values/tests.rs) call these names by their flat spelling, and
;; bare callers cannot see qualified names. Every public name keeps its
;; spelling — like eseq.effects.state, this hub mixes several prefix families
;; (`param-`, `process-map-`, `instrument-`, `fx-`) and stripping any of them
;; would collide — so every alias below is an identity alias. They are deleted
;; as the caller files convert. `%`-private helpers get no alias.

(def instrument-rack-target? (p)
  (not (= (get p :rack-track) nil)))

;; ── Process map arm ──

;; A process port armed to bind a param (step process lanes): its track
;; position and process instance id, the port's name and the kind of target
;; it takes ("" any). Track -1 while nothing is armed.
(def-kind process-map
  :key ()
  :state ((track -1)
          (instance-id 0)
          (port "")
          (target-kind "")))

(def process-map-active? ()
  (and (>= process-map.track 0)
       (> process-map.instance-id 0)
       (not (= process-map.port ""))))

(def process-map-port-active? (track slot port)
  (and (process-map-active?)
       (= process-map.track track)
       (= process-map.instance-id (get slot :instance-id))
       (= process-map.port (get port :name))))

(def process-map-arm-port (track slot port)
  (if (process-map-port-active? track slot port)
    (process-map-clear)
    (do
      (ms/clear-mapping-arm)
      (ms/rack-clear-mapping-arm)
      (plock-map-clear!)
      (set! instrument-view.mods-open false)
      (set! effect-mods.open false)
      (set! process-map.track track)
      (set! process-map.instance-id (get slot :instance-id))
      (set! process-map.port (get port :name))
      (set! process-map.target-kind (if (get port :target-kind) (get port :target-kind) ""))
      (eseq.seq-panels/seq-show-fx-lower-panel))))

(def process-map-clear ()
  (if (or (not (= process-map.track -1))
          (not (= process-map.instance-id 0))
          (not (= process-map.port ""))
          (not (= process-map.target-kind "")))
    (do
      (set! process-map.track -1)
      (set! process-map.instance-id 0)
      (set! process-map.port "")
      (set! process-map.target-kind ""))
    false))

;; ── P-lock target map arm (non-owning, multi-target) ──
;;
;; Lets any parallel p-lock sequencer (`cascade`, `phasor`, `cells`, `wake`, …)
;; arm a row/slot, highlight lockable parameters across track instruments,
;; track audio FX, and rack macros/slots in teal, and toggle parameters onto
;; that row on click without ever freezing or owning the mapped knobs.
(def-kind plock-map
  :key ()
  :state ((active false)
          (owner "")
          (label "")
          (rev 0)
          (is-mapped :any :default nil)
          (on-toggle :any :default nil)))

(def plock-map-active? ()
  (and plock-map.active (not (= plock-map.owner ""))))

(def plock-map-armed-for? (owner)
  (and (plock-map-active?) (= plock-map.owner owner)))

(def plock-map-structure-key ()
  (str "fx-plock-map-" plock-map.owner "-" plock-map.rev))

(def plock-map-clear! ()
  (if (or plock-map.active (not (= plock-map.owner "")))
    (do
      (set! plock-map.active false)
      (set! plock-map.owner "")
      (set! plock-map.label "")
      (set! plock-map.is-mapped nil)
      (set! plock-map.on-toggle nil)
      true)
    false))

(def plock-map-arm! (owner label is-mapped-fn on-toggle-fn)
  (do
    (ms/clear-mapping-arm)
    (ms/rack-clear-mapping-arm)
    (process-map-clear)
    (set! instrument-view.mods-open false)
    (set! effect-mods.open false)
    (set! plock-map.owner owner)
    (set! plock-map.label label)
    (set! plock-map.is-mapped is-mapped-fn)
    (set! plock-map.on-toggle on-toggle-fn)
    (set! plock-map.active true)
    (set! plock-map.rev (+ plock-map.rev 1))
    true))

(def plock-map-toggle-arm! (owner label is-mapped-fn on-toggle-fn)
  (if (plock-map-armed-for? owner)
    (do (plock-map-clear!) false)
    (plock-map-arm! owner label is-mapped-fn on-toggle-fn)))

(def plock-map-mapped? (track param-label)
  (let ((f plock-map.is-mapped))
    (if (and (plock-map-active?) f)
      (if (f track param-label) true false)
      false)))

;; Enrich a clicked control spec with the engine's canonical stored-unit range
;; and exponential curve from `(track-param-targets track)` so display-unit
;; controls (e.g. % knobs) always map in exact scheduler units.
(def plock-map-enrich-spec (spec)
  (let ((track (get spec :track))
        (param (get spec :param)))
    (let ((items (if (and (number? track) (>= track 0)) (track-param-targets track) (list))))
      (let ((found (first (filter (lambda (it) (= (get it :label) param)) items))))
        (if found
          (merge spec
            :min (get found :min)
            :max (get found :max)
            :exp (if (get found :exp) true false)
            :group (get found :group))
          spec)))))

(def plock-map-toggle! (spec)
  (let ((f plock-map.on-toggle))
    (if (and (plock-map-active?) f spec)
      (do
        (f (plock-map-enrich-spec spec))
        (set! plock-map.rev (+ plock-map.rev 1))
        true)
      false)))

;; Canonical `{ :track :param :display :min :max :exp }` for track instruments,
;; track audio FX, and rack slot instruments; nil for bus FX, MIDI FX,
;; rack-slot FX, or non-indexed controls.
(def plock-map-target-spec (fx p)
  (if (or (not (fx-param-has-idx? p)) (= (get p :control) "base-note"))
    nil
    (if fx
      (if (or (get fx :bus-fx) (get fx :midi-fx) (get fx :rack-fx))
        nil
        (let ((prm (dv/param-of fx p)))
          (let ((d (if prm prm.device (dv/param-device fx p))))
            (if (and d d.track (= d.role "effect"))
              (dict :track d.track.index
                    :param (str "fx" (+ d.slot 1) ":" d.type ":" (get p :name))
                    :display (get p :name)
                    :min (if (number? (get p :min)) (get p :min) 0)
                    :max (if (number? (get p :max)) (get p :max) 1)
                    :exp false)
              (let ((cur (dv/current-track-index)))
                (if (and (>= cur 0) (number? (get fx :slot-idx)) (string? (get fx :name)))
                  (dict :track cur
                        :param (str "fx" (+ (get fx :slot-idx) 1) ":" (get fx :name) ":" (get p :name))
                        :display (get p :name)
                        :min (if (number? (get p :min)) (get p :min) 0)
                        :max (if (number? (get p :max)) (get p :max) 1)
                        :exp false)
                  nil))))))
      (if (instrument-rack-target? p)
        (dict :track (get p :rack-track)
              :param (str "rack" (+ (get p :rack-slot) 1) ":instrument:" (get p :name))
              :display (get p :name)
              :min (if (number? (get p :min)) (get p :min) 0)
              :max (if (number? (get p :max)) (get p :max) 1)
              :exp false)
        (let ((prm (dv/param-of false p)))
          (let ((d (if prm prm.device (dv/param-device false p))))
            (if (and d d.track (= d.role "instrument"))
              (dict :track d.track.index
                    :param (str "instrument:" (get p :name))
                    :display (get p :name)
                    :min (if (number? (get p :min)) (get p :min) 0)
                    :max (if (number? (get p :max)) (get p :max) 1)
                    :exp false)
              (let ((cur (dv/current-track-index)))
                (if (>= cur 0)
                  (dict :track cur
                        :param (str "instrument:" (get p :name))
                        :display (get p :name)
                        :min (if (number? (get p :min)) (get p :min) 0)
                        :max (if (number? (get p :max)) (get p :max) 1)
                        :exp false)
                  nil)))))))))

;; Reusable teal highlight wrapper for non-owning p-lock click-to-map mode.
;; Note: rounded `box` fills the full rect with `:border-color` before drawing
;; `:background-color` inside, so `:background-color` uses near-opaque alpha
;; to prevent bright border bleed from washing out text contrast.
(def plock-map-box (key spec pad on-right-click body)
  (let ((mapped (plock-map-mapped? (get spec :track) (get spec :param))))
    (subtree :key (str key "-plock-map")
      (box :background-color (if mapped (rgba 0.09 0.34 0.38 0.98) (rgba 0.08 0.25 0.29 0.96))
           :debug-name (if mapped "plock-param-mapped-wrapper" "plock-param-map-wrapper")
           :corner-radius 8
           :border-width (if mapped 2 1)
           :border-color (if mapped (rgba 0.26 0.94 0.88 1.0) (rgba 0.14 0.64 0.64 0.85))
           :padding pad
           :capture-pointer true
           :on-click (lambda (info) (plock-map-toggle! spec))
           :on-right-click on-right-click
        body))))

(add-hook "macro-mapping-arm-enter-hook" "param-controls"
  (lambda ()
    (do
      (process-map-clear)
      (plock-map-clear!)
      (ms/rack-clear-mapping-arm)
      (set! instrument-view.mods-open false)
      (set! effect-mods.open false))))

(def process-map-target-map (fx p)
  (if (not (fx-param-has-idx? p))
    false
    (if fx
      (if (get fx :midi-fx)
        (dict :kind "midi-fx" :slot-idx (get fx :slot-idx)
              :fx (get fx :name) :param-idx (get p :idx) :param (get p :name))
        (if (get fx :bus-fx)
          false
          (dict :kind "effect" :slot-idx (get fx :slot-idx)
                :effect (get fx :name) :param-idx (get p :idx) :param (get p :name))))
      (if (instrument-rack-target? p)
        false
        (dict :kind "instrument" :param-idx (get p :idx) :param (get p :name))))))

(def process-map-target-compatible? (target)
  (let ((kind (get target :kind))
        (wanted process-map.target-kind))
    (if (= wanted "")
      true
      (if (= wanted "device-param")
        (or (= kind "instrument") (= kind "effect") (= kind "midi-fx") (= kind "bus-send"))
        (if (= wanted "instrument-param")
          (= kind "instrument")
          (if (= wanted "effect-param")
            (= kind "effect")
            (if (= wanted "midi-fx-param")
              (= kind "midi-fx")
              false)))))))

(def process-param-bindable? (fx p)
  (let ((target (process-map-target-map fx p)))
    (if target
      (process-map-target-compatible? target)
      false)))

(def process-bind-param-target (fx p)
  (let ((target (process-map-target-map fx p)))
    (if (and target (process-map-target-compatible? target))
      (do
        (seq-bind-process-port process-map.track process-map.instance-id process-map.port target)
        (process-map-clear))
      nil)))

(def explorer-map-active? ()
  (not (= explorer.map-mode "")))

;; Names the active explorer role brush and tagged param lists so the *fx*
;; buffer rebuilds cached parameter subtrees immediately when arming a brush
;; or clicking a knob to tag/untag it.
(def explorer-map-structure-key ()
  (str "fx-explorer-map-" explorer.map-mode
       "-l:" explorer.locked-params
       "-f:" explorer.focus-params
       "-p:" explorer.pitch-params
       "-d:" explorer.decay-params))

(def explorer-param-in-list? (items name)
  (and items (not (empty? (filter (lambda (x) (= x name)) items)))))

(def explorer-param-tagged? (p)
  (let ((nm (get p :name))
        (m explorer.map-mode))
    (match m
      "lock"  (explorer-param-in-list? explorer.locked-params nm)
      "focus" (explorer-param-in-list? explorer.focus-params nm)
      "pitch" (explorer-param-in-list? explorer.pitch-params nm)
      "decay" (explorer-param-in-list? explorer.decay-params nm)
      _ false)))

(def explorer-param-map-bg (p)
  (let ((tagged (explorer-param-tagged? p))
        (m explorer.map-mode))
    (match m
      "lock"  (if tagged (rgba 0.30 0.10 0.10 0.96) (rgba 0.14 0.11 0.11 0.88))
      "focus" (if tagged (rgba 0.08 0.27 0.17 0.96) (rgba 0.10 0.13 0.12 0.88))
      "pitch" (if tagged (rgba 0.07 0.22 0.32 0.96) (rgba 0.10 0.12 0.14 0.88))
      "decay" (if tagged (rgba 0.20 0.11 0.32 0.96) (rgba 0.12 0.11 0.14 0.88))
      _ :transparent)))

(def explorer-param-map-border (p)
  (let ((tagged (explorer-param-tagged? p))
        (m explorer.map-mode))
    (match m
      "lock"  (if tagged (rgba 1.00 0.42 0.34 1.00) (rgba 0.96 0.32 0.26 0.36))
      "focus" (if tagged (rgba 0.24 0.98 0.60 1.00) (rgba 0.16 0.84 0.48 0.36))
      "pitch" (if tagged (rgba 0.32 0.86 1.00 1.00) (rgba 0.20 0.72 0.96 0.36))
      "decay" (if tagged (rgba 0.82 0.56 1.00 1.00) (rgba 0.68 0.42 0.96 0.36))
      _ :transparent)))

(def explorer-toggle-param (p)
  (host-command "explorer-toggle-param-role"
    (dict :param (get p :name) :role explorer.map-mode)))

(def explorer-param-map-box (p key body)
  (let ((tagged (explorer-param-tagged? p)))
    (subtree :key (str key "-explorer-map-" explorer.map-mode "-" (if tagged "1" "0"))
      (box :background-color (explorer-param-map-bg p)
        :border-color (explorer-param-map-border p)
        :debug-name (if tagged "explorer-param-tagged-wrapper" "explorer-param-map-wrapper")
        :corner-radius 8
        :border-width (if tagged 2 1)
        :padding 0.08
        :capture-pointer true
        :on-click (lambda (info) (explorer-toggle-param p))
        body))))

(def process-param-map-bg (fx p)
  (if (and (process-map-active?) (process-param-bindable? fx p))
    (rgba 0.93 0.65 0.16 0.25)
    :transparent))

;; Mixer / track-panel bus sends as process targets. A process writes on
;; its own track, so only that track's send knobs light up while mapping:
;; clicking another strip's send would silently bind this track's send.
;; `send` names the bus as a dict (:bus-id :bus-idx :name): the track
;; panel's send entries, the mixer's `send-target` of a send instance.
(def process-send-target-map (send)
  (dict :kind "bus-send" :bus-id (get send :bus-id) :bus-idx (get send :bus-idx)
        :param (get send :name)))

(def process-send-bindable? (track send)
  (and (process-map-active?)
       (= track process-map.track)
       (process-map-target-compatible? (process-send-target-map send))))

(def process-bind-send-target (track send)
  (if (process-send-bindable? track send)
    (do
      (seq-bind-process-port process-map.track process-map.instance-id process-map.port
        (process-send-target-map send))
      (process-map-clear))
    nil))

;; Same box treatment as the instrument-knob map wrapper above: the box
;; captures the pointer so a click binds instead of starting a knob drag.
(def process-send-map-wrapper (track send key body)
  (if (process-send-bindable? track send)
    (subtree :key (str key "-process-map")
      (box :background-color (rgba 0.93 0.65 0.16 0.25)
        :debug-name "process-send-map-wrapper"
        :corner-radius 8
        :border-width 1
        :padding 0.08
        :capture-pointer true
        :on-click (lambda (info) (process-bind-send-target track send))
        body))
    body))

;; ── Macro mapping ──

(def param-macro-mapping-active? ()
  (or (and macro-arm.open (>= macro-arm.mid 0))
      (rack-armed?)))

;; The map-rack-macro-param command's address of a drum rack slot's param
;; (its instrument's or one of its effects'), false for any other param.
(def rack-macro-target-map (fx p)
  (if fx
    (if (get fx :rack-fx)
      (dict :kind "rack-slot-effect" :rack-slot (get fx :rack-slot)
        :effect-slot (get fx :slot-idx) :param-idx (get p :idx) :param (get p :name)
        :min (get p :min) :max (get p :max))
      false)
    (if (instrument-rack-target? p)
      (dict :kind "rack-slot-instrument" :rack-slot (get p :rack-slot)
        :param-idx (get p :idx) :param (get p :name) :min (get p :min) :max (get p :max))
      false)))

;; The current drum rack's macros (its instrument device's; empty for any
;; other track).
(def rack-macros ()
  (let ((d (dv/instrument-of selection.track)))
    (if d d.macros '())))

(def rack-macro-selected ()
  (first (filter (lambda (rm) (= rm.index macro-arm.rack-index)) (rack-macros))))

;; The mapping of macro m (a project or rack macro) driving prm, or nil. A
;; project mapping whose target is gone drives nothing.
(def mapping-onto (m prm)
  (if (and m prm)
    (first (filter (lambda (mm) (and (not mm.suspended) (= mm.target prm))) m.mappings))
    nil))

(def rack-macro-mapping-for (fx p)
  (mapping-onto (rack-macro-selected) (dv/param-of fx p)))

(def rack-macro-owner-for (fx p)
  (let ((prm (dv/param-of fx p)))
    (when prm (first (filter (lambda (rm) (mapping-onto rm prm)) (rack-macros))))))

;; The macro-map-param command's target dict for a track instrument, track
;; effect, or bus effect param. Resolves the owning track or bus directly from
;; the param's device instance so popped-out device tiles in custom views map
;; their own track/bus even when another track is selected.
(def macro-map-target-map (fx p)
  (if (not (fx-param-has-idx? p))
    false
    (let ((prm (dv/param-of fx p))
          (d (if prm prm.device (dv/param-device fx p))))
      (if d
        (if d.bus
          (dict :kind "bus-effect" :bus-id d.bus.bid :slot-idx d.slot
                :effect d.type :param-idx (get p :idx) :param (get p :name))
          (if d.track
            (if (= d.role "effect")
              (dict :kind "effect" :track d.track.index :slot-idx d.slot
                    :effect d.type :param-idx (get p :idx) :param (get p :name))
              (if (= d.role "instrument")
                (dict :kind "instrument" :track d.track.index
                      :param-idx (get p :idx) :param (get p :name))
                false))
            false))
        ;; Fallback when rendering without published device kinds (tests).
        (let ((fallback (process-map-target-map fx p)))
          (if fallback
            (merge fallback :track (dv/current-track-index))
            false))))))

;; Macros drive any param with an index, modulatable or not (they write the
;; param's value through the override seam, unlike a process OUT port, which
;; needs a modulation input).
(def param-macro-bindable? (fx p)
  (if (rack-armed?)
    (rack-macro-target-map fx p)
    (macro-map-target-map fx p)))

(def project-macro-selected ()
  (first (filter (lambda (m) (= m.mid macro-arm.mid)) (macros))))

;; Names the selected project macro's mappings, so the *fx* buffer's map
;; mode rebuilds when they change.
(def param-macro-structure-key ()
  (let ((m (project-macro-selected)))
    (str "fx-macro-map-" macro-arm.mid "-"
         (if m
           (map (lambda (mm) (list mm.index mm.label mm.suspended mm.min mm.max)) m.mappings)
           '()))))

(def param-macro-mapping-for (fx p)
  (mapping-onto (project-macro-selected) (dv/param-of fx p)))

(def param-macro-owner-for (fx p)
  (let ((prm (dv/param-of fx p)))
    (when prm (first (filter (lambda (m) (mapping-onto m prm)) (macros))))))

(def param-macro-owner-mapping-for (fx p)
  (let ((prm (dv/param-of fx p)))
    (when prm
      (mapping-onto (first (filter (lambda (m) (some-mapping? m prm)) (macros))) prm))))

;; Some rack or project macro drives p's param.
(def param-macro-owned? (fx p)
  (let ((prm (dv/param-of fx p)))
    (and prm
         (not (empty? (filter (lambda (m) (some-mapping? m prm))
                        (append (rack-macros) (macros))))))))

(def some-mapping? (m prm)
  (not (= (mapping-onto m prm) nil)))

(def param-macro-bg (fx p)
  (if (and (param-macro-mapping-active?) (param-macro-bindable? fx p))
    (if (if (rack-armed?)
          (rack-macro-mapping-for fx p)
          (param-macro-mapping-for fx p))
      (rgba 0.18 0.45 0.142 0.98)
      (rgba 0.18 0.35 0.242 0.9))
    :transparent))

(def param-macro-map (fx p)
  (if (rack-armed?)
    (let ((target (rack-macro-target-map fx p)) (mapped (rack-macro-mapping-for fx p)))
      (if mapped
        (host-command "unmap-rack-macro-param"
          (dict :track (dv/current-track-index) :id macro-arm.rack-index
            :mapping-idx mapped.index))
        (if target (host-command "map-rack-macro-param"
          (merge target :id macro-arm.rack-index :track (dv/current-track-index))) false)))
    (let ((mapped (param-macro-mapping-for fx p)))
      (if mapped
        (host-command "macro-unmap"
          (dict :id macro-arm.mid :mapping-idx mapped.index))
        (let ((target (macro-map-target-map fx p)))
          (if (and target
                   (not (rack-macro-owner-for fx p))
                   (not (param-macro-owner-mapping-for fx p)))
            (host-command "macro-map-param"
              (merge target :id macro-arm.mid))
            false))))))

;; ── Key locks (the instrument panel's keys tab) ──

(def instrument-target-param-dict (source-p idx)
  (if (instrument-rack-target? source-p)
    (dict :idx idx :control "param"
          :rack-track (get source-p :rack-track)
          :rack-slot (get source-p :rack-slot))
    (dict :idx idx :control "param")))

(def instrument-keys-active? ()
  (= instrument-view.tab 1))

(def instrument-key-lock-has-selection? ()
  (> (len key-lock-view.notes) 0))

(def instrument-key-lock-authoring-active? ()
  (and (instrument-keys-active?) (instrument-key-lock-has-selection?)))

;; The first selected key, or nil (note 0 is a key: compare with nil).
(def instrument-selected-key-note ()
  (first key-lock-view.notes))

;; p's key lock on `note`: its `(note value)` row, or nil.
(def instrument-param-key-lock-row (p note)
  (let ((prm (dv/param-of false p)))
    (if prm (first (filter (lambda (row) (= (first row) note)) prm.key-locks)) nil)))

(def instrument-param-key-lock-active? (p)
  (let ((note (instrument-selected-key-note)))
    (if (= note nil)
      false
      (if (instrument-param-key-lock-row p note) true false))))

;; ── Values ──

;; The effect a param dict belongs to, for the one-argument forms
;; (fx-param-value, param-mod-offset, …): the owner a custom UI's scoped param
;; (eseq.effects.custom-ui-runtime) or a built-in effect panel's param
;; (with-param-owners) carries, else false (an instrument param). Effect
;; panels may also pass their fx to the -for forms.
(def param-owner-fx (p)
  (let ((owner (get p :custom-ui-owner)))
    (if owner (get owner :fx) false)))

;; Effect panel dict fx's address (which effect it is), without its params,
;; sources or meter: what a param's owner (param-owner-fx) keeps. A param
;; carrying the whole panel dict carries every sibling param, and every
;; closure, subtree input and widget prop holding the param then copies and
;; compares all of them (a 249-param custom effect: ~4ms per knob).
(def fx-address (fx)
  (if fx
    (dict :name (get fx :name) :slot-idx (get fx :slot-idx)
          :track-idx (get fx :track-idx) :bus-idx (get fx :bus-idx)
          :rack-slot (get fx :rack-slot) :rack-fx (get fx :rack-fx)
          :bus-fx (get fx :bus-fx) :midi-fx (get fx :midi-fx))
    false))

;; fx with each of its params resolved once (`:prm`, eseq.effects.devices'
;; with-prm) and owned by it (param-owner-fx), for a panel that hands bare
;; param dicts to the one-argument forms. The owner is fx's address only, so
;; a param never carries its siblings.
(def with-param-owners (fx)
  (let ((owner (dict :fx (fx-address fx))))
    (merge fx :params
      (map (lambda (p) (merge (dv/with-prm fx p) :custom-ui-owner owner)) (get fx :params)))))

(def fx-param-has-idx? (p)
  (not (= (get p :idx) nil)))

;; The value param dict p shows, as a binding: its param's value (the base
;; note control: the instrument's base note), else the dict's own value.
(def param-base-value (fx p)
  (if (dv/base-note-param? p)
    (let ((d (dv/param-device fx p)))
      (if d #'d.base-note-display (get p :value)))
    (let ((prm (dv/param-of fx p)))
      (if prm #'prm.value (get p :value)))))

(def instrument-param-base-value (p)
  (param-base-value (param-owner-fx p) p))

(def instrument-param-key-lock-value (p)
  (let ((note (instrument-selected-key-note)))
    (if (= note nil)
      (param-base-value false p)
      (let ((row (instrument-param-key-lock-row p note)))
        (if row (nth row 1) (param-base-value false p))))))

;; With a pad variant focused on the pads tab, a knob writes that variant's
;; value for the param (docs/rack-pad-variants-spec.md §6.1).
(def fx-set-pad-variant-value (pad p v)
  (host-command "set-pad-variant-value"
    (dict :group-id pad.group.gid :note pad.note :param (get p :name) :value v)))

(def fx-set-instrument-value (p v)
  (do
    (pf/fx-clear-selected-effect)
    (let ((rack-track (get p :rack-track))
          (rack-slot (get p :rack-slot))
          (pad (pv/pads-authoring-pad)))
      (if (and pad (not (dv/base-note-param? p)))
        (fx-set-pad-variant-value pad p v)
      (if (instrument-rack-target? p)
        (if (dv/base-note-param? p)
          (host-command (if (seq-has-selection?) "set-rack-slot-param-plock" "set-rack-slot-base-note")
            (dict :track rack-track :slot rack-slot :param "base-note" :value v))
          (host-command
            (if (instrument-key-lock-authoring-active?)
              "set-rack-slot-instrument-key-lock"
              (if (seq-has-selection?) "set-rack-slot-instrument-plock" "set-rack-slot-instrument-param"))
            (dict :track rack-track :slot rack-slot :param-idx (get p :idx) :value v
                  :notes key-lock-view.notes)))
        (if (dv/base-note-param? p)
          (host-command "set-instrument-base-note" (dict :value v))
          (host-command
            (if (instrument-key-lock-authoring-active?)
              "set-instrument-key-lock-multi"
              (if (seq-has-selection?) "set-instrument-plock" "set-instrument-param"))
            (dict :param-idx (get p :idx) :value v :notes key-lock-view.notes))))))))

;; The focused pad variant when a pick of `label` on p's dropdown belongs to
;; it: p lists the option, so the variant can hold its index. Else nil.
(def pad-variant-option-pad (p label)
  (let ((pad (pv/pads-authoring-pad)))
    (if (and pad (fx-param-has-idx? p) (get p :options)
             (not (= (custom-ui-option-index (get p :options) label) nil)))
      pad
      nil)))

;; p's value in the focused pad variant, or nil (no variant, or it leaves p
;; to the patch). (0 is a value: compare with nil.)
(def pad-variant-param-value (fx p)
  (let ((pad (if fx nil (pv/pads-authoring-pad))))
    (if (and pad (fx-param-has-idx? p))
      (pv/pad-variant-value-of pad (get p :name))
      nil)))

(def fx-set-instrument-option (p label)
  (do
    (pf/fx-clear-selected-effect)
    (let ((rack-track (get p :rack-track))
          (rack-slot (get p :rack-slot))
          (pad (pad-variant-option-pad p label)))
      (if pad
        ;; an enum's value is its option's index
        (fx-set-pad-variant-value pad p (custom-ui-option-index (get p :options) label))
      (if (instrument-rack-target? p)
        (host-command
          (if (instrument-key-lock-authoring-active?)
            "set-rack-slot-instrument-key-lock-option"
            (if (seq-has-selection?) "set-rack-slot-instrument-plock-option" "set-rack-slot-instrument-param-option"))
          (dict :track rack-track :slot rack-slot :param-idx (get p :idx) :label label
                :notes key-lock-view.notes))
        (host-command
          (if (instrument-key-lock-authoring-active?)
            "set-instrument-key-lock-option-multi"
            (if (seq-has-selection?) "set-instrument-plock-option" "set-instrument-param-option"))
          (dict :param-idx (get p :idx) :label label :notes key-lock-view.notes)))))))

(def custom-ui-option-index (options label)
  (nth (filter |idx| (= (nth options idx) label) (range (len options))) 0))

;; Set fx's param p to v (display units), or p-lock the selected steps to it.
;; A param not published is left alone: its stored units are unknown.
(def fx-set-effect-value (fx p v)
  (let ((prm (dv/param-of fx p)))
    (when prm (fx-set-effect-stored-value fx p (dv/param-stored-value fx prm v)))))

;; fx's batch update setting p to v (display units), in the stored units the
;; batch commands take; nil for a param not published.
(def effect-param-update (fx p v)
  (let ((prm (dv/param-of fx p)))
    (when prm (dict :param-idx (get p :idx) :value (dv/param-stored-value fx prm v)))))

;; The batch updates of `pairs` ((p v) lists), skipping unpublished params.
(def effect-param-updates (fx pairs)
  (filter (lambda (u) (not (= u nil)))
    (map (lambda (pair) (effect-param-update fx (nth pair 0) (nth pair 1))) pairs)))

;; Only step-sequenced tracks support step p-locks (never bus/group effects
;; or audio clip tracks, which have no step sequencer).
(def fx-step-plock-allowed? (fx)
  (and (not (get fx :bus-fx))
       (let ((t (if (get fx :track-idx)
                  (dv/track-at (get fx :track-idx))
                  selection.track)))
         (not (and t (= t.instrument-type "audio"))))))

;; Set fx's param p to `stored`, already in the effect commands' stored units
;; (a preset table's), or p-lock the selected steps to it.
(def fx-set-effect-stored-value (fx p stored)
  (do
    (pf/fx-clear-selected-effect)
    (if (get fx :rack-fx)
      (host-command (if (seq-has-selection?) "set-rack-slot-effect-plock" "set-rack-slot-effect-param")
        (dict :track (get fx :track-idx)
              :rack-slot (get fx :rack-slot)
              :effect-slot (get fx :slot-idx)
              :param (get p :idx)
              :value stored))
    (if (get fx :bus-fx)
      (host-command "set-bus-effect-param"
        (dict :bus (get fx :bus-idx) :slot-idx (get fx :slot-idx)
              :param-idx (get p :idx) :value stored))
    (if (get fx :midi-fx)
      (host-command
        (if (seq-has-selection?) "set-midi-fx-plock" "set-midi-fx-param")
        (dict :slot-idx (get fx :slot-idx) :param-idx (get p :idx) :value stored))
      (if (and (seq-has-selection?) (fx-step-plock-allowed? fx))
        (seq-set-effect-plock (get fx :slot-idx) (get p :idx) stored (dv/fx-node-id fx))
        (host-command "set-effect-param"
          (dict :slot-idx (get fx :slot-idx)
                :target-node-id (dv/fx-node-id fx)
                :param-idx (get p :idx) :value stored))))))))

(def fx-toggle-instrument-value (p)
  (do
    (pf/fx-clear-selected-effect)
    (let ((rack-track (get p :rack-track))
          (rack-slot (get p :rack-slot)))
      (if (instrument-rack-target? p)
        (if (instrument-key-lock-authoring-active?)
          (host-command "set-rack-slot-instrument-key-lock"
            (dict :track rack-track :slot rack-slot :param-idx (get p :idx)
                  :notes key-lock-view.notes
                  :value (if (fx-param-on? p) 0 1)))
          (host-command
            (if (seq-has-selection?) "toggle-rack-slot-instrument-plock" "toggle-rack-slot-instrument-param")
            (dict :track rack-track :slot rack-slot :param-idx (get p :idx))))
        (if (instrument-key-lock-authoring-active?)
          (host-command "set-instrument-key-lock-multi"
            (dict :param-idx (get p :idx)
                  :notes key-lock-view.notes
                  :value (if (fx-param-on? p) 0 1)))
          (host-command "toggle-instrument-param"
            (dict :param-idx (get p :idx))))))))

(def fx-toggle-effect-value (fx p)
  (do
    (pf/fx-clear-selected-effect)
    (if (get fx :rack-fx)
      (host-command (if (seq-has-selection?) "set-rack-slot-effect-plock" "set-rack-slot-effect-param")
        (dict :track (get fx :track-idx)
              :rack-slot (get fx :rack-slot)
              :effect-slot (get fx :slot-idx)
              :param (get p :idx)
              :value (if (fx-param-on-for? fx p) 0 1)))
      (host-command "toggle-effect-param"
        (dict :bus (get fx :bus-idx)
              :bus-fx (get fx :bus-fx)
              :midi-fx (get fx :midi-fx)
              :slot-idx (get fx :slot-idx)
              :param-idx (get p :idx))))))

;; See fx-param-value-for (p's effect: param-owner-fx).
(def fx-param-value (p)
  (fx-param-value-for (param-owner-fx p) p))

;; The effect-mods track of fx: its track position, -1 for a bus effect or a
;; dict naming none (a MIDI effect's: the current track's).
(def effect-mods-track (fx)
  (let ((track (get fx :track-idx)))
    (if (or (get fx :bus-fx) (= track nil)) -1 track)))

(def effect-mods-active? (fx)
  (and fx
       effect-mods.open
       (= effect-mods.chain (pf/fx-effect-chain-kind fx))
       (= effect-mods.track (effect-mods-track fx))
       (= effect-mods.slot (get fx :slot-idx))
       (= effect-mods.rack-slot (if (get fx :rack-fx) (get fx :rack-slot) -1))
       (= effect-mods.bus (if (get fx :bus-fx) (get fx :bus-idx) -1))))

(def fx-has-modulators? (fx)
  (and fx (> (len (get fx :sources)) 0)))

(def param-mods-open? (fx)
  (if fx (effect-mods-active? fx) instrument-view.mods-open))

(def instrument-mod-selected-slot ()
  (if (> instrument-view.mod-slot 0) instrument-view.mod-slot 1))

(def param-mod-selected-slot (fx)
  (if fx
    (if (> effect-mods.mod-slot 0) effect-mods.mod-slot 1)
    (instrument-mod-selected-slot)))

;; ── Modulation lanes ──

;; The modulation lanes onto p's param (mod-target instances), or none.
(def param-mod-targets (fx p)
  (let ((prm (dv/param-of fx p)))
    (if prm prm.mod-targets '())))

;; The modulation source (1-4, 0 none) lane mt reads: its source param's
;; value, else its fixed slot.
(def mod-target-source-slot (mt)
  (let ((source mt.source))
    (if source source.value mt.slot)))

;; Lane mt's depth, as a binding (the depth param's display units).
(def mod-target-depth (mt)
  (let ((depth mt.depth))
    (if depth #'depth.value 0)))

(def mod-target-depth-idx (mt)
  (let ((depth mt.depth)) (if depth depth.index nil)))

(def mod-target-source-idx (mt)
  (let ((source mt.source)) (if source source.index nil)))

(def param-selected-mod-target (fx p)
  (first
    (filter (lambda (mt) (= (mod-target-source-slot mt) (param-mod-selected-slot fx)))
      (param-mod-targets fx p))))

(def param-empty-mod-target (fx p)
  (first
    (filter (lambda (mt) (and mt.source (= (mod-target-source-slot mt) 0)))
      (param-mod-targets fx p))))

(def param-control-mod-target (fx p)
  (let ((selected-target (param-selected-mod-target fx p)))
    (if selected-target
      selected-target
      (let ((empty-target (param-empty-mod-target fx p)))
        (if empty-target
          empty-target
          (first (param-mod-targets fx p)))))))

;; The value p's control shows: on the keys tab the selected key's lock; on
;; the pads tab the focused variant's value; while modulation is open (and p
;; modulatable) the depth of the lane its knob edits; else the param's value.
;; A binding where the value is live.
(def fx-param-value-for (fx p)
  (if (and (not fx) (instrument-keys-active?) (fx-param-has-idx? p))
    (instrument-param-key-lock-value p)
  (let ((pad (if fx nil (pv/pads-authoring-pad))))
  (if (and pad (fx-param-has-idx? p))
    (let ((value (pv/pad-variant-value-of pad (get p :name))))
      (if (= value nil) (param-base-value fx p) value))
    (if (and (param-mods-open? fx) (get p :modulatable))
      (let ((mt (param-control-mod-target fx p)))
        (if mt (mod-target-depth mt) 0))
      (param-base-value fx p))))))

;; Options are indexed by the param's value, which is not guaranteed to be in
;; range: a synced Delay time, for instance, stores milliseconds while its
;; sync options list holds a dozen divisions. `nth` past the end returns nil
;; and the dropdown then renders "nil", so clamp the index the way the old
;; Rust builder did.
(def fx-param-option-at (options value)
  (nth options (clamp (round value) 0 (- (len options) 1))))

;; The option label p's dropdown shows: on the keys tab the selected key's
;; lock's; else its param's text, not an index into the dict's :options by
;; value (they may leave options out: an effect's source types lack env);
;; the option at its value for a param with no labels of its own. The
;; mods-open depth branch must not leak into the label, so it reads the
;; param's own value.
(def fx-param-text-value-for (fx p)
  (let ((options (get p :options)))
    (if (and options
             (or (and (not fx) (instrument-keys-active?))
                 (not (= (pad-variant-param-value fx p) nil))))
      (fx-param-option-at options (fx-param-value-for fx p))
      (let ((prm (dv/param-of fx p)))
        (if (and prm (not (= prm.text "")))
          prm.text
          (if (and prm options)
            (fx-param-option-at options prm.value)
            (get p :text-value)))))))

;; The binding a dropdown of p shows its option at (`:value-index`, which
;; rounds and clamps like `fx-param-option-at`): the param's value, when
;; the value indexes p's options: all of its own enum's, or a list the dict
;; says its value indexes (`:index-options`, the synced Delay's divisions).
;; Nil otherwise (the keys tab, a dict that leaves options out), and the
;; dropdown shows `fx-param-text-value-for` instead. Bound, the label
;; follows an edit or a p-lock under the playhead without re-rendering
;; the panel.
(def param-option-indexed? (fx p)
  (let ((options (get p :options))
        (prm (dv/param-of fx p)))
    (if (and prm options
             (not (and (not fx) (instrument-keys-active?)))
             ;; a pad variant's own pick shows by label, not the patch's value
             (= (pad-variant-param-value fx p) nil)
             (or (get p :index-options)
                 (and (= prm.type "enum") (= (len options) (len prm.options)))))
      true
      false)))

;; (A binding read as a value is its value: test the predicate, never the
;; binding, or the dropdown's subtree reads the param's value.)
(def param-option-index (fx p)
  (if (param-option-indexed? fx p)
    (let ((prm (dv/param-of fx p))) #'prm.value)
    nil))

;; The label a dropdown of p shows by value: none while it is bound
;; (`param-option-index`).
(def param-option-label (fx p)
  (if (param-option-indexed? fx p) "" (fx-param-text-value-for fx p)))

(def param-plock-row-target (fx)
  (if fx
    (if (get fx :rack-fx) "rack-effect"
      (if (get fx :midi-fx) "midi-fx" "effect"))
    "instrument"))

;; ── P-locks ──

;; Active modulation lane while mods are open on a modulatable param, else nil.
(def param-edited-mod-target (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (param-control-mod-target fx p)
    nil))

;; The eseq.kinds param this control currently displays and edits: in mods mode
;; on a modulatable param, its active lane's depth param (nil if no lane exists
;; so base locks never leak into a mod-depth knob); otherwise the base param.
(def param-edited-prm (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (let ((mt (param-control-mod-target fx p)))
      (if mt mt.depth nil))
    (dv/param-of fx p)))

;; A p-lock supplies the value p's control shows at the displayed step.
(def param-locked? (fx p)
  (let ((mt (param-edited-mod-target fx p)))
    (if mt
      (let ((depth mt.depth) (source mt.source))
        (if (or (and depth depth.locked)
                (and source source.locked))
          true
          false))
      (let ((prm (param-edited-prm fx p)))
        (if prm prm.locked false)))))

(def param-plock-active? (fx p)
  (if (and (not fx) (instrument-keys-active?))
    (instrument-param-key-lock-active? p)
  (let ((pad (if fx nil (pv/pads-authoring-pad))))
  (if pad
    (not (= (pv/pad-variant-value-of pad (get p :name)) nil))
    (param-locked? fx p)))))

;; Automation presence (bead eseq-yr6w): the param this control edits carries
;; a p-lock on SOME step of the pattern, not necessarily the selected one.
;; Drives the corner dot and right-click clear menu, never the value readout.
(def param-plock-any? (fx p)
  (let ((mt (param-edited-mod-target fx p)))
    (if mt
      (let ((depth mt.depth) (source mt.source))
        (if (or (and depth depth.has-locks)
                (and source source.has-locks))
          true
          false))
      (let ((prm (param-edited-prm fx p)))
        (if prm prm.has-locks false)))))

;; The dot as a box's `:plock-any` binding. A wrapper evaluates outside the
;; knob's subtree (an instrument's in the *fx* root itself), so reading
;; has-locks there by value re-rendered and relaid out the whole buffer on a
;; param's first p-lock; bound, the dot only repaints.
(def param-plock-any-binding (fx p)
  (let ((mt (param-edited-mod-target fx p)))
    (if mt
      (let ((depth mt.depth) (source mt.source))
        (if (and source source.has-locks)
          1
          (if depth #'depth.has-locks false)))
      (let ((prm (param-edited-prm fx p)))
        (if prm #'prm.has-locks false)))))

;; The dot of a param the arrangement automates, bound the same way.
(def param-automated-binding (fx p)
  (if (param-edited-mod-target fx p)
    false
    (let ((prm (param-edited-prm fx p)))
      (if prm #'prm.automated false))))

;; --- Right-click "clear p-locks" menu (bead eseq-1gy6) ---------------------
;; One menu shared by every param control: open at the right-click's grid
;; point, on the key tuple of the param whose knob was right-clicked (the
;; clear-param-plocks command's address). The menu itself
;; (param-plock-context-menu) is rendered by each buffer that hosts knobs — an
;; overlay has to live in the active tile. More than one buffer hosts it
;; (*fx* and *mixer*), and the anchor is tile-relative, so the state also
;; records which host opened it: without that, every visible host draws a
;; copy at the same offset in its own tile, and the stray copy steals the
;; clicks meant for the real one.
;;
;; A param with no p-locks has nothing to offer, so its right-click is a no-op
;; and no empty menu opens. Every wrapper branch that can carry the presence
;; dot draws a box with the dot bound and binds :on-right-click on it.
(def-kind plock-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (host "fx")
          (target :any :default nil)))

;; Key tuple the host command clears by: the real slot indices of the
;; param's storage.
;; A rack slot's instrument param (no fx, the param dict names its rack track
;; and slot) stores its locks on the slot, not on the track's instrument.
;; The track whose steps hold p's locks: its device's own (a panel in a tile
;; of its own shows a device of any track), else the selected one.
(def param-track-index (fx p)
  (let ((prm (dv/param-of fx p)))
    (if (and prm prm.device prm.device.track)
      prm.device.track.index
      (dv/current-track-index))))

(def param-plock-menu-target (fx p)
  (let ((mt (param-edited-mod-target fx p))
        (mod-mode (and (param-mods-open? fx) (get p :modulatable)))
        (param-idx (if mod-mode
                     (if mt (mod-target-depth-idx mt) nil)
                     (get p :idx)))
        (extra-param-idx (if (and mt mt.source) (mod-target-source-idx mt) nil)))
    (if (= param-idx nil)
      nil
      (let ((base
              (if (and (not fx) (instrument-rack-target? p))
                (dict :track (get p :rack-track) :target "rack-slot-instrument"
                      :slot-idx (get p :rack-slot) :rack-slot 0
                      :param-idx param-idx)
                (dict :track (param-track-index fx p) :target (param-plock-row-target fx)
                      :slot-idx (if fx (get fx :slot-idx) 0)
                      :rack-slot (if (and fx (get fx :rack-fx)) (get fx :rack-slot) 0)
                      :param-idx param-idx))))
        (if (= extra-param-idx nil)
          base
          (merge base :extra-param-idx extra-param-idx))))))

(def open-param-plock-menu (event fx p)
  (let ((target (param-plock-menu-target fx p)))
    (if target
      (open-target-plock-menu event target (param-plock-any? fx p))
      false)))

(def open-target-plock-menu (event target has-locks)
  (open-host-plock-menu event (panel-plock-menu-host) target has-locks))

;; A device panel's knobs open the menu in *fx*, where the panels are drawn,
;; unless the buffer they were clicked in hosts the menu itself: a panel
;; drawn in a tile of its own (`param-plock-menu-in`).
(def plock-menu-buffers (list))

(def panel-plock-menu-host ()
  (let ((buffer (current-buffer-name)))
    (if (> (len (filter (lambda (b) (= b buffer)) plock-menu-buffers)) 0) buffer "fx")))

;; The menu, for a buffer other than *fx* that draws device panels.
(def param-plock-menu-in (buffer)
  (do
    (when (= (len (filter (lambda (b) (= b buffer)) plock-menu-buffers)) 0)
      (set! plock-menu-buffers (cons buffer plock-menu-buffers)))
    (param-plock-context-menu buffer)))

(def open-host-plock-menu (event host target has-locks)
  (if has-locks
    (do
      (set! plock-menu.host host)
      (set! plock-menu.target target)
      (open-menu! plock-menu event)
      true)
    false))

(def close-param-plock-menu ()
  (set! plock-menu.open false))

(def param-plock-selection-label (count)
  (if (= count 1)
    "Clear p-locks on 1 selected step"
    (str "Clear p-locks on " count " selected steps")))

;; The selection is read only while the menu is open, so the hosting buffer
;; does not follow it the rest of the time.
(def param-plock-menu-actions ()
  (if plock-menu.open
    (let ((count (len selection.steps)))
      (if (> count 0)
        (list (dict :id "all" :label "Clear p-locks")
              (dict :id "selected" :label (param-plock-selection-label count)))
        (list (dict :id "all" :label "Clear p-locks"))))
    (list)))

(def clear-param-plocks (scope)
  (let ((target plock-menu.target))
    (do
      (close-param-plock-menu)
      (if target
        (let ((payload (dict :track (get target :track)
                             :target (get target :target)
                             :slot-idx (get target :slot-idx)
                             :rack-slot (get target :rack-slot)
                             :param-idx (get target :param-idx)
                             :scope scope))
              (extra (get target :extra-param-idx)))
          (host-command "clear-param-plocks"
            (if (= extra nil)
              payload
              (merge payload :extra-param-idx extra))))
        false))))

(def param-plock-menu-open-in? (host)
  (and plock-menu.open (= plock-menu.host host)))

(def param-plock-context-menu (host)
  (context-menu :is-open (param-plock-menu-open-in? host)
    :anchor plock-menu.at
    :on-close (lambda () (close-param-plock-menu))
    (each (param-plock-menu-actions) |action|
      (menu-item (get action :label)
        :key (str "param-plock-menu-" (get action :id))
        :on-select (lambda (event) (clear-param-plocks (get action :id)))))))

;; Live print latch (bead eseq-4seq): param.printing marks the param held
;; while play+record writes its value onto passing steps. The print overlay
;; is a wrapper box's `:selected` binding (its selected colors are the
;; overlay), so a latch only repaints: read by value, the wrapper (outside
;; the knob's subtree) re-ran the *fx* root when a drag started printing and
;; again when it stopped.
(def param-print-binding (fx p)
  (let ((prm (param-edited-prm fx p)))
    (if prm #'prm.printing false)))

(def param-print-bg (rgba 0.04 0.20 0.26 0.92))

;; The value a locked control shows as its unlocked one: the displayed param's
;; own base value, bound. A control draws it only while its lock shows, so it
;; needs no by-value read of `locked` (which re-rendered the control each time
;; the playhead crossed into or out of a locked step).
(def param-plock-default (fx p)
  (let ((prm (param-edited-prm fx p)))
    (if prm #'prm.base (fx-param-value-for fx p))))

;; A knob's `:plock-active`, bound to the displayed param's `.locked` so
;; playing over locked steps repaints the knob instead of re-rendering it.
;; The keys tab decides it by value (a key lock); that is a view switch, not
;; a per-step change.
(def param-plock-active-prop (fx p)
  (if (and (not fx) (instrument-keys-active?))
    (if (param-plock-active? fx p) 1 0)
    (let ((mt (param-edited-mod-target fx p)))
      (if mt
        (let ((depth mt.depth) (source mt.source))
          (if (and source source.has-locks)
            (if (or (and depth depth.locked) source.locked) 1 0)
            (if depth #'depth.locked 0)))
        (let ((prm (param-edited-prm fx p)))
          (if prm #'prm.locked 0))))))

;; A knob's value text color when no lock shows: a knob draws its text in
;; the p-lock color itself while `:plock-active` is set, so this reads no
;; lock state.
(def param-knob-text-color (fx p)
  (if (param-process-mapped-for? fx p) :process-lane-accent :dim))

;; The p-lock accent: the color of the step variant the selected step plays,
;; else the default lock color. One effect (below) follows the current
;; track's variants; controls bind the components and only repaint.
(def-kind plock-color
  :key ()
  :state ((r 0.27058825)
          (g 0.78431374)
          (b 0.8627451)))

(def param-plock-color-r () #'plock-color.r)
(def param-plock-color-g () #'plock-color.g)
(def param-plock-color-b () #'plock-color.b)

(def sync-plock-color! ()
  (let ((t selection.track))
    (let ((v (if t (first (filter (lambda (v) v.current) t.variants)) nil)))
      (do
        (set! plock-color.r (if v (rgb-part v.color 0) 0.27058825))
        (set! plock-color.g (if v (rgb-part v.color 1) 0.78431374))
        (set! plock-color.b (if v (rgb-part v.color 2) 0.8627451))))))

;; Runs as a dedicated non-visual effect buffer: a plain (effect ...) treats
;; its result as the source buffer's widget tree, which would clobber the
;; buffer that loaded this file.
(effect-buffer "*plock-color-sync*"
  (do (sync-plock-color!) nil))


;; ── Control ranges and setters ──

(def param-control-min (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (let ((mt (param-control-mod-target fx p)))
      (if mt mt.depth-min -1))
    (get p :min)))

(def param-control-max (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (let ((mt (param-control-mod-target fx p)))
      (if mt mt.depth-max 1))
    (get p :max)))

;; Unit shown on a param's control. In the mods tab the knob edits a *depth*,
;; whose units are the destination's own modulation units and need not match
;; the base param's: the built-in Filter's cutoff reads 20..20000 Hz but scales
;; exponentially, so its depth is +/-4 *octaves*. Showing the depth's unit is
;; what makes that legible instead of looking like a 4 Hz sweep. Outside the
;; mods tab the param's own unit is used (an instrument panel's param dict
;; carries none; its prm's @unit does), and `false` when neither declares one
;; so the display is unchanged.
(def param-control-unit (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (let ((mt (param-control-mod-target fx p)))
      (if (and mt (not (= mt.unit ""))) mt.unit false))
    (let ((prm (get p :prm))
          (unit (if (get p :unit) (get p :unit) (if prm prm.unit false))))
      (if (and unit (not (= unit ""))) unit false))))

;; The :value-scale a percent control shows p with. Its own value: a 0-1
;; fraction (x 100) unless its unit is % (display units, x 1). A lane depth
;; while modulation is open: x 100 only for a % lane whose depth param is a
;; plain 0-1 fraction (no % of its own, so not already x 100).
(def percent-scale (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (let ((mt (param-control-mod-target fx p)))
      (if (and mt (= mt.unit "%") (not (depth-percent? mt))) 100 1))
    (if (= (get p :unit) "%") 1 100)))

(def depth-percent? (mt)
  (let ((depth mt.depth)) (and depth depth.percent)))

(def param-set-option (fx p label)
  (if fx
    (do
      (pf/fx-clear-selected-effect)
      (if (get fx :rack-fx)
        (host-command
          (if (seq-has-selection?) "set-rack-slot-effect-plock-option" "set-rack-slot-effect-param-option")
          (dict :track (get fx :track-idx)
                :rack-slot (get fx :rack-slot)
                :effect-slot (get fx :slot-idx)
                :param (get p :idx)
                :label label))
        (host-command
          (if (get fx :bus-fx)
            "set-bus-effect-param-option"
            (if (get fx :midi-fx)
              (if (seq-has-selection?) "set-midi-fx-plock-option" "set-midi-fx-param-option")
              (if (and (seq-has-selection?) (fx-step-plock-allowed? fx))
                "set-effect-plock-option"
                "set-effect-param-option")))
          (dict :bus (get fx :bus-idx) :slot-idx (get fx :slot-idx)
                :target-node-id (dv/fx-node-id fx)
                :param-idx (get p :idx) :label label))))
    (fx-set-instrument-option p label)))

;; Set param `idx` of p's device (a lane's source or depth) to v.
(def set-device-param-at (fx p idx v)
  (if fx
    (fx-set-effect-value fx (dict :idx idx :control "param") v)
    (fx-set-instrument-value (instrument-target-param-dict p idx) v)))

(def param-set-control-value (fx p v)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (let ((mt (param-control-mod-target fx p)))
      (if mt
        (let ((source-slot (mod-target-source-slot mt))
              (selected-slot (param-mod-selected-slot fx)))
          (if (= source-slot selected-slot)
            (set-device-param-at fx p (mod-target-depth-idx mt) v)
            (if (= source-slot 0)
              (do
                (set-device-param-at fx p (mod-target-source-idx mt) selected-slot)
                (set-device-param-at fx p (mod-target-depth-idx mt) v))
              nil)))
        nil))
    (if fx (fx-set-effect-value fx p v) (fx-set-instrument-value p v))))

(def param-toggle-modulation (fx p)
  (if (get p :modulatable)
    (let ((mt (param-selected-mod-target fx p))
          (selected-slot (param-mod-selected-slot fx)))
      (if mt
        (if mt.source
          (set-device-param-at fx p (mod-target-source-idx mt) 0)
          (set-device-param-at fx p (mod-target-depth-idx mt) 0))
        (let ((empty (param-empty-mod-target fx p)))
          (if empty
            (do
              (set-device-param-at fx p (mod-target-source-idx empty) selected-slot)
              (set-device-param-at fx p (mod-target-depth-idx empty) 0))
            nil))))
    nil))

;; ── Wrappers ──

(def param-mod-bg (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    :param-mod-bg
    :transparent))

(def param-mod-border (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    :param-mod-border
    :transparent))

(def param-mod-wrapper (fx p key body)
  (if (plock-map-active?)
    (let ((spec (plock-map-target-spec fx p)))
      (if spec
        (plock-map-box key spec 0.08
          (lambda (event) (open-param-plock-menu event fx p))
          body)
        body))
  (if (param-macro-mapping-active?)
    (if (param-macro-bindable? fx p)
      (let ((mapped (if (rack-armed?)
              (rack-macro-mapping-for fx p) (param-macro-mapping-for fx p)))
          (owner (param-macro-owned? fx p)))
        (subtree :key (str key "-macro-map")
          (box :background-color (param-macro-bg fx p)
            :debug-name (if owner "macro-param-owned-wrapper" "macro-param-map-wrapper")
            :corner-radius 8
            :border-width (if mapped 2 1)
            :border-color (if mapped (rgba 0.32 1.0 0.55 1.0)
              (if owner (rgba 0.18 0.85 0.42 0.62) (rgba 0.18 0.85 0.42 0.75)))
            :macro-owned (if owner 1 0)
            :padding 0.08
            :capture-pointer true
            :on-click (lambda (info) (param-macro-map fx p))
            :on-right-click (lambda (event) (open-param-plock-menu event fx p))
            body)))
      body)
    (if (and (not (param-mods-open? fx)) (param-macro-owned? fx p))
      (subtree :key (str key "-macro-owned")
        (box :debug-name "macro-param-owned-wrapper"
          :background-color :transparent
          :corner-radius 8
          :border-width 0
          :macro-owned 1
          :plock-any (param-plock-any-binding fx p)
          :automated (param-automated-binding fx p)
          :capture-pointer true
          :on-click (lambda (info) false)
          :on-right-click (lambda (event) (open-param-plock-menu event fx p))
          body))
      (if (and (not fx) (explorer-map-active?))
        (explorer-param-map-box p key body)
        (if (process-map-active?)
        (if (process-param-bindable? fx p)
          (subtree :key (str key "-process-map")
            (box :background-color (process-param-map-bg fx p)
              :debug-name "process-param-map-wrapper"
              :corner-radius 8
              :border-width 1
              :padding 0.08
              :capture-pointer true
              :on-click (lambda (info) (process-bind-param-target fx p))
              :on-right-click (lambda (event) (open-param-plock-menu event fx p))
              body))
          body)
        ;; The print overlay (param-print-binding) outranks the mods-tab
        ;; box's colors: while the knob is being recorded onto passing steps
        ;; that is the only thing worth saying about it.
        (if (and (param-mods-open? fx) (get p :modulatable))
          (subtree :key key
            (box :background-color (param-mod-bg fx p)
              :border-color (param-mod-border fx p)
              :corner-radius 8
              :border-width 1
              :plock-any (param-plock-any-binding fx p)
              :automated (param-automated-binding fx p)
              :selected (param-print-binding fx p)
              :selected-background-color param-print-bg
              :selected-border-color :widget-plock-accent
              :padding 0.08
              :on-double-click (lambda (info) (param-toggle-modulation fx p))
              :on-right-click (lambda (event) (open-param-plock-menu event fx p))
              body))
          (param-plock-wrapper fx p body))))))))

;; A param control's neutral wrapper: a borderless box carrying the bound
;; p-lock dot and print overlay, so a param's first p-lock or a print latch
;; repaints it and re-renders nothing. It is also the right-click target;
;; the menu reads has-locks when the click lands, a no-op for a param with
;; nothing to clear.
(def param-plock-wrapper (fx p body)
  (box :debug-name "param-plock-any-wrapper"
    :background-color :transparent
    :corner-radius 8
    :border-width 1
    :border-color :transparent
    :plock-any (param-plock-any-binding fx p)
    :automated (param-automated-binding fx p)
    :selected (param-print-binding fx p)
    :selected-background-color param-print-bg
    :selected-border-color :widget-plock-accent
    :on-right-click (lambda (event) (open-param-plock-menu event fx p))
    body))

(def fx-param-numeric-value (p)
  (fx-param-numeric-value-for (param-owner-fx p) p))

;; The value as a number, read now (0 for none).
(def fx-param-numeric-value-for (fx p)
  (number-now (fx-param-value-for fx p)))

;; v read now (a binding reads its field, spec §8) as a number, 0 for nil.
(def number-now (v)
  (if (= v nil) 0 (+ v 0)))

(def fx-param-on? (p)
  (> (fx-param-numeric-value p) 0.5))

(def fx-param-on-for? (fx p)
  (> (fx-param-numeric-value-for fx p) 0.5))

(def param-knob-mod-target (fx p idx)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (nth (param-mod-targets fx p) idx)
    false))

(def param-knob-mod-slot-prop (fx p idx)
  (let ((mt (param-knob-mod-target fx p idx)))
    (if mt (mod-target-source-slot mt) false)))

(def param-knob-mod-depth-prop (fx p idx)
  (let ((mt (param-knob-mod-target fx p idx)))
    (if mt (mod-target-depth mt) false)))

;; Live modulation offset for a param (eseq-hpc): how far modulation currently
;; pushes it from its base, in the base's own units. The host samples the
;; modulator node at meter rate; knobs draw their live dot at that
;; displacement from the base they are already showing.
;;
;; An offset rather than the absolute effective value on purpose. The base moves
;; the instant a knob is dragged while the sampler only runs at meter rate, so
;; an absolute value trails the drag and flashes a dot beside a knob nothing is
;; modulating; an offset rides along with the base instead, and an unmodulated
;; param's offset is exactly 0. Read-only telemetry either way — nothing here
;; writes back into widget state, so dragging a modulated knob still edits the
;; base value. An unmodulated param's offset is 0, which draws no dot;
;; `false` for a control with no param (nothing to show).
(def param-mod-offset-for (fx p)
  (let ((prm (dv/param-of fx p)))
    (if prm #'prm.mod-offset false)))

;; The absolute effective value, for curve visualizers: one binding straight
;; into a widget prop (a computed `base + offset` would not follow the bound
;; value). The param's value when it is not modulated.
;; On the pads tab with a variant selected, an instrument param the variant
;; sets shows the variant's value (a custom panel's map or meter reads this).
(def param-effective-value-for (fx p)
  (let ((variant (let ((pad (if fx nil (pv/pads-authoring-pad))))
                   (if pad (pv/pad-variant-value-of pad (get p :name)) nil))))
    (if (not (= variant nil))
      variant
      (let ((prm (dv/param-of fx p)))
        (if prm #'prm.mod-value (get p :value))))))

;; The effective value as a 0-1 fraction where p is a fraction % param
;; (param.mod-ratio: its display value / 100), for visualizers drawn on the
;; stored scale; else as param-effective-value-for. A binding.
(def param-effective-ratio-for (fx p)
  (let ((prm (dv/param-of fx p)))
    (if prm #'prm.mod-ratio (get p :value))))

;; The multiplicative form of the same displacement, for destinations whose
;; modulation mode is exponential (the built-in Filter's cutoff, whose depth is
;; in octaves). `base + offset` only composes with a *moving* base when the mode
;; is additive: a +2-octave lane sampled at 1 kHz reads a 3 kHz offset, and a
;; knob dragged to 8 kHz before the next 50 ms tick would draw its dot at
;; 11 kHz instead of 32 kHz. The scale is `2^octaves` — exactly 1.0 for
;; additive destinations — and the knob prefers `base * scale` whenever it is
;; not 1.0. `false` for a control with no param.
(def param-mod-scale-for (fx p)
  (let ((prm (dv/param-of fx p)))
    (if prm #'prm.mod-scale false)))

;; Process effective value (eseq-p1kg). When an enabled step process writes
;; to this instrument param through a bound OUT port, the value the instrument
;; actually received (base, or the step's p-lock, plus the port value, clamped
;; to the range) in the param's display units. The knob draws it as a second
;; dot in the process accent; the number picker as a strip anchored at the
;; base. Read-only: the control keeps editing the base. `false` while not
;; mapped, so a stale write never draws on an unmapped control.
(def param-process-mapped-for? (fx p)
  (let ((prm (dv/param-of fx p)))
    (if prm prm.process-mapped false)))

(def param-process-value-for (fx p)
  (let ((prm (dv/param-of fx p)))
    (if (and prm prm.process-mapped) #'prm.process-value false)))

;; True when the last process write hit the range end and was clamped.
(def param-process-clamped-for (fx p)
  (let ((prm (dv/param-of fx p)))
    (if (and prm prm.process-mapped) #'prm.process-clamped 0)))

;; The one-argument forms resolve p through its owner (param-owner-fx).
(def param-mod-offset (p) (param-mod-offset-for (param-owner-fx p) p))
(def param-mod-scale (p) (param-mod-scale-for (param-owner-fx p) p))
(def param-effective-value (p) (param-effective-value-for (param-owner-fx p) p))
(def param-effective-ratio (p) (param-effective-ratio-for (param-owner-fx p) p))
(def param-process-value (p) (param-process-value-for (param-owner-fx p) p))
(def param-process-clamped (p) (param-process-clamped-for (param-owner-fx p) p))
(def param-process-mapped? (p) (param-process-mapped-for? (param-owner-fx p) p))


(def param-base-value-prop (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (param-base-value fx p)
    false))

(def param-base-min-prop (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (get p :min)
    false))

(def param-base-max-prop (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (get p :max)
    false))

(def param-selected-mod-slot-prop (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    (param-mod-selected-slot fx)
    false))

(def param-control-key-mode (fx p)
  (if (and (param-mods-open? fx) (get p :modulatable))
    "-mod-depth"
    "-base"))

(def instrument-param-knob-mod-slot-prop (p idx)
  (param-knob-mod-slot-prop false p idx))

(def instrument-param-knob-mod-depth-prop (p idx)
  (param-knob-mod-depth-prop false p idx))

(def instrument-param-base-value-prop (p)
  (param-base-value-prop false p))

(def instrument-param-base-min-prop (p)
  (param-base-min-prop false p))

(def instrument-param-base-max-prop (p)
  (param-base-max-prop false p))

(def instrument-selected-mod-slot-prop (p)
  (param-selected-mod-slot-prop false p))

(def instrument-param-control-key-mode (p)
  (param-control-key-mode false p))

(def instrument-param-control-min (p)
  (param-control-min false p))

(def instrument-param-control-max (p)
  (param-control-max false p))

(def instrument-set-param-control-value (p v)
  (param-set-control-value false p v))

(def instrument-param-mod-bg (p)
  (if (and instrument-view.mods-open (get p :modulatable))
    (rgba 0.18 0.48 0.95 0.24)
    :transparent))

;; The instrument panel's own wrapper look (fainter macro borders, an
;; unbordered mods box) over the same states as param-mod-wrapper.
(def instrument-param-mod-wrapper (p key body)
  (if (plock-map-active?)
    (let ((spec (plock-map-target-spec false p)))
      (if spec
        (plock-map-box key spec 0.08
          (lambda (event) (open-param-plock-menu event false p))
          body)
        body))
  (if (param-macro-mapping-active?)
    (if (param-macro-bindable? false p)
      (let ((mapped (if (rack-armed?)
                      (rack-macro-mapping-for false p) (param-macro-mapping-for false p)))
            (owner (param-macro-owned? false p)))
        (subtree :key (str key "-macro-map")
          (box :background-color (param-macro-bg false p)
               :debug-name (if owner "macro-param-owned-wrapper" "macro-param-map-wrapper")
               :corner-radius 8
               :border-width (if mapped 2 1)
               :border-color (if mapped (rgba 0.32 1.0 0.55 1.0)
                 (if owner (rgba 0.18 0.85 0.42 0.22) (rgba 0.18 0.85 0.42 0.55)))
               :macro-owned (if owner 1 0)
               :padding 0.08
               :capture-pointer true
               :on-click (lambda (info) (param-macro-map false p))
               :on-right-click (lambda (event) (open-param-plock-menu event false p))
            body)))
      body)
  (if (and (not instrument-view.mods-open) (param-macro-owned? false p))
    (subtree :key (str key "-macro-owned")
      (box :debug-name "macro-param-owned-wrapper"
           :background-color :transparent
           :corner-radius 8
           :border-width 0
           :macro-owned 1
           :plock-any (param-plock-any-binding false p)
           :automated (param-automated-binding false p)
           :capture-pointer true
           :on-click (lambda (info) false)
           :on-right-click (lambda (event) (open-param-plock-menu event false p))
        body))
  (if (explorer-map-active?)
    (explorer-param-map-box p key body)
  (if (process-map-active?)
    (if (process-param-bindable? false p)
      (subtree :key (str key "-process-map")
        (box :background-color (process-param-map-bg false p)
             :debug-name "process-param-map-wrapper"
             :corner-radius 8
             :border-width 1
             :padding 0.0
             :capture-pointer true
             :on-click (lambda (info) (process-bind-param-target false p))
             :on-right-click (lambda (event) (open-param-plock-menu event false p))
          body))
      body)
    ;; See param-mod-wrapper: the boxes bind their dot and print overlay.
    (if (and instrument-view.mods-open (get p :modulatable))
      (subtree :key key
        (box :background-color (instrument-param-mod-bg p)
             :corner-radius 8
             :border-width 1
             :plock-any (param-plock-any-binding false p)
             :automated (param-automated-binding false p)
             :selected (param-print-binding false p)
             :selected-background-color param-print-bg
             :selected-border-color :widget-plock-accent
             :padding 0.08
             :on-double-click (lambda (info) (param-toggle-modulation false p))
             :on-right-click (lambda (event) (open-param-plock-menu event false p))
          body))
      (param-plock-wrapper false p body))))))))
