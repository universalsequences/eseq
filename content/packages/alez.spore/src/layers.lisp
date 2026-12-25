;; alez.spore.layers — what a spore can be painted with.
;;
;; Each layer takes its geometry as options, so it works on any shape: `:d`
;; is the distance to the thing it paints, `:shape` the part that computes
;; one. The numbers left in the bodies are the original site's tuning; pull
;; one out as an option when you want to play with it.

(module alez.spore.layers)

(import alez.spore.kit :refer (defpart deflayer))
(import alez.spore.fx)

;; ── Halo: light leaking out from behind the body ──────────────────────────

;; One sheet of the halo, leaning out from the edge `d`. `turn` rotates where
;; it blurs, `lean` where it bulges.
(defpart spore/halo-sheet (under color p d
                           &key (turn 0.0) (lean 0.0) (spread 0.858)
                                (gain 1.0) (soft 0.0) (lift 0.0) (pull 0.0))
  (let ((blur-at (fx/rot (fx/rot p turn) 4.45296638))
        (blur (+ 0.03160681 (* spread (smoothstep 0.18312630 2.12578583 (abs blur-at.x)))))
        (lean-at (fx/rot p lean))
        (edge (mix (- (+ d 0.012
                         (* 0.31408204 (smoothstep -0.58240075 1.0 lean-at.y))
                         (* -0.07580193 (smoothstep -0.05356191 -0.88833774 lean-at.x)))
                      0.03849776)
                   (- (length p) 0.444)
                   0.01035726)))
    (fx/over under color
      (fx/inside (+ edge lift (* -1.0 pull blur)) (+ (* gain blur) soft)))))

(deflayer spore/halo (&key (p p) (d body-d) (light halo-light) (mid halo-mid) (base accent)
                           (spread 0.858) (mist 4.61298811))
  (let ((tint (mix (mix (mix light mid (smoothstep -0.07308520 0.13224017 p.x))
                        (mix mid base (smoothstep 1.0 -0.45954142 p.y))
                        (smoothstep 0.139 -0.249 (- d)))
                   light
                   (perlin (* (vec3 p.x p.y 0.033) mist))))
        (dim (light-shift (hue-shift tint -0.00647318) -0.054))
        (deep (light-shift dim -0.24227052))
        (outer (spore/halo-sheet under deep p d :spread spread
                 :turn -0.235 :lean 0.548 :lift -0.0151671))
        (middle (spore/halo-sheet outer dim p d :spread spread
                  :turn 1.987 :lean 1.0 :gain 0.8 :soft 0.08647207 :lift 0.03132231 :pull 0.01))
        (inner (spore/halo-sheet middle tint p d :spread spread
                 :gain 0.991 :soft 0.02096157 :lift 0.02735043)))
    ;; Only the band just outside the body; the skin covers the rest.
    (if (and (>= d 0.0) (<= d 0.25)) inner under)))

;; ── Skin: the gummy body ──────────────────────────────────────────────────

;; The skin's height at `q`: noise, a raised edge, and a dimple that follows
;; `light`. Its slope is what the light catches.
(defpart spore/skin-height (q light lumps &fn (shape body-at))
  (let ((at (- q (vec2 0.0 0.10137995)))
        (field (shape q))
        (dimple (smoothstep -0.08883869 0.111 (distance light (+ at (vec2 0.0 0.1)))))
        (relief (+ (perlin (vec3 (* at lumps) 3.1))
                   (smoothstep 1.02604116 -0.16277730 field.x)
                   (* 0.004 (fx/grain (- at light)))
                   (* 1.83424301 (smoothstep 0.00223781 0.21001577 field.x))
                   (* -1.54 dimple))))
    (mix (* -1.54 dimple) relief dimple)))

