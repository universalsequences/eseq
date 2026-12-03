;; alez.explorer.engine — Hot-reloadable Lisp exploration orchestrator.
;;
;; All creative synthesis-exploration rules live here and can be edited live
;; without recompiling Rust:
;;   - `start-match!`: screen preset bank + modal seed -> 4-basin CMA-ES
;;   - `start-sprout!`: plant the selected/morphed bud -> 4 themed 360° branches
;;     (Tight, Timbre Drift, Shape Drift, Wild Cousin) with diversity budding
;;   - `start-blend-target!`: keep your current patch DNA and drop a 2nd sample
;;     to crossbreed across 4 hybrid blend weights in ONE parallel render pass!
;;
;; Heavy work (10-thread `.dylib` rendering, FFT/STFT perceptual scoring,
;; DGenAnalysis modal extraction, CMA-ES covariance math) runs through thin
;; Rust primitives (`explorer-prepare-pool`, `explorer-prepare-target`,
;; `explorer-eval-batch`, `explorer-cma-*`).

(module alez.explorer.engine)

(import alez.explorer.layout :refer (layout-branching-tree pack-garden-arrays))
(import eseq.kinds :refer (explorer))

(export start-match!
        start-recreate!
        recreate-current-target!
        start-sprout!
        start-blend-target!
        stop-exploration!
        select-bud!
        morph-buds!
        audition-target!
        audition-synth!
        apply-active-patch!
        save-active-sound!)

(def max-garden-nodes 64)

;; ── Small Pure Helpers ─────────────────────────────────────────────────────

(def in-list? (xs item)
  (reduce (lambda (found x) (or found (= x item))) false xs))

(def clamp-num (x lo hi)
  (max lo (min hi x)))

;; Lightweight deterministic LCG + Box-Muller Gaussian for Lisp mutations.
(def rng-next (seed)
  (let ((next (- (+ (* seed 1664525) 1013904223)
                 (* (floor (/ (+ (* seed 1664525) 1013904223) 4294967296)) 4294967296))))
    (list next (clamp-num (/ next 4294967296.0) 0.000001 0.999999))))

(def rng-gauss (seed)
  (let ((r1 (rng-next seed))
        (r2 (rng-next (nth r1 0)))
        (u1 (nth r1 1))
        (u2 (nth r2 1))
        (g (* (sqrt (* -2.0 (log u1))) (cos (* 6.283185307 u2)))))
    (list (nth r2 0) g)))

;; Active optimizable parameter schema respecting Lock / Focus role brushes.
(def active-param-schema (all-params)
  (let ((locked explorer.locked-params)
        (focus explorer.focus-params)
        (has-focus (> (len focus) 0)))
    (filter
      (lambda (p)
        (let ((nm (get p :name)))
          (and (< (get p :min) (get p :max))
               (not (in-list? locked nm))
               (if has-focus
                 (in-list? focus nm)
                 (and (not (get p :discrete))
                      (not (get p :gain))
                      (not (get p :expressive)))))))
      all-params)))

(def discrete-param-names (all-params)
  (map (lambda (p) (get p :name))
       (filter (lambda (p) (get p :discrete)) all-params)))

(def current-param-dict (all-params)
  (explorer-params-merge
    (dict)
    (map (lambda (p) (list (get p :name) (get p :value))) all-params)))

(def params->z (pmap schema)
  (map (lambda (p)
         (let ((v (explorer-params-get pmap (get p :name) (get p :default))))
           (explorer-param-to-z v (get p :min) (get p :max) (get p :unit))))
       schema))

(def z->params (base-params z schema)
  (explorer-params-merge
    base-params
    (map (lambda (i)
           (let ((p (nth schema i)))
             (list (get p :name)
                   (explorer-param-from-z (nth z i) (get p :min) (get p :max) (get p :unit)))))
         (range (len schema)))))

(def z-distance (za zb)
  (let ((n (len za)))
    (if (<= n 0)
      0.0
      (let ((sq (reduce (lambda (acc i)
                          (let ((d (- (nth za i) (nth zb i))))
                            (+ acc (* d d))))
                        0.0
                        (range n))))
        (sqrt (/ sq n))))))

(def min-z-distance (z history)
  (if (= (len history) 0)
    1.0
    (reduce (lambda (best h) (min best (z-distance z h))) 999.0 history)))

;; Sort indices `0..(len scores)` ascending by `(nth scores i)`.
(def argsort-asc (scores)
  (reduce
    (lambda (sorted idx)
      (let ((v (nth scores idx)))
        (let ((pos (reduce (lambda (p k)
                             (if (>= p 0) p (if (< v (nth scores (nth sorted k))) k -1)))
                           -1
                           (range (len sorted)))))
          (if (< pos 0)
            (append sorted (list idx))
            (append (map (lambda (k) (nth sorted k)) (range pos))
                    (list idx)
                    (map (lambda (k) (nth sorted k)) (range pos (len sorted))))))))
    (list)
    (range (len scores))))

;; ── Modal Seeding Rule (Editable in Lisp!) ─────────────────────────────────

(def apply-modal-seed (pmap target all-params pitch-roles decay-roles)
  (let ((f0 (get target :pitch-hz))
        (fstart (get target :start-hz))
        (decay-ms (get target :decay-ms))
        (drop-ms (* (get target :drop-slow-s) 1000.0))
        (sweep-st (if (> f0 1.0) (* 12.0 (/ (log (max 1.0 (/ fstart f0))) (log 2.0))) 0.0)))
    (explorer-params-merge
      pmap
      (reduce
        (lambda (pairs p)
          (let ((nm (get p :name))
                (unit (get p :unit))
                (lo (get p :min))
                (hi (get p :max)))
            (cond
              ((and (in-list? pitch-roles nm) (= unit "Hz") (<= lo f0) (>= hi f0))
               (append pairs (list (list nm f0))))
              ((and (in-list? pitch-roles nm) (or (= unit "st") (= unit "semitones")) (> sweep-st 2.0))
               (append pairs (list (list nm (clamp-num sweep-st lo hi)))))
              ((and (in-list? decay-roles nm) (= unit "ms") (> decay-ms 10.0))
               (let ((target-t (if (> hi 1000.0) decay-ms (max 15.0 drop-ms))))
                 (append pairs (list (list nm (clamp-num target-t lo hi))))))
              (else pairs))))
        (list)
        all-params))))

;; ── Session State Helpers on Instance `self` ───────────────────────────────

(def free-runners! (sess)
  (when sess
    (let ((runners (get sess :runners)))
      (when runners
        (map (lambda (r)
               (let ((cid (get r :cma-id)))
                 (when (and cid (> cid 0))
                   (explorer-cma-free cid))))
             runners)))))

(def best-node-index (nodes)
  (let ((n (len nodes)))
    (if (<= n 0)
      -1
      (reduce (lambda (best i)
                (if (< (get (nth nodes i) :total-loss)
                       (get (nth nodes best) :total-loss))
                  i
                  best))
              0
              (range n)))))

(def publish-garden! (self sess nodes status status-msg preview-best?)
  (let ((target (get sess :target))
        (laid (layout-branching-tree
                nodes
                (if target (get target :brightness) 0.35)
                (if target (get target :decay-ms) 300.0)))
        (packed (pack-garden-arrays laid))
        (best-idx (best-node-index laid))
        (cur-sel-id (get sess :selected-id))
        (sel-idx (let ((found (reduce (lambda (acc i)
                                        (if (>= acc 0)
                                          acc
                                          (if (= (get (nth laid i) :id) cur-sel-id) i -1)))
                                      -1
                                      (range (len laid)))))
                   (if (>= found 0) found best-idx)))
        (sel-node (if (and (>= sel-idx 0) (< sel-idx (len laid))) (nth laid sel-idx) nil))
        (next-sess (merge sess
                     :nodes laid
                     :selected-id (if sel-node (get sel-node :id) nil)
                     :active-params (if sel-node (get sel-node :params) (get sess :active-params)))))
    (do
      (set! self.session next-sess)
      (set! self.status status)
      (set! self.status-message status-msg)
      (set! self.node-count (get packed :count))
      (set! self.nodes-x (get packed :x))
      (set! self.nodes-y (get packed :y))
      (set! self.nodes-fit (get packed :fit))
      (set! self.nodes-basin (get packed :basin))
      (set! self.nodes-parent (get packed :parent))
      (set! self.selected-idx (if (>= sel-idx 0) sel-idx -1))
      (when sel-node
        (set! self.selected-label (get sel-node :label))
        (set! self.best-band-db (get sel-node :band-db))
        (set! self.best-mr (get sel-node :mr-stft)))
      (when (and preview-best? sel-node)
        (host-command "explorer-preview-params"
          (dict :track (get next-sess :track)
                :params (get sel-node :params)
                :force-snapshot true
                :trigger false
                :pitch-hz (if target (get target :pitch-hz) 110.0)
                :decay-ms (if target (get target :decay-ms) 300.0))))
      next-sess)))

