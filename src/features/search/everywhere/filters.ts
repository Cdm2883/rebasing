/**
 * Per-tab result filters of Search Everywhere: file types on Files and a file
 * mask on Text.
 */
import type { LanguageInfo } from "@/platform/ipc";
import type { TextSearchOptions } from "../find/store";
import type { SeTab } from "./model";

export interface SeFilters {
  /** Excluded language ids (Files). */
  files: { languages: string[] };
  /** Comma-separated globs (`*.ts, !*.test.*`); empty = every file. */
  text: { mask: string };
}

export type FilterTab = keyof SeFilters;

export const FILTER_TABS: readonly FilterTab[] = ["files", "text"];

export const isFilterTab = (tab: SeTab): tab is FilterTab => (FILTER_TABS as readonly string[]).includes(tab);

export const DEFAULT_FILTERS: SeFilters = {
  files: { languages: [] },
  text: { mask: "" },
};

const strings = (v: unknown): string[] =>
  Array.isArray(v) ? [...new Set(v.filter((x): x is string => typeof x === "string"))] : [];

/** Tolerates missing / malformed stored values (older or newer versions). */
export function sanitizeFilters(raw: unknown): SeFilters {
  const o = (raw && typeof raw === "object" ? raw : {}) as Record<string, Record<string, unknown> | undefined>;
  return {
    files: { languages: strings(o.files?.languages) },
    text: { mask: typeof o.text?.mask === "string" ? o.text.mask : "" },
  };
}

export function filterActive(filters: SeFilters, tab: SeTab): boolean {
  if (tab === "files") return filters.files.languages.length > 0;
  if (tab === "text") return !!filters.text.mask.trim();
  return false;
}

/** Extension (lower-case, without dot) → language id. */
export function extensionIndex(languages: readonly Pick<LanguageInfo, "id" | "extensions">[]): Map<string, string> {
  const m = new Map<string, string>();
  for (const l of languages) for (const e of l.extensions) if (!m.has(e.toLowerCase())) m.set(e.toLowerCase(), l.id);
  return m;
}

export function languageOf(path: string, byExt: ReadonlyMap<string, string>): string | null {
  const name = path.slice(path.lastIndexOf("/") + 1).toLowerCase();
  // Longest suffix first: `d.ts` before `ts`.
  for (let i = name.indexOf("."); i >= 0; i = name.indexOf(".", i + 1)) {
    const id = byExt.get(name.slice(i + 1));
    if (id) return id;
  }
  return null;
}

/** What the controller needs to apply a tab's filter. */
export interface ResolvedFilter {
  /** Language id of a path (null when unknown: never filtered out). */
  languageOf?: (path: string) => string | null;
  excludedLanguages?: readonly string[];
  /** Text tab: include globs. */
  mask?: string;
  /** Text tab: shared Find in Files matching options. */
  caseSensitive?: boolean;
  wholeWord?: boolean;
  isRegex?: boolean;
}

export function resolveFilter(
  filters: SeFilters,
  tab: SeTab,
  languageOfPath: ((path: string) => string | null) | undefined,
  textOptions?: TextSearchOptions,
): ResolvedFilter | null {
  if (tab === "text")
    return {
      mask: filters.text.mask.trim(),
      caseSensitive: textOptions?.caseSensitive ?? false,
      wholeWord: textOptions?.wholeWord ?? false,
      isRegex: textOptions?.isRegex ?? false,
    };
  if (!isFilterTab(tab) || !filterActive(filters, tab)) return null;
  if (tab === "files") return { languageOf: languageOfPath, excludedLanguages: filters.files.languages };
  return null;
}

/** Whether a result passes the file filter. */
export function passesFilter(f: ResolvedFilter, path: string): boolean {
  if (f.excludedLanguages?.length && f.languageOf) {
    const lang = f.languageOf(path);
    if (lang && f.excludedLanguages.includes(lang)) return false;
  }
  return true;
}
