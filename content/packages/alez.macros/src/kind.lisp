;; alez.macros.kind — scene-aware Macros module (`macros` instance kind).
;;
;; Each instance owns a dynamic bank of scene-scoped project macros (starting
;; with 4 knobs + a `+ macro` button). Every macro binds its value to an
;; instance document scene slot (`%instance/<id>/m-<n>`) so switching scenes
;; recalls each knob's per-scene value directly on the host — even when this
;; panel is hidden or during export — while mapped destination parameters are
;; locked and visualized as macro-controlled.
;;
;; Clicking `map` arms that macro inline (lighting up every bindable parameter
;; across tracks, buses, and popped-out device tiles green) and opens the
;; inline mapping drawer right inside this panel without hijacking the tab's
;; sidebar.

(module alez.macros.kind)

(import eseq.kinds :refer (macros))
(import eseq.macro-state :refer (macro-arm clear-mapping-arm))
(import eseq.macros :refer (macro-ensure-owned macro-armed? macro-toggle-inline-arm macro-inline-mapping-list))

(export macro-panel
        macro-init-defaults
        macro-add-slot!
        macro-delete-slot!
        owned-macros)

(def default-slot-count 4)
(def cards-per-row 4)

;; ── Macro slot identity & helpers ──────────────────────────────────────────

(def slot-key (inst-id n)
  (str "instance/" inst-id "/m-" n))

(def slot-scene-name (inst-id n)
  (str "%instance/" inst-id "/m-" n))

(def owned-macros (self)
  (filter (lambda (m) (= m.owner-instance self.id)) (macros)))

(def slot-number-from-key (inst-id key)
  (let ((prefix (str "instance/" inst-id "/m-")))
    (if (and (> (len key) (len prefix))
             (= (substring key 0 (len prefix)) prefix))
      (let ((tail (substring key (len prefix))))
        (let ((parsed (read-string tail)))
          (if (number? parsed) parsed 0)))
      0)))

(def next-slot-number (self)
  (+ 1 (reduce (lambda (hi m) (max hi (slot-number-from-key self.id m.script-key)))
               0 (owned-macros self))))

(def ensure-slot! (inst-id n label)
  (macro-ensure-owned (slot-key inst-id n) label inst-id (slot-scene-name inst-id n)))

;; :on-create hook — seed 4 scene-scoped macro knobs when a fresh module is added.
(def macro-init-defaults (self)
  (map (lambda (n) (ensure-slot! self.id n (str "Macro " n)))
       (range 1 (+ default-slot-count 1))))

(def macro-add-slot! (self)
  (let ((n (next-slot-number self)))
    (ensure-slot! self.id n (str "Macro " n))))

(def macro-delete-slot! (self m)
  (do
    (when (macro-armed? m) (clear-mapping-arm))
    (when (= self.selected-mid m.mid) (set! self.selected-mid -1))
    (host-command "macro-delete" (dict :id m.mid))))

;; Split `items` into rows of `size` for the knob grid.
(def drop-n (xs n)
  (if (or (<= n 0) (empty? xs)) xs (drop-n (rest xs) (- n 1))))

(def take-n (xs n)
  (if (or (<= n 0) (empty? xs)) (list) (cons (first xs) (take-n (rest xs) (- n 1)))))

(def chunk-rows (xs size)
  (if (empty? xs)
    (list)
    (cons (take-n xs size) (chunk-rows (drop-n xs size) size))))

;; ── Panel UI ───────────────────────────────────────────────────────────────

(def armed-owned-macro (ms)
  (first (filter macro-armed? ms)))

(def selected-owned-macro (self ms)
  (or (armed-owned-macro ms)
      (first (filter (lambda (m) (= m.mid self.selected-mid)) ms))))