;; ── Multi-Basin Streaming CMA-ES Loop (Driven by Async Batch Callbacks!) ───

;; Compute scalar objective for one runner from a multi-target batch item.
;; Supports single-target match (`blend-w = 0`), dual-target hybrid (`0 < blend-w < 1`),
;; and optional anchor pull toward the starting seed patch!
(def runner-loss (runner item z)
  (let ((tscores (get item :targets))
        (bw (get runner :blend-weight))
        (anchor-w (get runner :anchor-weight))
        (base-z (get runner :anchor-z))
        (t0 (if (>= (len tscores) 1) (get (nth tscores 0) :total) (get item :total)))
        (t1 (if (>= (len tscores) 2) (get (nth tscores 1) :total) t0))
        (spec-loss (if (> bw 0.0)
                     (+ (* (- 1.0 bw) t0) (* bw t1))
                     t0))
        (anchor-pen (if (and (> anchor-w 0.0) base-z)
                      (* anchor-w (z-distance z base-z))
                      0.0)))
    (+ spec-loss anchor-pen)))

(def prune-garden (nodes runners)
  (if (<= (len nodes) max-garden-nodes)
    nodes
    (let ((root-ids (map (lambda (r) (get r :root-id)) runners))
          (roots (filter (lambda (nd) (in-list? root-ids (get nd :id))) nodes))
          (others (filter (lambda (nd) (not (in-list? root-ids (get nd :id)))) nodes))
          (order (argsort-asc (map (lambda (nd) (get nd :total-loss)) others)))
          (room (max 0 (- max-garden-nodes (len roots))))
          (kept (map (lambda (k) (nth others (nth order k)))
                     (range (min room (len order))))))
      (append roots kept))))

(def step-evolution! (self run-token gen total-gens)
  (let ((sess self.session))
    (when (and sess (= (get sess :run-token) run-token))
      (if (>= gen total-gens)
        (let ((nodes (get sess :nodes))
              (best-i (best-node-index nodes))
              (bn (if (>= best-i 0) (nth nodes best-i) nil))
              (msg (if bn
                     (str (len nodes) " buds · best "
                          (/ (round (* (get bn :band-db) 100.0)) 100.0) " dB / "
                          (/ (round (* (get bn :mr-stft) 1000.0)) 1000.0) " MR")
                     (str (len nodes) " buds ready"))))
          (do
            (free-runners! sess)
            (publish-garden! self (merge sess :runners (list)) nodes "ready" msg false)))
        ;; Ask all runners in one combined parallel batch!
        (let ((runners (get sess :runners))
              (schema (get sess :schema))
              (asked
                (reduce
                  (lambda (acc r)
                    (let ((flat-z (nth acc 0))
                          (flat-maps (nth acc 1))
                          (ranges (nth acc 2))
                          (start (len flat-maps))
                          (zs (explorer-cma-ask (get r :cma-id)))
                          (base (get r :base-params))
                          (maps (map (lambda (z) (z->params base z schema)) zs)))
                      (list (append flat-z zs)
                            (append flat-maps maps)
                            (append ranges (list (list start (+ start (len maps))))))))
                  (list (list) (list) (list))
                  runners))
              (flat-z (nth asked 0))
              (flat-maps (nth asked 1))
              (ranges (nth asked 2))
              (target (get sess :target))
              (target-ids (get sess :eval-target-ids)))
          (host-command "explorer-eval-batch"
            (dict :pool-id (get sess :pool-id)
                  :targets target-ids
                  :candidates flat-maps
                  :pitch-hz (get target :pitch-hz)
                  :gate-frames (get target :gate-frames)
                  :total-frames (get target :total-frames)
                  :callback
                  (lambda (res)
                    (let ((cur self.session))
                      (when (and cur (= (get cur :run-token) run-token))
                        (if (not (get res :ok))
                          (do
                            (free-runners! cur)
                            (set! self.status "error")
                            (set! self.error (get res :error)))
                          (let ((items (get res :results))
                                (updated
                                  (reduce
                                    (lambda (acc r-idx)
                                      (let ((new-runners (nth acc 0))
                                            (nodes (nth acc 1))
                                            (next-id (nth acc 2))
                                            (runner (nth runners r-idx))
                                            (rng (nth ranges r-idx))
                                            (start (nth rng 0))
                                            (end (nth rng 1))
                                            (r-zs (map (lambda (k) (nth flat-z k)) (range start end)))
                                            (r-losses (map (lambda (k)
                                                             (runner-loss runner (nth items k) (nth flat-z k)))
                                                           (range start end))))
                                        (do
                                          (explorer-cma-tell (get runner :cma-id) r-zs r-losses)
                                          (let ((order (argsort-asc r-losses))
                                                (best-rel (nth order 0))
                                                (best-tot (nth r-losses best-rel))
                                                (improved (< best-tot (get runner :best-loss)))
                                                (bud-cnt (get runner :bud-count))
                                                (want-diverse (and (not improved)
                                                                   (< bud-cnt 7)
                                                                   (or (< gen 3) (= (- gen (* (floor (/ gen 2)) 2)) 1))))
                                                (pick-rel
                                                  (cond
                                                    (improved best-rel)
                                                    (want-diverse
                                                      (let ((top-k (min (len order) (max 2 (floor (/ (len order) 2)))))
                                                            (hist (get runner :bud-z-history)))
                                                        (reduce (lambda (best-idx k)
                                                                  (let ((cand (nth order k)))
                                                                    (if (> (min-z-distance (nth r-zs cand) hist)
                                                                           (min-z-distance (nth r-zs best-idx) hist))
                                                                      cand
                                                                      best-idx)))
                                                                (nth order 0)
                                                                (range top-k))))
                                                    (else -1))))
                                            (if (< pick-rel 0)
                                              (list (append new-runners (list runner)) nodes next-id)
                                              (let ((g-idx (+ start pick-rel))
                                                    (sc (nth items g-idx))
                                                    (picked-loss (nth r-losses pick-rel))
                                                    (nid next-id)
                                                    (par-id (get runner :last-best-id))
                                                    (new-node (dict :id nid
                                                                    :parent-id par-id
                                                                    :basin-idx (get runner :basin-idx)
                                                                    :label (str (get runner :tag) " · gen " (+ gen 1))
                                                                    :x 0.0 :y 0.0 :fitness 0.5
                                                                    :total-loss picked-loss
                                                                    :band-db (get sc :band-db)
                                                                    :mr-stft (get sc :mr-stft)
                                                                    :brightness (get sc :brightness)
                                                                    :decay-ms (get sc :decay-ms)
                                                                    :params (nth flat-maps g-idx)))
                                                    (next-runner (merge runner
                                                                   :best-loss (if improved best-tot (get runner :best-loss))
                                                                   :last-best-id (if improved nid par-id)
                                                                   :bud-count (+ bud-cnt 1)
                                                                   :bud-z-history (append (get runner :bud-z-history)
                                                                                          (list (nth r-zs pick-rel))))))
                                                (list (append new-runners (list next-runner))
                                                      (append nodes (list new-node))
                                                      (+ next-id 1))))))))
                                    (list (list) (get cur :nodes) (get cur :next-id))
                                    (range (len runners))))
                                (next-runners (nth updated 0))
                                (pruned-nodes (prune-garden (nth updated 1) next-runners))
                                (next-id (nth updated 2))
                                (best-i (best-node-index pruned-nodes))
                                (bn (if (>= best-i 0) (nth pruned-nodes best-i) nil))
                                (msg (str "Gen " (+ gen 1) "/" total-gens " · " (len pruned-nodes) " buds"
                                          (if bn
                                            (str " · best " (/ (round (* (get bn :band-db) 100.0)) 100.0) " dB")
                                            ""))))
                            (do
                              (publish-garden!
                                self
                                (merge cur :runners next-runners :next-id next-id)
                                pruned-nodes
                                "evolving"
                                msg
                                false)
                              (step-evolution! self run-token (+ gen 1) total-gens))))))))))))))