(deflayer spore/skin (&fn (shape body-at)
                      &key (p p) (light orb-light) (orb-d orb-d)
                           (ink ink) (matte matte) (stripe stripe) (rim rim-light) (gloss gloss) (edge accent)
                           (stripes 1.118) (density 9.68) (lumps 1.3335)
                           (spin 1.0) (grain 0.028) (shine 9.24) (glow 0.779))
  (let ((field (shape p))
        (d field.x)
        (to-orb (- p light))
        (near (length to-orb))

        ;; The outline runs from ink at the top left to the edge colour.
        (outline (mix ink edge
                   (clamp (- (smoothstep -0.126 0.334 p.x) (smoothstep -0.324 0.128 p.y)) 0.0 1.0)))

        ;; A rim light that turns slowly and leans toward the orb.
        (r (fx/rot p (* spin itime)))
        (rim-k (- (smoothstep 0.338 0.550
                    (mix (* 0.537 (pow (length (- r (+ light (vec2 0.42954918 0.10782578)))) 1.269))
                         (- (* -19.008 r.y) (- r.x 0.086))
                         (* -0.08857327 (- r.x 0.086))))))

        ;; The matte ground, shaded round the orb.
        (shade (* -32.5
                  (pow (* (smoothstep 0.01859365 0.28498537 near)
                          (smoothstep 0.07937141 -0.26268933 to-orb.y))
                       0.5)
                  (smoothstep -0.25562584 0.11866977 near)
                  (smoothstep -0.19477439 0.17952123 (- near))))
        (ground (mix (mix matte (fx/black) shade) rim rim-k))
        (ground (rgba ground.r ground.g ground.b 1.0))

        ;; Horizontal stripes that tighten as the orb drops.
        (wave (+ (smoothstep -0.491 0.796875 d)
                 (sin (* p.y (+ density (* 21.051 (clamp (- light.y) 0.0 1.0)))))))
        (edge-k (* -2.06613918
                   (- (* -6.31701205
                         (smoothstep (- (* -0.10546082 (smoothstep -0.717 0.608 (- p.y))) 0.007)
                                     0.15620022 d))
                      (* 4.0 (smoothstep 0.15922715 0.74132569 p.x)))))
        (striped (+ (mix (mix ground stripe (* stripes wave)) outline (+ edge-k rim-k))
                    (* grain (fx/grain p))))

        ;; Bands of that surface, ringing out from the orb.
        (banded (mix (mix outline (fx/black) (* 4.0 p.y))
                     striped
                     (smoothstep -0.011 0.341 (* 0.722 (abs (sin (* orb-d 3.878)))))))
        (stretched (mix banded edge (* glow (pow field.y 3.045))))

        ;; Light it by the slope of its height.
        (n (spore/skin-normal p light lumps
             (mix 0.01323295 0.03226913 (smoothstep 0.10670706 0.14649063 near))
             :shape shape))
        (sun (vec3 -0.78155520 0.42855978 0.30826620))
        (lambert (dot sun n))
        (lit (mix (mix stretched (fx/black) lambert)
                  (hue-shift gloss (* 0.3 lambert))
                  (fx/sheen n sun (vec3 -0.79387609 0.93661437 0.97632435) (vec3 p 1.0) shine))))
    (fx/over under lit (fx/inside d 0.012))))

;; The normal of `spore/skin-height` at `q`, sampled `e` either side.
(defpart spore/skin-normal (q light lumps e &fn (shape body-at))
  (let ((dx (vec2 e 0.0)) (dy (vec2 0.0 e)))
    (normalize
      (vec3 (- (spore/skin-height (+ q dx) light lumps :shape shape)
               (spore/skin-height (- q dx) light lumps :shape shape))
            (- (spore/skin-height (+ q dy) light lumps :shape shape)
               (spore/skin-height (- q dy) light lumps :shape shape))
            (* 2.0 e)))))

;; ── Glass: the orb ────────────────────────────────────────────────────────

;; The orb's height at `q`: a cap wrapped in noise.
(defpart spore/glass-height (q light)
  (let ((at (- q (vec2 0.0 0.10137995) (* light 0.90287982) (vec2 0.0 -0.10379716)))
        (l (length at))
        (cap (length (vec3 at.x at.y (* 6.30564819 (sqrt (max (- 0.02308850 (* l l)) 0.0))))))
        (fold (sin (* at.y 3.142)))
        (noise (perlin (* 0.82888889 (vec3 (* (cos (* at.x 6.283)) fold)
                                           (* (sin (* at.x 6.283)) fold)
                                           (cos (* at.y 3.142))))))
        (rim (* 3.05257270
                (smoothstep 0.07403901 0.00426043 (- l 0.02308850))
                (smoothstep -0.09235400 -0.16213197 (- (- l) 0.02308850)))))
    (mix (+ cap (* 5.1 noise)) l (mix rim 0.84992826 0.55561424))))

