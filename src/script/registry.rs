use std::sync::{Arc, LazyLock, OnceLock};

use macros_scheme::{
    Engine, FromSchemeVal, IntoSchemeVal, RegisterFn, SchemeError, SchemeResult, SchemeValue,
};
use ropey::Rope;

use crate::editor::StructuralOp;

use super::*;

/// The nullary commands: each Steel name pushes its variant and carries a
/// short one-line doc string for `(function-doc …)`, `describe`, `apropos`, and
/// the API reference. Shared by engine registration, `(command-list)`, and the
/// handle's fast-path table; built once.
pub(crate) fn nullary_commands() -> &'static [(&'static str, EditorCommand, &'static str)] {
    static COMMANDS: LazyLock<Vec<(&'static str, EditorCommand, &'static str)>> =
        LazyLock::new(build_nullary);
    &COMMANDS
}

fn build_nullary() -> Vec<(&'static str, EditorCommand, &'static str)> {
    use EditorCommand::*;
    let mut out = vec![
        (
            "forward-char",
            ForwardChar,
            "Move point forward one character.",
        ),
        (
            "backward-char",
            BackwardChar,
            "Move point backward one character.",
        ),
        ("next-line", NextLine, "Move point down one line."),
        ("previous-line", PreviousLine, "Move point up one line."),
        (
            "forward-word",
            ForwardWord,
            "Move point forward to the end of the next word.",
        ),
        (
            "forward-word-start",
            ForwardWordStart,
            "Move point forward to the start of the next word.",
        ),
        (
            "backward-word",
            BackwardWord,
            "Move point backward to the start of the previous word.",
        ),
        (
            "backward-word-start",
            BackwardWordStart,
            "Move point backward to the start of the previous word.",
        ),
        (
            "forward-word-end",
            ForwardWordEnd,
            "Move point forward to the end of the current or next word.",
        ),
        (
            "forward-bigword-start",
            ForwardBigwordStart,
            "Move point forward to the start of the next whitespace-delimited WORD.",
        ),
        (
            "backward-bigword-start",
            BackwardBigwordStart,
            "Move point backward to the start of the previous whitespace-delimited WORD.",
        ),
        (
            "forward-bigword-end",
            ForwardBigwordEnd,
            "Move point forward to the end of the next whitespace-delimited WORD.",
        ),
        (
            "indent-region",
            IndentRegion,
            "Indent the active region (or current line) by one level.",
        ),
        (
            "outdent-region",
            OutdentRegion,
            "Outdent the active region (or current line) by one level.",
        ),
        (
            "reindent-region",
            ReindentRegion,
            "Reindent the active region according to language rules.",
        ),
        (
            "json-pretty-print-buffer",
            JsonPrettyPrintBuffer,
            "Pretty-print the entire buffer as formatted JSON.",
        ),
        (
            "json-pretty-print",
            JsonPrettyPrintRegion,
            "Pretty-print the active region as formatted JSON.",
        ),
        (
            "move-beginning-of-line",
            BeginningOfLine,
            "Move point to the beginning of the current line.",
        ),
        (
            "move-end-of-line",
            EndOfLine,
            "Move point to the end of the current line.",
        ),
        (
            "beginning-of-buffer",
            BeginningOfBuffer,
            "Move point to the beginning of the buffer.",
        ),
        (
            "end-of-buffer",
            EndOfBuffer,
            "Move point to the end of the buffer.",
        ),
        (
            "set-mark",
            SetMark,
            "Set the mark at point and activate the region.",
        ),
        (
            "deactivate-mark",
            DeactivateMark,
            "Deactivate the active mark/region.",
        ),
        (
            "rectangle-mark-mode",
            RectangleMarkMode,
            "Toggle rectangular region selection mode.",
        ),
        (
            "exchange-point-and-mark",
            ExchangePointAndMark,
            "Swap point and mark.",
        ),
        (
            "mark-whole-buffer",
            MarkWholeBuffer,
            "Select the entire buffer as the active region.",
        ),
        (
            "narrow-to-defun",
            NarrowToDefun,
            "Restrict editing to the top-level definition around point.",
        ),
        (
            "widen",
            Widen,
            "Remove narrowing restrictions from the current buffer.",
        ),
        (
            "newline",
            Newline,
            "Insert a newline at point (with auto-indentation).",
        ),
        (
            "open-line",
            OpenLine,
            "Insert a newline after point without moving point.",
        ),
        (
            "indent-for-tab-command",
            IndentForTab,
            "Indent the current line or trigger completion according to context.",
        ),
        (
            "delete-char",
            DeleteChar,
            "Delete the character after point.",
        ),
        (
            "delete-backward-char",
            DeleteBackwardChar,
            "Delete the character before point.",
        ),
        (
            "transpose-chars",
            TransposeChars,
            "Swap the characters before and after point.",
        ),
        (
            "kill-line",
            KillLine,
            "Kill from point to the end of the line (or the newline if at EOL).",
        ),
        (
            "kill-word",
            KillWord,
            "Kill forward to the end of the next word.",
        ),
        (
            "backward-kill-word",
            BackwardKillWord,
            "Kill backward to the start of the previous word.",
        ),
        (
            "kill-region",
            KillRegion,
            "Kill the active region and copy it to the kill ring.",
        ),
        (
            "kill-ring-save",
            KillRingSave,
            "Copy the active region to the kill ring without deleting it.",
        ),
        (
            "yank",
            Yank,
            "Insert the most recent kill-ring entry at point.",
        ),
        (
            "yank-pop",
            YankPop,
            "Replace the previous yank with an older kill-ring entry.",
        ),
        (
            "clipboard-copy",
            ClipboardCopy,
            "Copy the active region to the system clipboard.",
        ),
        (
            "clipboard-cut",
            ClipboardCut,
            "Cut the active region to the system clipboard.",
        ),
        (
            "clipboard-paste",
            ClipboardPaste,
            "Paste text from the system clipboard at point.",
        ),
        ("undo", Undo, "Undo the most recent buffer edit."),
        ("redo", Redo, "Redo the most recently undone buffer edit."),
        (
            "scroll-up",
            ScrollUp,
            "Scroll the active window down by one page.",
        ),
        (
            "scroll-down",
            ScrollDown,
            "Scroll the active window up by one page.",
        ),
        (
            "recenter",
            Recenter,
            "Cycle centering the current line (middle, top, bottom) in the window.",
        ),
        (
            "keyboard-quit",
            KeyboardQuit,
            "Cancel the current prompt, prefix key, or active selection.",
        ),
        (
            "execute-extended-command",
            ExecuteExtendedCommand,
            "Prompt for a command name and execute it (M-x).",
        ),
        (
            "list-messages",
            ListMessages,
            "Switch to the *Messages* log buffer.",
        ),
        (
            "list-lsp-log",
            Lsp(LspCmd::ListLog),
            "Switch to the LSP server log buffer.",
        ),
        (
            "check-for-updates",
            CheckForUpdates,
            "Check for a newer Macros release.",
        ),
        (
            "eval-buffer",
            EvalBuffer,
            "Evaluate the current buffer as Steel Scheme.",
        ),
        (
            "eval-last-sexp",
            EvalLastSexp,
            "Evaluate the Steel S-expression immediately before point.",
        ),
        (
            "eval-defun",
            EvalDefun,
            "Evaluate the top-level Steel form around point.",
        ),
        (
            "forward-sexp",
            Structural(StructuralOp::ForwardSexp),
            "Move forward across one balanced S-expression.",
        ),
        (
            "backward-sexp",
            Structural(StructuralOp::BackwardSexp),
            "Move backward across one balanced S-expression.",
        ),
        (
            "up-list",
            Structural(StructuralOp::UpList),
            "Move forward out of one enclosing list.",
        ),
        (
            "backward-up-list",
            Structural(StructuralOp::BackwardUpList),
            "Move backward out of one enclosing list.",
        ),
        (
            "down-list",
            Structural(StructuralOp::DownList),
            "Move forward into the next nested list.",
        ),
        (
            "forward-list",
            Structural(StructuralOp::ForwardList),
            "Move forward across one parenthesized list.",
        ),
        (
            "backward-list",
            Structural(StructuralOp::BackwardList),
            "Move backward across one parenthesized list.",
        ),
        (
            "kill-sexp",
            Structural(StructuralOp::KillSexp),
            "Kill the balanced S-expression after point.",
        ),
        (
            "paredit-forward-slurp-sexp",
            Structural(StructuralOp::SlurpForward),
            "Extend the enclosing list to absorb the following S-expression.",
        ),
        (
            "paredit-forward-barf-sexp",
            Structural(StructuralOp::BarfForward),
            "Eject the last element out of the enclosing list.",
        ),
        (
            "paredit-raise-sexp",
            Structural(StructuralOp::Raise),
            "Replace the enclosing list with the S-expression at point.",
        ),
        (
            "paredit-splice-sexp",
            Structural(StructuralOp::Splice),
            "Remove the delimiters of the enclosing list.",
        ),
        (
            "paredit-wrap-round",
            Structural(StructuralOp::WrapRound),
            "Wrap the S-expression at point in parentheses.",
        ),
        (
            "eval-expression",
            EvalExpression,
            "Prompt for a Steel expression and evaluate it.",
        ),
        (
            "find-file",
            FindFile,
            "Prompt for a file path and open it in a buffer.",
        ),
        (
            "switch-buffer",
            SwitchBuffer,
            "Prompt to switch the active pane to another open buffer.",
        ),
        (
            "new-empty-buffer",
            NewEmptyBuffer,
            "Create and switch to a fresh empty [No Name] buffer in the active pane.",
        ),
        (
            "next-buffer",
            NextBuffer,
            "Switch to the next buffer in the active pane.",
        ),
        (
            "previous-buffer",
            PreviousBuffer,
            "Switch to the previous buffer in the active pane.",
        ),
        (
            "tab-group-new",
            NewTabGroup,
            "Create and switch to a new workspace tab group.",
        ),
        (
            "new-grid-buffer",
            NewGridBuffer,
            "Create and switch to a fresh empty spreadsheet grid buffer.",
        ),
        (
            "scratch",
            OpenScratchBuffer,
            "Switch to (or create) the *scratch* buffer.",
        ),
        (
            "tab-group-close",
            CloseTabGroup,
            "Close the active workspace tab group.",
        ),
        (
            "tab-group-next",
            NextTabGroup,
            "Switch to the next workspace tab group.",
        ),
        (
            "tab-group-previous",
            PreviousTabGroup,
            "Switch to the previous workspace tab group.",
        ),
        (
            "save-buffer",
            SaveBuffer,
            "Save the active buffer to its visited file.",
        ),
        (
            "save-some-buffers",
            SaveSomeBuffers,
            "Save modified file-visiting buffers.",
        ),
        (
            "revert-buffer",
            RevertBuffer,
            "Reload the active buffer from disk, discarding unsaved changes.",
        ),
        (
            "line-numbers-mode",
            ToggleLineNumbers,
            "Toggle line numbers in the gutter.",
        ),
        (
            "scroll-bar-mode",
            ToggleScrollBar,
            "Toggle the editor scrollbar.",
        ),
        (
            "mode-line-mode",
            ToggleModeLine,
            "Toggle the bottom mode line.",
        ),
        (
            "buffer-header-mode",
            ToggleBufferHeader,
            "Toggle the per-pane buffer header bar.",
        ),
        (
            "buffer-bevel-mode",
            ToggleBufferBevel,
            "Toggle rounded buffer card bevels.",
        ),
        (
            "toggle-mode-line-position",
            ToggleModeLinePosition,
            "Toggle cursor line/column position display in the mode line.",
        ),
        (
            "word-wrap-mode",
            ToggleWordWrap,
            "Toggle soft word wrapping.",
        ),
        (
            "magit-gutter-mode",
            ToggleGitGutter,
            "Toggle git diff indicators in the gutter.",
        ),
        (
            "magit-gutter-refresh",
            GitGutterRefresh,
            "Refresh git diff gutter indicators for the active buffer.",
        ),
        (
            "electric-pair-mode",
            ToggleElectricPair,
            "Toggle automatic insertion of matching delimiters.",
        ),
        (
            "snippet-next-field",
            SnippetNextField,
            "Jump to the next placeholder field in an active snippet.",
        ),
        (
            "snippet-prev-field",
            SnippetPrevField,
            "Jump to the previous placeholder field in an active snippet.",
        ),
        (
            "mc-add-cursor-below",
            McAddBelow,
            "Add a cursor on the line below the last cursor.",
        ),
        (
            "mc-add-cursor-above",
            McAddAbove,
            "Add a cursor on the line above the first cursor.",
        ),
        (
            "mc-mark-next-like-this",
            McMarkNext,
            "Add a cursor on the next occurrence of the selected text.",
        ),
        (
            "mc-clear",
            McClear,
            "Clear all extra cursors, keeping only the primary cursor.",
        ),
        (
            "kill-buffer",
            KillBuffer,
            "Kill the active buffer (prompting if modified).",
        ),
        (
            "mcp-server-info",
            McpServerInfo,
            "Display the local MCP server status, connection command, and request log.",
        ),
        (
            "server-edit",
            ServerEdit,
            "Finish editing the current macros --client buffer.",
        ),
        (
            "install-cli",
            InstallCli,
            "Install the 'macros' command on the user's PATH.",
        ),
        (
            "uninstall-cli",
            UninstallCli,
            "Remove the 'macros' command from the user's PATH.",
        ),
        (
            "kill-buffer-and-window",
            KillBufferAndWindow,
            "Kill the active buffer and close its pane.",
        ),
        (
            "read-only-mode",
            ToggleReadOnly,
            "Toggle read-only protection on the active buffer.",
        ),
        ("quit", Quit, "Quit the Macros editor."),
        (
            "lsp-find-definition",
            Lsp(LspCmd::Definition),
            "Jump to the LSP definition of the symbol at point.",
        ),
        (
            "lsp-find-declaration",
            Lsp(LspCmd::Declaration),
            "Jump to the LSP declaration of the symbol at point.",
        ),
        (
            "lsp-find-type-definition",
            Lsp(LspCmd::TypeDefinition),
            "Jump to the LSP type definition of the symbol at point.",
        ),
        (
            "lsp-find-implementation",
            Lsp(LspCmd::Implementation),
            "Jump to the LSP implementation of the symbol at point.",
        ),
        (
            "lsp-find-references",
            Lsp(LspCmd::References),
            "List all LSP references to the symbol at point.",
        ),
        (
            "lsp-hover",
            Lsp(LspCmd::Hover),
            "Show LSP hover documentation for the symbol at point.",
        ),
        (
            "lsp-signature-help",
            Lsp(LspCmd::SignatureHelp),
            "Show LSP function signature help at point.",
        ),
        (
            "lsp-document-symbols",
            Lsp(LspCmd::DocumentSymbols),
            "Browse LSP symbols in the current buffer.",
        ),
        (
            "lsp-code-action",
            Lsp(LspCmd::CodeAction),
            "List and apply LSP code actions at point.",
        ),
        (
            "lsp-format-buffer",
            Lsp(LspCmd::FormatBuffer),
            "Format the active buffer using its language server.",
        ),
        (
            "lsp-restart",
            Lsp(LspCmd::Restart),
            "Restart the language server for the active buffer.",
        ),
        (
            "lsp-call-hierarchy-incoming",
            Lsp(LspCmd::CallHierarchyIncoming),
            "Show incoming LSP call hierarchy for the symbol at point.",
        ),
        (
            "lsp-call-hierarchy-outgoing",
            Lsp(LspCmd::CallHierarchyOutgoing),
            "Show outgoing LSP call hierarchy for the symbol at point.",
        ),
        (
            "lsp-rename",
            Lsp(LspCmd::PrepareRename),
            "Rename the symbol at point across the workspace via LSP.",
        ),
        (
            "lsp-code-lens",
            Lsp(LspCmd::CodeLens),
            "Run an LSP code lens command in the current buffer.",
        ),
        (
            "lsp-xref-visit",
            Lsp(LspCmd::XrefVisit),
            "Visit the cross-reference entry on the current line.",
        ),
        (
            "lsp-apply-code-action",
            Lsp(LspCmd::ApplyCodeAction),
            "Apply the selected LSP code action.",
        ),
        (
            "xref-push-marker",
            XrefPushMarker,
            "Push the current buffer position onto the xref jump stack.",
        ),
        (
            "xref-pop-marker",
            XrefPopMarker,
            "Pop and jump back to the previous xref marker.",
        ),
        (
            "clear-overlay-faces",
            ClearOverlayFaces,
            "Remove all face overlays from the active buffer.",
        ),
        (
            "clear-overlay-hides",
            ClearOverlayHides,
            "Remove all hidden/fold overlays from the active buffer.",
        ),
        (
            "clear-line-suffixes",
            ClearLineSuffixes,
            "Remove all virtual line suffixes from the active buffer.",
        ),
        (
            "completion-at-point",
            CompletionAtPoint,
            "Trigger completion at point.",
        ),
        (
            "completion-next",
            CompletionNext,
            "Select the next completion candidate.",
        ),
        (
            "completion-previous",
            CompletionPrevious,
            "Select the previous completion candidate.",
        ),
        (
            "completion-accept",
            CompletionAccept,
            "Accept the selected completion candidate.",
        ),
        (
            "completion-abort",
            CompletionAbort,
            "Dismiss the active completion popup.",
        ),
        (
            "helm-M-x",
            HelmMx,
            "Open Helm fuzzy picker to run an interactive command.",
        ),
        ("helm-next", HelmNext, "Move to the next candidate in Helm."),
        (
            "helm-previous",
            HelmPrevious,
            "Move to the previous candidate in Helm.",
        ),
        (
            "helm-accept",
            HelmAccept,
            "Run the default action on the selected Helm candidate.",
        ),
        ("helm-abort", HelmAbort, "Close the active Helm session."),
        (
            "helm-actions",
            HelmActions,
            "Open the alternate-actions menu in Helm.",
        ),
        (
            "helm-mark",
            HelmToggleMark,
            "Toggle marking the current candidate in Helm.",
        ),
        (
            "enable-lsp",
            Lsp(LspCmd::Enable),
            "Start the configured language server for the active buffer.",
        ),
        (
            "macros-steel-mode",
            EnterMacrosSteel,
            "Switch the active buffer to Macros Steel mode.",
        ),
        ("helix-mode", HelixMode, "Enable Helix modal editing."),
        (
            "helix-disable",
            HelixDisable,
            "Disable Helix modal editing.",
        ),
        (
            "helix-normal-state",
            HelixNormalState,
            "Switch to Helix normal state.",
        ),
        ("evil-mode", EvilMode, "Enable Evil (Vim) modal editing."),
        (
            "evil-normal-state",
            EvilNormalState,
            "Switch to Evil normal state.",
        ),
        (
            "evil-insert-state",
            EvilInsertState,
            "Switch to Evil insert state.",
        ),
        (
            "evil-visual-state",
            EvilVisualState,
            "Switch to Evil characterwise visual state.",
        ),
        (
            "evil-visual-line-state",
            EvilVisualLineState,
            "Switch to Evil linewise visual state.",
        ),
        (
            "evil-visual-insert",
            EvilVisualInsert,
            "Insert at the start of each line in visual mode.",
        ),
        (
            "evil-visual-append",
            EvilVisualAppend,
            "Append at the end of each line in visual mode.",
        ),
        (
            "evil-visual-block-state",
            EvilVisualBlockState,
            "Switch to Evil blockwise visual state.",
        ),
        (
            "evil-block-insert",
            EvilBlockInsert,
            "Insert before each line of the visual block selection.",
        ),
        (
            "evil-block-append",
            EvilBlockAppend,
            "Append after each line of the visual block selection.",
        ),
        (
            "evil-block-delete",
            EvilBlockDelete,
            "Delete the visual block selection.",
        ),
        (
            "evil-block-change",
            EvilBlockChange,
            "Change the visual block selection.",
        ),
        (
            "evil-block-yank",
            EvilBlockYank,
            "Yank the visual block selection.",
        ),
        ("evil-disable", EvilDisable, "Disable Evil modal editing."),
        (
            "evil-scroll-down",
            EvilScrollDown,
            "Scroll half a page down (C-d).",
        ),
        (
            "evil-scroll-up",
            EvilScrollUp,
            "Scroll half a page up (C-u).",
        ),
        (
            "evil-search-forward",
            EvilSearchForward,
            "Start a forward Evil regex search (/).",
        ),
        (
            "evil-search-backward",
            EvilSearchBackward,
            "Start a backward Evil regex search (?).",
        ),
        (
            "evil-search-next",
            EvilSearchNext,
            "Jump to the next Evil search match (n).",
        ),
        (
            "evil-search-previous",
            EvilSearchPrevious,
            "Jump to the previous Evil search match (N).",
        ),
        (
            "evil-ex-command",
            EvilExCommand,
            "Open the Evil Ex command prompt (:).",
        ),
        (
            "evil-paste-after",
            EvilPasteAfter,
            "Paste register contents after point or below the current line (p).",
        ),
        (
            "evil-paste-before",
            EvilPasteBefore,
            "Paste register contents before point or above the current line (P).",
        ),
        (
            "evil-replace-char",
            EvilReplaceChar,
            "Replace the character at point with the next typed character (r).",
        ),
        (
            "evil-set-linewise",
            EvilSetLinewise,
            "Mark the pending Evil register/operator as linewise.",
        ),
        (
            "evil-set-charwise",
            EvilSetCharwise,
            "Mark the pending Evil register/operator as charwise.",
        ),
        (
            "count-repeat-step",
            CountRepeatStep,
            "Internal step for numeric count repetition.",
        ),
        (
            "replay-step",
            ReplayStep,
            "Internal step for dot-repeat replay.",
        ),
        (
            "evil-repeat",
            EvilRepeat,
            "Repeat the last Evil change (.).",
        ),
        (
            "evil-reselect-visual",
            EvilReselectVisual,
            "Reselect the previous visual selection (gv).",
        ),
        (
            "evil-jump-backward",
            EvilJumpBackward,
            "Jump to an older position in the Evil jump list (C-o).",
        ),
        (
            "evil-jump-forward",
            EvilJumpForward,
            "Jump to a newer position in the Evil jump list (C-i).",
        ),
        (
            "windmove-left",
            WindmoveLeft,
            "Move focus to the pane to the left.",
        ),
        (
            "windmove-down",
            WindmoveDown,
            "Move focus to the pane below.",
        ),
        ("windmove-up", WindmoveUp, "Move focus to the pane above."),
        (
            "windmove-right",
            WindmoveRight,
            "Move focus to the pane to the right.",
        ),
        (
            "previous-window-any-frame",
            PreviousWindow,
            "Move focus to the previous pane in cycle order.",
        ),
        (
            "evil-window-mru",
            LastWindow,
            "Move focus to the most recently used pane.",
        ),
        (
            "evil-window-top-left",
            TopLeftWindow,
            "Move focus to the top-left pane.",
        ),
        (
            "evil-window-bottom-right",
            BottomRightWindow,
            "Move focus to the bottom-right pane.",
        ),
        (
            "balance-windows",
            BalanceWindows,
            "Equalize the sizes of all split panes.",
        ),
        (
            "winner-undo",
            WinnerUndo,
            "Undo the last window layout change.",
        ),
        (
            "winner-redo",
            WinnerRedo,
            "Redo the last undone window layout change.",
        ),
        (
            "evil-window-set-height",
            MaximizeWindowHeight,
            "Maximize the height of the active pane.",
        ),
        (
            "evil-window-set-width",
            MaximizeWindowWidth,
            "Maximize the width of the active pane.",
        ),
        (
            "evil-window-move-far-left",
            MoveWindowFarLeft,
            "Move the active pane to the far left edge.",
        ),
        (
            "evil-window-move-very-bottom",
            MoveWindowFarDown,
            "Move the active pane to the very bottom edge.",
        ),
        (
            "evil-window-move-very-top",
            MoveWindowFarUp,
            "Move the active pane to the very top edge.",
        ),
        (
            "evil-window-move-far-right",
            MoveWindowFarRight,
            "Move the active pane to the far right edge.",
        ),
        (
            "evil-window-exchange",
            ExchangeWindow,
            "Swap the active pane's buffer with the next pane.",
        ),
        (
            "evil-window-rotate-downwards",
            RotateWindowsDown,
            "Rotate pane buffers downwards/right.",
        ),
        (
            "evil-window-rotate-upwards",
            RotateWindowsUp,
            "Rotate pane buffers upwards/left.",
        ),
        (
            "evil-window-new",
            NewWindowBelow,
            "Split the active pane horizontally and open a brand-new empty buffer below (:new).",
        ),
        (
            "evil-window-vnew",
            NewWindowRight,
            "Split the active pane vertically and open a brand-new empty buffer to the right (:vnew).",
        ),
        (
            "helix-paste-after",
            HelixPasteAfter,
            "Paste after the Helix selection.",
        ),
        (
            "helix-paste-before",
            HelixPasteBefore,
            "Paste before the Helix selection.",
        ),
        (
            "isearch-forward",
            IsearchForward,
            "Start incremental forward search (C-s).",
        ),
        (
            "isearch-backward",
            IsearchBackward,
            "Start incremental backward search (C-r).",
        ),
        (
            "split-window-below",
            SplitWindowBelow,
            "Split the active pane vertically, placing a new pane below (C-x 2).",
        ),
        (
            "split-window-right",
            SplitWindowRight,
            "Split the active pane horizontally, placing a new pane to the right (C-x 3).",
        ),
        (
            "split-window-terminal-right",
            SplitWindowTerminalRight,
            "Split the active pane to the right and open a fresh terminal.",
        ),
        (
            "split-window-terminal-below",
            SplitWindowTerminalBelow,
            "Split the active pane below and open a fresh terminal.",
        ),
        (
            "toggle-window-zoom",
            ToggleWindowZoom,
            "Toggle zooming the active pane to fill the tab group.",
        ),
        (
            "other-window",
            OtherWindow,
            "Move focus to the next pane in cycle order (C-x o).",
        ),
        (
            "delete-window",
            DeleteWindow,
            "Close the active pane (C-x 0).",
        ),
        (
            "delete-other-windows",
            DeleteOtherWindows,
            "Close all panes except the active one (C-x 1).",
        ),
        (
            "enlarge-window",
            EnlargeWindow,
            "Increase the active pane's height.",
        ),
        (
            "shrink-window",
            ShrinkWindow,
            "Decrease the active pane's height.",
        ),
        (
            "enlarge-window-horizontally",
            EnlargeWindowHorizontally,
            "Increase the active pane's width.",
        ),
        (
            "shrink-window-horizontally",
            ShrinkWindowHorizontally,
            "Decrease the active pane's width.",
        ),
        (
            "start-kbd-macro",
            StartKbdMacro,
            "Start recording a keyboard macro.",
        ),
        (
            "end-kbd-macro",
            EndKbdMacro,
            "Stop recording the current keyboard macro.",
        ),
        (
            "call-last-kbd-macro",
            CallLastKbdMacro,
            "Replay the last recorded keyboard macro.",
        ),
    ];
    // Grid buffer commands (scheme/grid.scm binds them) — one table so the
    // command set lives with the grid code.
    out.extend(
        sheets::grid::cmd::GRID_COMMANDS
            .iter()
            .map(|&(name, cmd)| (name, Grid(cmd.into()), "Grid buffer command.")),
    );
    // Hex buffer commands (scheme/hex.scm binds them).
    out.extend(
        crate::hexview::cmd::HEX_COMMANDS
            .iter()
            .map(|&(name, cmd)| (name, Hex(cmd), "Hex buffer command.")),
    );
    // Prose / writer buffer commands (scheme/prose.scm binds them).
    out.extend(
        crate::prose::cmd::PROSE_COMMANDS
            .iter()
            .map(|&(name, cmd)| (name, Prose(cmd), "Prose buffer command.")),
    );
    out.extend(
        crate::editor::EMACS_INPUT_COMMANDS
            .iter()
            .map(|&(name, cmd)| (name, EmacsInput(cmd), "Emacs input command.")),
    );
    out
}

