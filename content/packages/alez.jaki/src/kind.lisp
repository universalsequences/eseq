;; alez.jaki.kind — jaki without typing: the `jaki` instance kind
;; (docs/jaki-kind-spec.md).
;;
;; A jaki pattern is figures plus routed rows:
;;
;;   (jak "hello" :16
;;     . . -                  <- the figure strip:  [. . -] [+]
;;     -> 0 left              <- row 0:  [1 Kick ▾]  left  +
;;     -> 2 (trunc 3) right)  <- row 2:  [3 Hat ▾]  (trunc 3)  right  +
;;
;; An instance holds any number of patterns, each its own figure strip and
;; rows — one jaki voice each, cycling on its own beside the others (kick and
;; snare on `. . -`, the hat on `. -`). `+ pattern` adds one.
;;
;; A row's modifiers are one sexp-slot (docs/sexp-slot-spec.md): type
;; `(every 2 (rev swap))` on its `+`, scrub numbers, pick words; any argument
;; may be a list, one per cycle.
;;
;; A row is a lane (jaki-sequencer-spec §7.6). Its number, at the left, is how
;; other rows name it; double-click it to give it a name instead. Row words
;; `(like LANE)` (that lane's whole chain, live) and `(steal LANE :scope)`
;; (priority over it) pick from the pattern's other lanes. Right-click a row
;; for Copy / Paste / Paste as Link / Duplicate / Name / Detach / Clear.
;;
;; A row's `rules` toggle, before its words, opens a box of its rules under it
;; (docs/jaki-row-processes-spec.md §9, §15), one line each: TRIGGER ->
;; STAGES… ACTIONS…, both sexp-slots; `+ rule` adds one, and the row's seed
;; (rarely touched: it rerolls the coins) sits at the right of that line.
;;
;; Each instance ("New jaki" on the package row, or "New jaki in rack" on a
;; rack) is the host's: it publishes the :generator under its own id, gets its
;; own `*jaki · <label>*` buffer and tab, and renders (jk-panel self) there.
;; Rack-owned, a row's route is a pad (rack member) instead of a track.
;;
;; STATE: the pattern is the instance's :document (per scene, saved,
;; undoable, read by the scheduler tick as `self`); nothing here is global.

(module alez.jaki.kind)

(import alez.jaki.doc)
(import alez.jaki.chords)
(import eseq.view-kit :refer (color-rgba open-menu! menu-of listed?))
(import eseq.kinds :refer (tracks groups generator-of generator-mark-named generator-mark-of))
(import eseq.scene-banks :refer (scene-viewed-bank bank-tracks))
(import eseq.glance)

(export jk-panel
        ;; the row menu's edits, for tests
        jk-commit-name jk-hold-row jk-paste-row jk-paste-link jk-duplicate-row
        jk-detach-row jk-clear-row)

(def jk-max-rows 16)
(def jk-row-height 1.3)

;; ── small list helpers ─────────────────────────────────────────────────────

(def jk-update-nth (items index update)
  (map (lambda (i) (if (= i index) (update (nth items i)) (nth items i)))
       (range 0 (len items))))

(def jk-remove-nth (items index)
  (reduce (lambda (acc i) (if (= i index) acc (append acc (list (nth items i)))))
          (list) (range 0 (len items))))

(def jk-index-of (xs item)
  (reduce (lambda (acc i) (if (and (< acc 0) (= (nth xs i) item)) i acc))
          -1 (range 0 (len xs))))

;; ── document edits (each is one undoable scene-slot edit) ──────────────────
;; Pattern 0 is the document's own figures/rows/row-count; pattern k > 0 is
;; entry k - 1 of self.patterns (alez.jaki.doc, the document).

(def jk-patterns (self)
  (alez.jaki.doc/pattern-list self.figures self.rows self.row-count self.patterns))

(def jk-put (self k field value)
  (if (= k 0)
    (if (= field :figures)
      (set! self.figures value)
      (if (= field :rows) (set! self.rows value) (set! self.row-count value)))
    (set! self.patterns
      (jk-update-nth self.patterns (- k 1) (lambda (p) (merge p field value))))))

(def jk-field (self k field) (get (nth (jk-patterns self) k) field))

(def jk-add-figure (self k label)
  (let ((i (jk-index-of alez.jaki.doc/figure-option-labels label)))
    (if (>= i 0)
      (jk-put self k :figures
        (append (jk-field self k :figures)
                (list (nth (nth alez.jaki.doc/figure-options i) 1))))
      nil)))

(def jk-replace-figure (self k index label)
  (let ((i (jk-index-of alez.jaki.doc/figure-option-labels label)))
    (if (>= i 0)
      (jk-put self k :figures
        (jk-update-nth (jk-field self k :figures) index
          (lambda (f) (alez.jaki.doc/with-times
                        (nth (nth alez.jaki.doc/figure-options i) 1)
                        (alez.jaki.doc/figure-times f)))))
      nil)))

;; How many times the figure plays back to back (×1 … ×16).
(def jk-set-figure-times (self k index n)
  (jk-put self k :figures
    (jk-update-nth (jk-field self k :figures) index
      (lambda (f) (alez.jaki.doc/with-times f (max 1 (min 16 n)))))))

(def jk-remove-figure (self k index)
  (jk-put self k :figures (jk-remove-nth (jk-field self k :figures) index)))

;; Rows are stored only as far as the last one ever edited; the rest read the
;; default (off, no modifiers).
(def jk-edit-row (self k index update)
  (let ((rows (jk-field self k :rows)))
    (let ((padded (if (< index (len rows))
                    rows
                    (append rows (map (lambda (j) alez.jaki.doc/default-row)
                                      (range (len rows) (+ index 1)))))))
      (jk-put self k :rows (jk-update-nth padded index update)))))

;; A row switched to Chords with nothing on it gets a progression to hear
;; and edit: I IV V7 I in C, one chord per cycle.
(def jk-chords-starter
  (list (list "key" "C" ":major")
        (list "chord" (list "I" "IV" "V7" "I"))))

;; `pick`: (list route variant) from jk-route-of-label; variant 0 plays the
;; member's plain pad (docs/rack-pad-variants-spec.md §7)
(def jk-set-route (self k index pick)
  (let ((route (first pick)) (variant (nth pick 1)))
    (jk-edit-row self k index
      (lambda (row)
        (if (and (= route alez.jaki.doc/chords-route) (empty? (alez.jaki.doc/row-mods row)))
          (merge row :route route :variant 0 :mods jk-chords-starter)
          (merge row :route route :variant variant))))))

(def jk-set-mods (self k index mods)
  (jk-edit-row self k index (lambda (row) (merge row :mods mods))))

