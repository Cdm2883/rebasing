/** Edit › Paste from History and Code › Unwrap/Remove: the parts that need popups or the backend. */
import { readClipboardPlainText, writeClipboardText } from "@/platform/clipboard";
import type { EditorView } from "@codemirror/view";
import { executeAction } from "@/platform/actions";
import { tx } from "@/platform/i18n";
import { clipboardHistory, isLinewiseClipboardText, recordClipboard } from "./clipboardHistory";
import { openPasteHistory, type PasteMode } from "./view/PasteHistoryDialog";
import { dispatchPaste } from "./cm/clipboard";
import type { EditorSlot } from "./model/slot";

const hint = (text: string) => void executeAction("editor.showHint", { text });

export function pasteText(view: EditorView, text: string, mode: PasteMode = "normal") {
  if (view.state.readOnly) return;
  dispatchPaste(view, text, mode === "plain" ? "input.pastePlain" : "input.paste");
  view.focus();
}

/** ⇧⌘V: chooses an earlier copied text; the choice also becomes the clipboard's content. */
export function pasteFromHistory(view: EditorView) {
  const items = clipboardHistory();
  if (!items.length) {
    hint("Nothing to paste: the clipboard history is empty");
    return;
  }
  openPasteHistory(view, (text, linewise, mode) => {
    recordClipboard(text, linewise);
    void writeClipboardText(text).catch(() => {});
    pasteText(view, text, mode);
  });
}

/** Unwrap/Remove needs a tree-sitter structure service, which is not available. */
export async function unwrapAtCaret(_slot: EditorSlot) {
  hint("Unwrap/Remove is not available");
}

/**
 * Edit › Paste as Plain Text (⌥⇧⌘V): the clipboard text exactly as copied,
 * without Reformat on Paste (its filter only handles `input.paste`).
 */
export async function pasteAsPlainText(view: EditorView) {
  if (view.state.readOnly) return;
  let text: string;
  try {
    text = await readClipboardPlainText();
  } catch {
    hint("Cannot read the clipboard");
    return;
  }
  if (!text && !isLinewiseClipboardText(text)) return;
  dispatchPaste(view, text, "input.pastePlain");
  view.focus();
}