/// Build the Steel engine and register every command/bridge function. Runs on
/// the engine thread (the engine is `!Send`).
pub(crate) fn build_engine(shared: &EngineShared) -> (Engine, Vec<String>) {
    let EngineShared { queue, .. } = shared;
    let mut engine = Engine::new();
    let mut names: Vec<String> = Vec::new();
    let mut api: Vec<ApiEntry> = Vec::new();
    // Filled once registration finishes; `api-reference` reads it lazily.
    let api_cell: Arc<OnceLock<Vec<ApiEntry>>> = Arc::new(OnceLock::new());
    let mut reg = Registrar {
        engine: &mut engine,
        names: &mut names,
        api: &mut api,
        section: Section::Commands,
    };
    for (name, command, _) in nullary_commands() {
        register_nullary(&mut reg, queue, name, command.clone());
    }
    prims::register_all(&mut reg, shared, &api_cell);
    // The unlocked authinfo.gpg store behind scheme/secrets.scm.
    reg.section(Section::Secrets);
    crate::authinfo::register(&mut reg, queue);
    let _ = api_cell.set(api);
    (engine, names)
}

/// Registers Steel functions into the engine while recording every registered
/// name. The global-name list (consumed by the built-in Steel LSP and the
/// minibuffer symbol completion via [`ScriptEngine::global_names`]) is thus
/// derived from registration itself and can never drift from it.
///
/// It also records each primitive's category (the current [`Registrar::section`])
/// and its argument/return types for the package-API reference ([`super::api`]).
pub(crate) struct Registrar<'a> {
    engine: &'a mut Engine,
    names: &'a mut Vec<String>,
    api: &'a mut Vec<ApiEntry>,
    section: Section,
}