;; ── lanes: names, links, the row menu ─────────────────────────────────────
;; (alez.jaki.doc, "lanes"). A lane reference is stored as the lane's label:
;; its name, or its number as a word. Whatever changes a label — a rename, a
;; row moving down — rewrites the references to it in the same edit.

(def jk-take (xs n) (map (lambda (i) (nth xs i)) (range 0 (min n (len xs)))))

(def jk-padded-rows (rows n)
  (if (< n (len rows))
    rows
    (append rows (map (lambda (j) alez.jaki.doc/default-row) (range (len rows) (+ n 1))))))

;; a stored lane reference naming `old`: the label itself, or a typed number
(def jk-ref-is? (x old)
  (or (= x old) (and (number? x) (= (str (round x)) old))))

;; a row's words with every lane reference passed through `f`
(def jk-map-refs (row f)
  (merge row :mods
    (map (lambda (m)
           (if (alez.jaki.doc/like-item? m)
             (list "like" (f (nth m 1)))
             (if (alez.jaki.doc/steal-item? m)
               (cons "steal" (map (lambda (x) (if (or (= x "all") (and (string? x) (= (substring x 0 1) ":")))
                                                x
                                                (f x)))
                                  (rest m)))
               m)))
         (alez.jaki.doc/row-mods row))))

(def jk-relabel (rows old new)
  (map (lambda (row) (jk-map-refs row (lambda (x) (if (jk-ref-is? x old) new x)))) rows))

;; One write for a pattern's rows and row count, so they undo together.
(def jk-put-rows (self k rows count)
  (if (= k 0)
    (__instance-doc-write-many self "rows" rows "row-count" count)
    (set! self.patterns
      (jk-update-nth self.patterns (- k 1)
        (lambda (p) (merge p :rows rows :row-count count))))))

;; A name another lane answers to, a number, or a steal word would make
;; references ambiguous: such a name is refused (the old label stays).
(def jk-name-ok? (name rows count index)
  (and (not (= name "all"))
       (and (not (= (substring name 0 1) ":"))
            (and (not (number? (read-string name)))
                 (not (listed? name (alez.jaki.doc/lane-labels rows count index)))))))

(def jk-start-naming (self k index)
  (let ((name (alez.jaki.doc/row-name (alez.jaki.doc/row-at (jk-field self k :rows) index))))
    (set! self.name-draft (if name name ""))
    (set! self.naming (jk-rules-key k index))))

;; "" clears the name: the row answers to its number again
(def jk-commit-name (self k index)
  (let ((rows (jk-padded-rows (jk-field self k :rows) index))
        (count (jk-field self k :row-count))
        (name self.name-draft))
    (set! self.naming "")
    (when (or (= name "") (jk-name-ok? name rows count index))
      (let ((old (alez.jaki.doc/lane-label rows index))
            (new (if (= name "") (str index) name)))
        (jk-put self k :rows
          (jk-relabel (jk-update-nth rows index (lambda (row) (merge row :name name)))
                      old new))))))

;; the row menu's target, and the copied lane. Singletons: one menu is open
;; at a time, and a lane copied in one jaki pastes into another.
(def-kind jk-row-menu
  :key ()
  :state ((open false)
          (at :point :default nil)
          (inst :any :default nil)
          (k 0)
          (index 0)))

(def-kind jk-clip
  :key ()
  :state ((row :any :default nil)
          (inst :any :default nil)
          (k 0)
          (index 0)))

(def jk-open-row-menu (self k index event)
  (set! jk-row-menu.inst self.id)
  (set! jk-row-menu.k k)
  (set! jk-row-menu.index index)
  (open-menu! jk-row-menu event))

;; a row's words as the text a jak form holds: left (dashdecay 0)
(def jk-row-text (row)
  (reduce (lambda (acc w) (if (= acc "") (source w) (str acc " " (source w))))
          "" (map alez.jaki.doc/mod-form (get row :mods))))

;; Copy keeps the lane here (words, rules, seed) and puts its words on the
;; system clipboard as text.
(def jk-hold-row (self k index)
  (set! jk-clip.row (alez.jaki.doc/row-at (jk-field self k :rows) index))
  (set! jk-clip.inst self.id)
  (set! jk-clip.k k)
  (set! jk-clip.index index))

(def jk-copy-row (self k index)
  (jk-hold-row self k index)
  (clipboard-write (jk-row-text jk-clip.row)))

(def jk-row-seed (row) (let ((s (get row :seed))) (if (and (number? s) (>= s 0)) s -1)))

;; Paste replaces the row's words, rules and seed; its destination and its
;; name stay.
(def jk-paste-row (self k index)
  (let ((src jk-clip.row))
    (when src
      (jk-edit-row self k index
        (lambda (row)
          (merge row :mods (alez.jaki.doc/row-mods src)
                     :procs (alez.jaki.doc/row-procs src)
                     :seed (jk-row-seed src)))))))

;; the copied lane can be linked to from row `index`: same jaki, same pattern
;; (a link shares the pattern's figures), another row
(def jk-can-link? (self k index)
  (and jk-clip.row
       (and (= jk-clip.inst self.id)
            (and (= jk-clip.k k)
                 (and (not (= jk-clip.index index))
                      (< jk-clip.index (jk-field self k :row-count)))))))

(def jk-paste-link (self k index)
  (when (jk-can-link? self k index)
    (let ((ref (alez.jaki.doc/lane-label (jk-field self k :rows) jk-clip.index)))
      (jk-edit-row self k index
        (lambda (row) (merge row :mods (list (list "like" ref)) :procs (list) :seed -1))))))

;; A copy of the row right under it, without its name. Rows below move down
;; one (the last falls off a full pattern), and references to their numbers
;; follow them.
(def jk-duplicate-row (self k index)
  (let ((count (jk-field self k :row-count)))
    (let ((rows (jk-padded-rows (jk-field self k :rows) (- count 1))))
      (let ((moved (reduce (lambda (rs j) (jk-relabel rs (str j) (str (+ j 1))))
                           rows
                           ;; highest first, so a moved number is not moved twice
                           (map (lambda (i) (- (+ count index) i)) (range (+ index 1) count))))
            (n (min jk-max-rows (+ count 1))))
        ;; a copied lane below the new row moved down with the rest
        (when (and (= jk-clip.inst self.id) (and (= jk-clip.k k) (> jk-clip.index index)))
          (set! jk-clip.index (+ jk-clip.index 1)))
        (jk-put-rows self k
          (jk-take (append (jk-take moved (+ index 1))
                           (list (merge (nth moved index) :name ""))
                           (map (lambda (j) (nth moved j)) (range (+ index 1) (len moved))))
                   jk-max-rows)
          n)))))

(def jk-row-links? (row)
  (reduce (lambda (a m) (or a (alez.jaki.doc/like-item? m))) false (alez.jaki.doc/row-mods row)))

;; Detach: each (like LANE) becomes a copy of what the link gave the row:
;; that lane's words as they are now (not its steals, which a link never
;; carries), its rules, and its seed when the row has none of its own.
(def jk-detach-row (self k index)
  (let ((rows (jk-field self k :rows)) (count (jk-field self k :row-count)))
    (let ((master (lambda (m)
                    (let ((j (alez.jaki.doc/lane-ref-index rows count (nth m 1))))
                      (if (and (>= j 0) (not (= j index))) (alez.jaki.doc/row-at rows j) nil)))))
      (jk-edit-row self k index
        (lambda (row)
          (let ((got (reduce (lambda (acc m)
                               (let ((src (if (alez.jaki.doc/like-item? m) (master m) nil)))
                                 (if src
                                   (dict :mods (append (get acc :mods)
                                                       (filter (lambda (x) (not (alez.jaki.doc/steal-item? x)))
                                                             (alez.jaki.doc/row-mods src)))
                                         :procs (append (get acc :procs) (alez.jaki.doc/row-procs src))
                                         :seed (if (< (get acc :seed) 0) (jk-row-seed src) (get acc :seed)))
                                   (if (alez.jaki.doc/like-item? m)
                                     acc
                                     (merge acc :mods (append (get acc :mods) (list m)))))))
                             (dict :mods (list) :procs (list) :seed (jk-row-seed row))
                             (alez.jaki.doc/row-mods row))))
            (merge row :mods (get got :mods)
                       :procs (append (get got :procs) (alez.jaki.doc/row-procs row))
                       :seed (get got :seed))))))))