(defpart spore/glass-normal (q light e)
  (let ((dx (vec2 e 0.0)) (dy (vec2 0.0 e)))
    (normalize
      (vec3 (- (spore/glass-height (+ q dx) light) (spore/glass-height (- q dx) light))
            (- (spore/glass-height (+ q dy) light) (spore/glass-height (- q dy) light))
            (* 2.0 e)))))

(deflayer spore/glass (&key (p p) (d orb-d) (center orb-ball) (light orb-light)
                            (touch (vec2 press-x press-y)) (press press) (press-glow 0.3)
                            (deep accent) (body mint) (mist mist) (gum gum) (shade shade) (tint orb-tint)
                            (bands 32.0) (fog 8.5) (shine 32.0) (depth 0.775))
  (let ((to-orb (- p light))

        ;; A ball: its normal, and how much of it faces the light.
        (s (- p (* 0.614 center)))
        (n (normalize (vec3 s.x s.y (sqrt (max (- 0.01623662 (dot s s)) 0.0)))))
        (facing (dot n (vec3 (- -0.41926806 center.x) -0.57136863 -0.25608305)))

        ;; The gummy ring round the point the orb was grabbed.
        (swirl (perlin (* (vec3 to-orb.x to-orb.y 0.0) (* facing -0.29617282))))
        (ring (* press press-glow (+ facing 10.0)
                 (smoothstep 0.08493553 -0.51678648
                   (+ (distance p (+ touch light)) (* 2.58955133 swirl)))))

        ;; Bands wrapped round the ball.
        (uv (+ (* 1.366 (vec2 (- 0.5 (* 0.5 (/ (atan2 n.z n.x) 3.142)))
                              (- (/ (acos (clamp s.y -1.0 1.0)) 3.142))))
               (* -0.666 center)))
        (v (* -0.28005092
              (sin (* uv.y (+ ring bands)))
              (sin (* uv.x 0.39477504 (+ ring bands)))))
        (band (* (smoothstep 0.00063706 0.06763413 v)
                 (smoothstep -3.98022955 -3.91323248 (- v))))

        ;; Mist drifting inside.
        (m (* facing 1.16276189 (+ to-orb (vec2 0.041 -0.206))))
        (haze (clamp (* fog (perlin (vec3 (* m.x 1.09645545) m.y (* facing -0.16273871)))) 0.0 1.0))

        (banded (mix deep (mix body deep 0.571) band))
        (filled (mix banded (light-shift body -0.01371178) (* facing -1.22760887)))
        (misted (mix filled mist haze))
        (dimmed (mix misted (fx/black)
                  (* (smoothstep 0.74455437 0.30760190 facing) (- (length to-orb) 0.334))))
        (gummed (mix dimmed
                     (hue-shift (mix gum (fx/white) (smoothstep 0.34383059 1.73599121 (* 155.37308 swirl)))
                                0.051)
                     (clamp (* 3.8 ring) 0.0 1.3)))

        ;; A warm tint where the rim curves away: the slope of a smoothstep
        ;; of the distance, whose own slope is 1.
        (t (clamp (/ (+ d 0.06441598) 0.69220727) 0.0 1.0))
        (slope (/ (* 6.0 t (- 1.0 t)) 0.69220727))
        (glass (mix gummed tint (/ -0.088 (sqrt (+ 1.0 (* slope slope))))))

        ;; Light it by the slope of its height.
        (bump (spore/glass-normal p light 0.03693040))
        (sun (vec3 -0.36657824 -0.48536443 1.34052301))
        (hue (hue-shift glass (* -0.018 d)))
        (lit (mix hue
                  (mix (mix shade hue (max (dot bump sun) 0.0))
                       (fx/white)
                       (fx/sheen bump sun (vec3 2.31210437 -0.72250234 0.27676916) (vec3 p 0.0) shine))
                  depth))
        (glowing (fx/over under glass (fx/inside (+ d 0.05796533) 0.05282185))))
    (fx/over glowing lit (fx/inside (+ d 0.02400544) 0.00875453))))

