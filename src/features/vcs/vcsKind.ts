/** Git is the only version control system the VCS feature supports. */
import type { VcsKind } from "@/bindings";
import type { Action } from "@/platform/actions";

export function gateByVcsKind(actions: Action[]): Action[] {
  return actions;
}

export function vcsIcon(_kind: VcsKind): null {
  return null;
}

export function vcsToolWindowTitle(_kind: VcsKind): string {
  return "Git";
}

export function showCommitInLogLabel(_kind: VcsKind): string {
  return "Show Commit in Git Log";
}

export function vcsToolWindowIcon(_kind: VcsKind): string {
  return "toolwindow-git";
}