;; Launch CMA-ES runners from a list of seed specs:
;; each seed is `(dict :basin-idx :label :tag :sigma :blend-weight :anchor-weight :params :score)`.
(def launch-runners! (self sess run-token seeds total-gens pop-per-basin)
  (let ((schema (get sess :schema))
        (salt (- (floor (explorer-now-ms)) (* (floor (/ (explorer-now-ms) 65536)) 65536)))
        (built
          (reduce
            (lambda (acc i)
              (let ((nodes (nth acc 0))
                    (runners (nth acc 1))
                    (sd (nth seeds i))
                    (pmap (get sd :params))
                    (sc (get sd :score))
                    (x0 (params->z pmap schema))
                    (cid (explorer-cma-new x0 (get sd :sigma) pop-per-basin (+ 1009 (* i 97) salt)))
                    (node (dict :id i
                                :parent-id nil
                                :basin-idx (get sd :basin-idx)
                                :label (get sd :label)
                                :x 0.0 :y 0.0 :fitness 0.5
                                :total-loss (get sc :total)
                                :band-db (get sc :band-db)
                                :mr-stft (get sc :mr-stft)
                                :brightness (get sc :brightness)
                                :decay-ms (get sc :decay-ms)
                                :params pmap))
                    (runner (dict :basin-idx (get sd :basin-idx)
                                  :tag (get sd :tag)
                                  :root-id i
                                  :last-best-id i
                                  :base-params pmap
                                  :cma-id cid
                                  :best-loss (get sc :total)
                                  :bud-count 1
                                  :bud-z-history (list x0)
                                  :blend-weight (get sd :blend-weight)
                                  :anchor-weight (get sd :anchor-weight)
                                  :anchor-z x0)))
                (list (append nodes (list node))
                      (append runners (list runner)))))
            (list (list) (list))
            (range (len seeds))))
        (init-nodes (nth built 0))
        (runners (nth built 1))
        (next-sess (merge sess
                     :runners runners
                     :next-id (len init-nodes)
                     :selected-id nil)))
    (do
      (publish-garden! self next-sess init-nodes "evolving"
        (str "Evolving " (len runners) " branches across " (len schema) " knobs…")
        true)
      (step-evolution! self run-token 0 total-gens))))

;; ── Recipe 1: Fresh 4-Basin Sample Match ───────────────────────────────────

(def start-match! (self path name)
  (let ((prev self.session)
        (token (+ (if prev (get prev :run-token) 0) 1)))
    (do
      (free-runners! prev)
      (host-command "explorer-cancel" (dict))
      (set! self.status "analyzing")
      (set! self.error "")
      (set! self.blend-target-name "")
      (set! self.status-message "Preparing synth & analyzing sample…")
      (set! self.session (merge (if prev prev (dict)) :run-token token :runners (list)))
      (host-command "explorer-prepare-pool"
        (dict :callback
          (lambda (pool-res)
            (let ((cur self.session))
              (when (and cur (= (get cur :run-token) token))
                (if (not (get pool-res :ok))
                  (do (set! self.status "error") (set! self.error (get pool-res :error)))
                  (do
                    (set! self.instrument-name (get pool-res :display-name))
                    (set! self.status-message (str "Analyzing sample for " (get pool-res :display-name) "…"))
                    (host-command "explorer-prepare-target"
                      (dict :path path :name name :callback
                        (lambda (tgt-res)
                          (let ((cur2 self.session))
                            (when (and cur2 (= (get cur2 :run-token) token))
                              (if (not (get tgt-res :ok))
                                (do (set! self.status "error") (set! self.error (get tgt-res :error)))
                                (let ((all-params (get pool-res :params))
                                      (schema (active-param-schema all-params))
                                      (discrete (discrete-param-names all-params))
                                      (probed (get pool-res :probed-roles))
                                      (pitch-roles explorer.pitch-params)
                                      (decay-roles explorer.decay-params)
                                      (cur-pmap (current-param-dict all-params))
                                      (presets (append (list (dict :name "Current" :params cur-pmap))
                                                       (get pool-res :presets)))
                                      (cands (reduce
                                               (lambda (acc pr)
                                                 (let ((nm (get pr :name))
                                                       (pm (explorer-params-merge cur-pmap (get pr :params)))
                                                       (ms (apply-modal-seed pm tgt-res all-params pitch-roles decay-roles)))
                                                   (append acc
                                                           (list (dict :name nm :base nm :params pm)
                                                                 (dict :name (str nm " · modal") :base nm :params ms)))))
                                               (list)
                                               presets))
                                      (sess (dict :run-token token
                                                  :pool-id (get pool-res :pool-id)
                                                  :track (get pool-res :track)
                                                  :instrument-name (get pool-res :instrument-name)
                                                  :display-name (get pool-res :display-name)
                                                  :all-params all-params
                                                  :schema schema
                                                  :discrete discrete
                                                  :presets (get pool-res :presets)
                                                  :probed-roles probed
                                                  :target tgt-res
                                                  :blend-target nil
                                                  :eval-target-ids (list (get tgt-res :target-id))
                                                  :nodes (list)
                                                  :runners (list))))
                                  (do
                                    (set! self.session sess)
                                    (set! self.target-name (get tgt-res :title))
                                    (set! self.pitch-hz (get tgt-res :pitch-hz))
                                    (set! self.start-hz (get tgt-res :start-hz))
                                    (set! self.decay-ms (get tgt-res :decay-ms))
                                    (set! self.status "screening")
                                    (set! self.status-message (str "Screening " (len cands) " preset & modal basins…"))
                                    (host-command "explorer-eval-batch"
                                      (dict :pool-id (get pool-res :pool-id)
                                            :targets (list (get tgt-res :target-id))
                                            :candidates (map (lambda (c) (get c :params)) cands)
                                            :pitch-hz (get tgt-res :pitch-hz)
                                            :gate-frames (get tgt-res :gate-frames)
                                            :total-frames (get tgt-res :total-frames)
                                            :callback
                                            (lambda (eval-res)
                                              (let ((cur3 self.session))
                                                (when (and cur3 (= (get cur3 :run-token) token))
                                                  (if (not (get eval-res :ok))
                                                    (do (set! self.status "error") (set! self.error (get eval-res :error)))
                                                    (let ((scores (get eval-res :results))
                                                          (order (argsort-asc (map (lambda (s) (get s :total)) scores)))
                                                          (tags (list "B1" "B2" "B3" "B4"))
                                                          (picked
                                                            (reduce
                                                              (lambda (acc idx)
                                                                (let ((seeds (nth acc 0))
                                                                      (seen (nth acc 1)))
                                                                  (if (>= (len seeds) 4)
                                                                    acc
                                                                    (let ((c (nth cands idx))
                                                                          (base (get c :base)))
                                                                      (if (in-list? seen base)
                                                                        acc
                                                                        (let ((b (len seeds)))
                                                                          (list (append seeds
                                                                                        (list (dict :basin-idx b
                                                                                                    :label (get c :name)
                                                                                                    :tag (nth tags b)
                                                                                                    :sigma 0.16
                                                                                                    :blend-weight 0.0
                                                                                                    :anchor-weight 0.0
                                                                                                    :params (get c :params)
                                                                                                    :score (nth scores idx))))
                                                                                (append seen (list base)))))))))
                                                              (list (list) (list))
                                                              order)))
                                                      (launch-runners! self cur3 token (nth picked 0) 16 8))))))))))))))))))))))))))

;; ── Recipe 2: 4-Branch 360° Sprout Around Selected Patch ───────────────────

(def mutate-seed-z (base-z schema pitch-roles decay-roles branch-idx amp seed-in)
  (reduce
    (lambda (acc k)
      (let ((rng-s (nth acc 0))
            (zs (nth acc 1))
            (p (nth schema k))
            (nm (get p :name))
            (is-pd (or (in-list? pitch-roles nm) (in-list? decay-roles nm)))
            (w (cond
                 ((= branch-idx 1) (if is-pd 0.35 1.25))  ;; Timbre Drift
                 ((= branch-idx 2) (if is-pd 1.45 0.45))  ;; Shape Drift
                 (else 1.15)))                            ;; Wild Cousin
            (rg (rng-gauss rng-s))
            (z-new (clamp-num (+ (nth base-z k) (* (nth rg 1) amp w)) 0.0 1.0)))
        (list (nth rg 0) (append zs (list z-new)))))
    (list seed-in (list))
    (range (len schema))))

