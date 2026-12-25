;; alez.spore.tweak — the panel that turns a look while it runs.
;;
;; (tweak-panel "spore-look") lists what a `deflook` declared: its layers, to
;; hide or see alone; its probes; and its knobs. Save writes the turned knobs
;; into the look's source file, and reset drops them. Clicking a turned
;; knob's name puts that one back.

(module alez.spore.tweak)

(import alez.spore.kit :as kit)

(export tweak-panel)

;; The colour knob whose picker is open, as (look knob), and the picker's
;; hue, kept while the colour is grey.
(defstate picking (list))
(defstate hue 0)

(def note (text &optional (color :dim) (width 8))
  (label text :width width :font-size 8.5 :color color :bg :transparent :truncate true))

(def switch (key text on act)
  (button text :key key :debug-name key :height 1.0 :font-size 8.2 :corner-radius 4
    :active (if on 1 0)
    :background-color :mixer-control-bg :active-background-color (rgba 0.35 0.65 0.95 0.22)
    :color :dim :active-color :foreground :border-color :transparent
    :on-click (lambda (event) (act))))

(def heading (text)
  (label text :font-size 8.5 :bold true :color :fg :bg :transparent))

;; ── Knobs ─────────────────────────────────────────────────────────────────

;; The knob's name, bright once turned; a click puts it back.
(def knob-name (look spec)
  (let ((turned (kit/tweaked? look spec)))
    (label spec.name :width 8 :font-size 8.5 :bg :transparent :truncate true
      :color (if turned :ui-accent-blue :dim)
      :on-click (lambda (event) (kit/reset-knob! look spec)))))

(def number-row (look spec)
  (let ((value (kit/knob-value look spec)))
    (h-stack :width :fill :gap 0.4 :align :center
      (knob-name look spec)
      (hslider :debug-name (str "look-knob-" spec.name) :width 13
        :value value :min spec.min :max spec.max :fill :ui-accent-blue
        :on-change (lambda (v) (kit/set-knob! look spec v)))
      (note (str (/ (round (* value 1000)) 1000)) :fg 5))))

(def set-hsva! (look spec h s v a)
  (let ((rgb (hsv->rgb h s v)))
    (do (set! hue h)
        (kit/set-knob! look spec (append rgb (list a))))))

(def color-row (look spec)
  (let ((color (kit/knob-value look spec))
        (id (list look spec.name))
        (open (= picking (list look spec.name)))
        (hsv (rgb->hsv (nth color 0) (nth color 1) (nth color 2))))
    (v-stack :width :fill :gap 0.3
      (h-stack :width :fill :gap 0.4 :align :center
        (knob-name look spec)
        (box :debug-name (str "look-knob-" spec.name)
          :width 13 :height 0.95 :corner-radius 4 :background-color color
          :border-width 1 :border-color (if open :fg :border-dim)
          :on-click (lambda (event)
            (do (set! hue (first hsv))
                (set! picking (if open (list) id))))))
      (when open
        (color-picker :debug-name "look-color-picker" :width 26 :height 7
          :h (if (> (nth hsv 1) 0) (first hsv) hue) :s (nth hsv 1) :v (nth hsv 2) :a (nth color 3)
          :on-change (lambda (h s v a) (set-hsva! look spec h s v a)))))))

(def knob-row (look spec)
  (subtree :key (str "look-" look "-" spec.name)
    (if spec.color (color-row look spec) (number-row look spec))))

;; ── Layers and probes ─────────────────────────────────────────────────────

(def layer-row (look i name)
  (h-stack :width :fill :gap 0.4 :align :center
    (note name (if (kit/layer-shown? look i) :fg :dimmer) 13)
    (switch (str "look-solo-" i) "solo" (kit/soloed? look i)
      (lambda () (kit/toggle-solo! look i)))
    (switch (str "look-hide-" i) "hide" (not (kit/layer-shown? look i))
      (lambda () (kit/toggle-mute! look i)))))

(def probe-row (look probes)
  (wrap :width :fill :gap 0.3 :row-gap 0.3
    (map (lambda (i)
           (switch (str "look-probe-" (nth probes i)) (nth probes i)
             (= (kit/probing look) (+ i 1))
             (lambda () (kit/probe! look (+ i 1)))))
         (range 0 (len probes)))))

;; ── Saving ────────────────────────────────────────────────────────────────

(def save! (look)
  (let ((path (get (kit/look-named look) :path))
        (saved (look-file-save path look (kit/edits look))))
    (if (= saved true)
      (do (kit/adopt-tweaks! look)
          (status (str "Saved " look " to " path)))
      (status (str "Not saved: " saved)))))

(def panel-header (look)
  (let ((turned (len (kit/edits look))))
    (h-stack :width :fill :gap 0.4 :align :center
      (label (if (> turned 0) (str turned " changed") "look")
        :flex 1 :font-size 9.5 :bold true :color :fg :bg :transparent)
      (when (> turned 0)
        (switch "look-reset" "reset" false (lambda () (kit/reset-look! look))))
      (when (> turned 0)
        (switch "look-save" "save to file" true (lambda () (save! look)))))))

;; ── Panel ─────────────────────────────────────────────────────────────────

(def groups-of (specs)
  (reduce (lambda (acc spec)
            (if (empty? (filter (lambda (g) (= g spec.group)) acc))
              (append acc (list spec.group))
              acc))
          (list) specs))

(def tweak-panel (name)
  (let ((look (kit/look-named name)))
    (box :key (str "look-panel-" name) :debug-name "look-panel"
      :width 29 :height :fill :padding 0.6 :corner-radius 6 :background-color :bg
      (v-stack :width :fill :height :fill :gap 0.5
        (subtree :key (str "look-header-" name) (panel-header name))
        (scroll :width :fill :flex 1
          (v-stack :width :fill :gap 0.35
            (heading "layers")
            (map (lambda (i) (layer-row name i (nth look.layers i))) (range 0 (len look.layers)))
            (heading "see only")
            (probe-row name look.probes)
            (map (lambda (group)
                   (v-stack :width :fill :gap 0.35
                     (heading group)
                     (map (lambda (spec) (knob-row name spec))
                          (filter (lambda (s) (= s.group group)) look.knobs))))
                 (groups-of look.knobs))))))))
