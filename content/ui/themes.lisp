;; Command-facing sequencer theme registry.

(defstate seq-current-theme "mac-osx-dark")

(def seq-theme-registry ()
  (append (seq-theme-builtin-registry) (seq-theme-discovered)))

;; Theme files in ui/themes/ the list below does not name (the theme
;; editor's Save As writes them there), offered under their file name.
(def seq-theme-discovered ()
  (let ((dir (seq-factory-path "ui/themes"))
        (known (map |entry| (get entry :file) (seq-theme-builtin-registry))))
    (if (not (directory? dir))
      (list)
      (map |file| (let ((name (substring file 0 (- (len file) 5))))
                    (dict :name name :curated true :label name
                          :file (str "@/ui/themes/" file)))
           (filter |file| (and (string-ends-with? file ".lisp")
                               (not (reduce (lambda (acc known-file)
                                              (if (= known-file (str "@/ui/themes/" file)) true acc))
                                            false known)))
                   (list-directory-names dir))))))

(def seq-theme-builtin-registry ()
  (list
    (dict :name "mac-osx-dark" :curated true :label "macOS Dark" :command "seq-theme-mac-osx-dark" :file "@/ui/themes/mac-osx-dark.lisp")
    (dict :name "mac-osx-light-theme" :label "macOS Light" :command "seq-theme-mac-osx-light" :file "@/ui/themes/mac-osx-light-theme.lisp")
    (dict :name "ableton-mid" :label "Ableton Mid" :command "seq-theme-ableton-mid" :file "@/ui/themes/ableton-mid.lisp")
    (dict :name "mac-osx-graphite" :label "macOS Graphite" :command "seq-theme-mac-osx-graphite" :file "@/ui/themes/mac-osx-graphite.lisp")
    (dict :name "mac-osx-haze" :curated true :label "macOS Haze" :command "seq-theme-mac-osx-haze" :file "@/ui/themes/mac-osx-haze.lisp")
    (dict :name "mac-osx-rune" :label "macOS Rune" :command "seq-theme-mac-osx-rune" :file "@/ui/themes/mac-osx-rune.lisp")
    (dict :name "mac-osx-midnight" :curated true :label "macOS Midnight" :command "seq-theme-mac-osx-midnight" :file "@/ui/themes/mac-osx-midnight.lisp")
    (dict :name "mac-osx-midnight-50" :curated true :label "macOS Midnight 50" :command "seq-theme-mac-osx-midnight-50" :file "@/ui/themes/mac-osx-midnight-50.lisp")
    (dict :name "black-ir-theme" :label "Black IR" :command "seq-theme-black-ir" :file "@/ui/themes/black-ir-theme.lisp")
    (dict :name "mac-osx-ember" :label "macOS Ember" :command "seq-theme-mac-osx-ember" :file "@/ui/themes/mac-osx-ember.lisp")
    (dict :name "mac-osx-violet" :label "macOS Violet" :command "seq-theme-mac-osx-violet" :file "@/ui/themes/mac-osx-violet.lisp")
    (dict :name "tahoe-terminal" :curated true :label "Tahoe Terminal" :command "seq-theme-tahoe-terminal" :file "@/ui/themes/tahoe-terminal.lisp")
    (dict :name "phosphor" :curated true :label "Phosphor" :command "seq-theme-phosphor" :file "@/ui/themes/phosphor.lisp")
    (dict :name "phosphor-blue" :curated true :label "Phosphor Blue" :command "seq-theme-phosphor-blue" :file "@/ui/themes/phosphor-blue.lisp")
    (dict :name "cathode-amber" :curated true :label "Cathode Amber" :command "seq-theme-cathode-amber" :file "@/ui/themes/cathode-amber.lisp")
    (dict :name "aura" :label "Aura" :command "seq-theme-aura" :file "@/ui/themes/aura.lisp")))

;; The palette's "Change Theme" choices: the curated themes by label. The
;; others stay registered (a saved choice still loads) but are not offered.
(def seq-theme-choices ()
  (map (lambda (theme) (dict :label (get theme :label) :value (get theme :name)))
       (filter (lambda (theme) (get theme :curated)) (seq-theme-registry))))

(def seq-current-theme-name () seq-current-theme)

;; Live preview for the palette: applies a theme as the highlight lands on
;; it (and the original again if the pick is abandoned), without a status.
(def seq-preview-theme (theme)
  (let ((entry (find-by-key (seq-theme-registry) :name theme)))
    (if (= entry nil) nil (seq-load-theme-file theme (get entry :file)))))

(def change-theme (theme)
  :doc "Switch the UI theme.
Lists the curated themes, with the current one checked."
  :command "Change Theme"
  :icon :swatch
  :prompt "Theme"
  :choices seq-theme-choices
  :current seq-current-theme-name
  :preview seq-preview-theme
  :pinned true
  (let ((entry (find-by-key (seq-theme-registry) :name theme)))
    (if (= entry nil)
      (status (str "Unknown theme: " theme))
      (seq-apply-theme-file theme (get entry :file)))))

;; A theme that sets no track colors gets the stock ones, not whatever the
;; previous theme left behind.
(def seq-load-theme-file (name file)
  (apply-theme-slots (theme-slot-defaults "track-color-"))
  (load file)
  (set! seq-current-theme name))

(def seq-apply-theme-file (name file)
  (do
    (seq-load-theme-file name file)
    (status (fmt "Theme applied: {}" name))))

(def seq-theme-mac-osx-dark ()
  (seq-apply-theme-file "mac-osx-dark" "@/ui/themes/mac-osx-dark.lisp"))

(def seq-theme-mac-osx-light ()
  (seq-apply-theme-file "mac-osx-light-theme" "@/ui/themes/mac-osx-light-theme.lisp"))

(def seq-theme-ableton-mid ()
  (seq-apply-theme-file "ableton-mid" "@/ui/themes/ableton-mid.lisp"))

(def seq-theme-mac-osx-graphite ()
  (seq-apply-theme-file "mac-osx-graphite" "@/ui/themes/mac-osx-graphite.lisp"))

(def seq-theme-mac-osx-haze ()
  (seq-apply-theme-file "mac-osx-haze" "@/ui/themes/mac-osx-haze.lisp"))

(def seq-theme-mac-osx-rune ()
  (seq-apply-theme-file "mac-osx-rune" "@/ui/themes/mac-osx-rune.lisp"))

(def seq-theme-mac-osx-midnight ()
  (seq-apply-theme-file "mac-osx-midnight" "@/ui/themes/mac-osx-midnight.lisp"))

(def seq-theme-mac-osx-midnight-50 ()
  (seq-apply-theme-file "mac-osx-midnight-50" "@/ui/themes/mac-osx-midnight-50.lisp"))

(def seq-theme-black-ir ()
  (seq-apply-theme-file "black-ir-theme" "@/ui/themes/black-ir-theme.lisp"))

(def seq-theme-mac-osx-ember ()
  (seq-apply-theme-file "mac-osx-ember" "@/ui/themes/mac-osx-ember.lisp"))

(def seq-theme-mac-osx-violet ()
  (seq-apply-theme-file "mac-osx-violet" "@/ui/themes/mac-osx-violet.lisp"))

(def seq-theme-tahoe-terminal ()
  (seq-apply-theme-file "tahoe-terminal" "@/ui/themes/tahoe-terminal.lisp"))

(def seq-theme-phosphor ()
  (seq-apply-theme-file "phosphor" "@/ui/themes/phosphor.lisp"))

(def seq-theme-phosphor-blue ()
  (seq-apply-theme-file "phosphor-blue" "@/ui/themes/phosphor-blue.lisp"))

(def seq-theme-cathode-amber ()
  (seq-apply-theme-file "cathode-amber" "@/ui/themes/cathode-amber.lisp"))

(def seq-theme-aura ()
  (seq-apply-theme-file "aura" "@/ui/themes/aura.lisp"))
