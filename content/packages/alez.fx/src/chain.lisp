;; alez.fx.chain — put catalog entries on a bus and keep them there
;; (docs/spores-dj-fx-spec.md §2.2).
;;
;; Everything here is a reconcile step: call it every frame with what you
;; want and it sends at most one round of host commands, then waits for the
;; host to publish the result before sending more. A step returns true once
;; the bus already matches, so callers chain them with `and`.
;;
;; Ownership is positional: a caller owns a bus's devices from slot `n` on
;; (the slots before it belong to someone else, e.g. the Spores rig chain).

(module alez.fx.chain)

(import eseq.kinds :refer (device-param))
(import alez.fx.catalog :as cat)

(export owned-devices chain-matches? sync-chain! device-of-tag
        apply-init! set-base! spec-target mapping-matches? sync-macro!
        send-spec)

;; ── Waiting on the host ──────────────────────────────────────────────────

;; (key frames-left) rows: a key that sent commands waits this many calls
;; (or until it matches) before sending again.
(def waits (list))
(def wait-frames 30)

(def busy? (key)
  (let ((row (first (filter |r| (= (first r) key) waits))))
    (if (and row (> (nth row 1) 0))
      (do (set! waits (map |r| (if (= (first r) key) (list key (- (nth r 1) 1)) r) waits))
          true)
      false)))

(def mark-busy! (key)
  (set! waits (cons (list key wait-frames) (filter |r| (not (= (first r) key)) waits))))

(def clear-busy! (key)
  (when (not (empty? (filter |r| (= (first r) key) waits)))
    (set! waits (filter |r| (not (= (first r) key)) waits))))

;; ── Devices ──────────────────────────────────────────────────────────────

(def owned-devices (b n)
  (if b
    (let ((ds b.devices))
      (map |k| (nth ds k) (range (min n (len ds)) (len ds))))
    (list)))

(def types-of (ds) (map |d| d.type ds))

(def first-mismatch (have want)
  (let ((n (min (len have) (len want)))
        (hits (filter |k| (not (= (nth have k) (nth want k))) (range n))))
    (if (empty? hits) n (first hits))))

(def chain-matches? (b n devs)
  (= (types-of (owned-devices b n)) (map |d| d.name devs)))

;; One step toward bus b holding exactly `devs` (catalog dev dicts) from
;; slot n: delete from the first mismatch to the end, append the rest.
(def sync-chain! (b n devs)
  (if (= b nil)
    false
    (let ((key (str "chain " b.bid)))
      (if (chain-matches? b n devs)
        (do (clear-busy! key) true)
        (if (busy? key)
          false
          (let ((own (owned-devices b n))
                (have (types-of own))
                (want (map |d| d.name devs))
                (i (first-mismatch have want)))
            (do
              (for-each |k| (let ((d (nth own k)))
                              (host-command "delete-bus-effect" (dict :bus b.index :slot d.slot)))
                        (reverse (range i (len own))))
              (for-each |k| (let ((d (nth devs k)))
                              (host-command (if (= d.kind :dgen) "add-bus-effect" "add-builtin-bus-effect")
                                            (dict :bus b.index :name d.name)))
                        (range i (len devs)))
              (mark-busy! key)
              false)))))))

;; The device of `entry`'s `tag`, given its owned devices on b from slot n.
(def device-of-tag (b n entry tag)
  (let ((own (owned-devices b n)) (k (cat/device-index entry tag)))
    (if (and (>= k 0) (< k (len own))) (nth own k) nil)))

;; Param `name` of d to v (display units), only when it differs.
(def set-base! (d name v)
  (let ((p (if d (device-param d name) nil)))
    (when (and p (> (abs (- p.base v)) 0.0001))
      (set! p.base v))))

;; Write each device's :init. Run once after the chain first matches for an
;; entry (and again when the entry changes).
(def apply-init! (b n entry)
  (for-each |d| (let ((dv (device-of-tag b n entry d.tag)))
                  (for-each |pv| (set-base! dv (first pv) (nth pv 1)) d.init))
            entry.devices))

;; ── Macros ───────────────────────────────────────────────────────────────
;;
;; A resolved spec is a dict:
;;   :args   the macro-map-param payload (without :id)
;;   :match  (fn (mm) …) — does mapping mm realise it?
;;   :lo :hi :curve

(def mapping-matches? (mm did pname)
  (let ((p mm.target))
    (and (not (= p nil)) (= p.name pname) p.device (= p.device.did did))))

;; Catalog target (tag param lo hi curve) on an entry living on bus b from
;; slot n → a resolved spec, or nil while its device is missing.
(def spec-target (b n entry spec)
  (let ((d (device-of-tag b n entry (first spec)))
        (pname (nth spec 1))
        (p (if d (device-param d pname) nil)))
    (if p
      (dict :args (dict :kind "bus-effect" :bus-id b.bid :slot-idx d.slot
                        :effect d.type :param-idx p.index :param pname)
            :match |mm| (mapping-matches? mm d.did pname)
            :lo (nth spec 2) :hi (nth spec 3) :curve (nth spec 4))
      nil)))

;; Track t's send to bus `rb` as a resolved spec.
(def send-spec (t rb lo hi curve)
  (dict :args (dict :kind "bus-send" :track t.index :bus-id rb.bid)
        :match |mm| (and (= mm.target nil) (= mm.path (str "Track " (+ t.index 1)))
                         (str-contains? mm.param-label "send"))
        :lo lo :hi hi :curve curve))

(def spec-for (specs mm)
  (first (filter |s| ((get s :match) mm) specs)))

;; One step toward macro m mapping exactly `specs` (nil specs are skipped,
;; and the step reports not-ready while any is nil): unmap strays, then map
;; what is missing, then set ranges. Returns true when all match.
(def sync-macro! (m specs)
  (if (= m nil)
    false
    (let ((key (str "macro " m.mid))
          (live (filter |s| (not (= s nil)) specs))
          (mms m.mappings)
          (strays (filter |k| (= (spec-for live (nth mms k)) nil) (range (len mms))))
          (missing (filter |s| (empty? (filter |mm| ((get s :match) mm) mms)) live)))
      (cond
        ((not (empty? strays))
         (if (busy? key) false
           (do (for-each |k| (host-command "macro-unmap" (dict :id m.mid :mapping-idx k))
                         (reverse strays))
               (mark-busy! key)
               false)))
        ((not (empty? missing))
         (if (busy? key) false
           (do (for-each |s| (host-command "macro-map-param" (merge (get s :args) :id m.mid)) missing)
               (mark-busy! key)
               false)))
        (else
          (do (clear-busy! key)
              (for-each |mm| (let ((s (spec-for live mm)))
                               (when s
                                 (do (when (> (abs (- mm.min (get s :lo))) 0.0001) (set! mm.min (get s :lo)))
                                     (when (> (abs (- mm.max (get s :hi))) 0.0001) (set! mm.max (get s :hi)))
                                     (when (not (= mm.curve (get s :curve))) (set! mm.curve (get s :curve))))))
                        mms)
              (= (len live) (len specs))))))))
