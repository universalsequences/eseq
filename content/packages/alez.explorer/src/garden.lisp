;; alez.explorer.garden — Synplant-inspired SDF timbral garden widget.
;;
;; Renders the live population of explored synth patches as an organic spore
;; network radiating from the target sample seed at (0, 0). Closer buds have
;; higher perceptual fitness; tendrils connect children to their parent patch
;; (or basin roots to the target core), tinted by synthesis basin.

(module alez.explorer.garden)

(export explorer-garden explorer-tab-icon)

;; ── Helpers ────────────────────────────────────────────────────────────────

;; Polynomial smooth minimum (Inigo Quilez), blending organic stems together.
(defmacro smin (a b k)
  `(let ((sm-a ,a)
         (sm-b ,b)
         (sm-k ,k)
         (sm-h (clamp (+ 0.5 (* 0.5 (/ (- sm-b sm-a) sm-k))) 0.0 1.0)))
     (- (mix sm-b sm-a sm-h) (* sm-k sm-h (- 1.0 sm-h)))))

;; Distance from point `p` to line segment `a`..`b` with a gentle botanical bow.
(defmacro tendril-dist (p a b phase)
  `(let ((td-a ,a)
         (td-b ,b)
         (td-pa (- ,p td-a))
         (td-ba (- td-b td-a))
         (td-len2 (max (dot td-ba td-ba) 0.0001))
         (td-h (clamp (/ (dot td-pa td-ba) td-len2) 0.0 1.0))
         (td-perp (vec2 (- td-ba.y) td-ba.x))
         (td-bow (* (sin (* td-h 3.14159265)) 0.055 (sin ,phase)))
         (td-pt (+ td-a (* td-ba td-h) (* td-perp td-bow))))
     (length (- ,p td-pt))))

;; Straight segment distance (used for the active morph bridge).
(defmacro seg-dist (p a b)
  `(let ((sd-a ,a)
         (sd-b ,b)
         (sd-pa (- ,p sd-a))
         (sd-ba (- sd-b sd-a))
         (sd-h (clamp (/ (dot sd-pa sd-ba) (max (dot sd-ba sd-ba) 0.0001)) 0.0 1.0)))
     (length (- sd-pa (* sd-ba sd-h)))))

;; Basin palette (4 luminous synth-basin hues, repeating mod 4).
(defmacro basin-rgb (b)
  `(let ((br-m (floor-mod (round ,b) 4.0)))
     (if (< br-m 0.5)
       (vec3 0.20 0.92 0.62)          ;; 0: bioluminescent mint
       (if (< br-m 1.5)
         (vec3 1.00 0.72 0.30)        ;; 1: warm amber
         (if (< br-m 2.5)
           (vec3 0.26 0.76 0.98)      ;; 2: electric cyan
           (vec3 0.76 0.52 0.99)))))) ;; 3: orchid violet

;; ── Garden SDF Widget ──────────────────────────────────────────────────────