(def start-sprout! (self)
  (let ((sess self.session))
    (if (or (= sess nil) (= (get sess :pool-id) nil) (= (get sess :active-params) nil))
      (status "Explore a sample and select a bud before sprouting")
      (let ((token (+ (get sess :run-token) 1))
            (all-params (get sess :all-params))
            (schema (active-param-schema all-params))
            (probed (get sess :probed-roles))
            (pitch-roles explorer.pitch-params)
            (decay-roles explorer.decay-params)
            (seed-pmap (get sess :active-params))
            (base-z (params->z seed-pmap schema))
            (target (get sess :target))
            (rng0 (+ (floor (explorer-now-ms)) 9713))
            ;; Candidate 0 is exact selected seed; 4 mutations each for branches 1..3.
            (gen-cands
              (reduce
                (lambda (acc bspec)
                  (let ((b-idx (nth bspec 0))
                        (amp (nth bspec 1)))
                    (reduce
                      (lambda (st _)
                        (let ((m (mutate-seed-z base-z schema pitch-roles decay-roles b-idx amp (nth st 0))))
                          (list (nth m 0)
                                (append (nth st 1)
                                        (list (dict :basin-idx b-idx
                                                    :params (z->params seed-pmap (nth m 1) schema)))))))
                      acc
                      (range 4))))
                (list rng0 (list (dict :basin-idx 0 :params seed-pmap)))
                (list (list 1 0.22) (list 2 0.20) (list 3 0.30))))
            (cands (nth gen-cands 1))
            (next-sess (merge sess :run-token token :schema schema :runners (list))))
        (do
          (free-runners! sess)
          (host-command "explorer-cancel" (dict))
          (set! self.session next-sess)
          (set! self.status "screening")
          (set! self.error "")
          (set! self.status-message "Sprouting 4 variation branches around selected bud…")
          (host-command "explorer-eval-batch"
            (dict :pool-id (get next-sess :pool-id)
                  :targets (get next-sess :eval-target-ids)
                  :candidates (map (lambda (c) (get c :params)) cands)
                  :pitch-hz (get target :pitch-hz)
                  :gate-frames (get target :gate-frames)
                  :total-frames (get target :total-frames)
                  :callback
                  (lambda (res)
                    (let ((cur self.session))
                      (when (and cur (= (get cur :run-token) token))
                        (if (not (get res :ok))
                          (do (set! self.status "error") (set! self.error (get res :error)))
                          (let ((scores (get res :results))
                                (best-for-branch
                                  (lambda (b-idx)
                                    (reduce (lambda (best i)
                                              (if (not (= (get (nth cands i) :basin-idx) b-idx))
                                                best
                                                (if (or (< best 0)
                                                        (< (get (nth scores i) :total)
                                                           (get (nth scores best) :total)))
                                                  i
                                                  best)))
                                            -1
                                            (range (len cands)))))
                                (i1 (best-for-branch 1))
                                (i2 (best-for-branch 2))
                                (i3 (best-for-branch 3))
                                (seeds
                                  (list
                                    (dict :basin-idx 0 :label "Seed · Tight" :tag "Tight" :sigma 0.09
                                          :blend-weight 0.0 :anchor-weight 0.0
                                          :params (get (nth cands 0) :params) :score (nth scores 0))
                                    (dict :basin-idx 1 :label "Timbre Drift" :tag "Timbre" :sigma 0.20
                                          :blend-weight 0.0 :anchor-weight 0.0
                                          :params (get (nth cands i1) :params) :score (nth scores i1))
                                    (dict :basin-idx 2 :label "Shape Drift" :tag "Shape" :sigma 0.18
                                          :blend-weight 0.0 :anchor-weight 0.0
                                          :params (get (nth cands i2) :params) :score (nth scores i2))
                                    (dict :basin-idx 3 :label "Wild Cousin" :tag "Wild" :sigma 0.26
                                          :blend-weight 0.0 :anchor-weight 0.0
                                          :params (get (nth cands i3) :params) :score (nth scores i3)))))
                            (launch-runners! self cur token seeds 12 8)))))))))))))

;; ── Recipe 3: Crossbreed / Blend Current Patch + Newly Dropped 2nd Sample ──
;;
;; Keeps your current patch DNA + primary target, analyzes the newly dropped
;; 2nd sample, and evaluates ONE 10-thread render pass against BOTH targets
;; simultaneously across 4 hybrid blend weights:
;;   - Mint   (Keep + 25% New): keeps current DNA, hints of the new sample
;;   - Amber  (50/50 Hybrid):   true halfway crossbreed of both samples
;;   - Cyan   (75% New Timbre): leans strongly into the new sample from your patch
;;   - Violet (Wild Fusion):    exploratory mutation blending both targets

(def start-blend-target! (self path name)
  (let ((sess self.session))
    (if (or (= sess nil) (= (get sess :pool-id) nil) (= (get sess :active-params) nil))
      (start-match! self path name)
      (let ((token (+ (get sess :run-token) 1))
            (seed-pmap (get sess :active-params))
            (all-params (get sess :all-params))
            (schema (active-param-schema all-params))
            (probed (get sess :probed-roles))
            (pitch-roles explorer.pitch-params)
            (decay-roles explorer.decay-params)
            (t1 (get sess :target))
            (next-sess (merge sess :run-token token :schema schema :runners (list))))
        (do
          (free-runners! sess)
          (host-command "explorer-cancel" (dict))
          (set! self.session next-sess)
          (set! self.status "analyzing")
          (set! self.error "")
          (set! self.status-message "Analyzing 2nd sample for crossbreed…")
          (host-command "explorer-prepare-target"
            (dict :path path :name name :callback
              (lambda (t2)
                (let ((cur self.session))
                  (when (and cur (= (get cur :run-token) token))
                    (if (not (get t2 :ok))
                      (do (set! self.status "error") (set! self.error (get t2 :error)))
                      (let ((eval-targets (list (get t1 :target-id) (get t2 :target-id)))
                            (modal-t2 (apply-modal-seed seed-pmap t2 all-params pitch-roles decay-roles))
                            (half-seed (explorer-morph-params seed-pmap modal-t2 0.5 (get cur :discrete)))
                            (rng0 (+ (floor (explorer-now-ms)) 4129))
                            (wild-m (mutate-seed-z (params->z half-seed schema) schema pitch-roles decay-roles 3 0.24 rng0))
                            (wild-seed (z->params half-seed (nth wild-m 1) schema))
                            (seed-maps (list seed-pmap half-seed modal-t2 wild-seed))
                            (cur-blend (merge cur
                                         :blend-target t2
                                         :eval-target-ids eval-targets)))
                        (do
                          (set! self.session cur-blend)
                          (set! self.blend-target-name (get t2 :title))
                          (set! self.status "screening")
                          (set! self.status-message (str "Crossbreeding with " (get t2 :title) "…"))
                          (host-command "explorer-eval-batch"
                            (dict :pool-id (get cur-blend :pool-id)
                                  :targets eval-targets
                                  :candidates seed-maps
                                  :pitch-hz (get t1 :pitch-hz)
                                  :gate-frames (get t1 :gate-frames)
                                  :total-frames (get t1 :total-frames)
                                  :callback
                                  (lambda (eval-res)
                                    (let ((cur2 self.session))
                                      (when (and cur2 (= (get cur2 :run-token) token))
                                        (if (not (get eval-res :ok))
                                          (do (set! self.status "error") (set! self.error (get eval-res :error)))
                                          (let ((scores (get eval-res :results))
                                                (seeds
                                                  (list
                                                    (dict :basin-idx 0 :label "Keep · 25% New" :tag "25%" :sigma 0.14
                                                          :blend-weight 0.25 :anchor-weight 0.35
                                                          :params (nth seed-maps 0) :score (nth scores 0))
                                                    (dict :basin-idx 1 :label "50/50 Hybrid" :tag "50%" :sigma 0.18
                                                          :blend-weight 0.50 :anchor-weight 0.15
                                                          :params (nth seed-maps 1) :score (nth scores 1))
                                                    (dict :basin-idx 2 :label "New · 75%" :tag "75%" :sigma 0.20
                                                          :blend-weight 0.75 :anchor-weight 0.05
                                                          :params (nth seed-maps 2) :score (nth scores 2))
                                                    (dict :basin-idx 3 :label "Wild Fusion" :tag "Fuse" :sigma 0.26
                                                          :blend-weight 0.60 :anchor-weight 0.0
                                                          :params (nth seed-maps 3) :score (nth scores 3)))))
                                            (launch-runners! self cur2 token seeds 14 8)))))))))))))))))))))

;; ── Recipe 4: Multi-Avenue Recreation Mode (Sobol → Coarse → Fine → GPU Autograd → Polish) ──

(def fmt-2dp (x)
  (/ (round (* x 100.0)) 100.0))

(def fmt-3dp (x)
  (/ (round (* x 1000.0)) 1000.0))

