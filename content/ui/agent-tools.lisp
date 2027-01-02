;; ui/agent-tools.lisp — the agent tool registry (bead eseq-maxc).
;;
;; A tool is a name, a doc the model reads to decide when to call it, its
;; parameters, and a function of one argument: a map of what the model
;; passed. `metal_seq mcp` lists these beside its host tools (eval, outline,
;; define_form, capture, …) and calls them through `call-tool`. The running
;; app serves the same registry to the agent pane and to agents attached
;; with `metal_seq mcp --attach`, so there a tool acts on the user's own
;; project. Any module can add one:
;;
;;   (import eseq.agent-tools :refer (define-agent-tool))
;;   (define-agent-tool "track_names"
;;     :doc "The project's track names, in order."
;;     :run (lambda (args) …))
;;
;; Parameters are `(name :type "doc")`, with :type :string, :number,
;; :integer or :bool, plus `:optional true` for one the model may leave out:
;;
;;   :params '((bars :integer "How many bars" :optional true))
;;
;; `run` reads them as `args.bars`. It returns a string, shown as is, or any
;; value, which is printed. Defining a name again replaces the tool.
;;
;; `:reach` says how far into the user's project the tool goes, for the reach
;; they set in the agent pane: "read" changes nothing, "mix" edits the mixer,
;; "sound" changes how a track sounds, "parts" writes patterns, adds tracks
;; or modules, or changes the tempo. A tool that gives none is held to
;; "parts", the most the user can allow. Only calls on the running app are
;; held to it: a headless session's project is its own.

(module eseq.agent-tools)

(import eseq.kinds :refer (tracks))

(export define-agent-tool tool-specs has-tool? tool-reach call-tool)

(defstate registry (list))

;; Add (or replace) an agent tool: `doc` is what the model reads, `params`
;; a list of (name :type "doc" [:optional true]), `run` a function of the
;; arguments map, `reach` what it does to the project ("read", "mix",
;; "sound" or "parts").
(def define-agent-tool (name &key doc params run reach)
  (set! registry
    (append (filter |tool| (not (= (get tool :name) name)) registry)
            (list (dict :name name :doc doc :params params :run run
                        :reach (or reach "parts"))))))

;; What the host lists: every tool without its function.
(def tool-specs ()
  (map |tool| (dict :name (get tool :name) :doc (get tool :doc) :params (get tool :params))
       registry))

;; The reach tool `name` needs, or nil when there is no such tool.
(def tool-reach (name)
  (let ((tool (first (filter |tool| (= (get tool :name) name) registry))))
    (if (= tool nil) nil (get tool :reach))))

;; Whether a tool with this name is registered.
(def has-tool? (name)
  (not (empty? (filter |tool| (= (get tool :name) name) registry))))

;; Run tool `name` with the arguments map `args`.
(def call-tool (name args)
  (let ((tool (first (filter |tool| (= (get tool :name) name) registry))))
    (if (= tool nil)
      (str "no agent tool " name)
      (apply (get tool :run) (list args)))))

(define-agent-tool "track_names"
  :doc "The project's tracks, one per line: index and name. Sequencer kinds route their notes to tracks by index."
  :reach "read"
  :run (lambda (args)
         (let ((names (map |track| track.name (tracks))))
           (reduce |acc i| (str acc i "  " (nth names i) "\n") "" (range (len names))))))

