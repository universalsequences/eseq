;; ui/transport.lisp — Transport bar UI (Logic Pro style)
;; Renders to *transport* buffer. Loaded by ui/main.lisp. Converted in S3b.
;;
;; NEVER `(import eseq.transport …)`. `import` EVALUATES its target and this
;; file is a live render root: the `(effect-buffer "*transport*" …)` at the
;; bottom registers a buffer at top level, so importing it would drag the
;; transport UI into every VM that loads the importer (the wave-2 lesson that
;; broke 60 tests). Callers reach the names below through the identity compat
;; aliases instead — which is also why `pattern-control-style`, used by the
;; converted `eseq.sequencer`, is aliased rather than requalified at its call
;; sites.
;;
;; Every other outbound reference evaluated at event time is left bare: a
;; Rust native (`host-command`), a function in ui/seq-panels.lisp (the panel
;; toggles and the two view switches), or a name owned by a UI ROOT module
;; reached through that root's own compat alias (`set-arrangement-cursor` →
;; eseq.arrangement, `sbrowser-*` → eseq.browser). All of those are reached
;; only from `on-click` lambdas — i.e. at event time, long after main.lisp has
;; loaded everything. A reference evaluated during the RENDER cannot rely on
;; that; see the eseq.seq-step-tabs import note below.
;;
;; Host state comes from eseq.kinds (docs/kind-bindings-spec.md): `transport`,
;; `master`, `engine`, `song`, the banks and their scenes. A field read by
;; value (`transport.sequence-rolling`) re-renders its subtree; a `#'` binding
;; (`#'transport.playing` on an icon, `#'engine.cpu-load` on the readout)
;; only repaints. The menus, the bank rename and the scene push are this
;; view's own state: `:key ()` singletons below.
;;
;; The three panel-visibility reads (`samples-sidebar-visible`,
;; `mixer-panel-visible`, `lower-panel-visible`) are qualified reads of
;; `defstates owned by `eseq.seq-core-state`, which main.lisp loads first.
(module eseq.transport)
;; Compile-time edge (spec §4): the shared defstate keyspace + compat
;; aliases must exist before this unit's readers compile.
(import eseq.seq-core-state)

;; This import is load-bearing rather than cosmetic. The two view
;; buttons at the right edge call `seq-arrangement-view?` at RENDER time, and
;; main.lisp loads ui/seq-step-tabs.lisp (its owner) at line 41 — sixteen lines
;; AFTER this file. The transport's effect body runs once at load, so that call
;; hits an empty slot; a headerless file survives that because the flat slot it
;; interned is later filled by the vanilla `def`, but a module's
;; `eseq.transport/seq-arrangement-view?` slot has nothing to heal onto at that
;; instant and the two subtrees stay permanently empty (they never re-run,
;; nothing invalidates them). `import` resolves the module to its file and
;; evaluates it if it has not been evaluated yet (spec §4), so the owner is
;; loaded before this body ever runs. Safe to import: eseq.seq-step-tabs is a
;; state/accessor hub with no `effect-buffer`, not one of the four UI roots.
(import eseq.seq-step-tabs :as tabs)
;; Same hazard for the three panel toggles in `titlebar-leading`: their
;; `:active` reads the `seq-*-toggle-on?` readers at render time. seq-panels
;; imports only seq-core-state and kinds and has no effect-buffer.
(import eseq.seq-panels)
;; Only for `titlebar-corner`, which picks what the titlebar band shows.
(import eseq.seq-layout)

;; Shared scene-bank view state (see that module's header). A state/accessor
;; hub with no effect-buffer, and ui/main.lisp reaches it through this import
;; before the transport body runs.
(import eseq.scene-banks :refer (scene-viewed-bank view-scene-bank! view-new-scene-bank!
                                 show-all-tracks toggle-show-all-tracks!))
(import eseq.view-kit :refer (open-menu! menu-of nothing listed? rgb-part palette-color-names))
(import eseq.kinds :refer (transport master engine song project scenes banks launch! roll-rate-options
                           delete-scene! launch-quantize-options record-quantize-options))
(import eseq.menus :as menus)
(import eseq.application-menus)
(import eseq.materials)

(export transport-stop
        seq-set-scene-launch-quantize
        seq-set-record-quantize
        seq-switch-pattern
        seq-switch-relative
        seq-clone-pattern
        seq-reorder-scene-drop
        scene-push
        scene-push-begin
        scene-push-drag
        scene-push-end
        pattern-control-style
        transport-body
        titlebar-body
        transport-leading
        transport-playback
        transport-led
        transport-clock-panel
        transport-meter-panel
        transport-scene-strip
        transport-trailing)

;; Identity compat aliases (spec §10 slice 3). Each covers a flat caller that
;; cannot see a qualified name; every one is a function or a singleton
;; instance, both immune to hazard (m):
;;   transport-stop, seq-set-scene-launch-quantize, seq-set-record-quantize,
;;   seq-switch-pattern, seq-reorder-scene-drop, scene-push-begin,
;;   scene-push-drag — evaluated by name from Rust tests in
;;   src/ui/state_values/tests.rs.
;;   scene-push — the push gesture's view singleton, which
;;   ui/capture-fixtures/scene-push-transport.lisp and state_values/tests.rs
;;   write through a local (`(let ((p eseq.transport/scene-push)) (set!
;;   p.target 1))`: a qualified name takes no dotted field).
;;   pattern-control-style — a write-once style `def` read bare by
;;   ui/sequencer.lisp (eseq.sequencer), which may not import a UI root, so
;;   the alias is the supported edge.

;; ── Shared container backgrounds ──
;; `defwidget` names live in their own flat keyspace (hazard e) and are left
;; unrenamed: `transport-btn-bg`, `pattern-pill-bg`, `pattern-pill-btn-bg`,
;; `queued-scene-pill-bg`, `transport-scene-strip-bg` and `save-icon` are named
;; as `:background` strings from other lisp files, capture fixtures and Rust.
;; The `:shader`/`:material` bodies expand OUTSIDE this module (hazard g/h), so
;; every `sdf/*`, `material`, `shadow`, `lighting` reference in them stays FLAT.



(defwidget transport-btn-bg
  :width 1 :height 1
  :paint-margin 0.3
  :state (active)
  :shader
  (sdf/layer
    (sdf/fill (sdf/rounded-rect width height 0.4)
      (material :color (if active :mixer-strip-selected-bg :mixer-strip-bg)
        :shadow (shadow :color (rgba 0 0 0 0.4) :blur 0.08 :offset (vec2 0 0.03))))))

;; Scene-strip variant: the targeted pill grows a rounded lobe out of the
;; shared container as interpolation increases. At zero the lobe is contained
;; entirely by the base, so the idle silhouette is identical to transport-btn-bg.
(defwidget transport-scene-strip-bg
  :width 1 :height 1
  :paint-margin 1.3
  :state (push push-target scene-count)
  :shader
  (let ((amount (clamp push 0.0 1.0))
        (count (max scene-count 1.0))
        ;; Layout geometry in cells: 0.2 outer padding, 2.5-wide scene pills,
        ;; and 0.1 gaps. The trailing spacer (0.2), +/- controls (2.5 each),
        ;; bank selector group (4.2 + 0.12 + 0.45), their 3 gaps, and both
        ;; paddings account for 10.67 cells.
        (total-cells (+ (* count 2.6) 10.67))
        (target-center (+ 0.2 1.25 (* (clamp push-target 0.0 (- count 1.0)) 2.6)))
        (target-x (* aspect (- (* 2.0 (/ target-center total-cells)) 1.0)))
        (base (sdf/rounded-rect width height 0.7))
        (growth (sdf/translate target-x 0.0
          (sdf/rounded-rect
            (mix 0.42 0.82 amount)
            (mix 0.48 1.10 amount)
            (mix 0.32 0.82 amount))))
        (shape (if (< push-target 0.0)
          base
          (sdf/smooth-union (+ 0.001 (* 1.242 amount)) base growth))))
    (sdf/layer
      (sdf/fill shape
        (material :color :mixer-strip-bg
          :shadow (shadow :color (rgba 0 0 0 0.4) :blur 0.08 :offset (vec2 0 0.03)))))))

(defwidget transport-led-bg
  :width 1 :height 1
  :paint-margin 0.3
  :shader
  (sdf/layer
    (sdf/fill (sdf/rounded-rect width height 0.7)
      (material
        :color :mixer-strip-bg))))

(defwidget transport-master-meter
  :width 10.5 :height 0.34
  :paint-margin 0.012
  :state (level)
  :shader
  (let ((lvl (min 1.0 (max 0.0 level)))
      (track (sdf/rounded-rect width height height))
      (green-end (min lvl 0.60))
      (yellow-end (min lvl 0.85))
      (red-end lvl))
    (sdf/layer
      (sdf/fill track
        (material :color (rgba 0.06 0.07 0.08 0.2)))
      (if (> green-end 0.005)
        (sdf/fill
          (let ((__start 0.0)
              (__end green-end)
              (__half_w (* 0.5 aspect (- __end __start)))
              (__half_h 0.32)
              (__radius (min 0.16 (min __half_h (max __half_w 0.001)))))
            (let ((x (+ (* 0.5 x) (* 0.5 aspect (- 1.0 (+ __start __end)))))
                (y (* 0.5 y)))
              (sdf/rounded-rect __half_w __half_h __radius)))
          (material :color (rgba 0.34 0.86 0.40 1)))
        (rgba 0 0 0 0))
      (if (> (- yellow-end 0.60) 0.005)
        (sdf/fill
          (let ((__start 0.60)
              (__end yellow-end)
              (__half_w (* 0.5 aspect (- __end __start)))
              (__half_h 0.32)
              (__radius (min 0.16 (min __half_h (max __half_w 0.001)))))
            (let ((x (+ (* 0.5 x) (* 0.5 aspect (- 1.0 (+ __start __end)))))
                (y (* 0.5 y)))
              (sdf/rounded-rect __half_w __half_h __radius)))
          (material :color (rgba 0.86 0.72 0.22 1)))
        (rgba 0 0 0 0))
      (if (> (- red-end 0.85) 0.005)
        (sdf/fill
          (let ((__start 0.85)
              (__end red-end)
              (__half_w (* 0.5 aspect (- __end __start)))
              (__half_h 0.32)
              (__radius (min 0.16 (min __half_h (max __half_w 0.001)))))
            (let ((x (+ (* 0.5 x) (* 0.5 aspect (- 1.0 (+ __start __end)))))
                (y (* 0.5 y)))
              (sdf/rounded-rect __half_w __half_h __radius)))
          (material :color (rgba 0.92 0.24 0.22 1)))
        (rgba 0 0 0 0))
      (sdf/fill
        track
        (material :color
          (rgba
            (+ 0.02 (* 0.03 (smoothstep 0.0 0.8 (- y))))
            (+ 0.02 (* 0.03 (smoothstep 0.0 0.8 (- y))))
            (+ 0.03 (* 0.05 (smoothstep 0.0 0.8 (- y))))
            0.18))))))

(defwidget transport-led-container
  :width 1 :height 1
  :shader
  (sdf/layer
    (sdf/fill 
      (sdf/rounded-rect (* 0.98 width) (* 0.98 height) 0.54)
      (material :color :transport-led-bg)
      )
    ))

(defwidget pattern-pill-bg
  :width 1 :height 1
  :state (active push push-target scene)
  :paint-margin 0.3
  :shader
  (let ((push-amount (if (= scene push-target) push 0.0)))
    (sdf/layer
      (sdf/fill (sdf/rounded-rect width height 0.74)
        (material
          :lighting (lighting :edge-min -0.115 :edge-max 1.2413
            :light (vec3 -0.51 -1.851 2.5) :shininess 91.0)
          :color
          (if (> active 0)
            (eseq.materials/color-cell :scene-active-base :scene-active-base)        
            (rgba 0 0 0 0)
            )
        ))
      (sdf/fill (sdf/rounded-rect (* 0.94 width) (* 0.94 height) 0.70)
        (material
          :lighting (lighting :edge-min -0.015 :edge-max 1.2413
            :light (vec3 -0.51 -1.851 1.5) :shininess 91.0)
          :color
          ;; The inner face of an active pill keeps the active tint: every
          ;; theme's `:scene-active-base` is opaque, while `:scene-hover-base`
          ;; is translucent grey in most themes and would bury the cue for
          ;; which scene is playing.
          (if (> active 0)
            (mix :scene-active-base (eseq.materials/color-cell :scene-active-base :scene-active-base) (smoothstep -0.1 0 d))
            (if hit/hover
              (let ((base :scene-hover-base)
                  (lit (+ 0.06 (* 0.03 diffuse)))
                  (shine (* 0.25 specular)))
                (+ base (rgba lit lit lit 1) (rgba shine shine shine 0)))
              (rgba 0 0 0 0)))))
      (if (> push-amount 0.001)
        (sdf/fill (sdf/rounded-rect width height 0.54)
          (material
            :lighting (lighting :edge-min -0.1015 :edge-max 0.9413
              :light (vec3 -0.31 -0.851 1.5) :shininess 51.0)
            :color
            (let ((amount (clamp push-amount 0.0 1.0))
                (lit (* amount (+ 0.04 (* 0.05 diffuse))))
                (shine (* amount 0.24 specular)))
              (* (+ :scene-push-base (rgba (+ lit shine) (+ lit shine) (+ lit shine) 0))
                (rgba 1 1 1 (* 0.88 amount))))))
        (rgba 0 0 0 0)))))

(defwidget queued-scene-pill-bg
  :width 1 :height 1
  :state (push push-target scene)
  :paint-margin 0.3
  :animates true
  :shader
  (let ((pulse (+ 0.5 (* 0.5 (cos (* itime 5.4)))))
        (push-amount (if (= scene push-target) push 0.0))
        (base (+ :scene-queued-base (* :scene-queued-pulse pulse))))
    (sdf/layer
      (sdf/fill (sdf/rounded-rect width height 0.54)
        (material
          :lighting (lighting :edge-min -0.1015 :edge-max 0.9413
            :light (vec3 -0.31 -0.851 1.5) :shininess 51.0)
          :color
          (let ((lit (+ 0.05 (* 0.04 diffuse)))
                (shine (* (+ 0.12 (* 0.16 pulse)) specular)))
            (+ base
              (rgba lit lit lit 1)
              (rgba shine shine shine 0)))))
      (if (> push-amount 0.001)
        (sdf/fill (sdf/rounded-rect width height 0.54)
          (material
            :lighting (lighting :edge-min -0.1015 :edge-max 0.9413
              :light (vec3 -0.31 -0.851 1.5) :shininess 51.0)
            :color
            (let ((amount (clamp push-amount 0.0 1.0))
                  (lit (* amount (+ 0.04 (* 0.05 diffuse))))
                  (shine (* amount 0.20 specular)))
              (* (+ :scene-push-base (rgba (+ lit shine) (+ lit shine) (+ lit shine) 0))
                (rgba 1 1 1 (* 0.72 amount))))))
        (rgba 0 0 0 0)))))


(defwidget scene-bank-playing-indicator
  :width 0.45 :height 0.45
  :paint-margin 0.15
  :animates true
  :shader
  (let ((pulse (+ 0.58 (* 0.42 (cos (* itime 4.8))))))
    (sdf/fill (sdf/circle (* 0.34 (+ 0.82 (* 0.18 pulse))))
      (material :color (* :scene-bank-indicator (rgba 1 1 1 pulse))))))

(defwidget pattern-pill-btn-bg
 :width 1 :height 1
  :state (active)
  :paint-margin 0.3
  :shader
  (sdf/layer
    (sdf/fill (sdf/rounded-rect width height height)
      (material
        :lighting (lighting :edge-min -0.1015 :edge-max 0.9413
          :light (vec3 -0.31 -0.851 0.5) :shininess 51.0)
        :color
        (if (> active 0)
          (let ((base :scene-action-base)
                (lit (+ 0.06 (* 0.03 diffuse)))
                (shine (* 0.25 specular)))
            (+ base (rgba lit lit lit 1) (rgba shine shine shine 0)))
          (if hit/hover
            (let ((base :scene-hover-base)
                  (lit (+ 0.06 (* 0.03 diffuse)))
                  (shine (* 0.25 specular)))
              (+ base (rgba lit lit lit 1) (rgba shine shine shine 0)))
            (rgba 0 0 0 0)))))))

(defwidget add-track-icon
  :width 2.5 :height 2.5
  :paint-margin 0.5
  :state (active)
  :shader
  (let ((fg-col (if (= active 1) :icon-active-fg :icon-fg)))
    (sdf/layer
        (rgba 0 0 0 0)
      (sdf/fill (sdf/rounded-rect 0.12 0.72 0.05)
        (material :color fg-col))
      (sdf/fill (sdf/rounded-rect 0.72 0.12 0.05)
        (material :color fg-col)))))

(defwidget save-icon
  :width 2.8 :height 1.4
  :paint-margin 0.5
  :state (active)
  :shader
  (let ((fg-col :save-icon-fg)
      (bg-col (if (= active 1)
          :mixer-strip-selected-bg
          :mixer-strip-bg
          )))
    (sdf/layer
      (sdf/fill
        (sdf/rounded-rect width height 0.4)
        (material :color bg-col))
      
      (sdf/fill
        (sdf/translate 0.0 -0.60
          (sdf/rounded-rect 0.42 0.32 0.12))
        (material :color fg-col))
      (sdf/fill
        (sdf/translate 0.22 -0.60
          (sdf/rounded-rect 0.14 0.26 0.1))
        (material :color bg-col))
      (sdf/fill
        (sdf/translate 0.0 0.38
          (sdf/rounded-rect 0.48 0.33 0.12))
        (material :color fg-col)))))

(defwidget samples-sidebar-icon
  :width 3.5 :height 1.5
  :paint-margin 0.5
  :state (active)
  :shader
  ;; The macOS "sidebar.left" glyph: a rounded window outline split by a
  ;; divider, with three short rows in the left pane. `active`: 0 plain,
  ;; 1 on a lit chip (the transport row), 2 the left pane filled in
  ;; ("sidebar.left.fill": the titlebar's views-rail toggle while it shows).
  (let ((panel-col :fg)
        (filled (= active 2)))
    (sdf/layer
      (sdf/fill
        (sdf/rounded-rect (* 0.9 width) (* 0.9 height) (* 0.75 width))
        (material :color (if (= active 1) :gray :transparent)))
      (sdf/fill
        (- (abs (sdf/rounded-rect 0.56 0.42 0.14)) 0.045)
        (material :color panel-col))
      (sdf/fill
        (sdf/translate -0.17 0.0
          (sdf/rect 0.045 0.42))
        (material :color panel-col))
      (sdf/fill
        (sdf/translate -0.365 0.0
          (sdf/rounded-rect 0.16 0.38 0.1))
        (material :color (if filled panel-col :transparent)))
      (sdf/fill
        (sdf/translate -0.37 -0.2
          (sdf/rounded-rect 0.1 0.04 0.04))
        (material :color (if filled :transparent panel-col)))
      (sdf/fill
        (sdf/translate -0.37 -0.06
          (sdf/rounded-rect 0.1 0.04 0.04))
        (material :color (if filled :transparent panel-col)))
      (sdf/fill
        (sdf/translate -0.37 0.08
          (sdf/rounded-rect 0.1 0.04 0.04))
        (material :color (if filled :transparent panel-col))))))

(defwidget seq-panel-icon
  :width 3.5 :height 1.5
  :paint-margin 0.5
  :state (active bare)
  :shader
  ;; A 4x2 step-sequencer pad matrix: alternating lit and dim pads.
  ;; `bare` (the thin titlebar row): no chip; the glyph is bright while
  ;; the panel shows and dim while it is hidden.
  (let ((panel-col (if (> bare 0) (if (= active 1) :fg :dimmer) :fg))
        (soft-col (* panel-col (rgba 1 1 1 0.35))))
    (sdf/layer
      (sdf/fill
        (sdf/rounded-rect (* 0.9 width) (* 0.9 height) (* 0.75 width))
        (material :color (if (> bare 0) :transparent (if (= active 1) :gray :transparent))))
      (sdf/fill (sdf/translate -0.45 -0.18 (sdf/rounded-rect 0.11 0.11 0.04)) (material :color panel-col))
      (sdf/fill (sdf/translate -0.15 -0.18 (sdf/rounded-rect 0.11 0.11 0.04)) (material :color soft-col))
      (sdf/fill (sdf/translate  0.15 -0.18 (sdf/rounded-rect 0.11 0.11 0.04)) (material :color panel-col))
      (sdf/fill (sdf/translate  0.45 -0.18 (sdf/rounded-rect 0.11 0.11 0.04)) (material :color soft-col))
      (sdf/fill (sdf/translate -0.45  0.18 (sdf/rounded-rect 0.11 0.11 0.04)) (material :color soft-col))
      (sdf/fill (sdf/translate -0.15  0.18 (sdf/rounded-rect 0.11 0.11 0.04)) (material :color panel-col))
      (sdf/fill (sdf/translate  0.15  0.18 (sdf/rounded-rect 0.11 0.11 0.04)) (material :color soft-col))
      (sdf/fill (sdf/translate  0.45  0.18 (sdf/rounded-rect 0.11 0.11 0.04)) (material :color panel-col)))))

(defwidget mix-panel-icon
  :width 3.5 :height 1.5
  :paint-margin 0.5
  :state (active bare)
  :shader
  ;; Three vertical faders: thin tracks, caps at different heights.
  ;; `bare` (the thin titlebar row): no chip; the glyph is bright while
  ;; the panel shows and dim while it is hidden.
  (let ((panel-col (if (> bare 0) (if (= active 1) :fg :dimmer) :fg)))
    (sdf/layer
      (sdf/fill
        (sdf/rounded-rect (* 0.9 width) (* 0.9 height) (* 0.75 width))
        (material :color (if (> bare 0) :transparent (if (= active 1) :gray :transparent)))
        )
      (sdf/fill
        (sdf/translate -0.36 0.0 (sdf/rounded-rect 0.05 0.44 0.03))
        (material :color panel-col))
      (sdf/fill
        (sdf/translate 0.0 0.0 (sdf/rounded-rect 0.05 0.44 0.03))
        (material :color panel-col))
      (sdf/fill
        (sdf/translate 0.36 0.0 (sdf/rounded-rect 0.05 0.44 0.03))
        (material :color panel-col))
      (sdf/fill
        (sdf/translate -0.36 0.16 (sdf/rounded-rect 0.12 0.07 0.04))
        (material :color panel-col))
      (sdf/fill
        (sdf/translate 0.0 -0.2 (sdf/rounded-rect 0.12 0.07 0.04))
        (material :color panel-col))
      (sdf/fill
        (sdf/translate 0.36 0.04 (sdf/rounded-rect 0.12 0.07 0.04))
        (material :color panel-col)))))

(defwidget fx-panel-icon
  :width 3.5 :height 1.6
  :paint-margin 0.5
  :state (active bare)
  :shader
  ;; Two knobs: outlined dials with pointers at different settings.
  ;; `bare` (the thin titlebar row): no chip; the glyph is bright while
  ;; the panel shows and dim while it is hidden.
  (let ((panel-col (if (> bare 0) (if (= active 1) :fg :dimmer) :fg)))
    (sdf/layer
      
      (sdf/fill
        (sdf/rounded-rect (* 0.9 width) (* 0.9 height) (* 0.75 width))
        (material :color (if (> bare 0) :transparent (if (= active 1) :gray :transparent)))
        )
      
      (sdf/fill
        (sdf/translate -0.3 0.02
          (- (abs (sdf/circle 0.25)) 0.055))
        (material :color panel-col))
      (sdf/fill
        (sdf/translate -0.3 0.02
          (- (sdf/line 0.0 0.0 -0.13 -0.14) 0.055))
        (material :color panel-col))
      (sdf/fill
        (sdf/translate 0.3 0.02
          (- (abs (sdf/circle 0.25)) 0.055))
        (material :color panel-col))
      (sdf/fill
        (sdf/translate 0.3 0.02
          (- (sdf/line 0.0 0.0 0.16 -0.1) 0.055))
        (material :color panel-col)))))

(defwidget session-view-icon
  :width 3.8 :height 1.6
  :paint-margin 0.5
  :state (active)
  :shader
  (let ((fg-col :fg)
      (muted-col :gray)
      (bg-col :transparent)
      (line-col (if (= active 1) fg-col muted-col)))
    (sdf/layer
     
      (sdf/fill
        (sdf/rounded-rect width height 0.4)
        (material :color bg-col))
      (sdf/fill
        (sdf/translate -0.34 0.22
          (sdf/rounded-rect 0.09 0.22 0.09))
        (material :color line-col))
      (sdf/fill
        (sdf/translate 0.0 0.08
          (sdf/rounded-rect 0.09 0.36 0.09))
        (material :color line-col))
      (sdf/fill
        (sdf/translate 0.34 -0.08
          (sdf/rounded-rect 0.09 0.52 0.09))
        (material :color line-col)))))

(defwidget arrangement-view-icon
  :width 3.8 :height 1.6
  :paint-margin 0.5
  :state (active)
  :shader
  (let ((fg-col :fg)
      (muted-col :gray)
      (bg-col :transparent)
      (line-col (if (= active 1) fg-col muted-col)))
    (sdf/layer
    
      (sdf/fill
        (sdf/rounded-rect width height 0.4)
        (material :color bg-col))
      (sdf/fill
        (sdf/translate -0.20 -0.32
          (sdf/rounded-rect 0.34 0.08 0.08))
        (material :color line-col))
      (sdf/fill
        (sdf/translate -0.08 0.0
          (sdf/rounded-rect 0.46 0.08 0.08))
        (material :color line-col))
      (sdf/fill
        (sdf/translate 0.04 0.32
          (sdf/rounded-rect 0.58 0.08 0.08))
        (material :color line-col)))))

(defwidget transport-tool-chip-bg
  :width 1 :height 1
  :state (active)
  :paint-margin 0.3
  :shader
  (sdf/layer
    (sdf/fill (sdf/rounded-rect width height height)
      (material
        :color (if (= active 1)
                 (rgba 0.00 0.35 0.82 1.0)
                 (rgba 0.18 0.18 0.20 1.0))
        :shadow (shadow :color (rgba 0 0 0 0.42) :blur 0.06 :offset (vec2 0 0.02))))))

;; ── Button widgets — icons scaled 2x ──

(defwidget stop-icon
  :width 2.5 :height 1.8
  :paint-margin 0.5
  :shader
  (sdf/layer
    (sdf/fill (sdf/rounded-rect 0.44 0.44 0.05)
      (material :color :icon-fg))))

;; Stop returns the arrangement insertion/start marker to the beginning even
;; when playback is already stopped. The cursor mirror makes the next Play
;; start at beat zero; -1 leaves no track-specific cursor line behind.
(def transport-stop ()
  (when transport.playing (set! transport.playing false))
  (eseq.arrangement/set-cursor 0 -1))

(defwidget play-icon
  :width 2.5 :height 1.8
  :paint-margin 0.5
  :state (active)
  :shader
  (let ((fg-col (if (= active 1) :icon-active-fg :icon-fg)))
    (sdf/layer
      (if (= active 1)
        (sdf/fill (sdf/rounded-rect (* 0.65 height) (* 0.65 height) 0.5)
          (material
            :lighting (lighting :edge-min -0.1015 :edge-max 0.9413
              :light (vec3 -0.31 -0.851 1.3) :shininess 51.0)
            :color
            (let ((base :play-active-base)
                  (lit (+ 0.025 (* 0.05 diffuse)))
                  (shine (* 0.18 specular)))
              (+ base (rgba lit lit lit 1) (rgba shine shine shine 0)))))
        (rgba 0 0 0 0))
      (sdf/fill
        (let ((p1x -0.35) (p1y -0.5) (p2x -0.35) (p2y 0.5) (p3x 0.55) (p3y 0.0))
          (let ((d1 (- (* (- p2x p1x) (- y p1y)) (* (- p2y p1y) (- x p1x))))
                (d2 (- (* (- p3x p2x) (- y p2y)) (* (- p3y p2y) (- x p2x))))
                (d3 (- (* (- p1x p3x) (- y p3y)) (* (- p1y p3y) (- x p3x)))))
            (max (max d1 d2) d3)))
        (material :color fg-col)))))

;; Back to Arrangement: a theme-accent tile with a play triangle
;; and three arrangement lanes beside it. Lights the moment a manual launch
;; overrides the arrangement; fully transparent while nothing is latched.
(defwidget back-to-arrangement-icon
  :width 2.5 :height 1.8
  :paint-margin 0.5
  :state (active)
  :shader
  (if (= active 1)
    (sdf/layer
      
      (sdf/fill (sdf/rounded-rect (* 0.65 height) (* 0.65 height) 0.5)
        (material
          :lighting (lighting :edge-min -0.1015 :edge-max 0.9413
            :light (vec3 -0.31 -0.851 1.3) :shininess 51.0)
          :color
          (eseq.materials/color-cell :arrangement-return-base :black)
          ))      
      (sdf/fill (sdf/rounded-rect (* 0.62 height) (* 0.62 height) 0.47)
        (material
          :lighting (lighting :edge-min -0.1015 :edge-max 0.9413
            :light (vec3 -0.31 -0.851 1.3) :shininess 51.0)
          :color
          (+  (* 0.8 (eseq.materials/color-cell :arrangement-return-base :arrangement-return-base)) (rgba 0 0 0 0.2))
          ))
      (sdf/fill
        (let ((p1x -0.54) (p1y -0.3) (p2x -0.54) (p2y 0.3) (p3x -0.09) (p3y 0.0))
          (let ((d1 (- (* (- p2x p1x) (- y p1y)) (* (- p2y p1y) (- x p1x))))
              (d2 (- (* (- p3x p2x) (- y p2y)) (* (- p3y p2y) (- x p2x))))
              (d3 (- (* (- p1x p3x) (- y p3y)) (* (- p1y p3y) (- x p3x)))))
            (max (max d1 d2) d3)))
        (material :color :arrangement-return-fg))
      (sdf/fill (sdf/translate 0.33 -0.24 (sdf/rounded-rect 0.24 0.05 0.03))
        (material :color :arrangement-return-fg))
      (sdf/fill (sdf/translate 0.33 0.0 (sdf/rounded-rect 0.24 0.05 0.03))
        (material :color :arrangement-return-fg))
      (sdf/fill (sdf/translate 0.33 0.24 (sdf/rounded-rect 0.24 0.05 0.03))
        (material :color :arrangement-return-fg)))
    (rgba 0 0 0 0)))

(defwidget rec-icon
  :width 2.5 :height 1.9
  :paint-margin 0.5
  :state (active)
  :shader
  (let ((fg-col (if (= active 1) :icon-active-fg :record-idle-fg)))
    (sdf/layer
      (if (= active 1)
        (sdf/fill (sdf/rounded-rect (* 0.65 height) (* 0.65 height) 0.9)
          (material
            :lighting (lighting :edge-min -0.1015 :edge-max 0.9413
              :light (vec3 -0.31 -0.851 1.5) :shininess 51.0)
            :color
            (let ((base :record-active-base)
                  (lit (+ 0.06 (* 0.40 diffuse)))
                  (shine (* 0.25 specular)))
              (+ base (rgba lit 0 0 1) (rgba shine shine shine 0)))))
        (rgba 0 0 0 0))
      (sdf/fill (sdf/circle 0.4)
        (material :color fg-col)))))

;; The master recorder's light: a plain dot, red while the performance is
;; being written to a WAV file.
(defwidget master-rec-icon
  :width 1.2 :height 1.2
  :paint-margin 0.2
  :state (active)
  :shader
  (sdf/fill (sdf/circle 0.78)
    (material :color (if (= active 1) (rgba 0.93 0.18 0.16 1) :fg-muted))))

;; The dot as a button: click starts and stops the master WAV recording.
(def master-record-button (key)
  (subtree :key key
    (box :debug-name key :width 1.2 :v-align :center
      :on-click |x y r| (toggle! master.recording)
      (master-rec-icon :width 1.2 :height 1.2 :active #'master.recording))))

;; A label field the host has not published yet reads "": show its default.
(def label-or (text default) (if (= text "") default text))
(def launch-quantize () (label-or transport.launch-quantize "1/16"))

(def seq-set-scene-launch-quantize (value)
  (set! transport.launch-quantize value))

(def seq-set-record-quantize (value)
  (set! transport.record-quantize value))

;; The titlebar's one grid picker: launch and record quantization together.
;; Both start at 1/16; the rec button's right-click menu still sets record
;; quantization alone.
(def seq-set-transport-quantize (value)
  (seq-set-scene-launch-quantize value)
  (seq-set-record-quantize value))

(def seq-switch-pattern (idx)
  (host-command "switch-pattern" (dict :idx idx :quantize (launch-quantize))))

;; Resolve relative movement in the host when commands are drained. Several
;; button presses in one MIDI batch must advance from each other's targets.
(def seq-switch-relative (delta)
  (host-command "switch-pattern-relative" (dict :delta delta :quantize (launch-quantize))))

;; ── Menus ──
;; Each context menu is a `:key ()` singleton with `open`, `at` (where it
;; opens) and what it targets (eseq.view-kit's open-menu! and menu-of).

;; ── Scene banks ──
;; The viewed bank lives in eseq.scene-banks so the mixer clip grid
;; (scene-banks spec 10.1) shares it with this strip. A bank or scene a menu
;; or the rename holds can go stale (a project load, an undo, an edit from
;; elsewhere) while it is open: the actions check it is still listed before
;; sending its id.

(def scene-bank-labels () (map (lambda (b) b.label) (banks)))

(def bank-labelled (text) (first (filter (lambda (b) (= b.label text)) (banks))))

;; A bank's size, and the index its first scene has (or would have: banks
;; are consecutive spans of the scene list, and a bank can be empty).
(def bank-size (b) (len b.scenes))
(def bank-offset (b)
  (reduce |n x| (if (< x.index b.index) (+ n (bank-size x)) n) 0 (banks)))
(def bank-full? (b) (>= (bank-size b) 24))

(def select-scene-bank (text)
  (if (= text "New bank")
    (do
      ;; create-scene-bank appends; the view lands on it once the host lists it.
      (view-new-scene-bank!)
      (host-command "create-scene-bank" (dict)))
    (let ((b (bank-labelled text)))
      (when b (view-scene-bank! b)))))

;; The viewed bank's Rename / Delete menu, and its inline rename (`bank` is
;; the bank being renamed, nil when none is).
(def-kind bank-ops-menu
  :key ()
  :state ((open false)
          (at :point :default nil)))

(def-kind bank-rename
  :key ()
  :state ((bank bank :default nil)
          (draft "")))

(def open-scene-bank-ops-menu (event)
  (open-menu! bank-ops-menu event))

(def begin-scene-bank-rename ()
  (let ((b (scene-viewed-bank)))
    (set! bank-ops-menu.open false)
    (set! bank-rename.draft b.name)
    (set! bank-rename.bank b)))

;; Stored names are trimmed host-side, so compare against the trimmed draft;
;; a no-op commit would otherwise surface a host error status.
(def scene-bank-rename-changed? ()
  (let ((b bank-rename.bank))
    (and b (listed? b (banks)) (not (= (string-trim bank-rename.draft) b.name)))))

(def finish-scene-bank-rename (commit)
  (let ((b bank-rename.bank))
    (when b
      (when (and commit (scene-bank-rename-changed?))
        (host-command "rename-scene-bank" (dict :bank-id b.bid :name bank-rename.draft)))
      (set! bank-rename.bank nil)
      (set! bank-rename.draft ""))))

;; Deleting a bank moves its scenes into its neighbor (the next bank for the
;; first one, else the previous), which must have room for them.
(def scene-bank-neighbor (b)
  (let ((all (banks)))
    (if (<= (len all) 1)
      nil
      (nth all (if (= b.index 0) 1 (- b.index 1))))))

(def scene-viewed-bank-deletable? ()
  (let ((b (scene-viewed-bank)))
    (let ((target (if b (scene-bank-neighbor b) nil)))
      (and target (<= (+ (bank-size b) (bank-size target)) 24)))))

(def delete-viewed-scene-bank ()
  (when (scene-viewed-bank-deletable?)
    (let ((b (scene-viewed-bank)))
      (set! bank-ops-menu.open false)
      (view-scene-bank! (scene-bank-neighbor b))
      (host-command "delete-scene-bank" (dict :bank-id b.bid)))))

(def scene-bank-ops-context-menu ()
  (menu-of bank-ops-menu
    (menu-item "Rename bank"
      :key "scene-bank-rename-action"
      :on-select (lambda (event) (begin-scene-bank-rename)))
    (menu-item "Delete bank"
      :key "scene-bank-delete-action"
      :disabled (not (scene-viewed-bank-deletable?))
      :on-select (lambda (event) (delete-viewed-scene-bank)))
    ;; Bank-scoped display (docs/rig-spec.md §9).
    (menu-item "Show all tracks"
      :key "scene-bank-show-all-tracks"
      :checked show-all-tracks
      :on-select (lambda (event)
        (set! bank-ops-menu.open false)
        (toggle-show-all-tracks!)))))

(def scene-bank-selector (b)
  (box :key "scene-bank-selector"
    :width 4.2 :height 0.8
    :on-right-click (lambda (event) (open-scene-bank-ops-menu event))
    (if bank-rename.bank
      (text-input :key "scene-bank-rename-input"
        :width 4.2 :height 0.8 :font-size 8
        :value bank-rename.draft
        :auto-focus true
        :select-all-on-focus true
        :on-change (lambda (name) (set! bank-rename.draft name))
        :on-submit (lambda () (finish-scene-bank-rename true))
        :on-cancel (lambda () (finish-scene-bank-rename false))
        :on-blur (lambda () (finish-scene-bank-rename true)))
      (dropdown :key "scene-bank-dropdown"
        :value b.label
        :options (append (scene-bank-labels) (list "New bank"))
        :on-change   select-scene-bank
        :bg-color :transport-led-bg
        :border-color :transparent
        :badge-color :transport-led-bg
        :chevron-color :clock-fg
        :text-color :clock-fg
        :width 5.0 :height 0.5 :font-size 10))))

;; A new scene at the end of the viewed bank.
(def seq-clone-pattern ()
  (let ((b (scene-viewed-bank)))
    (host-command "clone-pattern"
      (dict :bank-id b.bid :insert-position (+ (bank-offset b) (bank-size b))))))

;; A scene's "Move to bank" menu.
(def-kind scene-bank-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (scene scene :default nil)))

(def open-scene-bank-menu (event s)
  (set! scene-bank-menu.scene s)
  (open-menu! scene-bank-menu event))

(def scene-bank-is-source? (b)
  (let ((s scene-bank-menu.scene))
    (and s (= s.bank b))))

(def move-scene-to-scene-bank (b)
  (let ((s scene-bank-menu.scene))
    (unless (or (scene-bank-is-source? b) (bank-full? b))
      (set! scene-bank-menu.open false)
      (when (and (listed? s (scenes)) (listed? b (banks)))
        (host-command "move-scene-to-scene-bank" (dict :scene s.index :bank-id b.bid))))))

(def set-menu-scene-color (i)
  (let ((s scene-bank-menu.scene))
    (set! scene-bank-menu.open false)
    (when (listed? s (scenes))
      (host-command "set-scene-color" (dict :scene s.index :color i)))))

;; Deleting a scene closes the gap: the later scenes move down one.
(def delete-menu-scene ()
  (let ((s scene-bank-menu.scene))
    (set! scene-bank-menu.open false)
    (when (and (> (len project.scenes) 1) (listed? s (scenes)))
      (delete-scene! s))))

(def scene-color-menu-item ()
  (let ((s scene-bank-menu.scene)
        (palette (seq-track-palette)))
    (apply menu-item "Color"
      :key "scene-color-menu" :icon :swatch
      (each (range 0 (len palette)) |i|
        (menu-item (nth palette-color-names i)
          :key (str "scene-color-" i)
          :icon :swatch :icon-color (nth palette i)
          :checked (if s (= s.color i) false)
          :on-select (lambda (event) (set-menu-scene-color i)))))))

(def scene-bank-context-menu ()
  (apply menu-of scene-bank-menu
    (append
      (list (scene-color-menu-item))
      ;; Every bank but the scene's own (so none at all with one bank); a
      ;; full one is dimmed.
      (each (filter (lambda (b) (not (scene-bank-is-source? b))) (banks)) |b|
        (menu-item (str "Move to bank " b.label)
          :key (str "scene-bank-move-" b.bid)
          :disabled (bank-full? b)
          :on-select (lambda (event) (move-scene-to-scene-bank b))))
      (list
        (menu-separator)
        (menu-item "Delete scene"
          :key "scene-delete-action"
          :disabled (<= (len project.scenes) 1)
          :on-select (lambda (event) (delete-menu-scene)))))))

(def seq-reorder-scene-drop (event)
  (let ((source event.payload.scene)
        (target event.target.scene))
    (unless (= source target)
      (host-command "reorder-scene" (dict :source source :target target)))))

;; Shift gesture state is UI-local and intentionally ephemeral. The modifier
;; is sampled only on pointer-down; releasing Shift while still holding the
;; mouse cannot turn the gesture into a reorder operation. `target` is the
;; pushed scene's index (-1: none).
(def-kind scene-push
  :key ()
  :state ((target -1)
          (value 1.0)
          (start-y 0.0)
          (from-source false)))

(def reset-scene-push! ()
  (set! scene-push.target -1)
  (set! scene-push.from-source false)
  (set! scene-push.value 1.0))

;; Pointer-down on scene s's pill: Shift pushes toward it, Command pushes
;; from it; a plain press launches it.
(def scene-push-begin (s event)
  (if (or event.shift event.cmd)
    (let ((value (if event.cmd 0.0 1.0)))
      (set! scene-push.target s.index)
      (set! scene-push.from-source (if event.cmd true false))
      (set! scene-push.value value)
      (set! scene-push.start-y event.y)
      (host-command "scene-push-begin" (dict :target-scene s.index :value value)))
    (launch! s)))

(def scene-push-drag (s event)
  (when (= scene-push.target s.index)
    (let ((value (if scene-push.from-source
          (clamp (* 0.14 (- event.y scene-push.start-y)) 0.0 1.0)
          (clamp (+ 1.0 (* 0.14 (- scene-push.start-y event.y))) 0.0 1.0))))
      (set! scene-push.value value)
      (host-command "scene-push-set-value" (dict :value value)))))

(def scene-push-end (s event)
  (when (= scene-push.target s.index)
    (host-command "scene-push-end" (dict))
    (reset-scene-push!)))

(def transport-icon-style
  (ui/style
    :pressed (dict
      :scale 1.08
      :transition (dict :scale 0.12 :ease :smoothstep))
    :hover (dict
      :brightness 1.10
      :transition (dict :brightness 0.12 :ease :smoothstep))))

(def pattern-control-style
  (ui/style
    :pressed (dict
      :scale 1.06
      :transition (dict :scale 0.10 :ease :smoothstep))
    :hover (dict
      :brightness 1.12
      :transition (dict :brightness 0.12 :ease :smoothstep))))

;; Saved per scene; defscene supplies persistence, targeted repaint, and undo.
(defscene scene-transpose 0)

;; The transpose picker's "apply to" menu: the value and bank it opened on.
(def-kind transpose-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (value 0)
          (bank bank :default nil)))

(def open-transpose-menu (event)
  (set! transpose-menu.value scene-transpose)
  (set! transpose-menu.bank (scene-viewed-bank))
  (open-menu! transpose-menu event))

(def apply-transpose-menu (scope)
  (let ((b transpose-menu.bank))
    (set! transpose-menu.open false)
    (when (listed? b (banks))
      (host-command "apply-scene-transpose"
        (dict :scope scope :bank-id b.bid :value transpose-menu.value)))))

(def transpose-context-menu ()
  (menu-of transpose-menu
    (menu-item "Apply to all scenes in this bank"
      :key "transpose-apply-bank"
      :on-select (lambda (event) (apply-transpose-menu "bank")))
    (menu-item "Apply to all scenes in all banks"
      :key "transpose-apply-all-banks"
      :on-select (lambda (event) (apply-transpose-menu "all-banks")))))

;; One command catalog feeds the native macOS menu and the toolbar fallback.
;; Native availability is published only after the application installs a menu;
;; headless captures and other platforms retain the toolbar menus. `open` is
;; the open menu's id ("" for none).
(def-kind app-menu
  :key ()
  :state ((open "")
          (at :point :default nil)))

(def open-file-menu (event)
  (open-application-menu "File" event))

(def open-application-menu (name event)
  (set! app-menu.at event.at)
  (set! app-menu.open name))

(def close-application-menu ()
  (set! app-menu.open ""))

;; Save follows the buffer in front: one whose mode saves itself (an expr
;; card's edit buffer commits its body) takes the chord; everything else
;; saves the project.
(def file-menu-save ()
  (if (current-buffer-saves-itself?)
    (save-buffer)
    (host-command "project-save-open" (dict :mode "save"))))

(def file-menu-save-as ()
  (host-command "project-save-open" (dict :mode "save-as")))

(def file-menu-open-project ()
  (do
    (if (not eseq.seq-core-state/samples-sidebar-visible)
      (eseq.seq-panels/seq-toggle-samples-sidebar)
      nil)
    (eseq.browser/open-project-browser)))

(def application-menu-names ()
  (map (lambda (menu) (get menu :id))
    (filter (lambda (menu) (not (get menu :native-only))) (menus/current-menus))))

(def application-menu (id)
  (let ((matches (filter (lambda (menu) (= (get menu :id) id)) (menus/current-menus))))
    (if (> (len matches) 0) (nth matches 0) nil)))

(def application-menu-items (id) (get (application-menu id) :items))
(def run-menu-action (name id) (menus/activate id))

(def application-menu-row (item)
  (if item
    (menu-item (get item :label) :key (get item :id)
      :disabled (not (get item :enabled))
      :checked (get item :checked)
      :shortcut (menus/shortcut-label (get item :shortcut))
      :on-select (lambda (event) (menus/activate (get item :id)))
      (if (get item :items) (map application-menu-row (get item :items)) (list)))
    (menu-separator)))
 
(def application-context-menu (name)
  (context-menu :is-open (= app-menu.open name)
    :anchor app-menu.at
    :on-close (lambda () (close-application-menu))
    (map application-menu-row (application-menu-items name))))

(def file-context-menu () (application-context-menu "File"))

(def application-menu-button (name)
  (box :height 1.4 :padding 0.35 :corner-radius 12
    :background-color (if (= app-menu.open name) :mixer-strip-selected-bg :mixer-strip-bg)
    :style transport-icon-style
    :on-click (lambda (event) (if (get (application-menu name) :enabled) (open-application-menu name event) nil))
    (v-stack :align :center :height :fill
      (label (get (application-menu name) :label) :font-size 11 :color :white :bg :transparent))))

;; ── Transport layout ──

;; The Take | Pattern toggle beside Record (unified-transport spec 5):
;; where armed tracks' notes record. Either way a recording captures the
;; launches made during it into the arrangement.
(def record-into-takes? () (= transport.record-target "take"))

(def toggle-record-target! ()
  (set! transport.record-target (if (record-into-takes?) "pattern" "take"))
  ;; The icon alone does not say what it means: name the choice.
  (toast (if (record-into-takes?)
           "Record into takes: armed tracks record new takes in the arrangement"
           "Record into patterns: armed tracks overdub the playing pattern")))

;; Pattern: a row of steps over a second (a loop of steps). Take: staggered
;; lane bars (clips on an arrangement timeline).
(defwidget record-target-icon
  :width 3.0 :height 2.0
  :paint-margin 0.5
  :state (take)
  :shader
  (if (= take 1)
    (sdf/layer
      (sdf/fill (sdf/translate -0.256 -0.32 (sdf/rounded-rect 0.416 0.112 0.064))
        (material :color :clock-fg))
      (sdf/fill (sdf/translate 0.224 0 (sdf/rounded-rect 0.48 0.112 0.064))
        (material :color :clock-fg))
      (sdf/fill (sdf/translate -0.096 0.32 (sdf/rounded-rect 0.32 0.112 0.064))
        (material :color :clock-fg)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.48 -0.176 (sdf/rounded-rect 0.112 0.112 0.04))
        (material :color :clock-fg))
      (sdf/fill (sdf/translate -0.16 -0.176 (sdf/rounded-rect 0.112 0.112 0.04))
        (material :color :clock-fg))
      (sdf/fill (sdf/translate 0.16 -0.176 (sdf/rounded-rect 0.112 0.112 0.04))
        (material :color :clock-fg))
      (sdf/fill (sdf/translate 0.48 -0.176 (sdf/rounded-rect 0.112 0.112 0.04))
        (material :color :clock-fg))
      (sdf/fill (sdf/translate -0.48 0.176 (sdf/rounded-rect 0.112 0.112 0.04))
        (material :color :transport-led-dim))
      (sdf/fill (sdf/translate -0.16 0.176 (sdf/rounded-rect 0.112 0.112 0.04))
        (material :color :clock-fg))
      (sdf/fill (sdf/translate 0.16 0.176 (sdf/rounded-rect 0.112 0.112 0.04))
        (material :color :transport-led-dim))
      (sdf/fill (sdf/translate 0.48 0.176 (sdf/rounded-rect 0.112 0.112 0.04))
        (material :color :clock-fg)))))

(def record-target-toggle (key width height)
  (subtree :key key
    (box :debug-name key :width width :height height
      :style transport-icon-style
      :v-align :center
      :on-click |x y r| (toggle-record-target!)
      (record-target-icon :width width :height height
        :take (if (record-into-takes?) 1 0)))))

;; A label on a pill: white while on (a value or a #' binding), else gray.
(def pill-label (text on &key (font 9))
  (label text :font-size font :color :transport-led-dim :active on 
    :active-color :clock-fg
    :height :fill
    :h-align :center
    :v-align :center
    :bg :transparent))

;; Widget-only buffer: take the shared sequencer keymap (was an implicit host default).
(set-buffer-mode-for "*transport*" "eseq.sequencer-keys/sequencer-keys")
;; The transport is assembled from overridable functions so a package can
;; re-flow it without retyping the controls. `transport-body` lays out
;; `transport-leading` (the in-window menus) at the left, the playback group
;; and the LED (`transport-led`: clock group over the wrapped scene launcher)
;; in the centre, and `transport-meter-panel` at the right. The window
;; titlebar (`titlebar-body`, below) keeps only the panel toggles and the
;; session/arrangement pair. The list-returning ones splice into their stack.
(def transport-leading ()
  (list
    ;; A plain box, not an SDF icon: SDF widgets call `:on-click` with bare
    ;; |x y r| args, while a box passes the event map the menu anchors on.
    (subtree :key "transport-application-menus"
      (if (native-menu-installed?)
        (nothing)
        (h-stack :gap 0.2 :align :center
          (map (lambda (name)
              (subtree :key (str "transport-" name "-menu-button")
                (application-menu-button name)))
            (application-menu-names)))))))

;; Transport buttons in a shared rounded-rect container, about three quarters
;; the LED's height.
(def transport-playback ()
  (box :key "transport-playback-controls" :background "liquid-glass" :corner-radius 72 :padding 0.0015 :height 1.9
    (h-stack :gap 0.2 :align :center
      (box :width 0.3)
      (subtree :key "transport-stop-button"
        (box :width 3.0
          :on-click |x y r| (transport-stop)
          (stop-icon :width 3.0 :height 2.0)))
      (box :width 3.0
        :on-click |x y r| (toggle! transport.playing)
        (play-icon :width 3.0 :height 2.0 :active #'transport.playing))
      (box :width 3.0
        :v-align :center
        :on-click |x y r| (toggle! transport.recording)
        
        (rec-icon :width 3.0 :height 2.0 :active #'transport.recording
          ))
      (record-target-toggle "transport-record-target" 3.0 2.0)
      (subtree :key "transport-master-record-button"
        (box :debug-name "transport-master-record-button"
          :width 4.6 :height 1.5
          :background "pattern-pill-bg"
          :active #'master.recording
          :style transport-icon-style
          :v-align :center
          :on-click |x y r| (toggle! master.recording)
          (pill-label "WAV" #'master.recording :font 11
            )
          )
        )
      ;; Back to Arrangement (unified-transport spec; Ableton semantics):
      ;; lights the moment a manual launch overrides the arrangement,
      ;; SURVIVES transport stop, and clicking hands the latched lanes
      ;; back to the arrangement. The box is ALWAYS laid out (the icon
      ;; binds the latch, so a flip only repaints); the icon is
      ;; transparent while nothing is latched, and the click guards at
      ;; event time.
      (subtree :key "transport-back-to-arrangement"
        (box :debug-name "transport-back-to-arrangement"
          :width 3.0 :height 2.0
          :style transport-icon-style
          :on-click |x y r| (when song.manual-latch (set! song.manual-latch false))
          (back-to-arrangement-icon :width 3.0 :height 2.0 :active #'song.manual-latch)))
      (box :width 0.5))))

;; Hidden-drag takeover guard (as in step-param-grid): ignore a single large
;; synthetic delta when the hidden cursor takes over.
(def transport-drag-jump 2.5)

;; Session loop length options: label and duration in beats (4/4: 1bar = 4 beats).
(def session-loop-length-options
  (list (dict :label "1/4"  :beats 1.0)
        (dict :label "1/2"  :beats 2.0)
        (dict :label "1bar" :beats 4.0)))

;; Ephemeral loop-button state: chosen session loop length (default 1bar),
;; Shift+click inline selector, and Shift+hold vertical scrub.
(def-kind session-loop
  :key ()
  :state ((length-index 2)
          (selector-open false)
          (dragging false)
          (dragged false)
          (start-index 2)
          (last-row 0.0)
          (raw-index 2.0)))

(def session-loop-option (idx)
  (nth session-loop-length-options
    (clamp (round idx) 0 (- (len session-loop-length-options) 1))))

(def session-loop-beats ()
  (get (session-loop-option session-loop.length-index) :beats))

(def session-loop-label ()
  (get (session-loop-option session-loop.length-index) :label))

(def set-session-loop-length! (idx)
  (let ((clamped (clamp (round idx) 0 (- (len session-loop-length-options) 1))))
    (unless (= clamped session-loop.length-index)
      (set! session-loop.length-index clamped)
      (host-command "song-update-session-loop-length"
        (dict :length-beats (get (session-loop-option clamped) :beats))))))

(def transport-loop-toggle! ()
  (host-command "song-toggle-loop" (dict :length-beats (session-loop-beats))))

(def loop-button-down (event)
  (if event.shift
    (do
      (set! session-loop.dragging true)
      (set! session-loop.dragged false)
      (set! session-loop.start-index session-loop.length-index)
      (set! session-loop.raw-index session-loop.length-index)
      (set! session-loop.last-row event.row)
      (grab-pointer true))
    (transport-loop-toggle!)))

(def loop-button-drag (event)
  (when session-loop.dragging
    (let ((travel (- session-loop.last-row event.row)))
      (set! session-loop.last-row event.row)
      (when (<= (abs travel) transport-drag-jump)
        (let ((raw (clamp (+ session-loop.raw-index (* travel 0.4))
                          0.0 (- (len session-loop-length-options) 1))))
          (set! session-loop.raw-index raw)
          (let ((idx (round raw)))
            (when (or (not (= idx session-loop.start-index))
                      (>= (abs (- raw session-loop.start-index)) 0.25))
              (set! session-loop.dragged true))
            (set-session-loop-length! idx)))))))

(def loop-button-up (event)
  (when session-loop.dragging
    (let ((was-dragged session-loop.dragged))
      (set! session-loop.dragging false)
      (set! session-loop.dragged false)
      (unless was-dragged
        (set! session-loop.selector-open true)))))

(def loop-length-pick! (idx)
  (set-session-loop-length! idx)
  (set! session-loop.selector-open false))

;; Ephemeral roll-button gesture state. `mode` is "roll" (Shift+hold momentary
;; sequence roll + drag rate, restoring `start-index` on release), "rate" (plain
;; drag on the rate readout, keeping the new rate), or "".
(def-kind roll-hold
  :key ()
  :state ((mode "")
          (last-row 0.0)
          (raw-index 4.0)
          (rate-index 4)
          (start-index 4)))

;; Where the roll rate sits in roll-rate-options (16ths when unknown).
(def roll-rate-index ()
  (let ((found (filter (lambda (i) (= (nth roll-rate-options i) transport.roll-rate))
                 (range (len roll-rate-options)))))
    (if (> (len found) 0) (first found) 4)))

(def roll-rate-at-index (idx)
  (nth roll-rate-options (clamp (round idx) 0 (- (len roll-rate-options) 1))))

(def roll-rate-beats (label)
  (cond
    ((= label "4")   1.0)
    ((= label "4T")  (/ 2.0 3.0))
    ((= label "8")   0.5)
    ((= label "8T")  (/ 1.0 3.0))
    ((= label "16")  0.25)
    ((= label "16T") (/ 1.0 6.0))
    ((= label "32")  0.125)
    ((= label "32T") (/ 1.0 12.0))
    (true            0.25)))

(def roll-displayed-rate ()
  (roll-rate-at-index
    (if (= roll-hold.mode "") (roll-rate-index) roll-hold.rate-index)))

(def roll-drag-begin! (mode event)
  (let ((idx (roll-rate-index)))
    (set! roll-hold.mode mode)
    (set! roll-hold.last-row event.row)
    (set! roll-hold.raw-index idx)
    (set! roll-hold.rate-index idx)
    (set! roll-hold.start-index idx)
    (grab-pointer true)
    (when (= mode "roll")
      (seq-sequence-roll "transport-roll-button" true))))

(def roll-button-down (event)
  (if event.shift
    (roll-drag-begin! "roll" event)
    (toggle! transport.roll-mode)))

(def roll-rate-down (event)
  (roll-drag-begin! (if event.shift "roll" "rate") event))

(def roll-button-drag (event)
  (when (not (= roll-hold.mode ""))
    (let ((travel (- roll-hold.last-row event.row)))
      (set! roll-hold.last-row event.row)
      (when (<= (abs travel) transport-drag-jump)
        (let ((raw (clamp (+ roll-hold.raw-index (* travel 0.45))
                          0.0 (- (len roll-rate-options) 1))))
          (set! roll-hold.raw-index raw)
          (let ((idx (round raw)))
            (unless (= idx roll-hold.rate-index)
              (set! roll-hold.rate-index idx)
              (set! transport.roll-rate (roll-rate-at-index idx)))))))))

(def roll-button-up (event)
  (let ((m roll-hold.mode)
        (restore roll-hold.start-index)
        (current roll-hold.rate-index))
    (when (not (= m ""))
      (set! roll-hold.mode "")
      (when (= m "roll")
        (seq-sequence-roll "transport-roll-button" false)
        (unless (= current restore)
          (set! roll-hold.rate-index restore)
          (set! transport.roll-rate (roll-rate-at-index restore)))))))

;; The clock group on the LED's left half, two rows like a hardware LCD:
;; clock, BPM and scene transpose on top; launch/record quantize, MET and
;; ROLL beneath.
(def transport-clock-panel ()
  (v-stack :key "transport-clock-panel" :gap 0.15 :align :start
    (subtree :key "transport-clock"
      (h-stack :width :fill :gap 0 :align :center
        (transport-clock
          ;; One transport (docs/unified-transport-spec.md 4/8): the
          ;; parked arrangement cursor while stopped, the live absolute
          ;; arrangement clock during playback/capture.
          :playhead #'transport.position
          :song-position-beats
          (if (= song.mode "stopped") #'song.cursor #'song.position)
          :use-song-position true
          :font-size 17 :width 11 :height 1.2
          :color :clock-fg
          :bg :transparent)
        (box :width 0.6)
        (number-picker :value transport.bpm :min 20 :max 300 :decimals 1
          :key "transport-bpm"
          :noui true
          :font-size 17
          :text-color :clock-fg
          :on-change (lambda (v) (set! transport.bpm (floor v)))
          :width 7.5 :height 1.2)
        (subtree :key "transport-scene-transpose"
          (number-picker :value scene-transpose
            :key "transport-scene-transpose-picker"
            :debug-name "transport-scene-transpose"
            :on-right-click open-transpose-menu
            :min -48 :max 48 :step 1 :decimals 0 :unit "st"
            :noui true :font-size 17 :text-color :clock-fg
            :on-change (lambda (v) (set! scene-transpose (round v)))
            :width 6 :height 1.2))))
    (h-stack :width :fill :gap 0.4 :align :center
      (subtree :key "transport-scene-launch-quantize"
        (dropdown
          :bg-color :transport-led-bg
          :text-color :clock-fg
          :badge-color :transport-led-bg
          :chevron-color :clock-fg
          :border-color :transparent
          :key "transport-scene-launch-quantize-dropdown"
          :debug-name "transport-scene-launch-quantize"
          :value (launch-quantize)
          :options launch-quantize-options
          :on-change seq-set-scene-launch-quantize
          :width 6 :height 1.0 :font-size 9))
      (subtree :key "transport-record-quantize"
        (dropdown
          :bg-color :transport-led-bg
          :text-color :clock-fg
          :key "transport-record-quantize-dropdown"
          :debug-name "transport-record-quantize"
          :badge-color :transport-led-bg
          :border-color :transparent
          :chevron-color :clock-fg
          :value (label-or transport.record-quantize "1/16")
          :options record-quantize-options
          :on-change seq-set-record-quantize
          :width 6 :height 1.0 :font-size 9))
      (box :width 0.4)
      (subtree :key "transport-metronome-toggle"
        (box :debug-name "transport-metronome-toggle"
          :width 3.4 :height 1.0
          :v-align :center
          :background "pattern-pill-bg"
          :on-click |x y r| (toggle! transport.metronome)
          (v-stack :align :center
            (pill-label "MET" #'transport.metronome))))
      ;; The arrangement's loop (Ableton's loop switch): playback wraps
      ;; inside the ruler's loop brace while on. In session mode (not playing a
      ;; song), enabling places a loop of the chosen length at the current
      ;; transport position; Shift+click/drag selects 1/4, 1/2 or 1bar.
      (subtree :key "transport-loop-toggle"
        (if session-loop.selector-open
          (box :key "transport-loop-selector" :debug-name "transport-loop-selector"
            :height 1.0 :v-align :center
            :on-right-click (lambda (event) (set! session-loop.selector-open false))
            (h-stack :gap 0.15 :align :center
              (each (range (len session-loop-length-options)) |i|
                (let ((opt (nth session-loop-length-options i))
                      (selected (= i session-loop.length-index)))
                  (box :key (str "transport-loop-len-" i)
                    :debug-name (str "transport-loop-length-" (get opt :label))
                    :width (if (= i 2) 3.1 2.4) :height 1.0 :corner-radius 5
                    :background-color (if selected :mixer-strip-selected-bg :mixer-strip-bg)
                    :on-click (lambda (event) (loop-length-pick! i))
                    (label (get opt :label) :font-size 9 :width :fill :height :fill
                      :h-align :center :v-align :center
                      :color (if selected :clock-fg :transport-led-dim)
                      :bg :transparent))))))
          (box :key "transport-loop-toggle-box" :debug-name "transport-loop-toggle"
            :width 3.6 :height 1.0
            :v-align :center
            :capture-pointer true
            :background "pattern-pill-bg"
            :active (if session-loop.dragging 1 #'song.loop)
            :on-mouse-down (lambda (event) (loop-button-down event))
            :on-drag (lambda (event) (loop-button-drag event))
            :on-mouse-up (lambda (event) (loop-button-up event))
            (v-stack :align :center
              (if session-loop.dragging
                (pill-label (session-loop-label) true)
                (pill-label "LOOP" #'song.loop))))))
      ;; Roll mode (docs/rolling-core-spec.md 8): toggle + live rate
      ;; display. Shift+hold starts a momentary sequence roll and drags rate.
      (subtree :key "transport-roll-toggle"
        (box :key "transport-roll-toggle-box" :debug-name "transport-roll-toggle"
          :width 5.5 :height 1.0
          :v-align :center
          :capture-pointer true
          :background-color (if transport.sequence-rolling
            '(rgba 0.72 0.10 0.12 1)
            "pattern-pill-bg")
          :on-mouse-down (lambda (event) (roll-button-down event))
          :on-drag (lambda (event) (roll-button-drag event))
          :on-mouse-up (lambda (event) (roll-button-up event))
          (h-stack :align :baseline :gap 0.3
            (box :width 0.2)
            (pill-label "ROLL" (if transport.sequence-rolling true #'transport.roll-mode))
            (label (if (or transport.roll-mode transport.sequence-rolling) (roll-displayed-rate) "")
              :font-size 9
              :color '(rgba 0.63 0.88 0.41 1)
              :bg :transparent)))))))

;; The LED: one dark panel, two rows tall, holding the clock group on its
;; left half and the scene launcher, wrapped onto two rows, on its right.
(def transport-led ()
  (box :key "transport-led" 
    ;:background-color :transport-led-bg 
    :background "transport-led-container"
    ;:corner-radius 94 
    :height 2.8
    (h-stack :align :center :gap 0.8
      (box :width 0.4)
      (transport-clock-panel)
      (box :width 0.08 :height 2.2 :background-color :mixer-strip-selected-bg)
      (transport-scene-strip)
      (box :width 0.4))))

;; The master meters, CPU and output latency on their own LED panel, hugging
;; the right end of the *transport* row.
(def transport-meter-panel ()
  (box :key "transport-meter-panel" :background "liquid-glass" :corner-radius 64 :height 1.9
    :width 27
    (transport-meter-readouts)))

;; The meters, CPU and latency with no panel behind them (the titlebar's
;; transport shows them bare).
(def transport-meter-readouts ()
    (h-stack :align :center :gap 0.3
      (box :width 0.8)
      (master-record-button "transport-master-record-dot")
      (v-stack :gap 0.08 :padding 0.05
        (label "L"
          :font-size 5 :width 0.9
          :v-align :center
          :color '(rgba 0.63 0.88 0.41 1)
          :bg :transparent)
        
        (label "R"
          :font-size 5 :width 0.9
          :v-align :center
          :color '(rgba 0.63 0.88 0.41 1)
          :bg :transparent)          )
      
      
      (v-stack :gap 0.08 :padding 0.05
        (h-stack :gap 0.25
          
          (v-stack
            (box :height 0.0)
            (subtree :key "master-meter-l"
              (transport-master-meter :level #'master.peak-l))))
        (h-stack :gap 0.25 :align :center
          
          (v-stack (box :height 0.1)
            (subtree :key "master-meter-r"
              (transport-master-meter :level #'master.peak-r)))))
      (subtree :key "transport-cpu"
        (h-stack :gap 0 :align :center :padding 0.4
          (box :height 2.7
            (label "cpu"
              :v-align :center
              :font-size 12 :width 3.0
              :color :gray :active #'engine.overloaded :active-color :red
              :bg :transparent))
          (number-label :key "transport-cpu-value"
            :value #'engine.cpu-load
            :decimals 0 :min-integer-digits 2 :suffix "%"
            :font-size 12 :width 2.0 :height 1
            :color :gray :active #'engine.overloaded :active-color :red
            :bg :transparent)))
      (box :width 0.8)
      ;; The latency planner aligns every route to this delay. A latent FX
      ;; therefore delays the whole project, not only the track holding it.
      (subtree :key "transport-output-latency"
        (h-stack :gap 0 :align :baseline :padding 0.5
          (number-label :key "transport-output-latency-value"
            :value #'engine.latency-ms
            :decimals 1 :min-integer-digits 2 :suffix "ms"
            :font-size 12 :width 3.5 :height 1
            :color :gray
            :bg :transparent)))))

;; One scene's pill: lit while it plays (bindings: launches only repaint),
;; pulsing while queued. Its index addresses the host's commands.
(def scene-pill (s)
  (let ((scene s.index))
    (box :key (str "transport-scene-pill-" scene)
      :width 2.5 :height 1.1
      ;; queued-scene-pill-bg has no `active` state, so it takes no binding.
      :background (if s.queued "queued-scene-pill-bg" "pattern-pill-bg")
      :active (if s.queued (if s.active 1 0) #'s.active)
      :push #'scene-push.value
      :push-target scene-push.target
      :scene scene
      :style pattern-control-style
      :capture-pointer true
      :drag-type "transport-scene"
      :drag-modifier :none
      :drag-payload (dict :scene scene)
      :drop-types (list "transport-scene")
      :drop-meta (dict :scene scene)
      :drop-hover-border-color :mixer-strip-selected-border
      :on-drop seq-reorder-scene-drop
      :on-right-click (lambda (event) (open-scene-bank-menu event s))
      :on-mouse-down (lambda (event) (scene-push-begin s event))
      :on-drag (lambda (event) (scene-push-drag s event))
      :on-mouse-up (lambda (event) (scene-push-end s event))
      (v-stack :align :center
        (label (fmt " {} " s.number)
          :font-size 11
          :v-align :baseline
          :color (if s.queued :scene-active-fg :transport-led-dim)
          :active #'s.active :active-color :scene-active-fg
          :bg :transparent)))))

;; A "+" / "-" button of the strip; `enabled` lights it and lets it click.
(def scene-strip-button (key text enabled action)
  (box :key key :background "liquid-glass"
    :width 2.5 :height 1.1 :active true
    :style (if enabled pattern-control-style nil)
    :on-click |x y r| (action)
    (v-stack :align :center
      (label text
        :font-size 12
        :v-align :baseline
        :color (if enabled :white :dark-gray)
        :bg :transparent))))

;; The playing scene is in another bank than b.
(def scene-playing-in-other-bank? (b) (not b.playing))

(def scene-strip (b) (scene-strip-cols b 12))

;; The scene row's pills `cols` to a row, as many rows as the bank needs (24
;; scenes at most). The transport row keeps two even while the second is
;; empty; the rail starts at one.
(def scene-rows (b cols)
  (let ((offset (bank-offset b))
        (rows (max (if (= cols 12) 2 1) (ceil (/ (bank-size b) cols)))))
    (map (lambda (r)
           (h-stack :key (str "transport-scene-row-" r) :gap 0.1 :align :center
             (map scene-pill (filter (lambda (s) (= (floor (/ (- s.index offset) cols)) r)) b.scenes))))
         (range rows))))

;; The scene launcher: pills wrapping every `cols` (12 on the transport row,
;; 8 in the views rail), then + / - and the bank selector.
(def scene-strip-cols (b cols)
  (let ((offset (bank-offset b))
        (size (bank-size b))
        (deletable (and (> (len project.scenes) 1) b.playing)))
    ;; No background of its own: the LED is the scenes' container, and each
    ;; pill draws its own push interpolation.
    (box :key "transport-scene-strip"
      :debug-name "transport-scene-strip"
      (h-stack :gap 0.5 :align :center
        ;; Room for a full row: `cols` 2.5-wide pills at 0.1 gaps.
        (v-stack :gap 0.15 :width (+ (* cols 2.5) (* (- cols 1) 0.1))
          (scene-rows b cols))
        (v-stack :gap 0.15
          (h-stack :gap 0.1 :align :center
            (scene-strip-button "scene-bank-add" "+" (not (bank-full? b))
              (lambda ()
                (if (bank-full? b)
                  (status "This scene bank is full (24 scenes maximum)")
                  (seq-clone-pattern))))
            (scene-strip-button "scene-bank-delete" "-" deletable
              (lambda () (when deletable (delete-scene! transport.scene)))))
          (h-stack :gap 0.12 :align :center :height 1.1
            (scene-bank-selector b)
            (if (scene-playing-in-other-bank? b)
              (scene-bank-playing-indicator
                :debug-name "scene-bank-playing-other-indicator")
              (box :width 0.45 :height 0.45 :bg :transparent))))
        (scene-bank-context-menu)
        (scene-bank-ops-context-menu)))))

;; Pattern pills in their own subtree: scene/bank changes rerun just this
;; bar, not the whole transport. Nothing shows before the host has published
;; the banks.
(def transport-scene-strip ()
  (subtree :key "transport-pattern-pills"
    (let ((b (scene-viewed-bank)))
      (if b (scene-strip b) (nothing)))))

(def transport-trailing ()
  (list
    (subtree :key "transport-context-menus"
      (h-stack :gap 0 (map application-context-menu (application-menu-names))))))

(def transport-body ()
  ;; Fills its row and centres the controls vertically. The left and right
  ;; columns share the free width equally, so the playback group and the LED
  ;; stay centred whatever the menus and the meters measure.
  (h-stack :key "transport-bar" :width :fill :height :fill :gap 0.5
    :padding-left 0.5 :padding-right 0.5 :align :center
    (box :key "transport-leading-controls" :background "liquid-glass" :corner-radius 72 :padding 0.25 :height 1.9
      (h-stack :key "transport-left" :width 0 :flex 1 :height :fill :gap 0.2 :align :center
        (box :width 0.3)
        (titlebar-leading)
        (transport-leading)
        (box :width 0.3)
        )
      )
    (box :width 3)
    (box :flex 1 :height 0 :width 0)
    (transport-playback)
    (transport-led)
    (subtree :key "transport-transpose-context-menu"
      (transpose-context-menu))
    (transport-trailing)
    
    (h-stack :key "transport-right" :width 0 :flex 1 :height :fill :gap 0.5 :align :center
      (box :width 0 :flex 1 :height 0)
      (transport-meter-panel)
      (titlebar-trailing))))

;; ── Window titlebar ──
;; The window titlebar beside the traffic lights (`set-titlebar`, eseq-9ocu;
;; seq-layout mounts this buffer there) shows the project title: the panel toggles
;; (`titlebar-leading`) and the session/arrangement pair (`titlebar-trailing`)
;; sit at the ends of the *transport* row.
(set-buffer-mode-for "*titlebar*" "eseq.sequencer-keys/sequencer-keys")

(def titlebar-leading ()
  (list
    (subtree :key "transport-samples-sidebar-button"
      (samples-sidebar-icon
        :on-click |x y r| (eseq.seq-panels/seq-toggle-samples-sidebar)
        :style transport-icon-style
        :active (if (eseq.seq-panels/seq-sidebar-toggle-on?) 1 0)))

    (subtree :key "transport-sequencer-panel-button"
      (seq-panel-icon
        :on-click |x y r| (eseq.seq-panels/seq-toggle-sequencer-panel)
        :style transport-icon-style
        :active (if (eseq.seq-panels/seq-sequencer-toggle-on?) 1 0)))
    
    (subtree :key "transport-mixer-panel-button"
      (mix-panel-icon
        :on-click |x y r| (eseq.seq-panels/seq-toggle-mixer-panel)
        :style transport-icon-style
        :active (if (eseq.seq-panels/seq-mixer-toggle-on?) 1 0)))
    
    (subtree :key "transport-fx-panel-button"
      (fx-panel-icon
        :on-click |x y r| (eseq.seq-panels/seq-toggle-fx-panel)
        :style transport-icon-style
        :active (if (eseq.seq-panels/seq-lower-toggle-on?) 1 0)))))

;; Session and arrangement are app views, not tabs in the main buffer: the
;; pair sits at the titlebar's right end.
(def titlebar-trailing ()
  (box :key "transport-trailing-controls" :background "liquid-glass" :corner-radius 72 :padding 0.015 :height 1.9
    (h-stack :gap 0.1  :align :center
      (box :width 0.5)
      (view-mode-buttons)
      (box :width 0.5))))

;; The session / arrangement pair, as a list for the caller's row.
(def view-mode-buttons ()
      (list
        (subtree :key "transport-session-view-button"
          (session-view-icon
            :on-click |x y r| (eseq.seq-panels/seq-show-sequencer-main)
            :style transport-icon-style
            :active (if (tabs/seq-arrangement-view?) 0 1)))
        (subtree :key "transport-arrangement-view-button"
          (arrangement-view-icon
            :on-click |x y r| (eseq.seq-panels/seq-open-arrangement)
            :style transport-icon-style
            :active (if (tabs/seq-arrangement-view?) 1 0)))))

;; The project's name centred like a document title, followed by a green
;; "saved" only while there is nothing unsaved.
(def titlebar-project-title ()
  (subtree :key "titlebar-project-title"
    (h-stack :gap 0.6 :align :baseline
      (label (if (= project.name "") "Untitled" project.name)
        :font-size 12 :color :white :bg :transparent)
      (if project.dirty
        (nothing)
        (label "saved" :font-size 10
          :color '(rgba 0.34 0.86 0.40 1) :bg :transparent)))))

(def titlebar-body ()
  (if eseq.seq-layout/titlebar-corner
    ;; Corner band (minimal layout, eseq.seq-layout/titlebar-corner): the bar
    ;; is only the column under the traffic lights, so it holds the sidebar
    ;; toggle beside them instead of the title (the transport row that also
    ;; carries it is usually off in that layout).
    (h-stack :key "titlebar-bar" :width :fill :height :fill :gap 0.5
      :padding-left 0.5 :padding-right 0.5 :align :center
      ;; A bare glyph, as Rex draws it: no chip; while the sidebar shows its
      ;; left pane is filled in.
      (subtree :key "titlebar-samples-sidebar-button"
        (samples-sidebar-icon
          ;; With the views rail on, this is its button (Rex's sidebar
          ;; toggle); otherwise it shows and hides the browser.
          :on-click |x y r| (if eseq.seq-layout/views-rail
            (eseq.seq-layout/toggle-views-rail)
            (eseq.seq-panels/seq-toggle-samples-sidebar))
          :style transport-icon-style
          :active (if (if eseq.seq-layout/views-rail
              (eseq.seq-layout/views-rail-showing?)
              (eseq.seq-panels/seq-sidebar-toggle-on?))
            2 0)))
      ;; Beside it, Main's other two panels: the mixer and the device panel
      ;; (they belong to Main's layout, so a view of your own is unchanged).
      (if eseq.seq-layout/views-rail
        (list
          (subtree :key "titlebar-sequencer-panel-button"
            (seq-panel-icon
              :on-click |x y r| (eseq.seq-panels/seq-toggle-sequencer-panel)
              :style transport-icon-style
              :bare 1
              :active (if (eseq.seq-panels/seq-sequencer-toggle-on?) 1 0)))
          (subtree :key "titlebar-mixer-panel-button"
            (mix-panel-icon
              :on-click |x y r| (eseq.seq-panels/seq-toggle-mixer-panel)
              :style transport-icon-style
              :bare 1
              :active (if (eseq.seq-panels/seq-mixer-toggle-on?) 1 0)))
          (box :width 2)
          ;(subtree :key "titlebar-fx-panel-button"
          ;  (fx-panel-icon
          ;    :on-click |x y r| (eseq.seq-panels/seq-toggle-fx-panel)
          ;    :style transport-icon-style
          ;    :bare 1
          ;    :active (if (eseq.seq-panels/seq-lower-toggle-on?) 1 0)))
          )
        (nothing))
      ;; With the views rail the band spans the window and carries the
      ;; transport, on one row (`titlebar-transport`); without it, only
      ;; play and record.
      (if eseq.seq-layout/views-rail (titlebar-transport) (list (titlebar-playback) (box :width 0 :flex 1))))
    ;; The bar starts after the window buttons; the right spacer's extra base
    ;; width of that inset centres the title on the window, not on the bar.
    (h-stack :key "titlebar-bar" :width :fill :height :fill :gap 0.5
      :padding-left 0.5 :padding-right 0.5 :align :center
      (box :width 0 :flex 1)
      (titlebar-project-title)
      (box :width (window-titlebar-inset) :flex 1))))

(effect-buffer "*titlebar*"
  (titlebar-body))

;; ── The titlebar's transport (views rail on) ──
;; One thin row laid out after Ableton's control bar: related controls share
;; a panel, split into cells by hairlines, and the panels sit in the order
;; tempo, position, play and record (bare, as Ableton has them), loop and
;; roll, scenes; the meters and the session/arrangement pair end the row.
;; Everything is neutral: color only marks a control that is on.

;; A panel of the bar: `cells` side by side with a hairline between them.
(def bar-group (key cells)
  (box :key key :height 1.35 :corner-radius 16 :background-color :mixer-strip-bg
    (h-stack :gap 0 :align :center
      (reduce (lambda (row cell)
                (if (= (len row) 0)
                  (list cell)
                  (append row (list (box :width 0.12 :height 1.35 :background-color :bg) cell))))
        (list) cells))))

;; A cell's content with room either side of it.
(def bar-cell (child)
  (h-stack :gap 0 :align :center (box :width 0.35) child (box :width 0.35)))

(def titlebar-playback ()
  (subtree :key "titlebar-playback"
    (h-stack :gap 0.1 :align :center
      (box :debug-name "titlebar-stop-button"
        :width 2.97 :on-click |x y r| (transport-stop)
        (stop-icon :width 2.97 :height 2.03))
      (box :width 2.97 :on-click |x y r| (toggle! transport.playing)
        (play-icon :width 2.97 :height 2.03 :active #'transport.playing))
      ;; Right-click: record quantize.
      (box :width 2.97 :on-click |x y r| (toggle! transport.recording)
        :on-right-click (lambda (event) (open-menu! record-quantize-menu event))
        (rec-icon :width 2.97 :height 2.03 :active #'transport.recording))
      (record-target-toggle "titlebar-record-target" 2.97 2.03)
      ;; Back to Arrangement: lit while a manual launch overrides the
      ;; arrangement; a click hands the latched lanes back. Always laid
      ;; out, so lighting it does not move the row.
      (box :debug-name "titlebar-back-to-arrangement"
        :width 2.97 :height 2.03
        :style transport-icon-style
        :on-click |x y r| (when song.manual-latch (set! song.manual-latch false))
        (back-to-arrangement-icon :width 2.97 :height 2.03 :active #'song.manual-latch)))))

;; The scenes panel: the playing scene's name, the viewed bank's pads (one
;; "add" pad after the last) and the banks.
(def titlebar-scenes ()
  (subtree :key "titlebar-scene-pads"
    (let ((b (scene-viewed-bank)))
      (if b
        (bar-group "titlebar-scenes-group"
          (list
            (bar-cell
              (label (playing-scene-caption)
                :key "titlebar-scene-caption"
                ;; A fixed width: the caption changes mid-push, and the pads
                ;; under the pointer must not move.
                :width 5.5 :h-align :center
                :font-size 12 :color :fg-muted :bg :transparent))
            (bar-cell (scene-pads b))
            (bar-cell (h-stack :gap 0.2 :align :center (bank-letters b) (bank-rename-input)))))
        (nothing)))))

;; The master meters, CPU load (red while overloaded) and output latency, a
;; cell each.
(def titlebar-meter-cells ()
  (list
    (bar-cell (master-record-button "titlebar-master-record"))
    (bar-cell
      (h-stack (box :width 0.1)
      (v-stack :gap 0.12
        (subtree :key "titlebar-meter-l"
          (transport-master-meter :width 8.25 :level #'master.peak-l))
        (subtree :key "titlebar-meter-r"
          (transport-master-meter :width 8.25 :level #'master.peak-r)))))
    (bar-cell
      (subtree :key "titlebar-cpu"
        (h-stack :gap 0.3 :align :center
          (label "cpu" :font-size 12 :color :fg-muted :bg :transparent)
          (number-label :key "titlebar-cpu-value"
            :value #'engine.cpu-load
            :decimals 0 :suffix "%"
            :font-size 12 :width 2.8 :height 1
            :color :fg-muted :active #'engine.overloaded :active-color :red
            :bg :transparent))))
    (bar-cell
      (subtree :key "titlebar-output-latency"
        (number-label :key "titlebar-output-latency-value"
          :value #'engine.latency-ms
          :decimals 1 :suffix "ms"
          :font-size 12 :width 4.8 :height 1
          :color :fg-muted :bg :transparent)))))

;; The row's children, for `titlebar-body`'s stack.
(def titlebar-transport ()
  (list
    (bar-group "titlebar-tempo-group"
      (list (bar-cell (rail-bpm))
            (rail-metronome-toggle)
            (rail-launch-quantize)
            (bar-cell (rail-scene-transpose))))
    (box :width 0 :flex 1)
    (bar-group "titlebar-position-group" (list (bar-cell (rail-clock))))
    (titlebar-playback)
    (bar-group "titlebar-loop-group" (list (rail-loop-toggle) (rail-roll-control)))
    (titlebar-scenes)
    (box :width 0 :flex 1)
    (bar-group "titlebar-meter-group" (titlebar-meter-cells))
    (bar-group "titlebar-view-group"
      (list (bar-cell (h-stack :gap 0.1 :align :center (view-mode-buttons)))))
    (rail-transport-menus)))

;; ── The titlebar transport's pieces ──

;; A scene's pad: its color pulled down, and at full strength (ar ag ab)
;; while it plays.
(defwidget scene-pad-bg
  :width 1 :height 1
  :state (active hide plain cr cg cb ar ag ab)
  :paint-margin 0.1
  :shader
  ;; A scene with no color of its own (`plain`) takes the theme's.
  (let ((rest (if (> plain 0) :mixer-strip-selected-bg (rgba cr cg cb 1)))
        (lit (if (> plain 0) :clock-fg (rgba ar ag ab 1))))
    (sdf/fill (sdf/rounded-rect width height 0.18)
      (material :color
        ;; Gone while a scene push shows its morph over the row.
        (if (> hide 0)
          (rgba 0 0 0 0)
          (if (> active 0)
            lit
            (if hit/hover (+ rest (rgba 0.12 0.12 0.12 0)) rest)))))))

;; The playing mark: a short bar under the playing scene's pad, in its lit
;; color. Brightness alone does not single out the playing pad among
;; colored ones. Its own row, since the pad row clips what its pads draw
;; outside themselves.
(defwidget scene-pad-mark-bg
  :width 1 :height 1
  :state (active hide plain ar ag ab)
  :shader
  (sdf/fill (sdf/rounded-rect (* 0.5 width) height height)
    (material :color
      (if (> active 0)
        (if (> hide 0)
          (rgba 0 0 0 0)
          (if (> plain 0) :clock-fg (rgba ar ag ab 1)))
        (rgba 0 0 0 0)))))

;; A scene push (Shift- or Command-drag on a pad), drawn over the whole pad
;; row while the pads hide: the playing scene's pad and the target's, each
;; where it sits in the row (`sx`, `tx`: their centers as fractions of the
;; row; `pw`: a pad's width as one), joined by a thread. As `push` rises the
;; playing pad shrinks, the target grows, and a drop travels the thread from
;; one to the other, melting into whichever it is near. Color runs from the
;; playing scene's (fr fg fb) to the target's (tr tg tb) along the way.
;; Nothing while `on` is 0.
(defwidget scene-morph-bg
  :width 1 :height 1
  :state (on push sx tx pw fplain tplain fr fg fb tr tg tb)
  :paint-margin 0.2
  :shader
  (let ((amount (clamp push 0.0 1.0))
        ;; x runs -aspect..aspect over the row and y -1..1; rect sizes are
        ;; half-extents.
        (cs (* aspect (- (* 2.0 sx) 1.0)))
        (ct (* aspect (- (* 2.0 tx) 1.0)))
        (pad (* aspect pw))
        (small (mix 1.0 0.5 amount))
        (big (mix 0.5 1.0 amount))
        (src (sdf/translate cs 0.0 (sdf/rounded-rect (* pad small) small (* 0.18 small))))
        (tgt (sdf/translate ct 0.0 (sdf/rounded-rect (* pad big) big (* 0.18 big))))
        (drop (sdf/translate (mix cs ct amount) 0.0 (sdf/circle 0.5)))
        (thread (- (sdf/line cs 0.0 ct 0.0) 0.08))
        (shape (sdf/smooth-union 0.4
                 (sdf/smooth-union 0.4 src drop)
                 (sdf/smooth-union 0.4 tgt thread)))
        (span (- ct cs))
        (along (clamp (/ (- x cs) (if (< (abs span) 0.001) 0.001 span)) 0.0 1.0))
        ;; A scene with no color of its own takes the theme's.
        (from (if (> fplain 0) :clock-fg (rgba fr fg fb 1)))
        (to (if (> tplain 0) :clock-fg (rgba tr tg tb 1))))
    (sdf/fill shape
      (material :color
        (if (> on 0) (mix from to along) (rgba 0 0 0 0))))))

;; The same pad while its launch waits for the quantize boundary.
(defwidget queued-scene-pad-bg
  :width 1 :height 1
  :state (plain cr cg cb ar ag ab)
  :paint-margin 0.1
  :animates true
  :shader
  (let ((pulse (+ 0.5 (* 0.5 (cos (* itime 5.4)))))
        (rest (if (> plain 0) :mixer-strip-selected-bg (rgba cr cg cb 1)))
        (lit (if (> plain 0) :clock-fg (rgba ar ag ab 1))))
    (sdf/fill (sdf/rounded-rect width height 0.18)
      (material :color (mix rest lit pulse)))))

;; A metronome: the body's outline and its pendulum arm. While on it sits on
;; a neutral chip.
(defwidget metronome-icon
  :width 1 :height 1
  :paint-margin 0.3
  :state (active)
  :shader
  (let ((col (if (> active 0) :icon-active-fg :icon-fg)))
    (sdf/layer
      (if (> active 0)
        (sdf/fill (sdf/rounded-rect (* 0.92 height) (* 0.92 height) 0.5)
          (material :color :mixer-strip-selected-bg))
        (rgba 0 0 0 0))
      ;; One shape, filled once: separate hairline fills alias at this size.
      (sdf/fill
        (- (sdf/union
             (sdf/union
               (sdf/union (sdf/line -0.36 0.46 -0.14 -0.46) (sdf/line 0.36 0.46 0.14 -0.46))
               (sdf/union (sdf/line -0.36 0.46 0.36 0.46) (sdf/line -0.14 -0.46 0.14 -0.46)))
             (sdf/line 0.0 0.20 0.34 -0.34))
           0.075)
        (material :color col)))))

;; The arrangement's loop switch: the repeat glyph, two arrows chasing each
;; other. Drawn like the metronome: one shape, a neutral chip while on.
;; While looping in session mode (`session` > 0), the pill's border visualizes
;; live loop progress clockwise from 12 o'clock using pure `#'` bindings.
(defwidget loop-icon
  :width 1 :height 1
  :paint-margin 0.3
  :state (active session playing pos loop-start loop-end)
  :shader
  (let ((col (if (> active 0) :icon-active-fg :icon-fg))
        (pill-d (sdf/rounded-rect (* 1.25 height) (* 0.92 height) 0.5))
        (border-d (- (abs (+ pill-d 0.065)) 0.065))
        (show-border (* (if (> active 0.5) 1.0 0.0) (if (> session 0.5) 1.0 0.0)))
        (span (- loop-end loop-start))
        (in-loop (* (if (> playing 0.5) 1.0 0.0)
                    (if (> span 0.0001) 1.0 0.0)
                    (if (>= pos loop-start) 1.0 0.0)
                    (if (<= pos (+ loop-end 0.01)) 1.0 0.0)))
        (progress (clamp (/ (- pos loop-start) (max span 0.0001)) 0.0 1.0))
        ;; Clockwise angle from 12 o'clock (0, -1), normalized 0..1 around the pill.
        ;; Scaling x by pill height/width (0.92 / 1.25 = 0.736) keeps sweep speed
        ;; visually uniform and places beats 1/2/3/4 at 12/3/6/9 o'clock.
        (ang (mod (+ (atan2 (* x 0.736) (* -1.0 y)) 6.2831853) 6.2831853))
        (t (/ ang 6.2831853))
        (t-aa 0.008)
        (filled (* (if (> progress 0.001) 1.0 0.0)
                   (- 1.0 (smoothstep (- progress t-aa) (+ progress t-aa) t))))
        (behind (- progress t))
        (in-head (* (if (>= behind 0.0) 1.0 0.0) (if (<= behind 0.14) 1.0 0.0)))
        (head-falloff (- 1.0 (/ (clamp behind 0.0 0.14) 0.14)))
        (head-k (* in-head (* head-falloff head-falloff)))
        (lit-col (mix :arrangement-loop (rgba 1 1 1 1) (* 0.38 head-k)))
        (track-col (* :arrangement-loop (rgba 1 1 1 0.24)))
        (armed-col (* :arrangement-loop (rgba 1 1 1 0.42)))
        (border-col (if (> in-loop 0.5) (mix track-col lit-col filled) armed-col)))
    (sdf/layer
      (if (> active 0)
        (sdf/fill pill-d
          (material :color :mixer-strip-selected-bg))
        (rgba 0 0 0 0))
      (if (> show-border 0.5)
        (sdf/fill border-d
          (material :color border-col))
        (rgba 0 0 0 0))
      (sdf/fill
        (- (sdf/union
             ;; Top run, left to right, from its hook down the left side.
             (sdf/union
               (sdf/union (sdf/line -0.47 0.03 -0.47 -0.23) (sdf/line -0.47 -0.23 0.39 -0.23))
               (sdf/union (sdf/line 0.42 -0.23 0.23 -0.42) (sdf/line 0.42 -0.23 0.23 -0.05)))
             ;; Bottom run, right to left, from its hook up the right side.
             (sdf/union
               (sdf/union (sdf/line 0.47 -0.03 0.47 0.23) (sdf/line 0.47 0.23 -0.39 0.23))
               (sdf/union (sdf/line -0.42 0.23 -0.23 0.42) (sdf/line -0.42 0.23 -0.23 0.05))))
           0.06)
        (material :color col)))))

;; Roll mode: a tremolo's three slashes, lit while on. Its chip is the
;; roll control's (icon and rate share one).
(defwidget roll-icon
  :width 1 :height 1
  :paint-margin 0.3
  :state (active)
  :shader
  (let ((col (if (> active 0) :icon-active-fg :icon-fg)))
    (sdf/layer
      (sdf/fill
        (- (sdf/union
             (sdf/line -0.47 0.39 -0.16 -0.39)
             (sdf/union (sdf/line -0.16 0.39 0.16 -0.39) (sdf/line 0.16 0.39 0.47 -0.39)))
           0.07)
        (material :color col)))))

;; Background + live border visualizer for the titlebar's roll control
;; (matching `loop-icon`'s rounded pill and clockwise progress border). While a
;; sequence roll runs (`rolling` > 0), the border races clockwise around the
;; pill at `grid-beats` (the active roll rate) using pure `#'` bindings.
(defwidget roll-control-bg
  :width 1 :height 1
  :paint-margin 0.3
  :state (active rolling playing pos grid-beats)
  :shader
  (let ((pill-d (sdf/rounded-rect (* 0.96 width) (* 0.92 height) 0.5))
        (border-d (- (abs (+ pill-d 0.065)) 0.065))
        (lit-pill (if (> (+ active rolling) 0.5) 1.0 0.0))
        (fill-col (if (> rolling 0.5)
                    (mix :mixer-strip-selected-bg :red 0.28)
                    :mixer-strip-selected-bg))
        (grid (max grid-beats 0.001))
        (in-roll (* (if (> rolling 0.5) 1.0 0.0)
                    (if (> playing 0.5) 1.0 0.0)))
        (progress (/ (mod (max pos 0.0) grid) grid))
        (x-scale (/ height (max width 0.001)))
        (ang (mod (+ (atan2 (* x x-scale) (* -1.0 y)) 6.2831853) 6.2831853))
        (t (/ ang 6.2831853))
        (t-aa 0.008)
        (filled (* (if (> progress 0.001) 1.0 0.0)
                   (- 1.0 (smoothstep (- progress t-aa) (+ progress t-aa) t))))
        (behind (- progress t))
        (in-head (* (if (>= behind 0.0) 1.0 0.0) (if (<= behind 0.14) 1.0 0.0)))
        (head-falloff (- 1.0 (/ (clamp behind 0.0 0.14) 0.14)))
        (head-k (* in-head (* head-falloff head-falloff)))
        (lit-col (mix :red (rgba 1 0.92 0.88 1) (* 0.45 head-k)))
        (track-col (* :red (rgba 1 1 1 0.26)))
        (armed-col (* :red (rgba 1 1 1 0.55)))
        (border-col (if (> in-roll 0.5) (mix track-col lit-col filled) armed-col)))
    (sdf/layer
      (if (> lit-pill 0.5)
        (sdf/fill pill-d
          (material :color fill-col))
        (rgba 0 0 0 0))
      (if (> rolling 0.5)
        (sdf/fill border-d
          (material :color border-col))
        (rgba 0 0 0 0)))))

;; Square on screen (a cell is about twice as tall as it is wide), and
;; narrow enough that a full bank (24) fits the row.
(def scene-pad-width 1.5)
(def scene-pad-height 0.72)
(def scene-pad-mark-height 0.09)
;; Between pads, and so between their marks.
(def scene-pad-gap 0.2)

(def scene-colored? (s) (and s (not (= s.color nil)) (>= s.color 0)))

;; A scene's pad color as (r g b) scaled by `k` and lifted toward white by
;; `lift`: its palette color, a neutral gray while it has none.
(def scene-pad-rgb (s k lift)
  (let ((c (if (= s.color nil)
             nil
             (if (>= s.color 0) (nth (seq-track-palette) s.color) nil))))
    (map (lambda (i)
           (let ((v (if c (rgb-part c i) 0.52)))
             (+ (* k v (- 1 lift)) lift)))
         (range 3))))

;; A playing scene's color: full strength, lifted toward white. The pad and
;; its mark share it.
(def scene-pad-lit-rgb (s) (scene-pad-rgb s 1.0 0.45))

;; Click launches (Shift and Command push, as on the transport row's
;; pills), drag reorders, right-click opens the scene menu.
(def scene-pad (s)
  (let ((scene s.index)
        ;; Resting: pulled down. Playing: full strength, lifted toward white.
        (c (scene-pad-rgb s 0.55 0.0))
        (a (scene-pad-lit-rgb s)))
    (box :key (str "rail-scene-pad-" scene)
      :debug-name (str "rail-scene-pad-" scene)
      :width scene-pad-width :height scene-pad-height
      :background (if (and s.queued (not (scene-pushing?))) "queued-scene-pad-bg" "scene-pad-bg")
      :active (if s.queued (if s.active 1 0) #'s.active)
      :hide (if (scene-pushing?) 1 0)
      :plain (if (scene-colored? s) 0 1)
      :cr (nth c 0) :cg (nth c 1) :cb (nth c 2)
      :ar (nth a 0) :ag (nth a 1) :ab (nth a 2)
      :style pattern-control-style
      :capture-pointer true
      :drag-type "transport-scene"
      :drag-modifier :none
      :drag-payload (dict :scene scene)
      :drop-types (list "transport-scene")
      :drop-meta (dict :scene scene)
      :drop-hover-border-color :mixer-strip-selected-border
      :on-drop seq-reorder-scene-drop
      :on-right-click (lambda (event) (open-scene-bank-menu event s))
      :on-mouse-down (lambda (event) (scene-push-begin s event))
      :on-drag (lambda (event) (scene-push-drag s event))
      :on-mouse-up (lambda (event) (scene-push-end s event)))))

;; The pad after the last scene: adds one at the end of the bank.
(def scene-pad-slot (i)
  (box :key (str "rail-scene-slot-" i)
    :debug-name (str "rail-scene-slot-" i)
    :width scene-pad-width :height scene-pad-height
    :corner-radius 3
    :background-color (if (scene-pushing?) '(rgba 0 0 0 0) :buffer-bg)
    :on-click |x y r| (seq-clone-pattern)))

(def scene-pushing? () (>= scene-push.target 0))

;; The scene a push is aimed at, nil when none is.
(def pushed-scene ()
  (let ((target scene-push.target))
    (if (< target 0)
      nil
      (reduce (lambda (found b)
                (if found found (first (filter (lambda (s) (= s.index target)) b.scenes))))
        nil (banks)))))

(def scene-name (s) (if (and s s.bank) (str (bank-letter s.bank) s.number) ""))

;; The pad row's width in cells: the bank's pads and the "add" pad, at 0.2
;; gaps.
(def scene-pad-row-cells (b)
  (let ((n (+ (bank-size b) (if (bank-full? b) 0 1))))
    (- (* n (+ scene-pad-width scene-pad-gap)) scene-pad-gap)))

;; Where scene s's pad is centered, as a fraction of bank b's pad row. A
;; scene of another bank (or none) sits just off the row's left end.
(def scene-pad-center (b s)
  (if (and s s.bank (= s.bank.index b.index))
    (/ (+ (* (- s.index (bank-offset b)) (+ scene-pad-width scene-pad-gap)) (* 0.5 scene-pad-width))
       (scene-pad-row-cells b))
    -0.03))

;; The pad row inside the push morph's box (the pads stay in place, hidden,
;; while one is pushed: the drag is theirs).
(def scene-pad-row (b)
  (let ((target (pushed-scene))
        (from transport.scene))
    (let ((t (if target (scene-pad-rgb target 1.0 0.15) (list 0 0 0)))
          (f (if from (scene-pad-rgb from 1.0 0.15) (list 0 0 0))))
      (box :key "titlebar-scene-pad-box"
        :background "scene-morph-bg"
        :on (if target 1 0)
        :push #'scene-push.value
        :sx (scene-pad-center b from)
        :tx (scene-pad-center b target)
        :pw (/ scene-pad-width (scene-pad-row-cells b))
        :fplain (if (scene-colored? from) 0 1)
        :tplain (if (scene-colored? target) 0 1)
        :fr (nth f 0) :fg (nth f 1) :fb (nth f 2)
        :tr (nth t 0) :tg (nth t 1) :tb (nth t 2)
        (h-stack :key "titlebar-scene-pad-row" :gap scene-pad-gap :align :center
          (each b.scenes |s| (scene-pad s))
          (if (bank-full? b) (nothing) (scene-pad-slot (bank-size b))))))))

;; The marks under the pad row, one per pad (and a gap under the "add"
;; pad, so both rows are as wide and their pads line up).
(def scene-pad-marks (b)
  (h-stack :key "titlebar-scene-pad-marks" :gap scene-pad-gap :align :center
    (each b.scenes |s|
      (let ((a (scene-pad-lit-rgb s)))
        (box :key (str "rail-scene-mark-" s.index)
          :debug-name (str "rail-scene-mark-" s.index)
          :width scene-pad-width :height scene-pad-mark-height
          :background "scene-pad-mark-bg"
          :active #'s.active
          :hide (if (scene-pushing?) 1 0)
          :plain (if (scene-colored? s) 0 1)
          :ar (nth a 0) :ag (nth a 1) :ab (nth a 2))))
    (if (bank-full? b) (nothing) (box :width scene-pad-width :height scene-pad-mark-height))))

;; The widest pad row any bank has: the panel keeps this width whichever
;; bank is viewed, so switching banks moves nothing around it.
(def scene-pad-row-widest ()
  (reduce |w x| (max w (scene-pad-row-cells x)) 0 (banks)))

;; The pads over their playing marks, at the left of the widest bank's room.
(def scene-pads (b)
  (box :key "titlebar-scene-pads-room"
    :width (scene-pad-row-widest) :h-align :start
    (v-stack :key "titlebar-scene-pads-stack" :gap 0.1
      (scene-pad-row b)
      (scene-pad-marks b))))

(def bank-letter (b) (substring b.label 0 1))

;; "A9": the playing scene by its bank and place in it.
(def playing-scene-caption ()
  (let ((s transport.scene)
        (target (pushed-scene)))
    (if target
      ;; Mid-push: where it comes from and where it is headed.
      (str (scene-name s) " → " (scene-name target))
      (scene-name s))))

;; The banks as letters. The chip and the bright letter mean one thing: the
;; bank being viewed. The bank that holds the playing scene has a small bar
;; under its letter, whichever bank is viewed. Right-click a letter for
;; Rename and Delete; "+" adds a bank.
(def bank-letters (viewed)
  (h-stack :key "rail-bank-letters" :gap 0.2 :align :center
    (each (banks) |b|
      (box :key (str "rail-bank-" b.bid)
        :debug-name (str "rail-bank-" b.index)
        :width 2.2 :height 0.9 :corner-radius 6
        :background-color (if (= b.index viewed.index) :mixer-strip-selected-bg '(rgba 0 0 0 0))
        :on-click (lambda (event) (view-scene-bank! b))
        :on-right-click (lambda (event)
                          (view-scene-bank! b)
                          (open-scene-bank-ops-menu event))
        (v-stack :gap 0 :width :fill :height :fill :align :center
          ;; Keeps the letter on the "+" beside it: the bar takes the bottom.
          (box :width 0.1 :height 0.08)
          (label (bank-letter b)
            :font-size 10 :width :fill :height 0.72 :h-align :center :v-align :center
            :color (if (= b.index viewed.index) :fg :fg-muted)
            :bg :transparent)
          (box :debug-name (if b.playing "rail-bank-playing" "rail-bank-idle")
            :width 0.7 :height 0.1 :corner-radius 1
            :background-color (if b.playing :control-on-bg '(rgba 0 0 0 0))))))
    (box :key "rail-bank-add" :debug-name "rail-bank-add"
      :width 2.2 :height 0.9 :corner-radius 6
      :on-click (lambda (event) (select-scene-bank "New bank"))
      (label "+" :font-size 10 :width :fill :height :fill :h-align :center :v-align :center
        :color :fg-muted :bg :transparent))))

;; The viewed bank's name being edited (the bank menu's Rename), else nothing.
(def bank-rename-input ()
  (if bank-rename.bank
    (text-input :key "scene-bank-rename-input"
      :width 9 :height 0.9 :font-size 9
      :value bank-rename.draft
      :auto-focus true
      :select-all-on-focus true
      :on-change (lambda (name) (set! bank-rename.draft name))
      :on-submit (lambda () (finish-scene-bank-rename true))
      :on-cancel (lambda () (finish-scene-bank-rename false))
      :on-blur (lambda () (finish-scene-bank-rename true)))
    (nothing)))

;; Record quantize, on the record button's right-click.
(def-kind record-quantize-menu
  :key ()
  :state ((open false)
          (at :point :default nil)))

(def record-quantize-context-menu ()
  (menu-of record-quantize-menu
    (each record-quantize-options |q|
      (menu-item (str "Record quantize " q)
        :key (str "record-quantize-" q)
        :checked (= q (label-or transport.record-quantize "1/16"))
        :on-select (lambda (event)
          (set! record-quantize-menu.open false)
          (seq-set-record-quantize q))))))

;; The scene transpose (right-click applies it to the bank or to every bank).
(def rail-scene-transpose ()
  (subtree :key "rail-scene-transpose"
    (number-picker :value scene-transpose
      :key "rail-scene-transpose-picker"
      :debug-name "rail-scene-transpose"
      :on-right-click open-transpose-menu
      :min -48 :max 48 :step 1 :decimals 0 :unit "st"
      :noui true :font-size 12 :text-color :fg-muted
      :on-change (lambda (v) (set! scene-transpose (round v)))
      :width 4.4 :height 1.2)))

;; Loop: in session mode (not playing a song) clicking places a loop of the
;; chosen length (1bar by default) right where the transport sits; in
;; arrangement mode or song playback it toggles the ruler's loop brace.
;; Shift+click turns the button into an inline length selector (1/4, 1/2, 1bar);
;; Shift+drag scrubs through those lengths live.
(def rail-loop-toggle ()
  (subtree :key "rail-loop-toggle"
    (if session-loop.selector-open
      (box :key "rail-loop-selector" :debug-name "rail-loop-selector"
        :height 1.35
        :on-right-click (lambda (event) (set! session-loop.selector-open false))
        (h-stack :gap 0.1 :align :center :height :fill :padding-left 0.25 :padding-right 0.25
          (each (range (len session-loop-length-options)) |i|
            (let ((opt (nth session-loop-length-options i))
                  (selected (= i session-loop.length-index)))
              (box :key (str "rail-loop-len-" i)
                :debug-name (str "rail-loop-length-" (get opt :label))
                :width (if (= i 2) 3.6 2.7) :height 1.15 :corner-radius 5
                :background-color (if selected :mixer-strip-selected-bg '(rgba 0 0 0 0))
                :on-click (lambda (event) (loop-length-pick! i))
                (label (get opt :label)
                  :font-size 10 :width :fill :height :fill
                  :h-align :center :v-align :center
                  :color (if selected :fg :fg-muted)
                  :bg :transparent))))))
      (box :key "rail-loop-toggle-box" :debug-name "rail-loop-toggle"
        :width 3.2 :height 1.3
        :capture-pointer true
        :background-color (if session-loop.dragging :mixer-strip-selected-bg '(rgba 0 0 0 0))
        :on-mouse-down (lambda (event) (loop-button-down event))
        :on-drag (lambda (event) (loop-button-drag event))
        :on-mouse-up (lambda (event) (loop-button-up event))
        (if session-loop.dragging
          (label (session-loop-label)
            :font-size 10 :width :fill :height :fill
            :h-align :center :v-align :center
            :color :fg :bg :transparent)
          (loop-icon :width 3.2 :height 1.3
            :active #'song.loop
            :session (if (tabs/seq-arrangement-view?) 0 #'song.manual-latch)
            :playing #'transport.playing
            :pos #'song.position
            :loop-start #'song.loop-start
            :loop-end #'song.loop-end))))))

;; Roll: the switch and its rate in one cell, lit while on and with a live
;; border sweeping at the roll subdivision while a roll runs. Plain click on
;; the icon toggles roll mode; plain drag on the rate changes roll timing;
;; Shift+hold on either runs a momentary sequence roll and drags the roll
;; timing live until release (restoring the pre-click rate on release).
(def rail-roll-control ()
  (subtree :key "rail-roll-toggle"
    (box :key "rail-roll-control" :height 1.35
      :background "roll-control-bg"
      :active #'transport.roll-mode
      :rolling #'transport.sequence-rolling
      :playing #'transport.playing
      :pos #'song.position
      :grid-beats (roll-rate-beats (roll-displayed-rate))
      (h-stack :gap 0 :align :center
        (box :key "rail-roll-toggle-box" :debug-name "rail-roll-toggle"
          :width 2.8 :height 1.3
          :capture-pointer true
          :on-mouse-down (lambda (event) (roll-button-down event))
          :on-drag (lambda (event) (roll-button-drag event))
          :on-mouse-up (lambda (event) (roll-button-up event))
          (roll-icon :width 2.8 :height 1.3
            :active (if transport.sequence-rolling 1 #'transport.roll-mode)))
        (box :key "rail-roll-rate-box" :debug-name "rail-roll-rate"
          :width 3.2 :height 1.2
          :capture-pointer true
          :on-mouse-down (lambda (event) (roll-rate-down event))
          :on-drag (lambda (event) (roll-button-drag event))
          :on-mouse-up (lambda (event) (roll-button-up event))
          (label (roll-displayed-rate)
            :font-size 12 :width :fill :height :fill
            :h-align :center :v-align :center
            :color (if (or transport.roll-mode transport.sequence-rolling) :fg :fg-muted)
            :bg :transparent))
        (box :width 0.3)))))

(def rail-clock ()
  (subtree :key "rail-clock"
    (transport-clock
      :playhead #'transport.position
      :song-position-beats (if (= song.mode "stopped") #'song.cursor #'song.position)
      :use-song-position true
      :font-size 15 :width 9.5 :height 1.2
      :color :clock-fg :bg :transparent)))

(def rail-bpm ()
  (number-picker :value transport.bpm :min 20 :max 300 :decimals 1
    :key "rail-bpm" :noui true :font-size 14
    :text-color :clock-fg
    :on-change (lambda (v) (set! transport.bpm (floor v)))
    :width 6.4 :height 1.2))

(def rail-launch-quantize ()
  (subtree :key "rail-launch-quantize"
    (dropdown
      :key "rail-launch-quantize-dropdown"
      :debug-name "rail-launch-quantize"
      :bg-color :mixer-strip-bg
      :badge-color :mixer-strip-bg
      :border-color :transparent
      :text-color :fg-muted
      :chevron-color :fg-muted
      :value (launch-quantize)
      :options launch-quantize-options
      :on-change seq-set-transport-quantize
      :width 6.6 :height 1.0 :font-size 9)))

(def rail-metronome-toggle ()
  (subtree :key "rail-metronome-toggle"
    (box :debug-name "rail-metronome-toggle" :width 3.0 :height 1.3
      :on-click |x y r| (toggle! transport.metronome)
      (metronome-icon :width 3.0 :height 1.3 :active #'transport.metronome))))

;; The titlebar transport's menus, in one row of their own.
(def rail-transport-menus ()
  (h-stack :key "rail-transport-menus" :gap 0
    (subtree :key "rail-scene-menus"
      (h-stack :gap 0
        (scene-bank-context-menu)
        (scene-bank-ops-context-menu)))
    (subtree :key "rail-transpose-menu" (transpose-context-menu))
    (subtree :key "rail-record-quantize-menu" (record-quantize-context-menu))))

(effect-buffer "*transport*"
  (transport-body))
