;; eseq.new-file — "New eseqlisp File" and "Save as Module…".
;;
;; File > New eseqlisp File (`new-lisp-file`, src/ui/host_commands/new_file.rs)
;; opens an untitled source tab next to Seq: an ordinary eseqlisp buffer with
;; no file. It evaluates like any source buffer (C-x C-e, C-x C-b). Saving it
;; opens this form instead of writing anywhere (`save` is the editor's save
;; handler for buffers with no file, set in editor_setup.rs): pick a folder of
;; your local packages and a name, and the host writes the module there,
;; renames the buffer's `(module …)` to match and reopens it as that file.
;;
;; Mounted by eseq.file-dialogs next to the other dialogs.
(module eseq.new-file)
(export panel open close fail set-preview save-form save)

(def-kind save-form
  :key ()
  :state ((open false)
          ;; The untitled buffer being saved.
          (buffer "")
          (folder "my")
          (name "")
          ;; The folders already in the local packages.
          (folders (list))
          ;; Where the module would be written, from the host.
          (preview "")
          (error "")))

(def ask-preview ()
  (host-command "save-as-module-preview"
    (dict :folder save-form.folder :name save-form.name)))

(def open (buffer folders)
  (set! save-form.buffer buffer)
  (set! save-form.folders folders)
  (set! save-form.name "")
  (set! save-form.preview "")
  (set! save-form.error "")
  (set! save-form.open true)
  (ask-preview))

;; Cancel returns to the untitled tab; a save has already replaced it.
(def close ()
  (set! save-form.open false))

(def cancel ()
  (close)
  (eseq.seq-step-tabs/seq-select-main-step-tab-by-buffer save-form.buffer))

(def fail (error)
  (set! save-form.error error))

(def set-preview (preview)
  (set! save-form.preview preview))

(def commit ()
  (host-command "save-as-module"
    (dict :buffer save-form.buffer :folder save-form.folder :name save-form.name)))

(def set-folder (folder)
  (set! save-form.folder folder)
  (set! save-form.error "")
  (ask-preview))

(def folder-chip (folder)
  (button folder :key (str "folder-" folder) :font-size 10
    :variant (if (= folder save-form.folder) :primary :ghost)
    :on-click |event| (set-folder folder)))

(def body ()
  (v-stack :width :fill :height :fill :gap 0.6
    (v-stack :width :fill :gap 0.3
      (label "Folder" :bg :transparent :font-size 10 :color :dim)
      (text-input :key "folder" :width :fill :height 1.35 :font-size 11
        :value save-form.folder :placeholder "folder in your local packages (my, or my/sketches)"
        :on-change (lambda (v) (set-folder v)))
      (scroll :key "folders" :width :fill :height 1.6
        (h-stack :gap 0.4 (each save-form.folders (lambda (folder) (folder-chip folder))))))
    (v-stack :width :fill :gap 0.3
      (label "Name" :bg :transparent :font-size 10 :color :dim)
      (text-input :key "name" :width :fill :height 1.35 :font-size 11
        :value save-form.name :placeholder "module name" :auto-focus true
        :on-change (lambda (v) (do (set! save-form.name v) (set! save-form.error "") (ask-preview)))
        :on-submit (lambda () (commit))))
    (label save-form.preview :key "preview" :bg :transparent :font-size 10 :color :dim)
    (label save-form.error :key "error" :bg :transparent :font-size 11 :color :red)
    (box :height 0 :flex 1)
    (h-stack :width :fill :gap 0.8 :align :center
      (box :height 0 :flex 1)
      (button "Cancel" :key "cancel" :variant :ghost :on-click |event| (cancel))
      (button "Save" :key "commit"
        :disabled (= (string-trim save-form.name) "")
        :on-click |event| (commit)))))

(def panel ()
  (modal :key "save-as-module-modal" :is-open save-form.open :on-close (lambda () (cancel))
    :title "Save as Module" :width-px 820 :height-px 580
    (if save-form.open (body) (box :height 0 :width 0))))

;; Saving a buffer with no file: ask where the module goes. False leaves the
;; buffer modified; the host replaces it once the file is written.
(def save ()
  (do
    (host-command "save-as-module-open" (dict :buffer (current-buffer-name)))
    false))
