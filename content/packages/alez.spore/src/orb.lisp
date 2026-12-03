;; alez.spore.orb — the spore: a gummy four-lobed body with a glassy orb in it.
;;
;; A port of the spores-next landing-page shader (src/lib/3D/spores-shader.ts
;; with its tuned spores-uniforms.ts), rewritten in the defwidget SDF DSL.
;; The orb is a joystick: `orb-x`/`orb-y` move it (spore units, the original
;; clamped them to about ±0.26), the body stretches after it through a smooth
;; union that gets gooier the further the orb travels, and `press` paints the
;; gummy noise ring around the point the orb was grabbed (`press-x`/`press-y`,
;; relative to the orb's centre). `pin` (0..1) shows the Shift pin at
;; `pin-x`/`pin-y` (spore units, like `orb-x`/`orb-y`).
;;
;; Recolouring: every colour lives in the palette block below, one macro per
;; tint. Change the rgba there; nothing else in the file holds a colour.

(module alez.spore.orb)

(export spore-orb frame-half)

;; ── Palette ─────────────────────────────────────────────────────────────

;; The halo: the soft glow around the body, a gradient between these two
;; across x, washed with noise toward `halo-light`.
(defmacro halo-light () '(rgba 0.894 0.867 1.000 1))
(defmacro halo-mid () '(rgba 0.902 0.863 0.953 1))

;; The accent: the body's green rim, the glow where the body stretches
;; toward the orb, and the bottom of the halo.
(defmacro accent () '(rgba 0.063 0.580 0.106 1))

;; The body's outline gradient runs from `body-ink` (top left) to `accent`.
(defmacro body-ink () '(rgba 0.039 0.039 0.039 1))
;; The body's matte surface between the lights.
(defmacro body-matte () '(rgba 0.200 0.200 0.200 1))
(defmacro body-stripe () '(rgba 0.573 0.573 0.573 1))
;; The body's rotating rim light.
(defmacro body-rim () '(rgba 0.812 0.969 0.902 1))
;; The specular sheen on the body (hue-shifted by the light angle).
(defmacro body-sheen () '(rgba 0.922 0.898 1.000 1))

;; The orb: its glass is `orb-mint` banded with `accent`, misted by
;; `orb-mist`, its gummy press ring `orb-green` washed toward white.
(defmacro orb-mint () '(rgba 0.588 0.929 0.773 1))
(defmacro orb-mist () '(rgba 0.886 0.875 0.875 1))
(defmacro orb-green () '(rgba 0.075 0.588 0.141 1))
(defmacro orb-shade () '(rgba 0.200 0.200 0.200 1))
;; A faint warm tint where the orb's rim curves away.
(defmacro orb-tint () '(rgba 1.000 0.000 0.000 1))

;; The pin (Shift while dragging): its hot core and glow, its spinning
;; reticle, and the energy tether that runs from it to the orb.
(defmacro pin-core () '(rgba 0.780 1.000 0.880 1))
(defmacro pin-ring () '(rgba 0.180 0.950 0.420 1))
(defmacro pin-tether () '(rgba 0.420 1.000 0.700 1))

;; ── Tunables ────────────────────────────────────────────────────────────

;; How much of the spore the widget frames: half its height in spore units.
(defmacro frame-half () 0.4706)
;; How bright the press ring paints at press = 1 (0 in the original site).
(defmacro press-gain () 0.3)

;; ── Geometry ────────────────────────────────────────────────────────────
;; All points are in spore space: origin at the body's centre, y up.

;; Rotate point `p` counter-clockwise by `a` (GLSL `p * rotate2D(a)`).
(defmacro rot (p a)
  `(let ((rot-p ,p) (rot-c (cos ,a)) (rot-s (sin ,a)))
     (vec2 (- (* rot-c rot-p.x) (* rot-s rot-p.y))
           (+ (* rot-s rot-p.x) (* rot-c rot-p.y)))))

;; Per-pixel grain in 0..1.
(defmacro grain (p)
  `(let ((grain-p ,p))
     (fract (* (sin (dot grain-p (vec2 12.9898 78.233))) 43758.5453))))

;; The body at point `q`: (distance, stretch). The distance is a circle at
;; the centre power-smooth-unioned with a rounded box that trails the orb,
;; plus a quartic warp that pulls four lobes out as the orb travels. The
;; stretch is how much of the union's blend this point is (0..0.5), which
;; lights the neck between the body and the orb.
(defmacro body-at (q)
  `(let ((bd-q ,q)
         (bd-circle (- (length bd-q) 0.11024076))
         (bd-box (- (length (+ (abs (- bd-q trail)) 0.02346636)) 0.14502762))
         (bd-h (/ (max (- smooth-k (abs (- bd-circle bd-box))) 0.0) smooth-k))
         (bd-m (* (pow bd-h 2.73867596) 0.5))
         (bd-x2 (* bd-q.x bd-q.x))
         (bd-y2 (* bd-q.y bd-q.y))
         (bd-lo (+ 0.02948653 lobe))
         (bd-lobe-x (smoothstep 0.12032101 -0.01682566
                      (/ bd-x2 (+ (smoothstep bd-lo (- bd-lo 0.3) bd-y2) 0.45633351))))
         (bd-lobe-y (smoothstep 0.12032101 -0.01682566
                      (/ bd-y2 (+ (smoothstep bd-lo (- bd-lo 0.3) bd-x2) 0.45633351))))
         (bd-warp (* (- lobe 0.15687017)
                     (+ (pow bd-lobe-x 1.69776166) (pow bd-lobe-y 1.69776166)))))
     (vec2 (+ (- (min bd-circle bd-box) (* bd-m smooth-k 0.36514)) bd-warp) bd-m)))

;; The pin's light at `p` (already scaled by the pin's strength by the
;; caller): (intensity, rgb) packed as rgba with the intensity in alpha.
(defmacro pin-light (p pin-at orb-at strength)
  `(let ((pl-p ,p)
         (pl-at ,pin-at)
         (pl-to (- pl-p pl-at))
         (pl-d (length pl-to))
         (pl-a (/ (atan2 pl-to.y pl-to.x) 6.2832))
         (pl-pulse (+ 0.5 (* 0.5 (sin (* itime 6.0)))))
         ;; A hot core that breathes, inside a soft glow.
         (pl-core (smoothstep 0.010 0.0 (- pl-d (* 0.005 (+ 1.0 pl-pulse)))))
         (pl-glow (* (exp (* -55.0 pl-d)) (+ 0.35 (* 0.25 pl-pulse))))
         ;; Four reticle arcs spinning one way, twelve ticks the other.
         (pl-arcs (* (smoothstep 0.004 0.0 (abs (- pl-d 0.042)))
                     (step 0.45 (fract (+ (* pl-a 4.0) (* itime 0.6))))))
         (pl-ticks (* (smoothstep 0.0025 0.0 (abs (- pl-d 0.062)))
                      (step 0.7 (fract (- (* pl-a 12.0) (* itime 0.35))))))
         ;; The tether: dashes flowing from the pin to the orb.
         (pl-ab (- ,orb-at pl-at))
         (pl-len (max (length pl-ab) 0.0001))
         (pl-t (clamp (/ (dot pl-to pl-ab) (* pl-len pl-len)) 0.0 1.0))
         (pl-line (length (- pl-p (+ pl-at (* pl-ab pl-t)))))
         (pl-tether (* (smoothstep 0.0035 0.0 pl-line)
                       (step 0.45 (fract (- (* pl-t pl-len 45.0) (* itime 4.0))))
                       (smoothstep 0.05 0.07 pl-d)
                       (smoothstep 0.115 0.13 (distance pl-p ,orb-at))
                       (smoothstep 0.0 0.02 pl-len)))
         ;; Lock-on brackets: the corners of a square that turns slowly and
         ;; breathes with the core.
         (pl-q (alez.spore.orb/rot pl-to (* itime 0.8)))
         (pl-h (* 0.078 (+ 1.0 (* 0.08 pl-pulse))))
         (pl-qa (abs pl-q))
         (pl-brackets (* (smoothstep 0.0035 0.0 (abs (- (max pl-qa.x pl-qa.y) pl-h)))
                         (step (- pl-h 0.024) (min pl-qa.x pl-qa.y))))
         (pl-rgb (+ (* (alez.spore.orb/pin-core) (+ pl-core pl-glow))
                    (* (alez.spore.orb/pin-ring) (+ pl-arcs (* 0.8 pl-ticks) pl-brackets))
                    (* (alez.spore.orb/pin-tether) pl-tether)))
         (pl-k (* ,strength (clamp (+ pl-core pl-glow pl-arcs pl-ticks pl-brackets pl-tether) 0.0 1.0))))
     (rgba (* pl-rgb.rgb ,strength) pl-k)))

;; How much the pin darkens what is under it (0..1), so its light reads on
;; the body's bright side.
(defmacro pin-shade (p pin-at strength)
  `(* ,strength 0.6 (smoothstep 0.09 0.02 (distance ,p ,pin-at))))

;; The orb's distance at `q`.
(defmacro orb-at (q)
  `(- (length (- ,q orb-pos)) 0.11361212))

;; The body's bump height at `q`: noise, the body's own edge and a dimple
;; that follows the orb. Its slope lights the body.
(defmacro body-height (q)
  `(let ((bh-q ,q)
         (bh-raw (- bh-q (vec2 0.0 0.10137995)))
         (bh-d (alez.spore.orb/body-at bh-q))
         (bh-dimple (smoothstep -0.08883869 0.111 (distance orb-light (+ bh-raw (vec2 0.0 0.1)))))
         (bh-surface (+ (perlin (vec3 (* bh-raw 1.33348200) 3.1))
                        (smoothstep 1.02604116 -0.16277730 bh-d.x)
                        (* (alez.spore.orb/grain (- bh-raw orb-light)) 0.004)
                        (* (smoothstep 0.00223781 0.21001577 bh-d.x) 1.83424301)
                        (* bh-dimple -1.54))))
     (mix (* bh-dimple -1.54) bh-surface bh-dimple)))

;; The orb's bump height at `q`: a sphere cap with noise wrapped round it.
(defmacro orb-height (q)
  `(let ((oh-q (- ,q (vec2 0.0 0.10137995)))
         (oh-d (- oh-q (+ (* orb-light 0.90287982) (vec2 0.0 -0.10379716))))
         (oh-l (length oh-d))
         (oh-cap (length (vec3 oh-d.x oh-d.y
                               (* (sqrt (max (- 0.02308850 (* oh-l oh-l)) 0.0)) 6.30564819))))
         (oh-sx (* (sin (* oh-d.x 6.283)) (sin (* oh-d.y 3.142))))
         (oh-cx (* (cos (* oh-d.x 6.283)) (sin (* oh-d.y 3.142))))
         (oh-noise (perlin (* (vec3 oh-cx oh-sx (cos (* oh-d.y 3.142))) 0.82888889)))
         (oh-rim (* (smoothstep 0.07403901 0.00426043 (- oh-l 0.02308850))
                    (smoothstep -0.09235400 -0.16213197 (- (- oh-l) 0.02308850))
                    3.05257270)))
     (mix (+ oh-cap (* oh-noise 5.1)) oh-l (mix oh-rim 0.84992826 0.55561424))))

;; The unit normal of height macro `height` at `p`, by central differences.
(defmacro slope-normal (height p e)
  `(let ((sn-p ,p) (sn-e ,e))
     (normalize (vec3 (- (,height (+ sn-p (vec2 sn-e 0.0))) (,height (- sn-p (vec2 sn-e 0.0))))
                      (- (,height (+ sn-p (vec2 0.0 sn-e))) (,height (- sn-p (vec2 0.0 sn-e))))
                      (* 2.0 sn-e)))))

;; Blinn-style specular: `n` against a light at `l` seen from `v`.
(defmacro sheen (n l v p z power)
  `(pow (max (dot ,n (normalize (- (+ ,l ,v) (vec3 ,p ,z)))) 0.0) ,power))

;; ── Layers ──────────────────────────────────────────────────────────────

;; The halo shadow's blur at `p` (rotated per layer), 0 off the halo band.
(defmacro halo-blur (p)
  `(let ((hb-p (alez.spore.orb/rot ,p 4.45296638)))
     (if halo (+ 0.03160681 (* (smoothstep 0.18312630 2.12578583 (abs hb-p.x)) 0.85775499)) 0.0)))

;; The halo shadow's distance at `p`, leaning the body's edge outward.
(defmacro halo-edge (p)
  `(let ((he-p ,p))
     (if halo
       (mix (- (+ body-d 0.012 (* (smoothstep -0.58240075 1.0 he-p.y) 0.31408204)
                  (* (smoothstep -0.05356191 -0.88833774 he-p.x) -0.07580193))
               0.03849776)
            (- (length b) 0.444)
            0.01035726)
       body-d)))

;; smoothstep from `edge` down to 0 that stays a clean step at edge 0.
(defmacro fade-in (edge d)
  `(smoothstep (max ,edge 0.0001) 0.0 ,d))

(defwidget spore-orb
  :width 24 :height 12
  :paint-margin 0.0
  :animates true
  :state (orb-x orb-y press-x press-y press pin-x pin-y pin)
  :shader
  (let ((b (* (vec2 x (- y)) (alez.spore.orb/frame-half)))
        ;; The joystick and everything that follows it.
        (pos (vec2 orb-x orb-y))
        (reach (length pos))
        (trail (* pos 0.92))
        (orb-pos (* pos 1.01))
        (orb-light (* pos 1.11))
        (sphere (* pos 1.64327))
        (smooth-k (+ 0.176 (* reach 0.341)))
        (lobe (* reach reach 0.651))
        (body (alez.spore.orb/body-at b))
        (body-d body.x)
        (orb-d (alez.spore.orb/orb-at b))
        (none (rgba 0 0 0 0))

        ;; ── Halo: three soft shadows of the body ──
        (halo (and (>= body-d 0.0) (<= body-d 0.25)))
        (halo-noise (if halo (perlin (* (vec3 b.x b.y 0.033) 4.61298811)) 0.0))
        (halo-color
          (if halo
            (mix (mix (mix (alez.spore.orb/halo-light) (alez.spore.orb/halo-mid) (smoothstep -0.07308520 0.13224017 b.x))
                      (mix (alez.spore.orb/halo-mid) (alez.spore.orb/accent) (smoothstep 1.0 -0.45954142 b.y))
                      (smoothstep 0.139 -0.249 (- body-d)))
                 (alez.spore.orb/halo-light)
                 halo-noise)
            none))
        (halo-deep (light-shift (light-shift (hue-shift halo-color -0.00647318) -0.054) -0.24227052))
        (halo-dim (light-shift (hue-shift halo-color -0.00647318) -0.054))
        (outer (mix none halo-deep
                 (alez.spore.orb/fade-in (alez.spore.orb/halo-blur (if halo (alez.spore.orb/rot b -0.235) b))
                          (+ (- (alez.spore.orb/halo-edge (if halo (alez.spore.orb/rot b 0.548) b)) 0.023) 0.00783290))))
        (blur-mid (alez.spore.orb/halo-blur (if halo (alez.spore.orb/rot b 1.987) b)))
        (middle (mix outer halo-dim
                  (alez.spore.orb/fade-in (+ (* blur-mid 0.8) 0.08647207)
                           (+ (- (alez.spore.orb/halo-edge (if halo (alez.spore.orb/rot b 1.0) b)) 0.010 (* blur-mid 0.010))
                              0.04132231))))
        (inner (mix middle halo-color
                 (alez.spore.orb/fade-in (+ (* (alez.spore.orb/halo-blur b) 0.991) 0.02096157)
                          (+ (alez.spore.orb/halo-edge b) 0.02735043))))

        ;; ── Body ──
        (near (<= body-d 0.05))
        (on-body (<= body-d 0.1))
        (outline (mix (alez.spore.orb/body-ink) (alez.spore.orb/accent)
                   (clamp (- (smoothstep -0.126 0.334 b.x) (smoothstep -0.324 0.128 b.y)) 0.0 1.0)))
        ;; A rim light that turns slowly with time and leans toward the orb.
        (rim-p (alez.spore.orb/rot b itime))
        (rim (* -1.0 (smoothstep 0.338 0.550
                       (mix (* (pow (length (- rim-p (+ orb-light (vec2 0.42954918 0.10782578)))) 1.269) 0.537)
                            (- (* rim-p.y -19.008) (- rim-p.x 0.086))
                            (* (- rim-p.x 0.086) -0.08857327)))))
        (to-orb (- b orb-light))
        (to-orb-l (length to-orb))
        (shadowed (mix (alez.spore.orb/body-matte) (rgba 0 0 0 1)
                    (* (pow (* (smoothstep 0.01859365 0.28498537 to-orb-l)
                               (smoothstep 0.07937141 -0.26268933 to-orb.y))
                            0.5)
                       (smoothstep -0.25562584 0.11866977 to-orb-l)
                       (smoothstep -0.19477439 0.17952123 (- to-orb-l))
                       -32.5)))
        (lit (if near (mix shadowed (alez.spore.orb/body-rim) rim) (rgba 1 1 1 1)))
        (lit-a (if near rim 1.0))
        (stripes (if near (+ (smoothstep -0.491 0.796875 body-d)
                             (sin (* b.y (+ 9.67991737 (* (clamp (- orb-light.y) 0.0 1.0) 21.051)))))
                   0.0))
        (shading (if near (* (- (* (smoothstep (- (* (smoothstep -0.717 0.608 (- b.y)) -0.10546082) 0.007)
                                               0.15620022 body-d)
                                   -6.31701205)
                                (* (smoothstep 0.15922715 0.74132569 b.x) 4.0))
                             -2.06613918)
                   0.0))
        (surface (if on-body
                   (+ (mix (mix (rgba lit.r lit.g lit.b 1.0) (alez.spore.orb/body-stripe) (* stripes 1.11771486))
                           outline
                           (+ shading lit-a))
                      (* (alez.spore.orb/grain b) 0.028))
                   (rgba 1 1 1 1)))
        (banded (if on-body
                  (mix (mix outline (rgba 0 0 0 1) (* b.y 4.0))
                       surface
                       (smoothstep -0.011 0.341 (* (abs (sin (* orb-d 3.878))) 0.722)))
                  (rgba 1 1 1 1)))
        (bump-e (mix 0.01323295 0.03226913 (smoothstep 0.10670706 0.14649063 (distance b orb-light))))
        (body-n (if on-body (alez.spore.orb/slope-normal alez.spore.orb/body-height b bump-e) (vec3 0.02828283 0.0 0.0)))
        (body-light (vec3 -0.78155520 0.42855978 0.30826620))
        (body-lambert (dot body-light body-n))
        (body-color
          (if on-body
            (mix (mix (mix banded (alez.spore.orb/accent) (* (pow body.y 3.045) 0.779))
                      (rgba 0 0 0 1)
                      body-lambert)
                 (hue-shift (alez.spore.orb/body-sheen) (* body-lambert 0.3))
                 (alez.spore.orb/sheen body-n body-light (vec3 -0.79387609 0.93661437 0.97632435) b 1.0 9.23999951))
            (alez.spore.orb/body-sheen)))
        (with-body (mix inner body-color (alez.spore.orb/fade-in (if (<= body-d 1.0) 0.012 0.0) body-d)))

        ;; ── Orb ──
        (sph (- b (* sphere 0.614)))
        (sph-z (sqrt (max (- 0.01623662 (* sph.x sph.x) (* sph.y sph.y)) 0.0)))
        (sph-n (normalize (vec3 sph.x sph.y sph-z)))
        (glass-uv (+ (* (vec2 (- 0.5 (* (/ (atan2 sph-n.z sph-n.x) 3.142) 0.5))
                              (- (/ (acos (clamp sph.y -1.0 1.0)) 3.142)))
                        1.366)
                     (* sphere -0.666)))
        (facing (if (<= orb-d 0.01)
                  (dot sph-n (vec3 (- -0.41926806 sphere.x) -0.57136863 -0.25608305))
                  0.0))
        (in-orb (<= orb-d 0.016))
        (orb-local (if in-orb to-orb (vec2 0.041 -0.206)))
        (swirl (if in-orb (perlin (* (vec3 to-orb.x to-orb.y 0.0) (* facing -0.29617282))) 0.0))
        (ring (if in-orb
                (* (smoothstep 0.08493553 -0.51678648
                     (+ (distance b (+ (vec2 press-x press-y) orb-light)) (* swirl 2.58955133)))
                   (+ facing 10.0)
                   press
                   (alez.spore.orb/press-gain))
                0.0))
        (gummy (clamp (* ring 3.8) 0.0 1.3))
        (band-v (* (sin (* glass-uv.y (+ ring 32.0)))
                   (sin (* glass-uv.x 0.39477504 (+ ring 32.0)))
                   -0.28005092))
        (band (* (smoothstep 0.00063706 0.06763413 band-v)
                 (smoothstep -3.98022955 -3.91323248 (- band-v))))
        (mist-p (* facing (* (+ orb-local (vec2 0.041 -0.206)) 1.16276189)))
        (glass
          (mix (mix (mix (mix (mix (alez.spore.orb/accent) (mix (alez.spore.orb/orb-mint) (alez.spore.orb/accent) 0.571) band)
                              (light-shift (alez.spore.orb/orb-mint) -0.01371178)
                              (* facing -1.22760887))
                         (alez.spore.orb/orb-mist)
                         (clamp (* (perlin (vec3 (* mist-p.x 1.09645545) mist-p.y (* facing -0.16273871))) 8.5)
                                0.0 1.0))
                    (rgba 0 0 0 1)
                    (* (smoothstep 0.74455437 0.30760190 facing) (- (length orb-local) 0.334)))
               (hue-shift (mix (alez.spore.orb/orb-green) (rgba 1 1 1 1)
                               (smoothstep 0.34383059 1.73599121 (* swirl 2.58955133 60.0)))
                          0.051)
               gummy))
        ;; The orb's rim curvature: the slope of smoothstep(edge) of its
        ;; distance, which is 1 per unit, so the normal's z is analytic.
        (rim-t (clamp (/ (+ orb-d 0.06441598) 0.69220727) 0.0 1.0))
        (rim-slope (/ (* 6.0 rim-t (- 1.0 rim-t)) 0.69220727))
        (glass-lit (if in-orb
                     (mix glass (alez.spore.orb/orb-tint) (* -0.088 (/ 1.0 (sqrt (+ 1.0 (* rim-slope rim-slope))))))
                     (rgba 1 1 1 1)))
        (with-glow (mix with-body glass-lit (alez.spore.orb/fade-in 0.05282185 (+ orb-d 0.05796533))))
        (orb-n (if (<= orb-d 0.1) (alez.spore.orb/slope-normal alez.spore.orb/orb-height b 0.03693040) (vec3 0.035 0.0 0.0)))
        (orb-light-dir (vec3 -0.36657824 -0.48536443 1.34052301))
        (orb-hue (hue-shift glass-lit (* orb-d -0.018)))
        (orb-color
          (if (<= orb-d 0.0)
            (mix orb-hue
                 (mix (mix (alez.spore.orb/orb-shade) orb-hue (max (dot orb-n orb-light-dir) 0.0))
                      (rgba 1 1 1 1)
                      (alez.spore.orb/sheen orb-n orb-light-dir (vec3 2.31210437 -0.72250234 0.27676916) b 0.0 32.0))
                 0.77463689)
            (rgba 0 0 0 1)))
        ;; The layers above compose premultiplied (fading toward clear
        ;; scales colour with alpha); the widget pipeline blends straight.
        (body-out (mix with-glow orb-color (alez.spore.orb/fade-in 0.00875453 (+ orb-d 0.02400544))))
        ;; The pin, added light over everything (premultiplied).
        (pin-at (* (vec2 pin-x pin-y) 1.01))
        (pin-glow (alez.spore.orb/pin-light b pin-at orb-pos pin))
        (shaded (* body-out.rgb (- 1.0 (alez.spore.orb/pin-shade b pin-at pin))))
        (spore (rgba (+ shaded pin-glow.rgb) (max body-out.a pin-glow.a))))
    (rgba (/ spore.rgb (max spore.a 0.0001)) spore.a)))