impl Registrar<'_> {
    pub(crate) fn register_fn<M, F>(&mut self, name: &'static str, func: F)
    where
        F: RegisterFn<M>,
        M: 'static,
    {
        self.names.push(name.to_string());
        self.api.push(ApiEntry::from_marker(
            name,
            self.section,
            std::any::type_name::<M>(),
        ));
        self.engine.register_fn(name, func);
    }

    /// [`Self::register_fn`] for a closure that takes raw `SchemeValue`s and
    /// converts them itself: the API reference records `arg_types` (the types
    /// it converts to) rather than `SchemeValue`.
    fn register_fn_typed<M, F>(&mut self, name: &'static str, func: F, arg_types: &[&str])
    where
        F: RegisterFn<M>,
    {
        self.names.push(name.to_string());
        self.api
            .push(ApiEntry::with_types(name, self.section, arg_types, "()"));
        self.engine.register_fn(name, func);
    }

    /// File every following registration under `section` in the API reference.
    pub(crate) fn section(&mut self, section: Section) {
        self.section = section;
    }
}

/// Register a Scheme function `name` that, when called, enqueues a clone of `cmd`.
pub(crate) fn register_nullary(
    reg: &mut Registrar,
    queue: &Queue,
    name: &'static str,
    cmd: EditorCommand,
) {
    let q = queue.clone();
    reg.register_fn(name, move || q.push(cmd.clone()));
}

/// Convert one argument of a command primitive, rejecting negative integers
/// when an unsigned integer type is expected.
fn command_arg<T: FromSchemeVal + 'static>(val: &SchemeValue) -> SchemeResult<T> {
    use std::any::TypeId;
    let unsigned = [
        TypeId::of::<usize>(),
        TypeId::of::<u64>(),
        TypeId::of::<u32>(),
        TypeId::of::<u16>(),
        TypeId::of::<u8>(),
    ];
    if let SchemeValue::Int(n) = val
        && *n < 0
        && unsigned.contains(&TypeId::of::<T>())
    {
        return Err(SchemeError::ffi(format!(
            "expected a non-negative integer, found: {n}"
        )));
    }
    T::from_scheme_val(val)
}

