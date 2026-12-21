;; alez.spores.fx — push moves on the stem cards
;; (docs/spores-push-moves-spec.md).
;;
;; A move (alez.fx.moves) is pushed by holding its key, or latched by
;; clicking its button (Shift + key on the keyboard). While engaged it owns
;; the orb: x and y drive its channels, the orb's own quadrant FX rest. It
;; hits every stem unless aimed: hold 1/2/3 with the key, or click cards
;; while it is latched.
;;
;; Every move's devices stay loaded on every card, at rest, so a push only
;; writes macro values. Each chain holds at most 8 devices (MAX_CUSTOM_FX)
;; and the rig's card buses already use up to 5, so moves live on two owned
;; buses per card:
;;
;;   card bus ──output──▶ Strip bus ("Rhythm Strip" …) ──▶ main mix
;;                        [every move's :strip devices]
;;   card tracks ─sends─▶ Return bus ("Rhythm FX" …) ──▶ main mix
;;                        [the :return move's devices, its input gate first]
;;
;; Track sends tap the tracks before the card bus, so the return's gate
;; also closes when the card is muted or another card soloed, and a card
;; only sends while the bank has a return move.
;;
;; Macros (owned by the instance): spores/<id>/mv-<move>-<channel>-<card>.
;; Pushes are performance values: macro writes, no undo.

(module alez.spores.fx)

(import eseq.kinds :refer (buses macros device-param))
(import eseq.macros :refer (macro-ensure-owned))
(import alez.fx.catalog :as cat)
(import alez.fx.chain :as chain)
(import alez.fx.moves :as mv)
(import alez.spores.rig :as rig)

(export cards bank return-bus strip-bus card-tracks audible? fx-ready? tick-fx!
        channel-key held-moves engaged-moves engaged? any-engaged? latched? targets
        toggle-latch! unlatch-all! aim-held! toggle-aim! push-cards pad
        unresolved strip-devices return-devices)

(def cards (list :rhythm :vocals :synths))

(def card-name (card) (substring (str card) 1))

;; The bank: up to 8 moves (their devices must fit the chains).
(def bank (self) (mv/move-entries))

(def strip-devices (self) (reduce |acc m| (append acc (mv/move-devices m :strip)) (list) (bank self)))
(def return-devices (self) (reduce |acc m| (append acc (mv/move-devices m :return)) (list) (bank self)))

;; The chain each side holds, as an entry for alez.fx.chain lookups.
(def side-entry (self side)
  (dict :devices (if (= side :strip) (strip-devices self) (return-devices self))))

(def has-return? (self) (not (empty? (return-devices self))))

;; ── Push state ───────────────────────────────────────────────────────────
;;
;; self.push: (dict :latched (ids) :aim (dict id (cards))), the latches and
;; the cards each latch is aimed at (empty = every card).
;; held-aim: cards aimed while a move's key is held, by move id; dropped
;; on release.

(def push-of (self) (if self.push self.push (dict :latched (list) :aim (dict))))

(def latched? (self id) (not (empty? (filter |i| (= i id) (get (push-of self) :latched)))))

(def set-push! (self p)
  (do (set! self.push p) (instance-tick-wake self)))

(def toggle-latch! (self id)
  (let ((p (push-of self))
        (on (latched? self id)))
    (set-push! self (merge p :latched (if on (filter |i| (not (= i id)) (get p :latched))
                                         (cons id (get p :latched)))
                             :aim (merge (get p :aim) id (list))))))

(def unlatch-all! (self)
  (set-push! self (dict :latched (list) :aim (dict))))

(def toggle-in (xs x) (if (empty? (filter |y| (= y x) xs)) (append xs (list x)) (filter |y| (not (= y x)) xs)))

;; A latched move's aim: click a card to add it, again to drop it.
(def toggle-aim! (self id card)
  (let ((p (push-of self)) (aim (get p :aim)) (cur (or (get aim id) (list))))
    (set-push! self (merge p :aim (merge aim id (toggle-in cur card))))))

(def held-aim (dict))

(def held-moves (self) (filter |m| (key-held? m.key) (bank self)))

(def engaged? (self m) (or (key-held? m.key) (latched? self m.id)))

(def engaged-moves (self) (filter |m| (engaged? self m) (bank self)))

(def any-engaged? (self) (not (empty? (engaged-moves self))))

;; 1/2/3 while a key is held: aim the held moves at that card too. With
;; nothing held, it aims the latched moves. Returns true when consumed.
(def aim-held! (self card)
  (let ((held (held-moves self)))
    (if (not (empty? held))
      (do (for-each |m| (let ((cur (or (get held-aim m.id) (list))))
                          (when (empty? (filter |c| (= c card) cur))
                            (set! held-aim (merge held-aim m.id (append cur (list card))))))
                    held)
          (instance-tick-wake self)
          true)
      (let ((ls (get (push-of self) :latched)))
        (if (empty? ls)
          false
          (do (for-each |id| (toggle-aim! self id card) ls) true))))))

(def targets (self m)
  (let ((h (if (key-held? m.key) (or (get held-aim m.id) (list)) (list)))
        (l (if (latched? self m.id) (or (get (get (push-of self) :aim) m.id) (list)) (list))))
    (cond ((not (empty? h)) h) ((not (empty? l)) l) (else cards))))

;; Cards any engaged move hits.
(def push-cards (self)
  (filter |c| (not (empty? (filter |m| (not (empty? (filter |t| (= t c) (targets self m))))
                                   (engaged-moves self))))
          cards))

;; The pad, 0 … 1 each way (centre 0.5, y up), from the orb.
(def pad (self)
  (list (clamp (/ (+ (/ self.orb-x 0.26) 1) 2) 0 1)
        (clamp (/ (+ (/ self.orb-y 0.26) 1) 2) 0 1)))

;; ── Rig plumbing ─────────────────────────────────────────────────────────

(def channel-key (self m ch card)
  (str "spores/" self.id "/mv-" (card-name m.id) "-" (card-name ch.id) "-" (card-name card)))

(def macro-keys (self)
  (reduce |acc m| (append acc (reduce |a2 ch| (append a2 (map |c| (channel-key self m ch c) cards))
                                      (list) m.channels))
          (list) (bank self)))

(def owned-macro (self key)
  (first (filter |m| (and (= m.owner-instance self.id) (= m.script-key key)) (macros))))

;; The retired DJ-mixer section's macros, deleted once found.
(def retired-suffixes (list "/color-param" "/beat-depth-" "/beat-gate-" "/color-l-" "/color-r-" "/color-a-"))

(def retired-macros (self)
  (filter |m| (and (= m.owner-instance self.id)
                   (not (empty? (filter |s| (str-contains? m.script-key s) retired-suffixes))))
          (macros)))

(def return-name (card) (str (rig/card-group-name card) " FX"))
(def strip-name (card) (str (rig/card-group-name card) " Strip"))

(def owned-bus-named (self nm)
  (let ((ids (get (rig/owned-row self) :owned-buses)))
    (first (filter |b| (and (= b.name nm) (list? ids) (not (empty? (filter |i| (= i b.bid) ids))))
                   (buses)))))

(def return-bus (self card) (owned-bus-named self (return-name card)))
(def strip-bus (self card) (owned-bus-named self (strip-name card)))

;; Is the card bus routed into its strip?
(def routed? (self card)
  (let ((cb (rig/rig-bus self card)) (sb (strip-bus self card)))
    (and cb sb cb.output (= cb.output.bid sb.bid))))

;; Rig tracks of a card (base and alt slots).
(def card-tracks (self card)
  (filter |t| t
          (map |k| (rig/rig-track self k)
               (filter |k| (= (first (nth rig/track-roles k)) card) (range rig/track-count)))))

;; Which side a move's tag lives on.
(def side-of (m tag)
  (if (empty? (filter |d| (= d.tag tag) (get m :strip))) :return :strip))

(def side-bus (self card side) (if (= side :strip) (strip-bus self card) (return-bus self card)))

;; A value in display units, or (:beats n): the option of d's param nearest n.
(def resolve-value (d pname v)
  (if (and (list? v) (= (first v) :beats))
    (cat/option-for-beats (if d (device-param d pname) nil) (nth v 1))
    v))

;; A channel target (tag param lo hi curve) → a resolved macro spec on the
;; card's chain, or nil while its device is missing.
(def target-spec (self card m spec)
  (let ((side (side-of m (first spec)))
        (b (side-bus self card side))
        (e (side-entry self side))
        (tag (mv/move-tag m (first spec)))
        (d (chain/device-of-tag b 0 e tag)))
    (chain/spec-target b 0 e (list tag (nth spec 1)
                                   (resolve-value d (nth spec 1) (nth spec 2))
                                   (resolve-value d (nth spec 1) (nth spec 3))
                                   (nth spec 4)))))

(def apply-init! (self card)
  (for-each |side| (let ((b (side-bus self card side)) (e (side-entry self side)))
                     (for-each |dv| (let ((d (chain/device-of-tag b 0 e dv.tag)))
                                      (for-each |pv| (chain/set-base! d (first pv) (resolve-value d (first pv) (nth pv 1)))
                                                dv.init))
                               e.devices))
            (list :strip :return)))

;; Per-module memo: the bank (move ids) each card's :init and sends were
;; written for. A reopened project re-applies once, which is harmless.
(def applied (list))

(def bank-key (self) (map |m| m.id (bank self)))

(def applied? (self card)
  (not (empty? (filter |r| (and (= (first r) card) (= (nth r 1) (bank-key self))) applied))))

(def mark-applied! (self card)
  (set! applied (cons (list card (bank-key self)) (filter |r| (not (= (first r) card)) applied))))

;; One reconcile step for card: chains, init and sends, mappings. Returns
;; true when everything matches.
(def sync-card! (self card)
  (let ((sb (strip-bus self card))
        (rb (return-bus self card)))
    (if (or (= sb nil) (= rb nil))
      false
      (let ((s-ok (chain/sync-chain! sb 0 (strip-devices self)))
            (r-ok (chain/sync-chain! rb 0 (return-devices self))))
        (if (not (and s-ok r-ok))
          false
          (do
            (when (not (applied? self card))
              (do (apply-init! self card)
                  ;; Full sends into the return only while a move lives
                  ;; there, behind its gate: a send into an empty return
                  ;; would be a second, unmutable copy of the card.
                  (for-each |t| (host-command "set-track-bus-send"
                                  (dict :track t.index :bus rb.index :amount (if (has-return? self) 1 0)))
                            (card-tracks self card))
                  (mark-applied! self card)))
            (reduce |ok m| (reduce |ok2 ch| (and (chain/sync-macro! (owned-macro self (channel-key self m ch card))
                                                                   (map |s| (target-spec self card m s) ch.targets))
                                                 ok2)
                                   ok m.channels)
                    true (bank self))))))))

(def fx-ready? (self)
  (and (rig/rig-ready? self)
       (empty? (filter |k| (= (owned-macro self k) nil) (macro-keys self)))
       (empty? (filter |c| (not (and (return-bus self c) (routed? self c))) cards))))

;; Missing macros and buses, requested once per wait; retired macros go.
(def ensure-wait 0)

(def ensure! (self)
  (if (> ensure-wait 0)
    (set! ensure-wait (- ensure-wait 1))
    (do
      (for-each |m| (host-command "macro-delete" (dict :id m.mid)) (retired-macros self))
      (for-each |k| (when (= (owned-macro self k) nil)
                      (macro-ensure-owned k (str "Spores " (substring k (+ (len (str "spores/" self.id)) 4)))
                                          self.id ""))
                (macro-keys self))
      (for-each |c| (do (when (= (return-bus self c) nil)
                          (host-command "instance-add-owned-bus" (dict :id self.id :name (return-name c))))
                        (when (= (strip-bus self c) nil)
                          (host-command "instance-add-owned-bus" (dict :id self.id :name (strip-name c))))
                        (let ((cb (rig/rig-bus self c)) (sb (strip-bus self c)))
                          (when (and cb sb (not (routed? self c)))
                            (set! cb.output sb))))
                cards)
      (set! ensure-wait 30))))

;; ── Driving the macros ───────────────────────────────────────────────────

(def write! (m v)
  (when (and m (> (abs (- m.value v)) 0.0005)) (set! m.value v)))

;; Can the card be heard? Not when its bus is muted, or another card is
;; soloed. The return's gate follows it: the sends tap the tracks before
;; the card bus, so a muted card's echo stops taking new audio (its tail
;; rings out, like a DJM fader pulled down).
(def audible? (self card)
  (let ((b (rig/rig-bus self card))
        (solo (filter |c| (let ((cb (rig/rig-bus self c))) (and cb cb.soloed)) cards)))
    (and b (not b.muted)
         (or (empty? solo) (not (empty? (filter |c| (= c card) solo)))))))

;; A channel's next value: its :value while on, else toward :rest (held
;; when nil), gliding over :release seconds.
(def next-value (ch on xy cur dt)
  (if on
    (clamp ((get ch :value) (first xy) (nth xy 1)) 0 1)
    (let ((rest (get ch :rest)) (rel (or (get ch :release) 0)))
      (cond ((= rest nil) cur)
            ((or (<= rel 0) (< (abs (- cur rest)) 0.002)) rest)
            ;; Exponential, with a linear floor so it lands within rel.
            (else (let ((d (- rest cur))
                        (step (max (* (abs d) (/ (* 3 dt) rel)) (/ dt rel))))
                    (if (<= (abs d) step) rest (+ cur (if (> d 0) step (- 0 step))))))))))