;; Sounds by tag (docs/instrument-tags-spec.md): find presets by what they
;; are (synthesis:) and what they are for (role:, character:), then load one.
(define-agent-tool "find_sounds"
  :doc (str "Find instrument presets by tag. Instruments carry engine tags (synthesis:*, pitched/unpitched, generative); presets carry role:* and character:*; a preset has its instrument's tags too. Drum roles imply role:perc and synthesis:modal/waveguide imply synthesis:physical-model, so `all: synthesis:physical-model, role:perc` finds modal snares and bongos alike. Results group presets under their instrument with a one-line description and the name `add_sound_track` loads it by.\nVocabulary:\n"
            (seq-sound-tag-vocabulary))
  :params '((all :string "Tags every result must have, comma-separated, e.g. `role:bass, character:dark`")
            (any :string "Tags of which a result needs at least one" :optional true)
            (exclude :string "Tags no result may have" :optional true)
            (text :string "Words that must appear in the instrument name, its description or the preset name" :optional true)
            (limit :integer "Most presets to list (default 40)" :optional true))
  :reach "read"
  :run (lambda (args)
         (seq-find-sounds (or args.all "") (or args.any "") (or args.exclude "")
                          (or args.text "") (or args.limit 40))))

(define-agent-tool "add_sound_track"
  :doc "Add a new track playing an instrument, optionally at one of its presets. Pass `instrument` as the load name `find_sounds` printed (e.g. `Drums/PM Bongos/`) and `preset` as the quoted preset name."
  :params '((instrument :string "The instrument's load name from find_sounds")
            (preset :string "Preset name; leave out for the instrument's default" :optional true))
  :reach "parts"
  :run (lambda (args)
         (let ((preset (or args.preset "")))
           (host-command "add-track-instrument"
             (if (= preset "") (dict :name args.instrument) (dict :name args.instrument :preset preset)))
           (str "Adding a track: " args.instrument (if (= preset "") "" (str " at preset " preset))))))

;; The project tempo, as the transport's BPM field sets it: one undo step.
(define-agent-tool "set_tempo"
  :doc "Set the project's tempo in whole beats per minute, 20 to 300. One step the user can undo."
  :params '((bpm :integer "Beats per minute"))
  :reach "parts"
  :run (lambda (args)
         (let ((bpm args.bpm))
           (if (and (number? bpm) (= bpm (floor bpm)) (>= bpm 20) (<= bpm 300))
             (str "Tempo set to " (seq-set-bpm bpm) " BPM.")
             (str "The tempo was not changed: " bpm " is not a whole number from 20 to 300.")))))

;; Modules (a jaki, a spores, a neural, …) as the app's Add Module makes
;; them. A kind is found by its name, and by its module when two share one.
(def kinds-named (name module)
  (filter |kind| (and (= (string-downcase (get kind :name)) (string-downcase name))
                      (or (= module "") (= (get kind :module) module)))
          (seq-package-kind-choices)))

(def kind-lines (kinds)
  (reduce |acc kind| (str acc (get kind :name) "  " (or (get kind :module) "project") "\n") "" kinds))

(define-agent-tool "module_kinds"
  :doc "The kinds of module `add_module` can add to the project (sequencers such as jaki and spores, and panels), one per line: the kind's name, then the module that defines it."
  :reach "read"
  :run (lambda (args) (kind-lines (seq-package-kind-choices))))

(define-agent-tool "add_module"
  :doc "Add a new module of a kind to the project, as the app's Add Module does: a sequencer such as `jaki` or `spores`, or a panel. Its package is attached first when needed, and the new module opens in its own tab. `module_kinds` lists the kinds."
  :params '((kind :string "The kind's name from module_kinds, e.g. `jaki`")
            (module :string "The module that defines it, when two kinds share the name" :optional true))
  :reach "parts"
  :run (lambda (args)
         (let ((found (kinds-named (or args.kind "") (or args.module ""))))
           (if (empty? found)
             (str "No kind named " args.kind ". The kinds there are:\n" (kind-lines (seq-package-kind-choices)))
             (if (> (len found) 1)
               (str "More than one kind is named " args.kind "; pass `module` too:\n" (kind-lines found))
               (let ((kind (first found)))
                 (host-command "packages-new-instance"
                   (dict :module (get kind :module) :kind (get kind :kind) :kind-name (get kind :name)
                         :bank-id (eseq.scene-banks/scene-viewed-bank-id)))
                 (str "Adding a " (get kind :name) " module"
                      (if (get kind :module) (str " from " (get kind :module)) "") ".")))))))