(def jk-clear-row (self k index)
  (jk-edit-row self k index (lambda (row) (merge row :mods (list) :procs (list) :seed -1))))

(def jk-menu-do (action)
  (set! jk-row-menu.open false)
  (action))

;; The open row menu, drawn by the jaki whose row it is.
(def jk-row-menu-view (self)
  (if (and (= jk-row-menu.inst self.id) (< jk-row-menu.k (len (jk-patterns self))))
    (let ((k jk-row-menu.k) (index jk-row-menu.index))
      (let ((row (alez.jaki.doc/row-at (jk-field self k :rows) index)))
        (menu-of jk-row-menu
          (menu-item "Copy Lane" :key "jaki-row-menu-copy"
            :on-select (lambda (event) (jk-menu-do (lambda () (jk-copy-row self k index)))))
          (menu-item "Paste Lane" :key "jaki-row-menu-paste"
            :disabled (not jk-clip.row)
            :on-select (lambda (event) (jk-menu-do (lambda () (jk-paste-row self k index)))))
          (menu-item "Paste as Link" :key "jaki-row-menu-paste-link"
            :disabled (not (jk-can-link? self k index))
            :on-select (lambda (event) (jk-menu-do (lambda () (jk-paste-link self k index)))))
          (menu-item "Duplicate Below" :key "jaki-row-menu-duplicate"
            :on-select (lambda (event) (jk-menu-do (lambda () (jk-duplicate-row self k index)))))
          (menu-item "Name Lane…" :key "jaki-row-menu-name"
            :on-select (lambda (event) (jk-menu-do (lambda () (jk-start-naming self k index)))))
          (menu-item "Detach Link" :key "jaki-row-menu-detach"
            :disabled (not (jk-row-links? row))
            :on-select (lambda (event) (jk-menu-do (lambda () (jk-detach-row self k index)))))
          (menu-item "Clear Lane" :key "jaki-row-menu-clear"
            :on-select (lambda (event) (jk-menu-do (lambda () (jk-clear-row self k index))))))))
    nil))

;; What a row's (like LANE) words bring in, spelled out dim after its own
;; words — or, in the error color, the lane they cannot find.
(def jk-link-hint (rows count row index)
  (reduce
    (lambda (acc m)
      (if (alez.jaki.doc/like-item? m)
        (let ((j (alez.jaki.doc/lane-ref-index rows count (nth m 1))))
          (if (or (< j 0) (= j index))
            (list (str "no lane " (nth m 1)) :error)
            (if (and acc (= (nth acc 1) :error))
              acc
              (let ((src (alez.jaki.doc/row-at rows j)))
                (let ((n (len (alez.jaki.doc/row-procs src))) (text (jk-row-text src)))
                  (list (str (if acc (str (nth acc 0) "  ") "")
                             (if (= text "") "(no words)" text)
                             (if (> n 0) (str "  + rules " n) ""))
                        :dim))))))
        acc))
    nil (alez.jaki.doc/row-mods row)))

;; The row's lane label: its name or number. Double-click names it.
(def jk-label-width 4.6)

(def jk-row-label (self k index row live)
  (if (= self.naming (jk-rules-key k index))
    (text-input :key (jk-key k (str "jaki-row-name-" index))
      :width jk-label-width :height jk-row-height :font-size 9
      :value self.name-draft :placeholder (str index)
      :auto-focus true :select-all-on-focus true
      :on-change (lambda (value) (set! self.name-draft value))
      :on-submit (lambda () (jk-commit-name self k index))
      :on-cancel (lambda () (set! self.naming "")))
    (let ((name (alez.jaki.doc/row-name row)))
      (label (if name name (str index)) :key (jk-key k (str "jaki-row-label-" index))
        :width jk-label-width :height jk-row-height :font-size 9 :h-align :center
        :color (if name :process-lane-accent (if live :foreground :dim)) :bg :transparent
        :on-double-click (lambda (event) (jk-start-naming self k index))
        :on-right-click (lambda (event) (jk-open-row-menu self k index event))))))

;; ── row rules (docs/jaki-row-processes-spec.md §9; stored as :procs) ───────

(def jk-set-procs (self k index procs)
  (jk-edit-row self k index (lambda (row) (merge row :procs procs))))

(def jk-set-chain (self k index c chain)
  (jk-set-procs self k index
    (jk-update-nth (alez.jaki.doc/row-procs (alez.jaki.doc/row-at (jk-field self k :rows) index))
                   c (lambda (old) chain))))

;; A row without :seed plays its route index as the seed (alez.jaki.core
;; seed-route); the picker shows that, and any edit pins the number.
(def jk-set-seed (self k index v)
  (jk-edit-row self k index (lambda (row) (merge row :seed (max 0 (round v))))))

;; which row's rules box is open: "k:index", or "" (a view cell)
(def jk-rules-key (k index) (str k ":" index))
(def jk-rules-open? (self k index) (= self.rules-open (jk-rules-key k index)))
(def jk-toggle-rules (self k index)
  (set! self.rules-open (if (jk-rules-open? self k index) "" (jk-rules-key k index))))

