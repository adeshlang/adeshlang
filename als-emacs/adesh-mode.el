;;; adesh-mode.el --- Major mode for AdeshLang with LSP support -*- lexical-binding: t; -*-

;; Copyright (C) 2026 AdeshLang Team
;; Author: AdeshLang Team
;; Version: 0.5.0
;; Package-Requires: ((emacs "27.1"))
;; Keywords: languages tools
;; URL: https://github.com/adeshlang/adeshlang

;;; Commentary:
;; Major mode for editing AdeshLang files with syntax highlighting,
;; indentation, and LSP integration via lsp-mode or eglot.
;;
;; Features:
;; - Syntax highlighting for all AdeshLang keywords, types, and operators
;; - LSP integration (completion, diagnostics, hover, go-to-definition)
;; - Type-aware auto-completion (IntelliSense) via ALS
;; - Inline diagnostics (errors, warnings) like TypeScript/JavaScript
;; - Inlay hints for types and ownership
;; - Code formatting
;;
;; Installation:
;; 1. Put `als' on your PATH. It comes with the Adesh download; from a
;;    checkout of the repository, `cargo build -p als' builds it.
;; 2. Add this file to your load-path
;; 3. Add to your init.el:
;;    (require 'adesh-mode)
;;    (add-to-list 'auto-mode-alist '("\\.adesh\\'" . adesh-mode))
;;
;; For LSP integration, install either `lsp-mode' or `eglot':
;; - With lsp-mode: (add-hook 'adesh-mode-hook #'lsp)
;; - With eglot: (add-hook 'adesh-mode-hook #'eglot-ensure)

;;; Code:

(defvar adesh-mode-syntax-table
  (let ((table (make-syntax-table)))
    ;; `//' and `#' to the end of the line, and /* */
    (modify-syntax-entry ?/ ". 124b" table)
    (modify-syntax-entry ?* ". 23" table)
    (modify-syntax-entry ?# "< b" table)
    (modify-syntax-entry ?\n "> b" table)
    ;; A backquoted string can span lines and hold ${...}.
    (modify-syntax-entry ?\" "\"" table)
    (modify-syntax-entry ?\' "\"" table)
    (modify-syntax-entry ?` "\"" table)
    (modify-syntax-entry ?_ "_" table)
    table)
  "Syntax table for `adesh-mode'.")

;; BEGIN adesh keywords (checked against the compiler by als/tests/catalog.rs)
(defconst adesh-keywords
  '("type" "interface" "struct" "enum" "let" "const" "fn" "return" "if" "else" "elif"
    "do" "while" "break" "continue" "jump" "extend" "super" "on" "for" "in" "of" "and"
    "or" "not" "instanceof" "typeof" "class" "new" "this" "self" "constructor" "get"
    "set" "operator" "import" "as" "export" "from" "default" "try" "catch" "throw"
    "await" "spawn" "match" "decorator" "vec" "region" "defer" "alloc" "free" "compile"
    "runtime" "typecheck" "emit" "require" "proceed" "test" "ignore" "expect_fail"))

(defconst adesh-modifiers
  '("abstract" "sealed" "static" "readonly" "private" "protected" "public" "pub"
    "extends" "implements" "extern" "async" "raw" "thread_local" "atomic" "share"
    "strong" "weak" "unsafe"))

(defconst adesh-constants
  '("true" "false" "null"))

(defconst adesh-types
  '("int" "uint" "Int" "i8" "i16" "i32" "i64" "i128" "u8" "u16" "u32" "u64" "u128"
    "f32" "f64" "float" "number" "bigint" "bool" "string" "char" "complex" "void" "any"
    "never"))
;; END adesh keywords

(defvar adesh-font-lock-keywords
  `(("@[A-Za-z_][A-Za-z0-9_]*" . font-lock-preprocessor-face)
    ("\\_<fn[ \t]+\\([A-Za-z_][A-Za-z0-9_]*\\)" 1 font-lock-function-name-face)
    ("\\_<\\(?:class\\|struct\\|enum\\|interface\\|type\\|extend\\|new\\|extends\\|implements\\)[ \t]+\\(?:on[ \t]+\\)?\\([A-Za-z_][A-Za-z0-9_]*\\)"
     1 font-lock-type-face)
    ;; A member may be named like a keyword: `value.type'.
    ("[^.]\\.\\([A-Za-z_][A-Za-z0-9_]*\\)" 1 font-lock-variable-name-face)
    (,(regexp-opt adesh-keywords 'symbols) . font-lock-keyword-face)
    (,(regexp-opt adesh-modifiers 'symbols) . font-lock-keyword-face)
    (,(regexp-opt adesh-constants 'symbols) . font-lock-constant-face)
    (,(regexp-opt adesh-types 'symbols) . font-lock-type-face)
    ("\\_<\\(?:0[xX][0-9A-Fa-f_]+\\|0[bB][01_]+\\|0[oO][0-7_]+\\|[0-9][0-9_]*\\(?:\\.[0-9][0-9_]*\\)?\\(?:[eE][+-]?[0-9_]+\\)?\\)\\(?:[iu]\\(?:8\\|16\\|32\\|64\\|128\\)\\|f\\(?:32\\|64\\)\\|n\\|j\\)?\\_>"
     . font-lock-constant-face)
    ("\\_<\\([A-Za-z_][A-Za-z0-9_]*\\)[ \t]*(" 1 font-lock-function-name-face)
    ("\\_<\\([A-Z][A-Za-z0-9_]*\\)\\_>" 1 font-lock-type-face))
  "Font lock keywords for `adesh-mode'.")

(defvar adesh-lsp-settings '(:adesh (:format (:indentSize 4 :useTabs :json-false :enable t)
             :inlayHints (:enabled t :showTypes t :showParameterNames t :showReturnTypes t :showOwnership t)
             :completion (:enabled t :includeKeywords t :includeBuiltins t :autoImport t :postfix t :snippets t)
             :diagnostics (:enabled t :refreshOnSave t :unusedWarnings t :unreachableWarnings t :arityChecks t :memberChecks t)
             :codeLens (:enabled :json-false)
             :typeAssistance (:showInferredTypes t :strictMode :json-false)))
  "ALS settings shared by lsp-mode and Eglot.")

;;;###autoload
(define-derived-mode adesh-mode prog-mode "Adesh"
  "Major mode for editing AdeshLang files.

This mode provides syntax highlighting, indentation, and integrates
with LSP servers (ALS) for completion, diagnostics, and more.

\\{adesh-mode-map}"
  :syntax-table adesh-mode-syntax-table
  (setq-local comment-start "//")
  (setq-local comment-end "")
  (setq-local comment-start-skip "//+\\s-*")
  (setq-local comment-multi-line t)
  (setq-local font-lock-defaults '(adesh-font-lock-keywords))
  (setq-local indent-tabs-mode nil)
  (setq-local tab-width 4)
  (setq-local indent-line-function 'adesh-indent-line)
  (setq-local electric-indent-chars '(?\n ?\} ?\) ?\]))
  (setq-local require-final-newline t)
  (setq-local imenu-generic-expression
        `(("Functions" "^\\s-*fn\\s-+\\([a-zA-Z_][a-zA-Z0-9_]*\\)" 1)
          ("Classes" "^\\s-*class\\s-+\\([a-zA-Z_][a-zA-Z0-9_]*\\)" 1)
          ("Structs" "^\\s-*struct\\s-+\\([a-zA-Z_][a-zA-Z0-9_]*\\)" 1)
          ("Enums" "^\\s-*enum\\s-+\\([a-zA-Z_][a-zA-Z0-9_]*\\)" 1)
          ("Interfaces" "^\\s-*interface\\s-+\\([a-zA-Z_][a-zA-Z0-9_]*\\)" 1)
          ("Constants" "^\\s-*const\\s-+\\([a-zA-Z_][a-zA-Z0-9_]*\\)" 1)))

  ;; Prefer lsp-mode when both clients are installed; never start two servers.
  (setq-local eglot-workspace-configuration adesh-lsp-settings)
  (cond
   ((and (fboundp 'lsp) (featurep 'lsp-mode)) (lsp))
   ((and (fboundp 'eglot-ensure) (featurep 'eglot)) (eglot-ensure))))

(defun adesh--indent-to-depth (width)
  "Indent the current line to its bracket depth, WIDTH columns a level."
  (let* ((offset (max 0 (- (current-column) (current-indentation))))
         (state (save-excursion (syntax-ppss (line-beginning-position))))
         (depth (car state)))
    ;; The inside of a string or a comment is left as it is.
    (unless (or (nth 3 state) (nth 4 state))
      (save-excursion
        (back-to-indentation)
        (when (looking-at "[]})]")
          (setq depth (1- depth))))
      (indent-line-to (* width (max 0 depth)))
      (forward-char (min offset (- (line-end-position) (point)))))))

(defun adesh-indent-line ()
  "Indent the current line for Adesh mode."
  (interactive)
  (adesh--indent-to-depth tab-width))

;; LSP integration with lsp-mode
(defvar adesh-lsp-server-command '("als")
  "Command to start the Adesh Language Server (ALS).
Set this to the absolute path of the ALS binary if it's not in PATH.
Example: (setq adesh-lsp-server-command '(\"/opt/adesh/bin/als\"))")

(with-eval-after-load 'lsp-mode
  (lsp-register-client
   (make-lsp-client
    :new-connection (lsp-stdio-connection adesh-lsp-server-command)
    :major-modes '(adesh-mode adl-mode)
    :server-id 'als
    :initialized-fn (lambda (workspace)
                      (with-lsp-workspace workspace
                        (lsp--set-configuration
                         adesh-lsp-settings))))))

;; LSP integration with eglot
(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs
               `((adesh-mode adl-mode) . ,adesh-lsp-server-command)))

;;;###autoload
(add-to-list 'auto-mode-alist '("\\.adesh\\'" . adesh-mode))
(add-to-list 'auto-mode-alist '("\\.vy\\'" . adesh-mode))

;;; Adesh Package Manifest (ADL) Mode

(defvar adl-mode-syntax-table
  (let ((table (make-syntax-table)))
    ;; // and # line comments, /* */ block comments
    (modify-syntax-entry ?/ ". 124b" table)
    (modify-syntax-entry ?* ". 23" table)
    (modify-syntax-entry ?# "<" table)
    (modify-syntax-entry ?\n ">" table)
    ;; Strings
    (modify-syntax-entry ?\" "\"" table)
    ;; Extra characters in symbols
    (modify-syntax-entry ?_ "w" table)
    (modify-syntax-entry ?- "w" table)
    table)
  "Syntax table for `adl-mode'.")

(defconst adl-section-keywords
  '("project" "compiler" "dependencies" "scripts" "workspace"))

(defconst adl-lock-keywords
  '("lock" "confidential"))

(defconst adl-decl-keywords
  '("let" "const" "import" "if" "else"))

(defconst adl-typed-value-keywords
  '("path" "url" "duration" "version"))

(defvar adl-font-lock-keywords
  `((,(regexp-opt adl-section-keywords 'words) . font-lock-type-face)
    (,(regexp-opt adl-lock-keywords 'words) . font-lock-keyword-face)
    (,(regexp-opt adl-decl-keywords 'words) . font-lock-keyword-face)
    (,(regexp-opt adl-typed-value-keywords 'words) . font-lock-builtin-face)
    ;; Section headers [section]
    ("^\\s-*\\[\\([a-zA-Z_-]+\\)\\]" 1 font-lock-preprocessor-face)
    ;; Boolean and null
    ("\\b\\(true\\|false\\|null\\)\\b" . font-lock-constant-face)
    ;; Version requirements
    ("\\(?:\\^\\|~\\|>=\\|<=\\|>\\|<\\|=\\)?\\s-*[0-9]+\\.[0-9]+\\.[0-9]+" . font-lock-constant-face)
    ;; Strings
    ("\"[^\"]*\"" . font-lock-string-face)
    ;; Numbers
    ("\\b-?[0-9]+\\(\\.[0-9]+\\)?\\([eE][+-]?[0-9]+\\)?\\b" . font-lock-constant-face)
    ;; Property keys (key =)
    ("^\\s-*\\([a-zA-Z_][a-zA-Z0-9_-]*\\)\\s-*=" 1 font-lock-variable-name-face)
    ;; Object keys (key =)
    ("{\\s-*\\([a-zA-Z_][a-zA-Z0-9_-]*\\)\\s-*=" 1 font-lock-variable-name-face))
  "Font lock keywords for `adl-mode'.")

;;;###autoload
(define-derived-mode adl-mode prog-mode "ADL"
  "Major mode for editing Adesh Package Manifest (ADL) files.

ADL is the configuration format used by the Adesh package manager.
Files include `adesh.adl' (project manifest) and `adesh.lock.adl' (lockfile).

This mode provides syntax highlighting for sections, key-value pairs,
version requirements, strings, and comments.

\\{adl-mode-map}"
  :syntax-table adl-mode-syntax-table
  (setq-local comment-start "//")
  (setq-local comment-end "")
  (setq-local comment-start-skip "//+\\s-*")
  (setq-local comment-multi-line t)
  (setq-local font-lock-defaults '(adl-font-lock-keywords))
  (setq-local indent-tabs-mode nil)
  (setq-local tab-width 2)
  (setq-local indent-line-function 'adl-indent-line)
  (setq-local require-final-newline t)
  (setq-local imenu-generic-expression
        `(("Sections" "^\\s-*\\[\\([a-zA-Z_-]+\\)\\]" 1)
          ("Lock Block" "^\\s-*\\(lock\\)\\s-*{" 1)
          ("Scripts" "^\\s-*\\(const\\|let\\)\\s-+\\([a-zA-Z_][a-zA-Z0-9_]*\\)" 2))))

(defun adl-indent-line ()
  "Indent the current line for ADL mode."
  (interactive)
  (adesh--indent-to-depth tab-width))

;;;###autoload
(add-to-list 'auto-mode-alist '("\\.adl\\'" . adl-mode))

;; Debugging with dape
(defvar adesh-executable "adesh"
  "The compiler, which is the debug adapter as well.")

(defvar dape-configs)
(with-eval-after-load 'dape
  (add-to-list 'dape-configs
               `(adesh
                 modes (adesh-mode)
                 command ,adesh-executable
                 command-args ("debug-adapter")
                 :type "adesh"
                 :request "launch"
                 :program dape-buffer-default)))

(provide 'adesh-mode)
;;; adesh-mode.el ends here
