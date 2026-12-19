import type { Diagnostic } from "@/bindings";
import { onIdeEvent } from "@/platform/ipc";
import type { CommitCheckContext, CommitCheckResult } from "./commitCheckRegistry";

// Diagnostics seen per file (Analyze code)
const diagnostics = new Map<string, Map<string, Diagnostic[]>>();
const analyzed = new Set<string>();
const waiters = new Set<() => void>();

export function installDiagnosticsTracking(): () => void {
  return onIdeEvent("diagnostics", (e) => {
    let sources = diagnostics.get(e.path);
    if (!sources) diagnostics.set(e.path, (sources = new Map()));
    if (e.items.length) sources.set(e.source, e.items);
    else sources.delete(e.source);
    analyzed.add(e.path);
    waiters.forEach((w) => w());
  });
}

export function problemCounts(paths: readonly string[]): { errors: number; warnings: number; files: number } {
  let errors = 0;
  let warnings = 0;
  let files = 0;
  for (const p of paths) {
    const items = [...(diagnostics.get(p)?.values() ?? [])].flat();
    const e = items.filter((d) => d.severity === "error").length;
    const w = items.filter((d) => d.severity === "warning").length;
    errors += e;
    warnings += w;
    if (e + w) files++;
  }
  return { errors, warnings, files };
}

/** Code analysis relied on language servers, which are not part of this Git client. */
export async function analyzeCommit(_ctx: CommitCheckContext): Promise<CommitCheckResult | null> {
  return null;
}

export async function analyzeCommittedChanges(
  _files: readonly unknown[],
  _signal: AbortSignal,
): Promise<CommitCheckResult | null> {
  return null;
}