(def jk-add-rule (self k index)
  (jk-set-procs self k index
    (append (alez.jaki.doc/row-procs (alez.jaki.doc/row-at (jk-field self k :rows) index))
            (list alez.jaki.doc/new-chain))))

(def jk-add-pattern (self)
  (set! self.patterns (append self.patterns (list alez.jaki.doc/new-pattern))))

;; Removing the first pattern moves the second into its place.
(def jk-remove-pattern (self k)
  ;; a copied lane's pattern number no longer says where it came from
  (when (= jk-clip.inst self.id) (set! jk-clip.k -1))
  (if (> k 0)
    (set! self.patterns (jk-remove-nth self.patterns (- k 1)))
    (if (empty? self.patterns)
      nil
      (let ((next (first self.patterns)))
        ;; One host write so the four fields land, publish and undo together.
        (__instance-doc-write-many self
          "figures" (get next :figures)
          "rows" (get next :rows)
          "row-count" (get next :row-count)
          "patterns" (rest self.patterns))))))

;; How the pattern is clocked (docs/jaki-trig-modes-spec.md): loop on the
;; transport, or wait for a sequencer (a neuron routed here) to gate it.
(def jk-set-mode (self label)
  (let ((i (jk-index-of alez.jaki.doc/mode-labels label)))
    (if (>= i 0) (set! self.mode (nth alez.jaki.doc/modes i)) nil)))

;; The instance's clock offset (eseq-jrrq): sixteenths the whole stream plays
;; late (early when negative) — a translation in time, not a rotation, with
;; quant still on the bar grid.
(def jk-max-offset 64)

(def jk-set-offset (self v)
  (set! self.offset (max (- 0 jk-max-offset) (min jk-max-offset (round v)))))

(def jk-mode-index (self)
  (max 0 (jk-index-of alez.jaki.doc/modes (alez.jaki.doc/mode-of self.mode))))

(def jk-set-row-count (self k n)
  (jk-put self k :row-count (max 1 (min jk-max-rows (round n)))))

;; ── routes ─────────────────────────────────────────────────────────────────

;; The tracks a row may play: the project's, or on a rack its members (its
;; pads), in member order. `self.owner` is `:project` or the rack's group id.
(def jk-route-tracks (self)
  (let ((owner self.owner))
    (if (number? owner)
      (let ((rack (first (filter (lambda (g) (= g.gid owner)) (groups)))))
        (if rack rack.tracks (list)))
      (tracks))))

;; Option 0 is Off; option k+1 is route k (a track, or pad k on a rack).
;; Option 0 is Off, then the routes; the last is Chords: the row declares
;; the chord the other rows read (docs/harmony-declaration-spec.md).
(def jk-chords-label "Chords")

;; A drum-rack member's variant pads, in pad order (none for a track outside
;; a rack): each is a route of its own (docs/rack-pad-variants-spec.md §7).
(def jk-track-variants (t)
  (let ((p (if t t.pad nil)))
    (if p
      (filter (lambda (v) (and (= v.track t) (> v.variant 0))) p.group.pads)
      (list))))

(def jk-track-label (t) (str (eseq.kinds/track-number t) " " t.name))

;; "2 Latent Kick · D4 tight" (the note alone while unnamed)
(def jk-variant-label (t v)
  (str (jk-track-label t) " · " v.label (if (= v.name "") "" (str " " v.name))))

;; The menu's entries for tracks `ts`: each track, then its variants, as
;; (list track variant label).
(def jk-route-entries (ts)
  (reduce
    (lambda (acc t)
      (append acc
              (cons (list t 0 (jk-track-label t))
                    (map (lambda (v) (list t v.variant (jk-variant-label t v)))
                         (jk-track-variants t)))))
    (list) ts))

;; `routes`: (jk-route-tracks self)
(def jk-route-options (routes)
  (append
    (cons "Off" (map (lambda (e) (nth e 2)) (jk-route-entries routes)))
    (list jk-chords-label)))

(def jk-row-variant (row)
  (let ((v (get row :variant))) (if (and (number? v) (> v 0)) v 0)))

(def jk-chords-row? (row) (= (get row :route) alez.jaki.doc/chords-route))

;; `n`: how many routes there are
(def jk-route-index (row n)
  (let ((route (get row :route)))
    (if (jk-chords-row? row)
      (+ 1 n)
      (if (and (number? route) (>= route 0) (< route n))
        (+ route 1)
        0))))

;; The routes row `row`'s menu lists: on a rack its pads all (they follow
;; the kit's on/off together); on the project the tracks the viewed bank
;; `viewed` uses, plus the one the row plays now (docs/rig-spec.md §9). A
;; pick maps back by label over every route (jk-route-of-label), so hidden
;; tracks keep their indices.
(def jk-menu-routes (self routes row viewed)
  (if (number? self.owner)
    ;; Display order, as the grid draws the rack; picks still map back by
    ;; label over `routes` (pad order).
    (eseq.kinds/in-display-order routes)
    (let ((current (jk-row-track routes row)))
      (bank-tracks viewed (if current (list current) (list))))))

;; Row `row`'s option in the menu over `menu` (jk-menu-routes of `routes`).
(def jk-menu-index (routes menu row)
  (let ((entries (jk-route-entries menu)))
    (if (jk-chords-row? row)
      (+ 1 (len entries))
      (let ((at (jk-route-index row (len routes))))
        (if (= at 0)
          0
          (let ((t (nth routes (- at 1))) (variant (jk-row-variant row)))
            (let ((exact (jk-entry-index entries t variant)))
              ;; a variant whose pad is gone shows (and plays) the plain pad
              (+ 1 (max -1 (if (>= exact 0) exact (jk-entry-index entries t 0)))))))))))

(def jk-entry-index (entries t variant)
  (jk-index-of (map (lambda (e) (list (first e) (nth e 1))) entries) (list t variant)))

;; a dropdown label back to (list route variant): Off -1, a track its index,
;; Chords -2; variant 0 unless the label names a pad variant
(def jk-route-of-label (self label)
  (if (= label jk-chords-label)
    (list alez.jaki.doc/chords-route 0)
    (let ((routes (jk-route-tracks self)))
      (let ((entry (first (filter (lambda (e) (= (nth e 2) label)) (jk-route-entries routes)))))
        (if entry
          (list (jk-index-of routes (first entry)) (nth entry 1))
          (list -1 0))))))