(def macro-card (self m)
  (let ((armed (macro-armed? m))
        (selected (= self.selected-mid m.mid))
        (map-count (len m.mappings)))
    (box :key (str "macro-mod-card-" m.mid)
      :debug-name (str "macro-module-card-" m.mid)
      :width 7.6 :height 5.5 :padding 0.22
      :corner-radius 6
      :background-color :instrument-group-bg
      :border-width (if (or armed selected) 1 0)
      :border-color (if armed
        :rack-mapping-border
        (if selected (rgba 0.35 0.65 0.95 0.65) :transparent))
      (v-stack :gap 0.14 :align :center
        ;; Editable name + remove slot button
        (h-stack :width :fill :gap 0.12 :align :center
          (subtree :key (str "macro-mod-name-" m.mid)
            (text-input :debug-name (str "macro-module-name-" m.mid)
              :width 5.75 :height 0.92 :font-size 8.5 :value m.name
              :on-change (lambda (name) (set! m.name name))))
          (button "×" :debug-name (str "macro-module-delete-" m.mid)
            :width 1.1 :height 0.92 :font-size 8.5
            :corner-radius 3
            :background-color :transparent :border-color :transparent :color :dim
            :on-click (lambda (event) (macro-delete-slot! self m))))
        ;; Main macro knob (value synced per scene via :document / SceneSlotStore)
        (knob-number :debug-name (str "macro-module-knob-" m.mid)
          :value #'m.value :min 0 :max 1 :decimals 2
          :width 5.0 :height 2.85 :knob-size 2.05 :font-size 8.5 :label-font-size 8
          :text-color :fg
          :on-change (lambda (v) (set! m.value v)))
        ;; Map button + inline inspect trigger
        (h-stack :width :fill :gap 0.15 :align :center :h-align :center
          (button (if (> map-count 0) (str "map · " map-count) "map")
            :debug-name (str "macro-module-map-" m.mid)
            :width 6.6 :height 0.92 :font-size 8.0
            :corner-radius 4
            :active (if armed 1 0)
            :background-color :fx-panel-bg
            :active-background-color :rack-mapping-bg
            :border-color :transparent
            :color (if (> map-count 0) :green :dim)
            :active-color :black
            :on-click (lambda (event)
              (let ((now-armed (macro-toggle-inline-arm m)))
                (when now-armed
                  (set! self.selected-mid m.mid)
                  (set! self.show-mappings true))))))))))

(def total-mappings (ms)
  (reduce (lambda (acc m) (+ acc (len m.mappings))) 0 ms))

(def macro-header (self ms armed)
  (let ((n (len ms))
        (mapped (total-mappings ms)))
    (h-stack :width :fill :height 1.35 :gap 0.4 :align :center
      (if armed
        (h-stack :gap 0.35 :align :center :flex 1
          (box :padding 0.22 :corner-radius 4
               :background-color (rgba 0.18 0.85 0.42 0.18)
            (label (str "mapping " armed.name " — click any green parameter")
              :debug-name "macro-module-arm-banner"
              :width 31 :font-size 8.5 :color :green :bg :transparent))
          (button "done" :debug-name "macro-module-arm-done"
            :width 4.4 :height 1.0 :font-size 8.2 :corner-radius 4
            :background-color (rgba 0.18 0.85 0.42 0.26) :color :foreground
            :on-click (lambda (event) (clear-mapping-arm))))
        (label (str n (if (= n 1) " macro" " macros")
                    (if (> mapped 0) (str " · " mapped " mapped") "")
                    " · scene")
          :flex 1 :width 24 :font-size 8.5 :color :dim :bg :transparent))
      (button (if self.show-mappings "hide map" "mappings")
        :debug-name "macro-module-toggle-mappings"
        :width 6.4 :height 1.05 :font-size 8.2 :corner-radius 4
        :active (if self.show-mappings 1 0)
        :background-color :mixer-control-bg
        :active-background-color (rgba 0.35 0.65 0.95 0.22)
        :color :dim :active-color :foreground
        :on-click (lambda (event) (set! self.show-mappings (not self.show-mappings))))
      (button "+ macro" :debug-name "macro-module-add"
        :width 5.8 :height 1.05 :font-size 8.2 :corner-radius 4
        :background-color :mixer-control-bg :color :foreground
        :on-click (lambda (event) (macro-add-slot! self))))))