(def fmt-elapsed-s (started-ms)
  (let ((s (max 0 (round (/ (- (explorer-now-ms) started-ms) 1000.0)))))
    (str s "s")))

(def continuous-param-names (schema)
  (map (lambda (p) (get p :name))
       (filter (lambda (p) (not (get p :discrete))) schema)))

(def backend-tag (b)
  (if (= b "metal") "Metal GPU" "CPU"))

;; Stage 5: Parallel 1D coordinate polish around the best patch (two shrinking
;; step passes: ±0.06 then ±0.02 in normalized z-space).
(def run-coordinate-polish! (self run-token pass-idx deltas started-ms)
  (let ((sess self.session))
    (when (and sess (= (get sess :run-token) run-token))
      (if (>= pass-idx (len deltas))
        (let ((nodes (get sess :nodes))
              (bi (best-node-index nodes))
              (bn (if (>= bi 0) (nth nodes bi) nil))
              (msg (str "Recreation complete (" (fmt-elapsed-s started-ms) ")"
                        (if bn
                          (str " · best " (fmt-2dp (get bn :band-db)) " dB / " (fmt-3dp (get bn :mr-stft)) " MR")
                          ""))))
          (publish-garden! self sess nodes "ready" msg true))
        (let ((nodes (get sess :nodes))
              (bi (best-node-index nodes))
              (bn (if (>= bi 0) (nth nodes bi) nil))
              (schema (get sess :schema))
              (target (get sess :target))
              (delta (nth deltas pass-idx)))
          (if (or (= bn nil) (empty? schema))
            (publish-garden! self sess nodes "ready" "Recreation complete" true)
            (let ((base-pmap (get bn :params))
                  (base-z (params->z base-pmap schema))
                  (base-loss (get bn :total-loss))
                  (dim (len schema))
                  (cont-indices (filter (lambda (d) (not (get (nth schema d) :discrete))) (range dim)))
                  ;; Build +/- delta probes for every continuous param in one parallel batch.
                  (probes
                    (reduce
                      (lambda (acc d)
                        (let ((z0 (nth base-z d))
                              (zp (clamp-num (+ z0 delta) 0.0 1.0))
                              (zm (clamp-num (- z0 delta) 0.0 1.0))
                              (set-at (lambda (val)
                                        (map (lambda (k) (if (= k d) val (nth base-z k))) (range dim)))))
                          (append acc
                                  (list (dict :dim d :val zp :params (z->params base-pmap (set-at zp) schema))
                                        (dict :dim d :val zm :params (z->params base-pmap (set-at zm) schema))))))
                      (list)
                      cont-indices)))
              (if (empty? probes)
                (run-coordinate-polish! self run-token (+ pass-idx 1) deltas started-ms)
                (do
                  (set! self.status-message
                    (str "[4/4 Polish " (+ pass-idx 1) "/" (len deltas) "] Sweeping " (len cont-indices)
                         " knobs · " (fmt-elapsed-s started-ms)))
                  (host-command "explorer-eval-batch"
                    (dict :pool-id (get sess :pool-id)
                          :targets (get sess :eval-target-ids)
                          :candidates (map (lambda (pr) (get pr :params)) probes)
                          :pitch-hz (get target :pitch-hz)
                          :gate-frames (get target :gate-frames)
                          :total-frames (get target :total-frames)
                          :mode "full"
                          :backend "cpu"
                          :callback
                          (lambda (res)
                            (let ((cur self.session))
                              (when (and cur (= (get cur :run-token) run-token))
                                (if (not (get res :ok))
                                  (run-coordinate-polish! self run-token (+ pass-idx 1) deltas started-ms)
                                  (let ((scores (get res :results))
                                        ;; Pick the best single-coordinate improvement per dimension, then
                                        ;; test both the single-best move and the combined greedy move.
                                        (best-single-i
                                          (reduce (lambda (best i)
                                                    (if (< (get (nth scores i) :total)
                                                           (if (< best 0) base-loss (get (nth scores best) :total)))
                                                      i
                                                      best))
                                                  -1
                                                  (range (len scores))))
                                        (comb-z
                                          (reduce
                                            (lambda (zvec j)
                                              (let ((p-plus (nth probes (* j 2)))
                                                    (p-minus (nth probes (+ (* j 2) 1)))
                                                    (s-plus (get (nth scores (* j 2)) :total))
                                                    (s-minus (get (nth scores (+ (* j 2) 1)) :total))
                                                    (d (get p-plus :dim)))
                                                (cond
                                                  ((and (< s-plus base-loss) (<= s-plus s-minus))
                                                   (map (lambda (k) (if (= k d) (get p-plus :val) (nth zvec k))) (range dim)))
                                                  ((< s-minus base-loss)
                                                   (map (lambda (k) (if (= k d) (get p-minus :val) (nth zvec k))) (range dim)))
                                                  (else zvec))))
                                            base-z
                                            (range (len cont-indices))))
                                        (comb-pmap (z->params base-pmap comb-z schema)))
                                    (if (< best-single-i 0)
                                      (run-coordinate-polish! self run-token (+ pass-idx 1) deltas started-ms)
                                      ;; Verify combined greedy vector vs single-best move.
                                      (host-command "explorer-eval-batch"
                                        (dict :pool-id (get cur :pool-id)
                                              :targets (get cur :eval-target-ids)
                                              :candidates (list comb-pmap)
                                              :pitch-hz (get target :pitch-hz)
                                              :gate-frames (get target :gate-frames)
                                              :total-frames (get target :total-frames)
                                              :mode "full"
                                              :backend "cpu"
                                              :callback
                                              (lambda (vres)
                                                (let ((cur2 self.session))
                                                  (when (and cur2 (= (get cur2 :run-token) run-token))
                                                    (let ((comb-sc (if (and (get vres :ok) (> (len (get vres :results)) 0))
                                                                     (nth (get vres :results) 0)
                                                                     nil))
                                                          (single-sc (nth scores best-single-i))
                                                          (use-comb (and comb-sc (< (get comb-sc :total) (get single-sc :total))))
                                                          (win-sc (if use-comb comb-sc single-sc))
                                                          (win-pmap (if use-comb comb-pmap (get (nth probes best-single-i) :params))))
                                                      (if (< (get win-sc :total) base-loss)
                                                        (let ((nid (get cur2 :next-id))
                                                              (new-node (dict :id nid
                                                                              :parent-id (get bn :id)
                                                                              :basin-idx (get bn :basin-idx)
                                                                              :label (str "Polish " (+ pass-idx 1))
                                                                              :x 0.0 :y 0.0 :fitness 0.5
                                                                              :total-loss (get win-sc :total)
                                                                              :band-db (get win-sc :band-db)
                                                                              :mr-stft (get win-sc :mr-stft)
                                                                              :brightness (get win-sc :brightness)
                                                                              :decay-ms (get win-sc :decay-ms)
                                                                              :params win-pmap))
                                                              (next-nodes (prune-garden (append (get cur2 :nodes) (list new-node)) (get cur2 :runners)))
                                                              (next-sess (merge cur2 :next-id (+ nid 1))))
                                                          (do
                                                            (publish-garden! self next-sess next-nodes "evolving"
                                                              (str "[4/4 Polish " (+ pass-idx 1) "/" (len deltas) "] "
                                                                   (fmt-2dp (get win-sc :band-db)) " dB / " (fmt-3dp (get win-sc :mr-stft)) " MR · "
                                                                   (fmt-elapsed-s started-ms))
                                                              false)
                                                            (run-coordinate-polish! self run-token (+ pass-idx 1) deltas started-ms)))
                                                        (run-coordinate-polish! self run-token (+ pass-idx 1) deltas started-ms)))))))))))))))))))))))))

