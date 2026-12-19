/** State of the React popups the editor opens (rendered by `Popups.tsx`). */
import { create } from "zustand";
import type { EditorView } from "@codemirror/view";

export interface PopupPoint {
  x: number;
  y: number;
}

export interface ListPopupItem {
  id: string;
  label: string;
  section?: { id: string; label?: string };
  detail?: string;
  leadingDetail?: string;
  preview?: string;
  icon?: string;
  symbol?: string;
  emphasis?: boolean;
  disabled?: string | null;
  shortcut?: string;
  location?: { path: string; line: number };
  run: () => void | Promise<void>;
}

export type LspPopup =
  | {
      kind: "filePreview";
      path: string;
      anchor: PopupPoint;
    }
  | {
      kind: "list";
      anchor: PopupPoint | "center";
      title: string;
      items: ListPopupItem[];
      layout?: "copyPath";
      numbered?: boolean;
      compact?: boolean;
      busy?: boolean;
      pin?: { label: string; run: () => void };
      onClose?: () => void;
    };

interface PopupState {
  popup: LspPopup | null;
  seq: number;
}

export const useLspPopup = create<PopupState>(() => ({ popup: null, seq: 0 }));

export function openPopup(popup: LspPopup) {
  const previous = useLspPopup.getState().popup;
  useLspPopup.setState((s) => ({ popup, seq: s.seq + 1 }));
  if (previous && previous !== popup && previous.kind === "list") previous.onClose?.();
}

export function closePopup() {
  const previous = useLspPopup.getState().popup;
  useLspPopup.setState({ popup: null });
  if (previous?.kind === "list") previous.onClose?.();
}

export function closeFilePreview() {
  if (useLspPopup.getState().popup?.kind === "filePreview") closePopup();
}

export function updatePopup<K extends LspPopup["kind"]>(kind: K, patch: Partial<Extract<LspPopup, { kind: K }>>): void {
  const current = useLspPopup.getState().popup;
  if (current?.kind !== kind) return;
  useLspPopup.setState({ popup: { ...current, ...patch } as LspPopup });
}

export function caretAnchor(view: EditorView, pos: number, side: "below" | "above" = "below"): PopupPoint {
  const c = view.coordsAtPos(pos) ?? view.coordsAtPos(pos, -1);
  if (c) return { x: c.left, y: side === "below" ? c.bottom : c.top };
  const r = view.dom.getBoundingClientRect();
  return { x: r.left + 40, y: r.top + 40 };
}