/// Register a one-argument Scheme command: `name` enqueues the command built by
/// `make` from its argument. Collapses the `{ let q = queue.clone(); ... push }`
/// boilerplate for the many single-payload commands.
pub(crate) fn register_unary<T>(
    reg: &mut Registrar,
    queue: &Queue,
    name: &'static str,
    make: impl Fn(T) -> EditorCommand + Send + Sync + 'static,
) where
    T: FromSchemeVal + 'static,
{
    let q = queue.clone();
    reg.register_fn_typed(
        name,
        move |a: SchemeValue| -> SchemeResult<()> {
            q.push(make(command_arg(&a)?));
            Ok(())
        },
        &[std::any::type_name::<T>()],
    );
}

/// Register a two-argument Scheme command (see [`register_unary`]).
pub(crate) fn register_binary<T, U>(
    reg: &mut Registrar,
    queue: &Queue,
    name: &'static str,
    make: impl Fn(T, U) -> EditorCommand + Send + Sync + 'static,
) where
    T: FromSchemeVal + 'static,
    U: FromSchemeVal + 'static,
{
    let q = queue.clone();
    reg.register_fn_typed(
        name,
        move |a: SchemeValue, b: SchemeValue| -> SchemeResult<()> {
            q.push(make(command_arg(&a)?, command_arg(&b)?));
            Ok(())
        },
        &[std::any::type_name::<T>(), std::any::type_name::<U>()],
    );
}