;; Stage 4: Batched Metal GPU Autograd polish on the top-K diverse avenues.
(def run-gpu-autograd-stage! (self run-token started-ms)
  (let ((sess self.session))
    (when (and sess (= (get sess :run-token) run-token))
      (let ((nodes (get sess :nodes))
            (runners (get sess :runners))
            (schema (get sess :schema))
            (target (get sess :target))
            (learnable (continuous-param-names schema))
            ;; Pick the best node from each basin (up to 4 diverse avenues).
            (ave-nodes
              (reduce
                (lambda (acc b)
                  (let ((bnodes (filter (lambda (nd) (= (get nd :basin-idx) b)) nodes))
                        (bi (best-node-index bnodes)))
                    (if (>= bi 0)
                      (append acc (list (nth bnodes bi)))
                      acc)))
                (list)
                (range 4))))
        (if (or (empty? ave-nodes) (empty? learnable))
          (run-coordinate-polish! self run-token 0 (list 0.06 0.02) started-ms)
          (do
            (set! self.status-message
              (str "[3/4 GPU Autograd] Refining " (len ave-nodes) " avenues × "
                   (len learnable) " continuous knobs on Metal… · " (fmt-elapsed-s started-ms)))
            (host-command "explorer-gpu-refine"
              (dict :pool-id (get sess :pool-id)
                    :targets (get sess :eval-target-ids)
                    :candidates (map (lambda (nd) (get nd :params)) ave-nodes)
                    :learnable learnable
                    :pitch-hz (get target :pitch-hz)
                    :gate-frames (get target :gate-frames)
                    :total-frames (min 16384 (get target :total-frames))
                    :steps 40
                    :lr 0.008
                    :callback
                    (lambda (res)
                      (let ((cur self.session))
                        (when (and cur (= (get cur :run-token) run-token))
                          (if (not (get res :ok))
                            ;; Gracefully skip to coordinate polish if patch uses non-differentiable ops.
                            (do
                              (set! self.status-message
                                (str "[3/4 Autograd skipped] Polishing on CPU… · " (fmt-elapsed-s started-ms)))
                              (run-coordinate-polish! self run-token 0 (list 0.06 0.02) started-ms))
                            (let ((rcands (get res :candidates))
                                  (rscores (get res :results))
                                  (merged
                                    (reduce
                                      (lambda (acc i)
                                        (let ((nds (nth acc 0))
                                              (nid (nth acc 1))
                                              (wins (nth acc 2))
                                              (orig (nth ave-nodes i))
                                              (sc (nth rscores i))
                                              (pm (nth rcands i)))
                                          (if (< (get sc :total) (get orig :total-loss))
                                            (let ((nn (dict :id nid
                                                            :parent-id (get orig :id)
                                                            :basin-idx (get orig :basin-idx)
                                                            :label (str "GPU Auto · Ave " (+ i 1))
                                                            :x 0.0 :y 0.0 :fitness 0.5
                                                            :total-loss (get sc :total)
                                                            :band-db (get sc :band-db)
                                                            :mr-stft (get sc :mr-stft)
                                                            :brightness (get sc :brightness)
                                                            :decay-ms (get sc :decay-ms)
                                                            :params pm)))
                                              (list (append nds (list nn)) (+ nid 1) (+ wins 1)))
                                            acc)))
                                      (list (get cur :nodes) (get cur :next-id) 0)
                                      (range (min (len ave-nodes) (len rscores)))))
                                  (next-nodes (prune-garden (nth merged 0) (get cur :runners)))
                                  (next-id (nth merged 1))
                                  (wins (nth merged 2))
                                  (bi (best-node-index next-nodes))
                                  (bn (if (>= bi 0) (nth next-nodes bi) nil))
                                  (msg (str "[3/4 GPU Autograd] " wins "/" (len ave-nodes) " avenues improved"
                                            (if bn
                                              (str " · best " (fmt-2dp (get bn :band-db)) " dB / " (fmt-3dp (get bn :mr-stft)) " MR")
                                              "")
                                            " · " (fmt-elapsed-s started-ms))))
                              (do
                                (publish-garden! self (merge cur :next-id next-id) next-nodes "evolving" msg false)
                                (run-coordinate-polish! self run-token 0 (list 0.06 0.02) started-ms)))))))))))))))

