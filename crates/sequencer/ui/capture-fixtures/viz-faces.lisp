;; alez.viz faces capture (docs/defwidget-array-states-spec.md): every
;; visualizer of content/packages/alez.viz/src/faces.lisp drawn from fixed
;; lists, since a capture has no audio for the live feeds the Viz tab gives
;; them. Each is a 2-D defwidget reading array states in its fragment shader.
;;
;;   metal_seq capture --script crates/sequencer/ui/capture-fixtures/viz-faces.lisp \
;;     --buffer faces --width 1400 --height 1050 --out /tmp/viz-faces.png

(capture-project
  (track :sampler :name "Kick" :steps (0 4 8 12))
  (track :sampler :name "Hat" :steps (2 6 10 14 15)))

(import alez.viz.faces :as f)
(import eseq.kinds :refer (track tracks))

(def wave (map (lambda (i) (* 0.8 (sin (* i 0.05)) (cos (* i 0.007)))) (range 512)))
(def spectrum (map (lambda (i) (* (/ (- 48 i) 48) (+ 0.55 (* 0.45 (sin (* i 0.9)))))) (range 48)))
(def fall (map (lambda (i) (let ((row (floor (/ i 64))) (bin (mod i 64)))
                             (max 0 (- 1 (* 0.12 (abs (- bin (+ 20 (* 12 (sin (* row 0.4)))))))))))
               (range 2048)))
(def events (list (list -1 0 7.5 0 1) (list -1 1 7.0 12 0.8) (list -1 2 6.0 -7 1)
                  (list -1 0 5.5 3 0.6) (list -1 3 4.0 19 1) (list -1 1 2.0 -12 0.9)))

(def lane (t)
  (f/lane-face :key (str "lane-" t.index) :track t :width 80 :height 2
               :gate (map (lambda (s) (if s.active 1 0)) t.steps)
               :vel (map (lambda (s) s.velocity) t.steps)
               :pitch (map (lambda (s) s.transpose) t.steps)))

(effect-buffer "*faces*"
  (v-stack :gap 0.4 :padding 1
    (f/scope-face :key "scope" :gain 1 :thickness 0.03 :wave wave :width 80 :height 5)
    (h-stack :gap 1
      (f/bars-face :key "bars" :bins spectrum :width 50 :height 6)
      (f/ring-face :key "ring" :bins spectrum :wave wave :width 14 :height 6))
    (h-stack :gap 1
      (f/fall-face :key "fall" :spec fall :width 39 :height 6)
      (f/events-face :key "events" :now 8 :window 8 :ev events :width 40 :height 6))
    (each (tracks) |t| (lane t))))