(defwidget explorer-garden
  :width 12 :height 6
  :paint-margin 0.0
  :animates true
  :state (node-count
          selected-idx
          evolving
          has-target
          morph-active
          morph-ax morph-ay
          morph-bx morph-by
          morph-t
          (nodes-x :floats 64)
          (nodes-y :floats 64)
          (nodes-fit :floats 64)
          (nodes-basin :floats 64)
          (nodes-parent :floats 64))
  :shader
  (let ((p (vec2 x y))
        (r (length p))
        (angle (atan2 p.y p.x))

        ;; ── Deep botanical field & concentric fitness rings ───────────────
        (vignette (smoothstep 1.45 0.08 r))
        (bg-base (mix (vec3 0.045 0.052 0.068) (vec3 0.078 0.095 0.122) vignette))
        (ring1 (smoothstep 0.009 0.001 (abs (- r 0.28))))
        (ring2 (smoothstep 0.009 0.001 (abs (- r 0.56))))
        (ring3 (smoothstep 0.009 0.001 (abs (- r 0.84))))
        (axis-x (smoothstep 0.005 0.0005 (abs p.y)))
        (axis-y (smoothstep 0.005 0.0005 (abs p.x)))
        (grid-fade (smoothstep 0.92 0.12 r))
        (grid-ink (+ (* (+ ring1 (* 0.85 ring2) (* 0.65 ring3)) 0.14)
                     (* (+ axis-x axis-y) grid-fade 0.055)))
        ;; Expanding sonar ripple while actively evolving.
        (ripple-r (fract (* itime 0.34)))
        (ripple-ring (* evolving
                        (smoothstep 0.038 0.0 (abs (- r (* ripple-r 0.94))))
                        (- 1.0 ripple-r)
                        0.28))
        (field-rgb (+ bg-base
                      (* (vec3 0.32 0.54 0.62) grid-ink)
                      (* (vec3 0.22 0.92 0.64) ripple-ring)))

        ;; ── Pass 1: Organic smooth-unioned tendrils ───────────────────────
        ;; Accumulates (tint.r, tint.g, tint.b, min_stem_dist).
        (stems
          (sdf/fold (i node-count 64) (acc (vec4 0.0 0.0 0.0 10.0))
            (let ((bx (nodes-x i))
                  (by (nodes-y i))
                  (fit (clamp (nodes-fit i) 0.0 1.0))
                  (par (nodes-parent i))
                  (ax (if (>= par 0.0) (nodes-x par) 0.0))
                  (ay (if (>= par 0.0) (nodes-y par) 0.0))
                  (phase (+ (* i 1.91) (* itime 0.55)))
                  (d-seg (alez.explorer.garden/tendril-dist p (vec2 ax ay) (vec2 bx by) phase))
                  (thick (+ 0.0045 (* 0.0055 fit)))
                  (d-stem (- d-seg thick))
                  (d-next (alez.explorer.garden/smin acc.w d-stem 0.045))
                  (w (exp (* -26.0 (max d-seg 0.0))))
                  (col (alez.explorer.garden/basin-rgb (nodes-basin i)))
                  (glow (* w (+ 0.12 (* 0.24 fit)))))
              (vec4 (+ acc.x (* col.x glow))
                    (+ acc.y (* col.y glow))
                    (+ acc.z (* col.z glow))
                    d-next))))

        (stem-core (smoothstep 0.010 -0.002 stems.w))
        (stem-rgb (+ (* stems.xyz 0.72)
                     (* (+ (vec3 0.16 0.30 0.32) (* stems.xyz 0.9)) stem-core 0.55)))

        ;; ── Pass 2: Glowing spore buds + selected reticle ─────────────────
        ;; Accumulates additive/blended bud radiance (r, g, b, coverage).
        (buds
          (sdf/fold (i node-count 64) (acc (vec4 0.0 0.0 0.0 0.0))
            (let ((bpos (vec2 (nodes-x i) (nodes-y i)))
                  (fit (clamp (nodes-fit i) 0.0 1.0))
                  (is-sel (if (< (abs (- i selected-idx)) 0.5) 1.0 0.0))
                  (pulse (+ 1.0 (* 0.06 (sin (+ (* itime 2.6) (* i 1.3))))))
                  (rad (* (+ 0.020 (* 0.025 fit) (* 0.011 is-sel)) pulse))
                  (d (- (length (- p bpos)) rad))
                  (col (alez.explorer.garden/basin-rgb (nodes-basin i)))
                  ;; Soft outer bioluminescent aura (kept subtle so sibling buds stay distinct)
                  (aura (* (exp (* -24.0 (max d 0.0))) (+ 0.14 (* 0.22 fit) (* 0.28 is-sel))))
                  ;; Crisp glassy membrane body
                  (body (smoothstep 0.007 -0.004 d))
                  ;; Bright specular inner nucleus
                  (nuc (smoothstep (* rad 0.50) 0.0 (length (- (- p bpos) (vec2 (* -0.22 rad) (* -0.22 rad))))))
                  ;; Rotating dashed reticle around the selected bud
                  (ang (atan2 (- p.y bpos.y) (- p.x bpos.x)))
                  (ret-r (+ rad 0.024))
                  (ret-ring (smoothstep 0.006 0.001 (abs (- (length (- p bpos)) ret-r))))
                  (ret-dash (smoothstep -0.15 0.25 (sin (+ (* ang 4.0) (* itime 2.2)))))
                  (reticle (* is-sel ret-ring (+ 0.35 (* 0.65 ret-dash))))
                  (bud-col (+ (* col (+ aura (* body 0.78)))
                              (* (vec3 0.96 0.99 1.0) (+ (* body nuc 0.52) (* reticle 0.95)))))
                  (cov (clamp (+ (* body 0.92) (* reticle 0.85)) 0.0 1.0)))
              (vec4 (+ acc.x bud-col.x)
                    (+ acc.y bud-col.y)
                    (+ acc.z bud-col.z)
                    (max acc.w cov)))))

        ;; ── Target Sample Seed Core at (0, 0) ─────────────────────────────
        (seed-pulse (+ 1.0 (* (if (> evolving 0.5) 0.09 0.03) (sin (* itime 2.6)))))
        (seed-rad (* (if (> has-target 0.5) 0.064 0.088) seed-pulse))
        (seed-wobble (* 0.0025 (sin (+ (* angle 4.0) (* itime 1.3)))))
        (d-seed (- (- r seed-rad) seed-wobble))
        (seed-halo (exp (* -11.0 (max d-seed 0.0))))
        (seed-body (smoothstep 0.008 -0.004 d-seed))
        (seed-rim (smoothstep 0.010 0.001 (abs d-seed)))
        (seed-spec (smoothstep 0.044 0.0 (length (- p (vec2 -0.020 -0.022)))))
        (seed-tint (if (> has-target 0.5)
                     (vec3 0.24 0.90 0.68)
                     (vec3 0.42 0.56 0.72)))
        (seed-rgb (+ (* seed-tint (* seed-halo (if (> has-target 0.5) 0.40 0.24)))
                     (* (mix (vec3 0.08 0.16 0.20) seed-tint 0.48) seed-body)
                     (* (vec3 0.92 0.98 0.96) (+ (* seed-body seed-spec 0.55) (* seed-rim 0.58)))))

        ;; ── Live Morph Bridge (when dragging between two buds) ────────────
        (ma (vec2 morph-ax morph-ay))
        (mb (vec2 morph-bx morph-by))
        (mpos (mix ma mb (clamp morph-t 0.0 1.0)))
        (d-mseg (alez.explorer.garden/seg-dist p ma mb))
        (m-line (* morph-active (smoothstep 0.012 0.002 d-mseg)))
        (m-glow (* morph-active (exp (* -22.0 (max d-mseg 0.0))) 0.55))
        (d-morb (- (length (- p mpos)) 0.030))
        (m-orb (* morph-active (smoothstep 0.008 -0.004 d-morb)))
        (m-orb-halo (* morph-active (exp (* -18.0 (max d-morb 0.0))) 0.65))
        (morph-rgb (+ (* (vec3 0.96 0.86 0.48) (+ m-line m-glow))
                      (* (vec3 1.00 0.98 0.88) (+ m-orb m-orb-halo))))

        ;; ── Composite ─────────────────────────────────────────────────────
        (base-and-stems (+ field-rgb stem-rgb))
        (with-seed (mix base-and-stems (+ base-and-stems seed-rgb) (clamp (+ seed-body (* seed-halo 0.75)) 0.0 1.0)))
        (with-buds (+ (* with-seed (- 1.0 (* buds.w 0.35))) buds.xyz))
        (final-rgb (clamp (+ with-buds morph-rgb) (vec3 0.0 0.0 0.0) (vec3 1.0 1.0 1.0))))
    (rgba final-rgb.x final-rgb.y final-rgb.z 1.0)))

;; ── Tab Icon: a glowing botanical spore network ────────────────────────────

(defwidget explorer-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((ink (rgba 1 1 1 1))
        (p (vec2 x y))
        (core (- (length p) 0.24))
        (b1 (- (length (- p (vec2 0.48 -0.34))) 0.14))
        (b2 (- (length (- p (vec2 -0.50 -0.22))) 0.12))
        (b3 (- (length (- p (vec2 0.16 0.52))) 0.13))
        (buds (min b1 (min b2 b3)))
        (ring (- (length p) 0.62)))
    (sdf/layer
      (sdf/stroke ring 0.075 (rgba 1 1 1 0.55))
      (sdf/fill core ink)
      (sdf/fill buds ink))))
