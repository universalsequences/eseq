;; alez.spore.fx — shader parts any look (or any defwidget) can use.
;;
;; Their names carry their own `fx/` prefix, as the `sdf/` primitives do, so
;; they read the same from every module once this one is imported.
;; Points are vec2, y up. A field is a signed distance: negative inside.

(module alez.spore.fx)

(import alez.spore.kit :refer (defpart))

;; ── Space ─────────────────────────────────────────────────────────────────

;; `p` turned counter-clockwise by `a` radians.
(defpart fx/rot (p a)
  (let ((c (cos a)) (s (sin a)))
    (vec2 (- (* c p.x) (* s p.y))
          (+ (* s p.x) (* c p.y)))))

;; The angle of `p` around the origin, 0..1.
(defpart fx/turn (p)
  (fract (/ (atan2 p.y p.x) 6.2832)))

;; ── Masks ─────────────────────────────────────────────────────────────────

;; Coverage of a field: 1 where it is below -soft or so, fading to 0 at 0.
(defpart fx/inside (d soft)
  (smoothstep (max soft 0.0001) 0.0 d))

;; A line of half-width `w` where `d` crosses 0.
(defpart fx/line (d w)
  (smoothstep w 0.0 (abs d)))

;; `n` dashes per unit of `t`, each on for the last `duty` of its cell.
(defpart fx/dash (t n &key (duty 0.55))
  (step (- 1.0 duty) (fract (* t n))))

;; A sine swell, 0..1, `rate` radians a second.
(defpart fx/pulse (rate)
  (+ 0.5 (* 0.5 (sin (* itime rate)))))

;; ── Fields ────────────────────────────────────────────────────────────────

(defpart fx/ball (p radius)
  (- (length p) radius))

(defpart fx/soft-box (p half radius)
  (- (length (+ (abs p) half)) radius))

;; Two fields melted together over `goo`: (distance, blend), where blend is
;; 0 away from the join and 0.5 in the middle of it.
(defpart fx/melt (a b goo &key (curve 2.73867596) (depth 0.36514))
  (let ((h (/ (max (- goo (abs (- a b))) 0.0) goo))
        (blend (* (pow h curve) 0.5)))
    (vec2 (- (min a b) (* blend goo depth)) blend)))

;; ── Texture ───────────────────────────────────────────────────────────────

;; Per-pixel film grain, 0..1.
(defpart fx/grain (p)
  (fract (* (sin (dot p (vec2 12.9898 78.233))) 43758.5453)))

;; Three octaves of noise that drift with `flow`.
(defpart fx/clouds (p flow)
  (+ (* 0.57 (perlin (vec3 p.x p.y flow)))
     (* 0.29 (perlin (vec3 (* p.x 2.03) (* p.y 2.03) (+ flow 7.1))))
     (* 0.14 (perlin (vec3 (* p.x 4.01) (* p.y 4.01) (+ flow 13.7))))))

;; ── Light ─────────────────────────────────────────────────────────────────

;; The unit normal of the surface whose height at a point is `(height p)`,
;; sampled `e` either side.
(defpart fx/normal (p e &fn (height fx/flat))
  (normalize (vec3 (- (height (+ p (vec2 e 0.0))) (height (- p (vec2 e 0.0))))
                   (- (height (+ p (vec2 0.0 e))) (height (- p (vec2 0.0 e))))
                   (* 2.0 e))))
(defpart fx/flat (p) (* 0.0 p.x))

;; A highlight on normal `n`, lit from `light`, seen from `eye`.
(defpart fx/sheen (n light eye at power)
  (pow (max (dot n (normalize (- (+ light eye) at))) 0.0) power))

;; ── Colour ────────────────────────────────────────────────────────────────

(defpart fx/black () (rgba 0 0 0 1))
(defpart fx/white () (rgba 1 1 1 1))

;; A smooth rainbow over t = 0..1, wrapping.
(defpart fx/spectrum (t)
  (rgba (+ 0.5 (* 0.5 (cos (* 6.2832 t))))
        (+ 0.5 (* 0.5 (cos (* 6.2832 (- t 0.333)))))
        (+ 0.5 (* 0.5 (cos (* 6.2832 (- t 0.667)))))
        1.0))

;; ── Painting ──────────────────────────────────────────────────────────────

;; `color` over the picture where `coverage` is 1. Where it is 0 the colour is
;; not used at all, so a layer's maths may blow up away from what it paints.
(defpart fx/over (under color coverage)
  (if (> coverage 0.0) (mix under color coverage) under))

;; `color` added as light, which also shows where nothing is painted yet.
(defpart fx/glow (under color amount)
  (rgba (+ under.rgb (* color.rgb amount))
        (max under.a (clamp amount 0.0 1.0))))

;; ── Probes ────────────────────────────────────────────────────────────────

;; A number drawn as a map: green below 0, violet above, a bright line at 0
;; and a faint one every 0.05.
(defpart fx/show (v)
  (let ((side (step 0.0 v))
        (depth (exp (* -5.0 (abs v))))
        (rings (fx/line (- (abs (- (fract (* v 20.0)) 0.5)) 0.5) 0.08))
        (zero (fx/line v 0.004))
        (tone (mix (rgba 0.10 0.75 0.42 1) (rgba 0.55 0.36 0.95 1) side)))
    (rgba (+ (* tone.rgb (- 1.0 (* 0.75 depth)) (- 1.0 (* 0.35 rings))) (vec3 zero zero zero))
          1.0)))
