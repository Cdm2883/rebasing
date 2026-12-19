/** Markdown editor layout per editor tab: Editor only / Editor and Preview / Preview only. */
import type { MarkdownDefaultViewMode } from "@/bindings";
import { currentMarkdownDefaultViewMode, useMarkdownDefaultViewMode } from "@/platform/languageSettings";
import { createLayoutModes, type LayoutMode, type LayoutModesState } from "../layoutModes";

const markdown = createLayoutModes<LayoutMode>("openidea.markdown.defaultMode", ["editor", "split", "preview"]);

/** Tabs auto-pinned on mount rather than explicitly switched by the user. */
const autoPinnedTabs = new Set<string>();

/** Settings may still hold the removed Live Preview mode: open those tabs in Editor and Preview. */
function defaultMode(mode: MarkdownDefaultViewMode): LayoutMode {
  return mode === "editor" || mode === "preview" || mode === "split" ? mode : "split";
}

/**
 * Resolves a Markdown tab's layout mode. When `defaultViewMode` is a fixed mode (e.g. `"preview"`),
 * newly opened or restored tabs always use that mode regardless of `localStorage`/last-used fallback,
 * while still allowing the user to switch modes on an already-open tab.
 */
export function resolveMarkdownMode(
  s: LayoutModesState<LayoutMode>,
  tabId: string,
  defaultViewMode: MarkdownDefaultViewMode,
): LayoutMode {
  const explicit = tabId in s.byTab && (defaultViewMode === "remember" || !autoPinnedTabs.has(tabId));
  const fallback = defaultViewMode === "remember" ? s.fallback : defaultMode(defaultViewMode);
  return explicit ? s.byTab[tabId]! : fallback;
}

export const useMarkdownModes = markdown.useModes;

export function useMarkdownMode(tabId: string): LayoutMode {
  const defaultViewMode = useMarkdownDefaultViewMode();
  return useMarkdownModes((s) => resolveMarkdownMode(s, tabId, defaultViewMode));
}

export function useMarkdownSourceHidden(tabId: string): boolean {
  const defaultViewMode = useMarkdownDefaultViewMode();
  return useMarkdownModes((s) => resolveMarkdownMode(s, tabId, defaultViewMode) === "preview");
}

export function pinMarkdownMode(tabId: string): void {
  const defaultViewMode = currentMarkdownDefaultViewMode();
  if (useMarkdownModes.getState().byTab[tabId]) return;
  if (defaultViewMode !== "remember") return;
  autoPinnedTabs.add(tabId);
  useMarkdownModes.setState((s) => ({ byTab: { ...s.byTab, [tabId]: s.fallback } }));
}

export function setMarkdownMode(tabId: string, mode: LayoutMode): void {
  autoPinnedTabs.delete(tabId);
  markdown.set(tabId, mode);
}

/** Drops per-tab overrides when a Markdown tab closes so reopening honors a fixed `defaultViewMode`. */
export function releaseMarkdownMode(tabId: string): void {
  autoPinnedTabs.delete(tabId);
  const defaultViewMode = currentMarkdownDefaultViewMode();
  if (defaultViewMode === "remember") return;
  if (!(tabId in useMarkdownModes.getState().byTab)) return;
  useMarkdownModes.setState((s) => {
    const next = { ...s.byTab };
    delete next[tabId];
    return { byTab: next };
  });
}