/// Register a three-argument Scheme command (see [`register_unary`]).
pub(crate) fn register_ternary<T, U, V>(
    reg: &mut Registrar,
    queue: &Queue,
    name: &'static str,
    make: impl Fn(T, U, V) -> EditorCommand + Send + Sync + 'static,
) where
    T: FromSchemeVal + 'static,
    U: FromSchemeVal + 'static,
    V: FromSchemeVal + 'static,
{
    let q = queue.clone();
    reg.register_fn_typed(
        name,
        move |a: SchemeValue, b: SchemeValue, c: SchemeValue| -> SchemeResult<()> {
            q.push(make(command_arg(&a)?, command_arg(&b)?, command_arg(&c)?));
            Ok(())
        },
        &[
            std::any::type_name::<T>(),
            std::any::type_name::<U>(),
            std::any::type_name::<V>(),
        ],
    );
}

/// Register a nullary Scheme *read* bridge: `name` returns a value derived from
/// the editor's published snapshot. Collapses the repeated
/// `{ let shared = snapshot.clone(); engine.register_fn(name, move || …) }`
/// boilerplate for the many single-snapshot readers. `get` reads from the
/// lock-free `ArcSwap` snapshot guard and produces an owned value.
pub(crate) fn register_snapshot_read<T: IntoSchemeVal + 'static>(
    reg: &mut Registrar,
    snapshot: &SharedSnapshot,
    name: &'static str,
    get: impl Fn(&EditorSnapshot) -> T + Send + Sync + 'static,
) {
    let shared = snapshot.clone();
    reg.register_fn(name, move || get(&shared.load()));
}

/// Snap a byte index down to the nearest UTF-8 char boundary in `rope`, clamped
/// to its length. Slicing a `Rope` panics on a non-boundary index, so the
/// text-slicing bridges route caller-supplied offsets through this first — the
/// boundary safety the old `String`-slicing bridges did by hand.
pub(crate) fn snap_byte(rope: &Rope, byte: usize) -> usize {
    let byte = byte.min(rope.len_bytes());
    rope.char_to_byte(rope.byte_to_char(byte))
}