;; Lockstep multi-avenue CMA-ES loop for Recreation Mode (supports `:band` coarse
;; stage followed by `:full` fine stage + adaptive restart + handoff to GPU Autograd).
(def step-recreate-cma! (self run-token stage-idx gen total-gens score-mode reserves started-ms)
  (let ((sess self.session))
    (when (and sess (= (get sess :run-token) run-token))
      (let ((runners (get sess :runners)))
        (if (or (>= gen total-gens) (empty? runners))
          (do
            (free-runners! sess)
            (if (= stage-idx 1)
              ;; Transition Stage 1 (Coarse Band) -> Stage 2 (Fine Full band+MR-STFT + crest guard)
              (let ((nodes (get sess :nodes))
                    (target (get sess :target))
                    (ave-nodes
                      (reduce
                        (lambda (acc b)
                          (let ((bnodes (filter (lambda (nd) (= (get nd :basin-idx) b)) nodes))
                                (bi (best-node-index bnodes)))
                            (if (>= bi 0) (append acc (list (nth bnodes bi))) acc)))
                        (list)
                        (range 4))))
                (do
                  (set! self.status-message
                    (str "[2/4 Fine] Re-scoring " (len ave-nodes) " avenues with full MR-STFT… · " (fmt-elapsed-s started-ms)))
                  (host-command "explorer-eval-batch"
                    (dict :pool-id (get sess :pool-id)
                          :targets (get sess :eval-target-ids)
                          :candidates (map (lambda (nd) (get nd :params)) ave-nodes)
                          :pitch-hz (get target :pitch-hz)
                          :gate-frames (get target :gate-frames)
                          :total-frames (get target :total-frames)
                          :mode "full"
                          :backend "cpu"
                          :callback
                          (lambda (res)
                            (let ((cur self.session))
                              (when (and cur (= (get cur :run-token) run-token))
                                (if (not (get res :ok))
                                  (run-gpu-autograd-stage! self run-token started-ms)
                                  (let ((scores (get res :results))
                                        (schema (get cur :schema))
                                        (salt (- (floor (explorer-now-ms)) (* (floor (/ (explorer-now-ms) 65536)) 65536)))
                                        (built
                                          (reduce
                                            (lambda (acc i)
                                              (let ((nds (nth acc 0))
                                                    (rns (nth acc 1))
                                                    (orig (nth ave-nodes i))
                                                    (sc (nth scores i))
                                                    (pm (get orig :params))
                                                    (x0 (params->z pm schema))
                                                    (cid (explorer-cma-new x0 0.14 20 (+ 4001 (* i 113) salt)))
                                                    (root-nd (dict :id i
                                                                   :parent-id nil
                                                                   :basin-idx i
                                                                   :label (str "Ave " (+ i 1) " · fine")
                                                                   :x 0.0 :y 0.0 :fitness 0.5
                                                                   :total-loss (get sc :total)
                                                                   :band-db (get sc :band-db)
                                                                   :mr-stft (get sc :mr-stft)
                                                                   :brightness (get sc :brightness)
                                                                   :decay-ms (get sc :decay-ms)
                                                                   :params pm))
                                                    (rn (dict :basin-idx i
                                                              :tag (str "Ave " (+ i 1))
                                                              :root-id i
                                                              :last-best-id i
                                                              :base-params pm
                                                              :cma-id cid
                                                              :best-loss (get sc :total)
                                                              :bud-count 1
                                                              :bud-z-history (list x0)
                                                              :blend-weight 0.0
                                                              :anchor-weight 0.0
                                                              :anchor-z x0)))
                                                (list (append nds (list root-nd)) (append rns (list rn)))))
                                            (list (list) (list))
                                            (range (len ave-nodes))))
                                        (fine-nodes (nth built 0))
                                        (fine-runners (nth built 1))
                                        (next-sess (merge cur :runners fine-runners :next-id (len fine-nodes) :selected-id nil)))
                                    (do
                                      (publish-garden! self next-sess fine-nodes "evolving"
                                        (str "[2/4 Fine] Full MR-STFT search across " (len fine-runners) " avenues… · " (fmt-elapsed-s started-ms))
                                        false)
                                      (step-recreate-cma! self run-token 2 0 30 "full" reserves started-ms))))))))))
              ;; Stage 2 finished -> Stage 3 Batched Metal GPU Autograd!
              (do
                (set! self.session (merge sess :runners (list)))
                (run-gpu-autograd-stage! self run-token started-ms))))
          ;; Ask all avenues in lockstep and evaluate in ONE GPU/parallel batch.
          (let ((schema (get sess :schema))
                (target (get sess :target))
                (target-ids (get sess :eval-target-ids))
                (packed
                  (reduce
                    (lambda (acc r)
                      (let ((flat-z (nth acc 0))
                            (flat-maps (nth acc 1))
                            (ranges (nth acc 2))
                            (start (len flat-z))
                            (zs (explorer-cma-ask (get r :cma-id)))
                            (pmaps (map (lambda (z) (z->params (get r :base-params) z schema)) zs)))
                        (list (append flat-z zs)
                              (append flat-maps pmaps)
                              (append ranges (list (list start (+ start (len zs))))))))
                    (list (list) (list) (list))
                    runners))
                (flat-z (nth packed 0))
                (flat-maps (nth packed 1))
                (ranges (nth packed 2)))
            (host-command "explorer-eval-batch"
              (dict :pool-id (get sess :pool-id)
                    :targets target-ids
                    :candidates flat-maps
                    :pitch-hz (get target :pitch-hz)
                    :gate-frames (get target :gate-frames)
                    :total-frames (if (= score-mode "band")
                                    (min 16384 (get target :total-frames))
                                    (get target :total-frames))
                    :mode score-mode
                    :backend "auto"
                    :callback
                    (lambda (res)
                      (let ((cur self.session))
                        (when (and cur (= (get cur :run-token) run-token))
                          (if (not (get res :ok))
                            (do
                              (free-runners! cur)
                              (set! self.status "error")
                              (set! self.error (get res :error)))
                            (let ((items (get res :results))
                                  (btag (backend-tag (get res :backend)))
                                  (updated
                                    (reduce
                                      (lambda (acc r-idx)
                                        (let ((new-runners (nth acc 0))
                                              (nodes (nth acc 1))
                                              (next-id (nth acc 2))
                                              (runner (nth runners r-idx))
                                              (rng (nth ranges r-idx))
                                              (start (nth rng 0))
                                              (end (nth rng 1))
                                              (r-zs (map (lambda (k) (nth flat-z k)) (range start end)))
                                              (r-losses (map (lambda (k) (get (nth items k) :total)) (range start end))))
                                          (do
                                            (explorer-cma-tell (get runner :cma-id) r-zs r-losses)
                                            (let ((order (argsort-asc r-losses))
                                                  (best-rel (nth order 0))
                                                  (best-tot (nth r-losses best-rel))
                                                  (improved (< best-tot (get runner :best-loss))))
                                              (if (not improved)
                                                (list (append new-runners (list runner)) nodes next-id)
                                                (let ((g-idx (+ start best-rel))
                                                      (sc (nth items g-idx))
                                                      (nid next-id)
                                                      (par-id (get runner :last-best-id))
                                                      (new-node (dict :id nid
                                                                      :parent-id par-id
                                                                      :basin-idx (get runner :basin-idx)
                                                                      :label (str (get runner :tag)
                                                                                  (if (= stage-idx 1) " · c" " · f")
                                                                                  (+ gen 1))
                                                                      :x 0.0 :y 0.0 :fitness 0.5
                                                                      :total-loss best-tot
                                                                      :band-db (get sc :band-db)
                                                                      :mr-stft (get sc :mr-stft)
                                                                      :brightness (get sc :brightness)
                                                                      :decay-ms (get sc :decay-ms)
                                                                      :params (nth flat-maps g-idx)))
                                                      (next-runner (merge runner
                                                                     :best-loss best-tot
                                                                     :last-best-id nid
                                                                     :bud-count (+ (get runner :bud-count) 1)
                                                                     :bud-z-history (append (get runner :bud-z-history)
                                                                                            (list (nth r-zs best-rel))))))
                                                  (list (append new-runners (list next-runner))
                                                        (append nodes (list new-node))
                                                        (+ next-id 1))))))))
                                      (list (list) (get cur :nodes) (get cur :next-id))
                                      (range (len runners))))
                                  (next-runners (nth updated 0))
                                  (pruned-nodes (prune-garden (nth updated 1) next-runners))
                                  (next-id (nth updated 2))
                                  ;; Adaptive restart halfway through Stage 2 if the worst avenue stalled.
                                  (restarted
                                    (if (and (= stage-idx 2) (= gen 14) (not (empty? reserves)) (>= (len next-runners) 2))
                                      (let ((losses (map (lambda (r) (get r :best-loss)) next-runners))
                                            (ord (argsort-asc losses))
                                            (best-l (nth losses (nth ord 0)))
                                            (worst-i (nth ord (- (len ord) 1)))
                                            (worst-l (nth losses worst-i)))
                                        (if (> worst-l (* best-l 1.30))
                                          (let ((resv (first reserves))
                                                (old-r (nth next-runners worst-i))
                                                (x0 (params->z (get resv :params) schema))
                                                (new-cid (explorer-cma-new x0 0.22 20 (+ 7777 (* gen 31)))))
                                            (do
                                              (explorer-cma-free (get old-r :cma-id))
                                              (list
                                                (map (lambda (k)
                                                       (if (= k worst-i)
                                                         (merge old-r :cma-id new-cid :base-params (get resv :params)
                                                                      :best-loss 999.0 :tag (str "Restart " (+ worst-i 1)))
                                                         (nth next-runners k)))
                                                     (range (len next-runners)))
                                                (rest reserves))))
                                          (list next-runners reserves)))
                                      (list next-runners reserves)))
                                  (final-runners (nth restarted 0))
                                  (next-reserves (nth restarted 1))
                                  (bi (best-node-index pruned-nodes))
                                  (bn (if (>= bi 0) (nth pruned-nodes bi) nil))
                                  (stage-label (if (= stage-idx 1) "[1/4 Coarse · " "[2/4 Fine · "))
                                  (msg (str stage-label btag "] Gen " (+ gen 1) "/" total-gens
                                            (if bn
                                              (if (= stage-idx 1)
                                                (str " · best " (fmt-2dp (get bn :band-db)) " dB")
                                                (str " · best " (fmt-2dp (get bn :band-db)) " dB / " (fmt-3dp (get bn :mr-stft)) " MR"))
                                              "")
                                            " · " (fmt-elapsed-s started-ms))))
                              (do
                                (publish-garden!
                                  self
                                  (merge cur :runners final-runners :next-id next-id)
                                  pruned-nodes
                                  "evolving"
                                  msg
                                  false)
                                (step-recreate-cma! self run-token stage-idx (+ gen 1) total-gens score-mode next-reserves started-ms))))))))))))))))

