;; alez.spore.orb — the spore's look: a gummy four-lobed body with a glassy
;; orb in it. This is the file to play with.
;;
;; Save it and the running spore changes. Or press `look` on a Spore or Spores
;; tab to turn the :knobs live, then `save to file` to write them back here.
;;
;; To remix it: reorder or drop a layer, give one other options, paint one
;; twice, or write your own with `deflayer`. alez.spore.layers has the stock
;; ones, alez.spore.fx the parts they are made of, alez.spore.kit the rules.
;;
;; It began as the spores-next landing-page shader; the defaults are its look.

(module alez.spore.orb)

(import alez.spore.kit :refer (defpart deflayer deflook))
(import alez.spore.fx)
(import alez.spore.layers)

(export spore-orb frame-half)

;; How much of the spore the widget frames: half its height in spore units.
(defmacro frame-half () 0.4706)

;; ── Shape ─────────────────────────────────────────────────────────────────

;; The body at `q`: (distance, stretch). A ball melted into a soft box that
;; trails the orb, warped into four lobes as the orb travels. The stretch,
;; 0 to 0.5, is how deep in the melt the point is: the neck toward the orb.
(defpart body-at (q)
  (let ((melted (fx/melt (fx/ball q body-size)
                         (fx/soft-box (- q (* stick trail)) 0.02346636 (+ body-size 0.03478686))
                         (+ goo (* reach goo-pull))))
        (lobe (* reach reach lobes))
        (warp (* (- lobe 0.15687017)
                 (+ (lobe-at q.x q.y lobe) (lobe-at q.y q.x lobe)))))
    (vec2 (+ melted.x warp) melted.y)))

;; One pair of lobes, along `u`.
(defpart lobe-at (u v lobe)
  (let ((lo (+ 0.02948653 lobe)))
    (pow (smoothstep 0.12032101 -0.01682566
           (/ (* u u) (+ 0.45633351 (smoothstep lo (- lo 0.3) (* v v)))))
         1.69776166)))

;; ── Look ──────────────────────────────────────────────────────────────────

(deflook spore-look
  :size (24 12)

  ;; `orb-x`/`orb-y` move the orb, in spore units, y up. `press` lights the
  ;; ring round the grabbed point `press-x`/`press-y`, relative to the orb.
  ;; `pin` shows the held spot at `pin-x`/`pin-y`.
  :state (orb-x orb-y press-x press-y press pin-x pin-y pin)

  :knobs
  ((shape (body-size  0.11024 0.04 0.2)
          (orb-size   0.11361 0.03 0.2)
          (goo        0.176   0.02 0.6)
          (goo-pull   0.341   0 2)
          (lobes      0.651   0 4)
          (trail      0.92    0 1.6))
   (halo  (halo-light (rgba 0.894 0.867 1.000 1))
          (halo-mid   (rgba 0.902 0.863 0.953 1))
          (halo-spread 0.858  0 3)
          (halo-mist   4.613  0 20))
   (skin  (accent     (rgba 0.063 0.580 0.106 1))
          (ink        (rgba 0.039 0.039 0.039 1))
          (matte      (rgba 0.200 0.200 0.200 1))
          (stripe     (rgba 0.573 0.573 0.573 1))
          (rim-light  (rgba 0.812 0.969 0.902 1))
          (gloss      (rgba 0.922 0.898 1.000 1))
          (stripes    1.118  -2 4)
          (density    9.68    0 80)
          (lumps      1.3335  0 12)
          (rim-spin   1.0    -6 6)
          (grain      0.028   0 0.3)
          (shine      9.24    1 60))
   (glass (mint       (rgba 0.588 0.929 0.773 1))
          (mist       (rgba 0.886 0.875 0.875 1))
          (gum        (rgba 0.075 0.588 0.141 1))
          (shade      (rgba 0.200 0.200 0.200 1))
          (orb-tint   (rgba 1.000 0.000 0.000 1))
          (bands      32.0    0 200)
          (fog        8.5     0 30)
          (depth      0.775   0 1)
          (press-glow 0.3     0 2))
   (lock  (pin-core   (rgba 0.780 1.000 0.880 1))
          (pin-ring   (rgba 0.180 0.950 0.420 1))
          (pin-tether (rgba 0.420 1.000 0.700 1))
          (pin-rate   1.0     0 4)))

  :signals
  ((p         (* (vec2 x (- y)) (frame-half)))
   (stick     (vec2 orb-x orb-y))
   (reach     (length stick))
   (orb-pos   (* stick 1.01))
   (orb-light (* stick 1.11))
   (orb-ball  (* stick 1.64327))
   (pin-pos   (* (vec2 pin-x pin-y) 1.01))
   (body      (body-at p))
   (body-d    body.x)
   (orb-d     (fx/ball (- p orb-pos) orb-size)))

  :layers
  ((spore/halo  :spread halo-spread :mist halo-mist)
   (spore/skin  :shape body-at :stripes stripes :density density :lumps lumps
                :spin rim-spin :grain grain :shine shine)
   (spore/glass :bands bands :fog fog :depth depth :press-glow press-glow)
   (spore/pin   :rate pin-rate))

  :probes
  ((body    body-d)
   (orb     orb-d)
   (stretch body.y)
   (relief  (- (spore/skin-height p orb-light lumps :shape body-at) 1.0))))

;; The widget: the look with its live knobs plugged in.
(defmacro spore-orb (&rest props)
  `(alez.spore.orb/spore-look ,@props :look-dials (alez.spore.kit/live "spore-look")))
