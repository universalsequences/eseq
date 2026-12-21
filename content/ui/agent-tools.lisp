;; ui/agent-tools.lisp — the agent tool registry (bead eseq-maxc).
;;
;; A tool is a name, a doc the model reads to decide when to call it, its
;; parameters, and a function of one argument: a map of what the model
;; passed. `metal_seq mcp` lists these beside its host tools (eval, outline,
;; define_form, capture, …) and calls them through `call-tool`; the in-app
;; agent will read the same registry. Any module can add one:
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

(module eseq.agent-tools)

(import eseq.kinds :refer (tracks))

(export define-agent-tool tool-specs has-tool? call-tool)

(defstate registry (list))

;; Add (or replace) an agent tool: `doc` is what the model reads, `params`
;; a list of (name :type "doc" [:optional true]), `run` a function of the
;; arguments map.
(def define-agent-tool (name &key doc params run)
  (set! registry
    (append (filter |tool| (not (= (get tool :name) name)) registry)
            (list (dict :name name :doc doc :params params :run run)))))

;; What the host lists: every tool without its function.
(def tool-specs ()
  (map |tool| (dict :name (get tool :name) :doc (get tool :doc) :params (get tool :params))
       registry))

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
  :run (lambda (args)
         (seq-find-sounds (or args.all "") (or args.any "") (or args.exclude "")
                          (or args.text "") (or args.limit 40))))

(define-agent-tool "add_sound_track"
  :doc "Add a new track playing an instrument, optionally at one of its presets. Pass `instrument` as the load name `find_sounds` printed (e.g. `Drums/PM Bongos/`) and `preset` as the quoted preset name."
  :params '((instrument :string "The instrument's load name from find_sounds")
            (preset :string "Preset name; leave out for the instrument's default" :optional true))
  :run (lambda (args)
         (let ((preset (or args.preset "")))
           (host-command "add-track-instrument"
             (if (= preset "") (dict :name args.instrument) (dict :name args.instrument :preset preset)))
           (str "Adding a track: " args.instrument (if (= preset "") "" (str " at preset " preset))))))