(def macro-mapping-drawer (self ms armed)
  (let ((focused (if armed armed (selected-owned-macro self ms)))
        (show-all (or (= focused nil) (and (not armed) (empty? focused.mappings))))
        (owners (if show-all ms (list focused))))
    (box :debug-name "macro-module-mapping-drawer"
      :width :fill :padding 0.35 :corner-radius 6
      :background-color :bg
      (v-stack :width :fill :gap 0.22
        (h-stack :width :fill :height 1.1 :gap 0.35 :align :center
          (label (if show-all
                   "All mappings"
                   (str focused.name " · " (len focused.mappings) " mapped"))
            :flex 1 :width 20 :font-size 8.5 :color :foreground :bg :transparent)
          (when (and focused (not armed) (> (len ms) 1))
            (button "all" :debug-name "macro-module-show-all-mappings"
              :width 3.2 :height 0.95 :font-size 7.8 :corner-radius 3
              :background-color :mixer-control-bg :color :dim
              :on-click (lambda (event) (set! self.selected-mid -1)))))
        (macro-inline-mapping-list owners show-all
          (if armed
            "Click any green parameter on a track, bus, or device tile to map it"
            "No parameters mapped yet — click map on a knob, then click a green parameter"))))))

(def macro-panel (self)
  (let ((ms (owned-macros self))
        (armed (armed-owned-macro ms))
        (drawer-open (or self.show-mappings (not (= armed nil)))))
    (box :key (str "macro-module-panel-" self.id)
      :debug-name "macro-module-panel"
      :width :fill :height :fill :padding 0.45
      :background-color :buffer-bg
      (v-stack :width :fill :height :fill :gap 0.4
        (macro-header self ms armed)
        (scroll :width :fill :flex 1
          (v-stack :width :fill :gap 0.45
            (if (empty? ms)
              (box :width :fill :height 5.0 :h-align :center :v-align :center
                (button "+ add first macro" :debug-name "macro-module-add-first"
                  :width 12 :height 1.4 :font-size 9.0 :corner-radius 5
                  :background-color :mixer-control-bg :color :foreground
                  :on-click (lambda (event) (macro-add-slot! self))))
              (v-stack :gap 0.35
                (each (chunk-rows ms cards-per-row) |row|
                  (h-stack :gap 0.35
                    (each row |m| (macro-card self m))))))
            (when drawer-open
              (macro-mapping-drawer self ms armed))))))))

;; ── Tab icon (2×2 grid of macro knobs) ─────────────────────────────────────

(defwidget macro-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((ink (rgba 1 1 1 1)))
    (sdf/layer
      ;; Top-left knob (ring + pointer up-right)
      (sdf/stroke (sdf/translate -0.45 -0.45 (sdf/circle 0.32)) 0.11 ink)
      (sdf/fill (- (sdf/line -0.45 -0.45 -0.28 -0.62) 0.08) ink)
      ;; Top-right knob (ring + pointer down-right)
      (sdf/stroke (sdf/translate 0.45 -0.45 (sdf/circle 0.32)) 0.11 ink)
      (sdf/fill (- (sdf/line 0.45 -0.45 0.62 -0.28) 0.08) ink)
      ;; Bottom-left knob (ring + pointer up-left)
      (sdf/stroke (sdf/translate -0.45 0.45 (sdf/circle 0.32)) 0.11 ink)
      (sdf/fill (- (sdf/line -0.45 0.45 -0.62 0.28) 0.08) ink)
      ;; Bottom-right knob (ring + pointer right)
      (sdf/stroke (sdf/translate 0.45 0.45 (sdf/circle 0.32)) 0.11 ink)
      (sdf/fill (- (sdf/line 0.45 0.45 0.68 0.45) 0.08) ink))))

(def-kind macros
  :document ()
  :state ((selected-mid -1)
          (show-mappings false))
  :view macro-panel
  :icon "macro-tab-icon"
  :icon-fill '(0.18 0.78 0.48)
  :on-create macro-init-defaults)
