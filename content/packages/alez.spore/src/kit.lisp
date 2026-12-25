;; alez.spore.kit — a small language for shader looks you tune while they run.
;;
;;   (defpart name (args… &fn (f default) &key (k default)) body)
;;       a shader function. &key options are values; &fn options are the
;;       names of other parts, called in the body as (f …).
;;
;;   (deflayer name (&fn … &key …) body)
;;       a part that paints. `under` is the picture so far (premultiplied
;;       rgba); the body returns the picture with this layer on it.
;;
;;   (deflook name
;;     :size    (w h)
;;     :state   (x y …)                  ; what the host moves
;;     :knobs   ((group (k 0.5 0 1) (tint (rgba …))) …)   ; what you tune
;;     :signals ((s expr) …)             ; named values, each sees the last
;;     :layers  ((layer :k v …) …)       ; painted bottom to top
;;     :probes  ((view expr) …))         ; fields to look at on their own
;;       a widget. Any layer also takes :level, its opacity.
;;
;; A knob is a plain name everywhere in the look. Its value reaches the
;; shader through an array state, so turning one never recompiles. The tweak
;; panel (alez.spore.tweak) turns them, and writes them back to the source.

(module alez.spore.kit)

(export defpart deflayer deflook live
        expand-part expand-look part-macro unstamped register-look!
        look-named tweaked? knob-value set-knob! reset-knob! reset-look!
        edits adopt-tweaks!
        layer-shown? soloed? toggle-solo! toggle-mute! probing probe!)

;; ── Reading forms ─────────────────────────────────────────────────────────
;; These run while macros expand, so they may call only pure natives. That
;; rules out `cond`, whose expansion carries a source stamp; use `if`.

;; `form` without the source stamps the reader puts round macro calls.
(def unstamped (form)
  (if (list? form)
    (if (and (= (len form) 5) (= (source (first form)) "__source-origin"))
      (unstamped (nth form 4))
      (map unstamped form))
    form))

;; The spelling of a symbol, as a string.
(def name-of (symbol) (source symbol))

;; The value after :key in a flat (:key value …) list, or `default`. `key`
;; is a string without the colon.
(def option (opts key default)
  (if (< (len opts) 2) default
    (if (= (str (first opts)) (str ":" key))
      (nth opts 1)
      (option (rest (rest opts)) key default))))

;; The keys of `opts`, as strings with the colon.
(def option-keys (opts)
  (if (< (len opts) 2) (list)
    (cons (str (first opts)) (option-keys (rest (rest opts))))))

(def without-option (opts key)
  (if (< (len opts) 2) (list)
    (let ((others (without-option (rest (rest opts)) key)))
      (if (= (str (first opts)) (str ":" key))
        others
        (append (list (first opts) (nth opts 1)) others)))))

(def member? (x xs)
  (> (len (filter (lambda (y) (= x y)) xs)) 0))

(def concat (lists)
  (reduce (lambda (acc xs) (append acc xs)) (list) lists))

;; ── Parts ─────────────────────────────────────────────────────────────────

;; The parameters of `params` in one section: :args before any marker, else
;; those after `&fn` or `&key`.
(def section (params wanted)
  (nth (reduce (lambda (acc p)
                 (let ((at (first acc)) (found (nth acc 1)) (s (source p)))
                   (if (= s "&fn") (list "fn" found)
                     (if (= s "&key") (list "key" found)
                       (if (= at wanted) (list at (append found (list p))) acc)))))
               (list "args" (list)) params)
       1))

;; `form` with each (name replacement) of `swaps` applied to its symbols.
(def swap-names (form swaps)
  (if (list? form)
    (map (lambda (x) (swap-names x swaps)) form)
    (let ((hit (filter (lambda (s) (= (first s) form)) swaps)))
      (if (empty? hit) form (nth (first hit) 1)))))

;; What is wrong with a call, as a sentence, or "" when nothing is.
(def call-error (name args known call opts)
  (let ((unknown (filter (lambda (k) (not (member? k known))) (option-keys opts))))
    (if (< (len call) (len args))
      (str name " needs " (len args) " arguments, got " (len call))
      (if (not (= (mod (len opts) 2) 0))
        (str name " takes its options as :name value pairs")
        (if (empty? unknown) ""
          (str name " has no option " (first unknown) "; it takes " known))))))