(def drive! (self dt)
  (let ((xy (pad self)))
    (for-each |m| (let ((e (engaged? self m)) (ts (targets self m)))
                    (for-each |card| (let ((on (and e (not (empty? (filter |t| (= t card) ts))) (audible? self card))))
                                       (for-each |ch| (let ((mm (owned-macro self (channel-key self m ch card))))
                                                        (when mm (write! mm (next-value ch on xy mm.value dt))))
                                                 m.channels))
                              cards))
              (bank self))))

;; Is any channel still on its way to rest?
(def gliding? (self)
  (not (empty? (filter |m| (not (empty? (filter |ch| (let ((rest (get ch :rest)))
                                                         (and rest (not (empty? (filter |c| (let ((mm (owned-macro self (channel-key self m ch c))))
                                                                                             (and mm (> (abs (- mm.value rest)) 0.002))))
                                                                                       cards)))))
                                                m.channels)))
                       (bank self))))

;; Per frame once the rig is ready. Returns true while still building or
;; anything is gliding home.
(def tick-fx! (self dt)
  (do
    ;; A released key forgets its aim.
    (for-each |m| (when (and (get held-aim m.id) (not (key-held? m.key)))
                    (set! held-aim (merge held-aim m.id nil)))
              (bank self))
    (if (not (rig/rig-ready? self))
      false
      (if (not (fx-ready? self))
        (do (ensure! self) true)
        (let ((r (sync-card! self :rhythm))
              (v (sync-card! self :vocals))
              (s (sync-card! self :synths)))
          (do (drive! self dt)
              (or (not (and r v s)) (gliding? self))))))))

;; Diagnostics: the card's targets and inits that name no param of their
;; device, as strings. Empty when all resolve.
(def unresolved (self card)
  (reduce |acc m|
    (append acc
      (append
        (map |s| (str (card-name m.id) " " (first s) " " (nth s 1))
             (filter |s| (= (target-spec self card m s) nil)
                     (reduce |a ch| (append a ch.targets) (list) m.channels)))
        (reduce |a side| (let ((b (side-bus self card side)) (e (side-entry self side)))
                           (append a (reduce |a2 dv| (let ((d (chain/device-of-tag b 0 e (mv/move-tag m dv.tag))))
                                                       (append a2 (map |pv| (str (card-name m.id) " " dv.name " init " (first pv))
                                                                       (filter |pv| (or (= d nil) (= (device-param d (first pv)) nil))
                                                                               dv.init))))
                                             (list) (get m side))))
                (list) (list :strip :return))))
    (list) (bank self)))