;; The track a row plays (a rack's pad → its member track), or nil when the
;; row is Off: the sexp-slot's :dyn-context, so `(plock NAME V)` completes
;; and checks NAME against that track's parameters (jaki-plock-spec §5.3).
(def jk-row-track (routes row)
  (let ((route (get row :route)))
    (if (and (number? route) (>= route 0) (< route (len routes)))
      (nth routes route)
      nil)))

;; `t`: the row's track (jk-row-track)
(def jk-route-color (row t)
  (if (jk-chords-row? row)
    :process-lane-accent
    (if t (color-rgba t.color 1) :mixer-strip-border)))

;; ── generator marks ────────────────────────────────────────────────────────
;; The tick stamps marks as its hits sound (alez.jaki.doc/tick): the playing
;; tick under "", a Chords row's chord under "chord", and per route slot the
;; items applied to the hit and the (seq …) members it played (`(gen-mark v
;; key)`). A mark shows the stamp sounding now, 0 while stopped; it exists
;; from its first stamp on, so a read before that is 0 too.
(def jk-mark-value (self key)
  (let ((m (generator-mark-of self key))) (if m m.value 0)))

;; The mark as a binding: a hit repaints the widget without re-running Lisp.
;; `g`: the instance's generator (generator-of self, taken once per row), or
;; nil.
(def jk-mark-binding (g key)
  (let ((m (if g (generator-mark-named g key) nil))) (if m #'m.value 0)))

;; The chord a Chords row declared last, as it sounds: the tick stamps it as
;; a mark (alez.jaki.chords/field-code); its own subtree, so a chord change
;; repaints only this label. "—" before anything is declared (or stopped).
(def jk-chord-now (self k index)
  (subtree :key (jk-key k (str "jaki-chord-now-" index "-" self.id))
    (let ((name (alez.jaki.chords/decode-name (jk-mark-value self "chord"))))
      (label (if (= name "") "—" name)
        :width 6 :height jk-row-height :font-size 12 :h-align :center
        :color :process-lane-accent :bg :transparent))))

;; ── plock names after a reroute (jaki-plock-spec §6) ──────────────────────
;; The slot draws a name its track does not have in the error color and keeps
;; it; hovering the item says why. One hovered row at a time: the row (its
;; instance id, pattern and index; nil for none) and why.
(def-kind jk-plock-hover
  :key ()
  :state ((row :any :default nil)
          (reason "")))

;; the NAME of a (plock NAME V) item, bare or under (on SEL …); nil otherwise
(def jk-plock-name (item)
  ;; a slot item is a word string, a number, or a list
  (if (and item (not (string? item)) (not (number? item)) (not (empty? item)))
    (if (and (= (first item) "plock") (> (len item) 1) (string? (nth item 1)))
      (nth item 1)
      (if (and (= (first item) "on") (> (len item) 2))
        (jk-plock-name (nth item 2))
        nil))
    nil))

(def jk-plock-reason (item t)
  (let ((name (jk-plock-name item)))
    (if (and (string? name) t (= (dyn-word-valid? "param" t.index name) false))
      (str "not on " t.name)
      nil)))

(def jk-row-id (self k index) (list self.id k index))

(def jk-hover-row (self k index item t)
  (let ((text (jk-plock-reason item t)) (row (jk-row-id self k index)))
    (when text
      (set! jk-plock-hover.row row)
      (set! jk-plock-hover.reason text))
    (unless text
      (when (= jk-plock-hover.row row)
        (set! jk-plock-hover.row nil)))))

(def jk-row-reason (self k index)
  (if (= jk-plock-hover.row (jk-row-id self k index)) jk-plock-hover.reason nil))

;; ── widgets ────────────────────────────────────────────────────────────────

;; a widget key in pattern k (pattern 0 keeps the plain key)
(def jk-key (k name) (if (= k 0) name (str name "-p" k)))

(def jk-add-menu (key text labels placeholder width on-pick)
  (menu-button
    :key key
    :icon text
    :options labels
    :filterable true
    :filter-placeholder placeholder
    :width width :height jk-row-height :font-size 9 :menu-min-width 14
    :corner-radius 16
    :font-size 12
    :bg-color (rgba 0.28 0.20 0.11 1)
    :text-color :process-lane-accent
    :menu-bg :dropdown-menu-bg
    :menu-border-color :dropdown-menu-border
    :hover-bg :dropdown-hover-bg
    :on-change on-pick))

(def jk-x-button (key on-click)
  (button "×" :key key
    :width 1.2 :height 1.0 :padding 0 :font-size 9
    :variant :ghost :background-color :transparent :border-color :none :color :dim
    :on-click (lambda (event) (on-click))))

(def jk-times-labels (map (lambda (n) (list n (str "×" n))) (range 1 17)))

;; One figure box: a dropdown to swap the figure for another, its repeat
;; count, and ×.
(def jk-figure-box (self k index figure)
  (box :key (jk-key k (str "jaki-figure-" index))
    :width 13.6 :height jk-row-height :padding 0.3
    :background-color :mixer-strip-bg  :corner-radius 16
    (h-stack :gap 0.1 :align :center
      (dropdown
        :key (jk-key k (str "jaki-figure-pick-" index))
        :value-index (max 0 (jk-index-of alez.jaki.doc/figure-option-labels
                               (alez.jaki.doc/figure-label figure)))
        :options alez.jaki.doc/figure-option-labels
        :filterable true
          :border-color :transparent
        :width 7.8 :height 1.0 :font-size 13
        :on-change (lambda (label) (jk-replace-figure self k index label)))
      (number-picker
        :key (jk-key k (str "jaki-figure-times-" index))
        :value (alez.jaki.doc/figure-times figure) :min 1 :max 16 :step 1 :decimals 0
        :value-labels jk-times-labels
        :border-color :transparent 
        :width 3.8 :height 1.0 :font-size 11
        :on-change (lambda (v) (jk-set-figure-times self k index v)))
      (jk-x-button (jk-key k (str "jaki-figure-remove-" index))
        (lambda () (jk-remove-figure self k index))))))

(def jk-figure-strip (self k figures)
  (h-stack :gap 0.4 :align :center
    (label "figures" :width 5 :height jk-row-height :font-size 9 :color :dim :bg :transparent)
    (each (range 0 (len figures)) |i| (jk-figure-box self k i (nth figures i)))
    (jk-add-menu (jk-key k "jaki-figure-add") "+  figure" alez.jaki.doc/figure-option-labels
      "Filter figures…" 7
      (lambda (label) (jk-add-figure self k label)))))

;; ── hit strip with playhead ───────────────────────────────────────────────
;; Two cycles of the figure strip's pattern as its symbols — one cell per
;; dot, one double-width cell per dash — figures and cycles set apart. While
;; the transport plays, the symbol under the playhead lights up: the tick
;; stamps (gen-mark (+ tick 1)) at its audio time (alez.jaki.doc/tick), its
;; "" mark shows the latest sounded one (0 when stopped), and the strip
;; locates that tick in the pattern. The strip is its own subtree so the
;; playhead re-runs only it.

(def jk-preview-cycles 2)
(def jk-preview-width 80)

(def jk-last (xs) (nth xs (- (len xs) 1)))

;; hits → symbol cells (dict :e first-hit :units 1|2 :gap spacer-before); a
;; dash's second hit folds into its cell
(def jk-symbol-cells (hits)
  (reduce
    (lambda (acc e)
      (if (= (get e :hit) 2)
        acc
        (let ((prev (if (empty? acc) nil (get (jk-last acc) :e))))
          (append acc
            (list (dict :e e
                        :units (if (= (get e :sym) :dash) 2 1)
                        :gap (if (= prev nil)
                               0
                               (if (not (= (get prev :cycle) (get e :cycle)))
                                 1.2
                                 (if (not (= (get prev :fig) (get e :fig))) 0.4 0)))))))))
    (list) hits))

;; the playing (cycle unit) of pattern p, or nil when stopped
(def jk-playhead (self p)
  (let ((mark (jk-mark-value self "")))
    (if (> mark 0)
      (let ((tick (- mark 1)))
        (let ((loc (alez.jaki.core/locate p tick)))
          (list (nth loc 0) (- tick (nth loc 1)))))
      nil)))

(def jk-cell-playing? (cell ph)
  (if (= ph nil)
    false
    (let ((e (get cell :e)))
      (let ((u0 (/ (nth (get e :off) 0) (nth (get e :off) 1))) (u (nth ph 1)))
        (and (= (get e :cycle) (nth ph 0))
             (<= u0 u) (< u (+ u0 (get cell :units))))))))

(def jk-symbol-cell (key cell w playing? &key (height 1.0) (accent :process-lane-accent))
  (let ((width (+ (* w (get cell :units)) (* 0.08 (- (get cell :units) 1)))))
    (box :key key :width width :height height :padding 0 :corner-radius 6
      :background-color (if playing? accent :mixer-strip-bg)
      (label (if (= (get (get cell :e) :sym) :dash) "-" ".")
        :width width :height height :font-size 11 :h-align :center :v-align :center
        :color (if playing? :bg :dim) :bg :transparent))))

(def jk-preview-strip (self k figures &key (width jk-preview-width) (prefix "")
                                           (height 1.0) (accent :process-lane-accent))
  (let ((body (alez.jaki.doc/figures-body figures)))
    (let ((ph (jk-playhead self (alez.jaki.core/from-list body))))
      (let ((base (if (= ph nil) 0 (- (nth ph 0) (mod (nth ph 0) jk-preview-cycles)))))
        (let ((cells (jk-symbol-cells (alez.jaki.core/preview body base jk-preview-cycles))))
          (let ((units (reduce (lambda (acc c) (+ acc (get c :units))) 0 cells))
                (gaps (reduce (lambda (acc c) (+ acc (get c :gap))) 0 cells)))
            (let ((w (min 1.1 (/ (- width gaps) (max 1 units)))))
              (h-stack :gap 0.08 :align :center
                (each (range 0 (len cells)) |i|
                  (let ((c (nth cells i)))
                    (h-stack :gap 0 :align :center
                      (box :width (get c :gap) :height 1.0 :padding 0 :background-color :transparent)
                      (jk-symbol-cell (str prefix (jk-key k (str "jaki-hit-" i))) c w (jk-cell-playing? c ph)
                        :height height :accent accent))))))))))))

(def jk-preview (self k figures)
  (h-stack :gap 0.4 :align :center
    (label "hits" :width 5 :height jk-row-height :font-size 9 :color :dim :bg :transparent)
    (if (empty? figures)
      (box :width 1 :height 1.0 :background-color :transparent)
      (subtree :key (jk-key k (str "jaki-hits-" self.id))
        (jk-preview-strip self k figures)))))

;; Row i's route in the generator: its place among the live rows before it
;; (alez.jaki.doc/body leaves Off rows out), after every live row of the
;; sounding patterns before it (alez.jaki.doc/patterns-body).
(def jk-live-rows-before (rows i)
  (reduce (lambda (n j) (if (alez.jaki.doc/row-live? (alez.jaki.doc/row-at rows j)) (+ n 1) n))
          0 (range 0 i)))

(def jk-route-base (pats k)
  (reduce (lambda (n j)
            (let ((pat (nth pats j)))
              (if (alez.jaki.doc/pattern-sounds? pat)
                (+ n (jk-live-rows-before (get pat :rows) (get pat :row-count)))
                n)))
          0 (range 0 k)))

;; `sounding`: the row is routed and its pattern plays, so its route has marks
(def jk-row (self k index row route-slot sounding viewed rows count)
  (let ((live (alez.jaki.doc/row-live? row))
        (hint (jk-link-hint rows count row index))
        (routes (jk-route-tracks self))
        (menu (jk-menu-routes self routes row viewed))
        (t (jk-row-track routes row))
        (g (generator-of self))
        (reason (jk-row-reason self k index)))
    (box :key (jk-key k (str "jaki-row-" index))
      :height jk-row-height :padding 0 :background-color :transparent
      :on-right-click (lambda (event) (jk-open-row-menu self k index event))
      (h-stack :gap 0.4 :align :center
        (box :width 0.3 :height jk-row-height :corner-radius 2
          :background-color (jk-route-color row t))
        (jk-row-label self k index row live)
        (dropdown
          :key (jk-key k (str "jaki-route-" index))
          :value-index (jk-menu-index routes menu row)
          :options (jk-route-options menu)
           :bg-color :mixer-strip-bg
          :width 8 :height jk-row-height :font-size 9
          :on-change (lambda (label)
            (jk-set-route self k index (jk-route-of-label self label))))
        (if (jk-chords-row? row) (jk-chord-now self k index) nil)
        (jk-rules-toggle self k index row)
        (sexp-slot
          :key (jk-key k (str "jaki-mods-" index))
          ;; a Chords row offers only progression words
          ;; (like LANE) / (steal LANE …) pick from this pattern's other lanes
          :schema (if (jk-chords-row? row)
                    alez.jaki.doc/chords-row-schema
                    (alez.jaki.doc/row-schema-for (alez.jaki.doc/lane-labels rows count index)))
          :value (alez.jaki.doc/row-mods row)
          :height jk-row-height :font-size 9
          ;; one line always: the row is one line tall, a wrapped second
          ;; line would draw over the next row
          :wrap false
          :head-color :process-lane-accent
          ;; an (on SEL w) item's selector reads apart from its word
          :tint-args '(("on" 0))
          :font-size 11
          ;; the items applied to the sounding hit — (on …) and (every …) —
          ;; ring up: the tick stamps a bitmask per route at each hit's audio
          ;; time (jaki-sequencer-spec §7.3); a render binding, no Lisp rerun
          :lit (if sounding (jk-mark-binding g (str route-slot)) 0)
          ;; and the member of each (seq …) / cycle list the hit played (§7.4)
          :lit-values (if sounding
            (map (lambda (k) (jk-mark-binding g (str route-slot "." k)))
              (range 0 (len (get row :mods))))
            (list))
          :lit-color :process-lane-accent
          ;; `(dyn "param")` names complete and validate against this track
          :dyn-context (if t t.index nil)
          :on-hover (lambda (item) (jk-hover-row self k index item t))
          :on-change (lambda (mods) (jk-set-mods self k index mods)))
        (if hint
          (label (nth hint 0) :height jk-row-height :font-size 9 :v-align :center
            :color (nth hint 1) :bg :transparent)
          nil)
        (if reason
          (label reason :width 12 :height jk-row-height :font-size 9
            :color :error :bg :transparent)
          (box :width 0 :height 0 :background-color :transparent))))))

;; ── row rules: a box of lines under the row ───────────────────────────────

;; where the row's words start (color bar, index, route dropdown, gaps), so
;; the rules box lines up under them
(def jk-rule-indent 14.1)

(def jk-rules-toggle (self k index row)
  (let ((n (len (alez.jaki.doc/row-procs row))) (open (jk-rules-open? self k index)))
    (button (if (> n 0) (str "rules " n) "rules")
      :key (jk-key k (str "jaki-rules-toggle-" index))
      :width 4.8 :height jk-row-height :padding 0.1 :font-size 9 :corner-radius 16
      :background-color (if open :process-lane-accent :transparent)
      :border-color (if (> n 0) :process-lane-accent :mixer-strip-border)
      :color (if open :bg (if (> n 0) :process-lane-accent :dim))
      :on-click (lambda (event) (jk-toggle-rules self k index)))))

(def jk-add-rule-button (self k index)
  (button "+  rule" :key (jk-key k (str "jaki-rule-add-" index))
    :width 6 :height jk-row-height :padding 0 :font-size 11 :corner-radius 16
    :background-color (rgba 0.28 0.20 0.11 1) :border-color :none
    :color :process-lane-accent
    :on-click (lambda (event) (jk-add-rule self k index))))

(def jk-code (text)
  (label text :height jk-row-height :font-size 11 :v-align :center :color :dim :bg :transparent))

(def jk-rule-line (self k index procs c)
  (let ((chain (nth procs c)))
    (h-stack :gap 0.3 :align :center
      (sexp-slot
        :key (jk-key k (str "jaki-rule-trigger-" index "-" c))
        :schema alez.jaki.doc/proc-trigger-schema
        :value (alez.jaki.doc/chain-trigger-items chain)
        :height jk-row-height :font-size 11 :wrap false
        :head-color :process-lane-accent
        :on-change (lambda (items)
          (jk-set-chain self k index c (alez.jaki.doc/chain-with-trigger chain items))))
      (jk-code "->")
      (sexp-slot
        :key (jk-key k (str "jaki-rule-body-" index "-" c))
        :schema alez.jaki.doc/proc-body-schema
        :value (rest chain)
        :height jk-row-height :font-size 11 :wrap false
        :head-color :process-lane-accent
        :on-change (lambda (items)
          (jk-set-chain self k index c (cons (first chain) items))))
      (jk-x-button (jk-key k (str "jaki-rule-remove-" index "-" c))
        (lambda () (jk-set-procs self k index (jk-remove-nth procs c)))))))

(def jk-rules (self k index row route-slot)
  (let ((procs (alez.jaki.doc/row-procs row))
        (seed (let ((s (get row :seed))) (if (and (number? s) (>= s 0)) s route-slot))))
    (h-stack :gap 0 :align :top
      (box :width jk-rule-indent :height 1.0 :padding 0 :background-color :transparent)
      (box :key (jk-key k (str "jaki-rules-" index))
        :padding 0.5 :border-color :mixer-strip-border
        :background-color :mixer-strip-bg :corner-radius 12
      (v-stack :gap 0.15
        (each (range 0 (len procs)) |c| (jk-rule-line self k index procs c))
        (h-stack :gap 0.3 :align :center
          (jk-add-rule-button self k index)
          ;; seed is a rarely touched reroll: out of the way, at the right
          (box :width 40 :height 1.0 :padding 0 :background-color :transparent)
          (label "seed" :width 2.4 :height jk-row-height :font-size 9 :h-align :right
            :v-align :center :color :dim :bg :transparent)
          (number-picker
            :key (jk-key k (str "jaki-rule-seed-" index))
            :value seed :min 0 :max 999 :step 1 :decimals 0
            :border-color :transparent :background-color :transparent
            :width 3 :height jk-row-height :font-size 9
            :on-change (lambda (v) (jk-set-seed self k index v)))))))))

;; The pattern as the jak form it plays; several patterns are one voice line
;; each, a line apiece.
(def jk-code-lines (self pats)
  (let ((b (alez.jaki.doc/patterns-body pats))
        (off (alez.jaki.doc/offset-of self.offset)))
    (let ((head (if (= off 0) (list 'jak self.label :16) (list 'jak self.label :16 :offset off))))
      (if (= b nil)
        (list "route a row to hear it")
        (if (> (len (filter alez.jaki.doc/pattern-sounds? pats)) 1)
          (let ((n (len b)))
            (cons (str "(jak " (source self.label) " :16" (if (= off 0) "" (str " :offset " off)))
                  (map (lambda (i) (str "  " (source (nth b i)) (if (= i (- n 1)) ")" "")))
                       (range 0 n))))
          (list (source (append head b))))))))

(def jk-pattern-header (self k pat count)
  (h-stack :gap 0.6 :align :center
    (label (str "pattern " (+ k 1)) :width 5.5 :height jk-row-height :font-size 10
      :color :foreground :bg :transparent)
    (label "rows" :width 3 :height jk-row-height :font-size 9 :h-align :right
      :color :dim :bg :transparent)
    (number-picker
      :key (jk-key k "jaki-row-count")
      :value (get pat :row-count) :min 1 :max jk-max-rows :step 1 :decimals 0
      :width 4 :height jk-row-height :font-size 9
      :on-change (lambda (v) (jk-set-row-count self k v)))
    (if (> count 1)
      (jk-x-button (jk-key k "jaki-pattern-remove") (lambda () (jk-remove-pattern self k)))
      (box :width 1.2 :height 1.0 :background-color :transparent))))

(def jk-pattern (self pats k)
  (let ((pat (nth pats k)))
    (let ((figures (get pat :figures))
        (rows (get pat :rows))
        (sounds (alez.jaki.doc/pattern-sounds? pat))
        (base (jk-route-base pats k))
        (viewed (scene-viewed-bank)))
      (box :padding 1  
        (v-stack :gap 0.6
          (jk-pattern-header self k pat (len pats))
          (jk-figure-strip self k figures)
          (jk-preview self k figures)
          (v-stack :gap 0.25 
            (each (range 0 (get pat :row-count)) |i|
              (let ((row (alez.jaki.doc/row-at rows i))
                  (slot (+ base (jk-live-rows-before rows i))))
                (v-stack :gap 0.25
                  (jk-row self k i row slot (and sounds (alez.jaki.doc/row-live? row)) viewed
                          rows (get pat :row-count))
                  (if (jk-rules-open? self k i)
                    (jk-rules self k i row slot)
                    nil)))))))))
  )

(def jk-panel (self)
  (let ((pats (jk-patterns self)))
    (box :padding 0.85
      (box
         :padding 1
        (v-stack :gap 0.6
          (h-stack :gap 0.6 :align :center
            (label "mode" :v-align :center :width 3.5 :height jk-row-height :font-size 9 :h-align :right
              :color :dim :bg :transparent)
            (dropdown
              :key "jaki-mode"
              :value-index (jk-mode-index self)
              :options alez.jaki.doc/mode-labels
              :bg-color :mixer-strip-bg
              ;:border-color :mixer-strip-selected-bg
              :width 7 :height jk-row-height :font-size 9
              :on-change (lambda (label) (jk-set-mode self label)))
            (label "offset" :v-align :center :width 3.5 :height jk-row-height :font-size 9 :h-align :right
              :color :dim :bg :transparent)
            (number-picker
              :key "jaki-offset"
              :value (alez.jaki.doc/offset-of self.offset)
              :min (- 0 jk-max-offset) :max jk-max-offset :step 1 :decimals 0
              :width 4 :height jk-row-height :font-size 9
              :on-change (lambda (v) (jk-set-offset self v)))
            (label "16ths" :v-align :center :width 2.5 :height jk-row-height :font-size 9
              :color :dim :bg :transparent))
          (v-stack :gap 1.2
            (each (range 0 (len pats)) |k|
              (box :key (str "jaki-pattern-" k) :padding 0 :background-color :transparent
                (jk-pattern self pats k))))
          (button "+  pattern" :key "jaki-pattern-add"
            :width 7 :height jk-row-height :padding 0 :font-size 12 :corner-radius 16
            :background-color (rgba 0.28 0.20 0.11 1) :border-color :none
            :color :process-lane-accent
            :on-click (lambda (event) (jk-add-pattern self)))
          (box :width :fill :padding 0.4 :background-color :bg :corner-radius 6
            (v-stack :gap 0.1
              (each (jk-code-lines self pats) |line|
                (label line :width 92 :height 1.0 :font-size 8 :color :dim :bg :transparent))))
          (jk-row-menu-view self))))))

;; The kind (docs/instance-kinds-spec.md, docs/jaki-kind-spec.md). Each
;; instance publishes the :generator under its own id; its tick reads the
;; instance's document through `self`.
;; The jaki tab's icon: a figure of marks, dot dot dash over dash dot dot.
;; White on the tab chip's :icon-fill; coordinates run -1..1, y down.
(defwidget jaki-tab-icon
  :width 1 :height 1
  :state (selected)
  :shader
  (let ((ink (rgba 1 1 1 1))
        (soft (rgba 1 1 1 1)))
    (sdf/layer
      (sdf/fill (sdf/translate -0.74 -0.44 (sdf/circle 0.24)) ink)
      (sdf/fill (sdf/translate -0.13 -0.44 (sdf/circle 0.24)) ink)
      (sdf/fill (sdf/translate 0.61 -0.44 (sdf/rounded-rect 0.37 0.24 0.24)) ink)
      (sdf/fill (sdf/translate -0.61 0.44 (sdf/rounded-rect 0.37 0.24 0.24)) soft)
      (sdf/fill (sdf/translate 0.13 0.44 (sdf/circle 0.24)) soft)
      (sdf/fill (sdf/translate 0.74 0.44 (sdf/circle 0.24)) soft))))

(def-kind jaki
  :generator (:resolution :16
              :requires (alez.jaki.doc)
              :tick (alez.jaki.doc/tick-patterns-at self.figures self.rows self.row-count
                                                    self.mode self.offset self.patterns))
  :document ((figures (list (list :dot :dot :dash)))
             (rows (list (dict :route 0 :mods (list))))
             (row-count 8)
             (mode :loop)
             (offset 0)
             (patterns (list)))
  ;; Where rows store their track (a member position on a rack): the host
  ;; shifts these when a track or member is removed (Off when it was theirs).
  :routes '((rows * route) (patterns * rows * route))
  ;; view only: the row whose rules box is open ("k:index"),
  ;; and the row being named ("k:index") with the name as typed so far
  :state ((rules-open "")
          (naming "")
          (name-draft ""))
  :view jk-panel
  :icon "jaki-tab-icon"
  :icon-fill '(0.96 0.40 0.22))

;; The kind's glance (docs/rig-spec.md §7, eseq.glance): the first
;; pattern's hits strip, two cycles of its figures with the playing hit
;; lit, narrowed to fit a small view. `hint` is eseq.glance's: :height the
;; rows it fills (its cells grow with it, up to 2.2), :color the playing
;; hit's and the backdrop's tint (the theme accent when nil), :key the
;; caller's key prefix.
(def jk-glance-width 12)

(def jk-glance (self hint)
  (let ((figures self.figures)
        (prefix (str (get hint :key) "-jk-" self.id "-"))
        (h (max 1.3 (get hint :height)))
        (rgb (get hint :color))
        (cell (min 2.2 (max 1.0 (- h 0.4)))))
    (box :key (str prefix "glance") :debug-name "jaki-glance"
      :width :fill :height h :padding 0.15 :corner-radius 6 :v-align :center
      :background-color (if rgb (color-rgba rgb 0.12) :bg)
      (if (empty? figures)
        (label "no figures" :font-size 9 :height 1.0 :color :dim :bg :transparent)
        (subtree :key (str prefix "hits")
          (jk-preview-strip self 0 figures :width jk-glance-width :prefix prefix
            :height cell :accent (if rgb (color-rgba rgb 1.0) :process-lane-accent)))))))

;; A trampoline, so re-evaluating this file restyles every glance at once.
(eseq.glance/def-glance "alez/jaki:jaki" (lambda (self hint) (jk-glance self hint)))
