;; Rossler Fold Sequencer Device (docs/sequencer-devices-spec.md)
;; Coupled 3D Rossler strange attractor + wavefolded orbital rhythm generator.
;; Orbits smoothly in the x-y plane emitting folded orbital triggers, then
;; periodically erupts in dramatic Z-axis chaotic spikes that automatically
;; fire pitch-climbing high-speed flam clusters and a matching `spike` mod lane.

(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param speed    @default 10.0 @min 0.5 @max 35.0          @mod true @mod-mode additive)
(param chaos    @default 5.70 @min 2.5 @max 9.00          @mod true @mod-mode additive)
(param spike_hz @default 28.0 @min 4.0 @max 64.0 @unit hz @mod true @mod-mode additive)
(param range_st @default 12.0 @min 0.0 @max 36.0 @unit st @mod true @mod-mode additive)
(param excite   @default 0.40 @min 0.0 @max 1.00          @mod true @mod-mode additive)
(param fold     @default 1.60 @min 1.0 @max 4.00          @mod true @mod-mode additive)

(make-history rx)
(make-history ry)
(make-history rz)
(make-history seeded)
(make-history prev_fold)
(make-history prev_burst)

(def is_seeded (gt (read-history seeded) 0.5))
(def _wseed (write-history seeded 1.0))

(def trig_on (gt trigger 0.5))
(def x0 (gswitch is_seeded (read-history rx) 1.2))
(def y0 (gswitch is_seeded (read-history ry) 0.4))
(def z0 (gswitch is_seeded (read-history rz) 0.2))

;; Incoming step triggers nudge x & z to excite spikes on musical boundaries.
(def kick (* trig_on (mod excite)))
(def xp (+ x0 (* kick 2.4)))
(def zp (+ z0 (* kick 0.8)))

;; Rossler system: dx = -y - z, dy = x + a*y, dz = b + z*(x - c)
(def a 0.2)
(def b 0.2)
(def c (clip (mod chaos) 2.0 10.0))
(def dt (/ (max (mod speed) 0.1) (max samplerate 1.0)))

(def dx (- (- 0.0 y0) zp))
(def dy (+ xp (* a y0)))
(def dz (+ b (* zp (- xp c))))

(def x1 (clip (+ xp (* dx dt)) -22.0 22.0))
(def y1 (clip (+ y0 (* dy dt)) -22.0 22.0))
(def z1 (clip (+ zp (* dz dt)) 0.0 35.0))

(def _wx (write-history rx x1))
(def _wy (write-history ry y1))
(def _wz (write-history rz z1))

;; Normalized continuous orbital & spike modulation signals (0..1).
(def orbit_norm (clip (+ 0.5 (/ x1 24.0)) 0.0 1.0))
(def spike_norm (clip (/ z1 18.0) 0.0 1.0))

;; Wavefolded x signal emits smooth orbital triggers on rising zero crossings.
(def folded (sin (* x1 0.35 (max (mod fold) 0.5))))
(def prev_f (read-history prev_fold))
(def _wpf (write-history prev_fold folded))
(def orbit_pulse (* (gte folded 0.0) (lt prev_f 0.0)))

;; When Rossler z spikes above threshold, fire a high-speed cluster whose rate
;; tracks spike height!
(def in_spike (gt z1 3.5))
(def burst_rate (* (max (mod spike_hz) 2.0) (+ 0.4 (* 0.8 spike_norm))))
(def br (phasor burst_rate trig_on))
(def prev_b (read-history prev_burst))
(def _wpb (write-history prev_burst br))
(def spike_pulse (* (lt (- br prev_b) -0.5) in_spike))

(def pulse (min (+ orbit_pulse (+ spike_pulse trig_on)) 1.0))

;; Pitch orbits smoothly around 0 st, then climbs sharply during Z spikes!
(def orbit_st (* (/ x1 12.0) (mod range_st)))
(def spike_st (* spike_norm (mod range_st) 0.85))
(def note_st (clip (+ orbit_st spike_st) -36.0 36.0))

(def vel_out (clip (+ 0.30 (* 0.45 orbit_norm) (* 0.45 spike_norm)) 0.12 1.0))
(def dur_out (gswitch in_spike (clip (* 0.35 (- 1.1 spike_norm)) 0.08 0.5) 0.85))

(out pulse      1 @modulator 1 @name trig  @role trigger)
(out note_st    2 @modulator 2 @name note  @role note)
(out vel_out    3 @modulator 3 @name vel   @role velocity)
(out dur_out    4 @modulator 4 @name dur   @role duration)
(out orbit_norm 5 @modulator 5 @name orbit @role mod)
(out spike_norm 6 @modulator 6 @name spike @role mod)