(def launch-recreate-prior! (self pool-res tgt-res token started-ms)
  (let ((all-params (get pool-res :params))
        (schema (active-param-schema all-params))
        (discrete (discrete-param-names all-params))
        (pitch-roles explorer.pitch-params)
        (decay-roles explorer.decay-params)
        (cur-pmap (current-param-dict all-params))
        (salt (- (floor (explorer-now-ms)) (* (floor (/ (explorer-now-ms) 65536)) 65536)))
        (dim (len schema))
        (sobol-zs (if (> dim 0) (explorer-sobol-samples dim 1024 (+ 2026 salt)) (list)))
        (sobol-cands
          (map (lambda (z)
                 (let ((pm (z->params cur-pmap z schema)))
                   (dict :name "Sobol" :z z :params pm)))
               sobol-zs))
        (presets (append (list (dict :name "Current" :params cur-pmap))
                         (get pool-res :presets)))
        (preset-cands
          (reduce
            (lambda (acc pr)
              (let ((nm (get pr :name))
                    (pm (explorer-params-merge cur-pmap (get pr :params)))
                    (ms (apply-modal-seed pm tgt-res all-params pitch-roles decay-roles)))
                (append acc
                        (list (dict :name nm :z (params->z pm schema) :params pm)
                              (dict :name (str nm " · modal") :z (params->z ms schema) :params ms)))))
            (list)
            presets))
        (all-cands (append preset-cands sobol-cands))
        (sess (dict :run-token token
                    :pool-id (get pool-res :pool-id)
                    :track (get pool-res :track)
                    :instrument-name (get pool-res :instrument-name)
                    :display-name (get pool-res :display-name)
                    :all-params all-params
                    :schema schema
                    :discrete discrete
                    :probed-roles (get pool-res :probed-roles)
                    :presets (get pool-res :presets)
                    :target tgt-res
                    :target2 nil
                    :eval-target-ids (list (get tgt-res :target-id))
                    :nodes (list)
                    :runners (list)
                    :next-id 0
                    :selected-id nil
                    :active-params cur-pmap)))
    (do
      (set! self.session sess)
      (set! self.target-name (get tgt-res :title))
      (set! self.blend-target-name "")
      (set! self.pitch-hz (get tgt-res :pitch-hz))
      (set! self.start-hz (get tgt-res :start-hz))
      (set! self.decay-ms (get tgt-res :decay-ms))
      (set! self.status "screening")
      (set! self.status-message
        (str "[0/4 Prior] Screening " (len all-cands) " Sobol + preset patches across " dim " knobs…"))
      (host-command "explorer-eval-batch"
        (dict :pool-id (get sess :pool-id)
              :targets (get sess :eval-target-ids)
              :candidates (map (lambda (c) (get c :params)) all-cands)
              :pitch-hz (get tgt-res :pitch-hz)
              :gate-frames (get tgt-res :gate-frames)
              :total-frames (min 16384 (get tgt-res :total-frames))
              :mode "band"
              :backend "auto"
              :callback
              (lambda (eval-res)
                (let ((cur self.session))
                  (when (and cur (= (get cur :run-token) token))
                    (if (not (get eval-res :ok))
                      (do (set! self.status "error") (set! self.error (get eval-res :error)))
                      (let ((scores (get eval-res :results))
                            (btag (backend-tag (get eval-res :backend)))
                            (zs (map (lambda (c) (get c :z)) all-cands))
                            (totals (map (lambda (s) (get s :total)) scores))
                            (picked-idx (explorer-pick-diverse zs totals 8 0.20))
                            (top-idx (take-n-list picked-idx 4))
                            (reserve-idx (drop-n-list picked-idx 4))
                            (reserves (map (lambda (idx) (nth all-cands idx)) reserve-idx))
                            (built
                              (reduce
                                (lambda (acc i)
                                  (let ((nds (nth acc 0))
                                        (rns (nth acc 1))
                                        (idx (nth top-idx i))
                                        (cand (nth all-cands idx))
                                        (sc (nth scores idx))
                                        (pm (get cand :params))
                                        (x0 (get cand :z))
                                        (cid (explorer-cma-new x0 0.25 24 (+ 3001 (* i 107) salt)))
                                        (root-nd (dict :id i
                                                       :parent-id nil
                                                       :basin-idx i
                                                       :label (str "Ave " (+ i 1) " · " (get cand :name))
                                                       :x 0.0 :y 0.0 :fitness 0.5
                                                       :total-loss (get sc :total)
                                                       :band-db (get sc :band-db)
                                                       :mr-stft (get sc :mr-stft)
                                                       :brightness (get sc :brightness)
                                                       :decay-ms (get sc :decay-ms)
                                                       :params pm))
                                        (rn (dict :basin-idx i
                                                  :tag (str "Ave " (+ i 1))
                                                  :root-id i
                                                  :last-best-id i
                                                  :base-params pm
                                                  :cma-id cid
                                                  :best-loss (get sc :total)
                                                  :bud-count 1
                                                  :bud-z-history (list x0)
                                                  :blend-weight 0.0
                                                  :anchor-weight 0.0
                                                  :anchor-z x0)))
                                    (list (append nds (list root-nd)) (append rns (list rn)))))
                                (list (list) (list))
                                (range (len top-idx))))
                            (init-nodes (nth built 0))
                            (runners (nth built 1))
                            (next-sess (merge cur :runners runners :next-id (len init-nodes) :selected-id nil)))
                        (do
                          (publish-garden! self next-sess init-nodes "evolving"
                            (str "[1/4 Coarse · " btag "] 4 diverse avenues from " (len all-cands) " prior patches · "
                                 (fmt-elapsed-s started-ms))
                            true)
                          (step-recreate-cma! self token 1 0 30 "band" reserves started-ms))))))))))))

(def take-n-list (xs n)
  (if (or (<= n 0) (empty? xs)) (list) (cons (first xs) (take-n-list (rest xs) (- n 1)))))

(def drop-n-list (xs n)
  (if (or (<= n 0) (empty? xs)) xs (drop-n-list (rest xs) (- n 1))))

(def start-recreate! (self path name)
  (let ((prev self.session)
        (token (+ (if prev (get prev :run-token) 0) 1))
        (started-ms (explorer-now-ms)))
    (do
      (free-runners! prev)
      (host-command "explorer-cancel" (dict))
      (set! self.status "analyzing")
      (set! self.error "")
      (set! self.blend-target-name "")
      (set! self.status-message "Preparing synth & target for Recreation Mode…")
      (set! self.session (dict :run-token token :runners (list) :nodes (list)))
      (host-command "explorer-prepare-pool"
        (dict :callback
          (lambda (pool-res)
            (let ((cur self.session))
              (when (and cur (= (get cur :run-token) token))
                (if (not (get pool-res :ok))
                  (do (set! self.status "error") (set! self.error (get pool-res :error)))
                  (do
                    (set! self.instrument-name (get pool-res :display-name))
                    (set! self.status-message (str "Analyzing target for " (get pool-res :display-name) "…"))
                    (host-command "explorer-prepare-target"
                      (dict :path path :name name :callback
                        (lambda (tgt-res)
                          (let ((cur2 self.session))
                            (when (and cur2 (= (get cur2 :run-token) token))
                              (if (not (get tgt-res :ok))
                                (do (set! self.status "error") (set! self.error (get tgt-res :error)))
                                (launch-recreate-prior! self pool-res tgt-res token started-ms)))))))))))))))))

(def recreate-current-target! (self)
  (let ((sess self.session)
        (tgt (if sess (get sess :target) nil)))
    (if (and tgt (not (= (get tgt :path) "")))
      (start-recreate! self (get tgt :path) (get tgt :title))
      (status "Drop a WAV sample first to run Recreation Mode"))))

;; ── Direct Interactive Actions ─────────────────────────────────────────────

(def stop-exploration! (self)
  (let ((sess self.session))
    (do
      (free-runners! sess)
      (host-command "explorer-cancel" (dict))
      (when sess
        (set! self.session (merge sess :run-token (+ (get sess :run-token) 1) :runners (list))))
      (when (and (not (= self.status "idle")) (not (= self.status "ready")))
        (set! self.status "ready")
        (set! self.status-message (str "Paused · " self.node-count " buds ready"))))))

(def select-bud! (self slot trigger?)
  (let ((sess self.session))
    (when sess
      (let ((nodes (get sess :nodes)))
        (when (and (>= slot 0) (< slot (len nodes)))
          (let ((nd (nth nodes slot))
                (target (get sess :target)))
            (do
              (set! self.session (merge sess :selected-id (get nd :id) :active-params (get nd :params)))
              (set! self.selected-idx slot)
              (set! self.selected-label (get nd :label))
              (host-command "explorer-preview-params"
                (dict :track (get sess :track)
                      :params (get nd :params)
                      :force-snapshot true
                      :trigger trigger?
                      :pitch-hz (if target (get target :pitch-hz) 110.0)
                      :decay-ms (if target (get target :decay-ms) 300.0))))))))))

(def morph-buds! (self slot-a slot-b t trigger?)
  (let ((sess self.session))
    (when sess
      (let ((nodes (get sess :nodes)))
        (when (and (>= slot-a 0) (< slot-a (len nodes))
                   (>= slot-b 0) (< slot-b (len nodes)))
          (let ((na (nth nodes slot-a))
                (nb (nth nodes slot-b))
                (target (get sess :target))
                (blended (explorer-morph-params (get na :params) (get nb :params) t (get sess :discrete)))
                (pct (round (* (clamp-num t 0.0 1.0) 100.0))))
            (do
              (set! self.session (merge sess :active-params blended))
              (set! self.selected-label (str "Morph " (get na :label) " ↔ " (get nb :label) " (" pct "%)"))
              (host-command "explorer-preview-params"
                (dict :track (get sess :track)
                      :params blended
                      :force-snapshot trigger?
                      :trigger trigger?
                      :pitch-hz (if target (get target :pitch-hz) 110.0)
                      :decay-ms (if target (get target :decay-ms) 300.0))))))))))

(def audition-target! (self)
  (let ((sess self.session))
    (when (and sess (get sess :target))
      (host-command "explorer-audition-sample"
        (dict :path (get (get sess :target) :path))))))

(def audition-synth! (self)
  (let ((sess self.session))
    (when sess
      (let ((target (get sess :target)))
        (host-command "explorer-audition-note"
          (dict :track (get sess :track)
                :pitch-hz (if target (get target :pitch-hz) 110.0)
                :decay-ms (if target (get target :decay-ms) 300.0)))))))

(def apply-active-patch! (self)
  (let ((sess self.session))
    (if (and sess (get sess :active-params))
      (host-command "explorer-apply"
        (dict :track (get sess :track)
              :params (get sess :active-params)))
      (status "Select a bud to apply first"))))

(def save-active-sound! (self)
  (let ((sess self.session))
    (if (and sess (get sess :active-params))
      (let ((inst (if (not (= self.instrument-name "")) self.instrument-name "Synth"))
            (tname (if (not (= self.blend-target-name ""))
                     (str self.target-name " × " self.blend-target-name)
                     self.target-name))
            (sound-name (if (not (= tname ""))
                          (str tname " (" inst ")")
                          (str "Explored " inst))))
        (host-command "explorer-save-sound"
          (dict :track (get sess :track)
                :name sound-name
                :params (get sess :active-params))))
      (status "Select a bud to save first"))))