;; ── Pin: the lock-on that marks a held spot ───────────────────────────────

(deflayer spore/pin (&key (p p) (at pin-pos) (orb orb-pos) (on pin)
                          (core pin-core) (ring pin-ring) (tether pin-tether)
                          (arcs 4.0) (ticks 12.0) (rate 1.0))
  (let ((to (- p at))
        (d (length to))
        (a (fx/turn to))
        (time (* itime rate))
        (beat (fx/pulse (* 6.0 rate)))

        ;; A hot core that breathes inside a soft glow.
        (heat (+ (smoothstep 0.010 0.0 (- d (* 0.005 (+ 1.0 beat))))
                 (* (exp (* -55.0 d)) (+ 0.35 (* 0.25 beat)))))

        ;; A reticle: arcs spin one way, ticks the other, and brackets turn
        ;; slowly outside them.
        (arc (* (fx/line (- d 0.042) 0.004) (step 0.45 (fract (+ (* a arcs) (* time 0.6))))))
        (tick (* (fx/line (- d 0.062) 0.0025) (step 0.7 (fract (- (* a ticks) (* time 0.35))))))
        (q (abs (fx/rot to (* time 0.8))))
        (h (* 0.078 (+ 1.0 (* 0.08 beat))))
        (bracket (* (fx/line (- (max q.x q.y) h) 0.0035)
                    (step (- h 0.024) (min q.x q.y))))

        ;; Dashes flowing from the pin to the orb.
        (ab (- orb at))
        (reach (max (length ab) 0.0001))
        (along (clamp (/ (dot to ab) (* reach reach)) 0.0 1.0))
        (dash (* (smoothstep 0.0035 0.0 (length (- p (+ at (* ab along)))))
                 (step 0.45 (fract (- (* along reach 45.0) (* time 4.0))))
                 (smoothstep 0.05 0.07 d)
                 (smoothstep 0.115 0.13 (distance p orb))
                 (smoothstep 0.0 0.02 reach)))

        (light (+ (* core heat)
                  (* ring (+ arc (* 0.8 tick) bracket))
                  (* tether dash)))
        (amount (* on (clamp (+ heat arc tick bracket dash) 0.0 1.0)))
        ;; Darken what is under it, so the light reads on the bright side.
        (dimmed (* under.rgb (- 1.0 (* on 0.6 (smoothstep 0.09 0.02 d))))))
    (rgba (+ dimmed (* light.rgb on)) (max under.a amount))))

;; ── More to play with ─────────────────────────────────────────────────────
;; Not in the original. Add one to the look's :layers to try it.

;; An oil-film rainbow sliding over a field, strongest at its edge.
(deflayer spore/film (&key (p p) (d body-d) (amount 0.5) (scale 6.0) (flow 0.15) (soft 0.012))
  (let ((swirl (fx/clouds (* p scale) (* itime flow)))
        (color (fx/spectrum (+ swirl (* d 5.0) (* itime flow 0.5))))
        (edge (smoothstep -0.16 0.0 d)))
    (fx/over under (rgba (+ under.rgb (* color.rgb amount (+ 0.15 edge))) under.a)
      (fx/inside d soft))))

;; Contour lines of a field, drifting outward.
(deflayer spore/contours (&key (d body-d) (color rim-light) (every 0.03) (width 0.1)
                               (drift 0.2) (amount 0.6) (reach 0.25))
  (let ((t (fract (- (/ d every) (* itime drift))))
        (line (smoothstep width 0.0 (min t (- 1.0 t)))))
    (fx/glow under color (* amount line (smoothstep reach 0.0 (abs d))))))

;; Rings that run out from a point, for as long as `on` is up.
(deflayer spore/ripples (&key (p p) (at orb-pos) (on press) (color rim-light)
                              (count 14.0) (rate 1.5) (reach 0.4) (amount 0.5))
  (let ((l (distance p at))
        (wave (pow (+ 0.5 (* 0.5 (sin (* 6.2832 (- (* l count) (* itime rate)))))) 6.0)))
    (fx/glow under color (* on amount wave (smoothstep reach 0.0 l)))))