;; A call of part `name`. Its arguments are bound once each, outside the
;; body's own names, so an argument may mention anything at the call site. A
;; wrong call expands to a string, which the shader compiler reports.
(def expand-part (name params body call)
  (let ((args (section params "args"))
        (fns (section params "fn"))
        (keys (section params "key"))
        (opts (rest-from call (len args)))
        (known (map (lambda (p) (str ":" (name-of (first p)))) (append fns keys)))
        (problem (call-error name args known call opts)))
    (if (not (= problem ""))
      problem
      (let ((given (lambda (p) (option opts (name-of (first p)) (nth p 1))))
            (names (append args (map first keys)))
            (values (append (map (lambda (i) (nth call i)) (range 0 (len args)))
                            (map given keys)))
            (temps (map (lambda (n) (gensym "part")) names))
            (painted (swap-names body (map (lambda (f) (list (first f) (given f))) fns))))
        (if (empty? names) painted
          `(let (,@(pairs temps values) ,@(pairs names temps))
             ,painted))))))

(def rest-from (xs n)
  (if (<= n 0) xs (rest-from (rest xs) (- n 1))))

;; Two lists as the bindings of a `let`.
(def pairs (names values)
  (map (lambda (i) (list (nth names i) (nth values i))) (range 0 (len names))))

(def part-macro (name params body)
  (list 'defmacro name '(&rest call)
    (list 'alez.spore.kit/expand-part
          (name-of name) (list 'quote (unstamped params)) (list 'quote (unstamped body)) 'call)))

(defmacro defpart (name params body)
  (alez.spore.kit/part-macro name params body))

(defmacro deflayer (name params body)
  (alez.spore.kit/part-macro name (cons 'under params) body))

;; ── Looks ─────────────────────────────────────────────────────────────────
;; Everything live about a look rides in one array state, `look-dials`:
;;
;;   0          the probe shown, 0 for the picture itself
;;   1 …        one level per layer, 0 hidden to 1 shown
;;   then       the knobs in order, a number taking 1 float and a colour 4
;;
;; A widget drawn without dials reads the values written in the source.

;; One knob `(name default [min max])` of `group`, as the runtime keeps it.
;; A colour's default is the list of its channels.
(def knob-spec (group knob)
  (let ((value (nth knob 1)) (color (list? (nth knob 1))))
    (dict :group (name-of group) :name (name-of (first knob)) :color color
          :default (if color (rest value) value)
          :min (if (> (len knob) 2) (nth knob 2) 0)
          :max (if (> (len knob) 3) (nth knob 3) 1))))

(def knob-specs (groups)
  (concat (map (lambda (g) (map (lambda (k) (knob-spec (first g) k)) (rest g))) groups)))

(def knob-names (groups)
  (concat (map (lambda (g) (map first (rest g))) groups)))

(def knob-size (spec) (if spec.color 4 1))

;; Dial `i` in the shader, or `default` when the widget was given no dials.
(def dial (i default)
  `(if (> (size look-dials) 0.5) (look-dials ,i) ,default))

;; The binding that gives a knob its name in the shader, reading from `at`.
(def knob-binding (symbol spec at)
  (list symbol
    (if spec.color
      (cons 'rgba (map (lambda (i) (dial (+ at i) (nth spec.default i))) (range 0 4)))
      (dial at spec.default))))

(def knob-bindings (symbols specs at)
  (if (empty? specs) (list)
    (cons (knob-binding (first symbols) (first specs) at)
          (knob-bindings (rest symbols) (rest specs) (+ at (knob-size (first specs)))))))

;; Layers may be written bare: `spore/pin` for `(spore/pin)`.
(def as-call (layer) (if (list? layer) layer (list layer)))

;; Each layer paints onto the one before, faded by its :level and its dial.
(def layer-bindings (layers names)
  (concat
    (map (lambda (i)
           (let ((call (as-call (nth layers i)))
                 (under (nth names i)) (over (nth names (+ i 1)))
                 (level (option (rest call) "level" 1)))
             (list (list over
               `(mix ,under
                     (,(first call) ,under ,@(without-option (rest call) "level"))
                     (* ,level ,(dial (+ i 1) 1)))))))
         (range 0 (len layers)))))

;; The picture, or the probe the first dial picks.
(def probe-choice (probes picture n)
  (if (empty? probes) picture
    `(if (= look-probe ,n)
       (fx/show ,(nth (first probes) 1))
       ,(probe-choice (rest probes) picture (+ n 1)))))

(def expand-look (name spec)
  (let ((size (option spec "size" (list 10 10)))
        (groups (option spec "knobs" (list)))
        (layers (option spec "layers" (list)))
        (probes (option spec "probes" (list)))
        (specs (knob-specs groups))
        (first-knob (+ 1 (len layers)))
        (dials (+ first-knob (reduce (lambda (n s) (+ n (knob-size s))) 0 specs)))
        (canvases (map (lambda (i) (gensym "canvas")) (range 0 (+ 1 (len layers)))))
        (picture (nth canvases (len layers))))
    `(do
       (defwidget ,name
         :width ,(first size) :height ,(nth size 1)
         :paint-margin 0.0
         :animates true
         :state (,@(option spec "state" (list)) (look-dials :floats ,dials))
         :shader
         (let (,@(knob-bindings (knob-names groups) specs first-knob)
               ,@(option spec "signals" (list))
               (,(first canvases) (rgba 0 0 0 0))
               ,@(layer-bindings layers canvases)
               (look-probe ,(dial 0 0))
               ;; Layers compose premultiplied; the widget pipeline blends
               ;; straight colour.
               (look-out ,(probe-choice probes picture 1)))
           (rgba (/ look-out.rgb (max look-out.a 0.0001)) look-out.a)))
       (alez.spore.kit/register-look! ,(name-of name)
         (quote ,groups)
         (quote ,(map (lambda (l) (name-of (first (as-call l)))) layers))
         (quote ,(map (lambda (p) (name-of (first p))) probes))
         (current-source-path)))))

(defmacro deflook (name &rest spec)
  (alez.spore.kit/expand-look name (alez.spore.kit/unstamped spec)))

;; ── Live values ───────────────────────────────────────────────────────────
;; What the source says is in `looks`; what you turned since is in `tweaks`,
;; by name, so a tweak survives a reload that adds or reorders knobs, and an
;; untouched knob follows its source.

(defstate looks (dict))
(defstate tweaks (dict))

(def register-look! (name groups layers probes path)
  (set! looks
    (merge looks name
      (dict :name name :knobs (knob-specs groups)
            :layers layers :probes probes :path path))))

(def look-named (name) (get looks name))

(def look-tweaks (name) (or (get tweaks name) (dict)))

(def tweak! (name key value)
  (set! tweaks (merge tweaks name (merge (look-tweaks name) key value))))

;; A tweak is `(value)`, so 0 and false count as set and `()` as unset.
(def tweak (name key default)
  (let ((held (get (look-tweaks name) key)))
    (if (or (= held nil) (empty? held)) default (first held))))

(def knob-key (spec) (str "knob/" spec.name))

(def tweaked? (name spec)
  (not (= (tweak name (knob-key spec) nil) nil)))

(def knob-value (name spec) (tweak name (knob-key spec) spec.default))
(def set-knob! (name spec value) (tweak! name (knob-key spec) (list value)))
(def reset-knob! (name spec) (tweak! name (knob-key spec) (list)))
(def reset-look! (name) (set! tweaks (merge tweaks name (dict))))

;; The tweaked knobs of `name` as (group knob value), to write to the source.
(def edits (name)
  (map (lambda (s) (list s.group s.name (knob-value name s)))
       (filter (lambda (s) (tweaked? name s)) (get (look-named name) :knobs))))

;; Once `edits` are in the source: make them the defaults, as the reload
;; that follows will, and forget the tweaks.
(def adopt-tweaks! (name)
  (let ((look (look-named name)))
    (do
      (set! looks (merge looks name
        (merge look :knobs
          (map (lambda (s) (merge s :default (knob-value name s))) look.knobs))))
      (map (lambda (s) (reset-knob! name s)) look.knobs))))

;; ── Looking at one thing ──────────────────────────────────────────────────

;; Layers are known by position: a look may use one twice.
(def soloed? (name i) (= (tweak name "solo" -1) i))
(def toggle-solo! (name i)
  (tweak! name "solo" (list (if (soloed? name i) -1 i))))

(def muted? (name i) (tweak name (str "mute/" i) false))
(def toggle-mute! (name i)
  (tweak! name (str "mute/" i) (list (not (muted? name i)))))

(def layer-shown? (name i)
  (let ((solo (tweak name "solo" -1)))
    (if (>= solo 0) (= solo i) (not (muted? name i)))))

;; The probe shown: 0 for the picture, else its place in :probes from 1.
(def probing (name) (tweak name "probe" 0))
(def probe! (name n) (tweak! name "probe" (list (if (= (probing name) n) 0 n))))

;; ── Feeding the shader ────────────────────────────────────────────────────

;; Every dial of look `name`, in the order the shader reads them.
(def live (name)
  (let ((look (look-named name)))
    (if (= look nil) (list)
      (append
        (list (probing name))
        (map (lambda (i) (if (layer-shown? name i) 1 0)) (range 0 (len look.layers)))
        (concat (map (lambda (s) (let ((v (knob-value name s))) (if s.color v (list v))))
                     look.knobs))))))
