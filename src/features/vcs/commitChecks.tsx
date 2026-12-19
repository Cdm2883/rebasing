/**
 * Commit checks (Settings › Version Control › Commit / Git): the checks
 * registered through `commitCheckRegistry` (Analyze code, Check TODO) and the
 * Git warnings (detached HEAD / rebase, file names, large files, CRLF line
 * separators). Before-commit code modifications relied on language servers,
 * which are not part of this Git client.
 */
import type { ReactNode } from "react";
import type { FileStatus, TextEdit } from "@/bindings";
import { call, commands, isTauri, nextRequestId } from "@/platform/ipc";
import { openExternalUrl } from "@/platform/openUrl";
import { workflowSettings } from "@/platform/workflowSettings";
import { addedThenDeleted } from "./changes";
import { problemCounts } from "./commitAnalysis";
import { baseName, effectiveKind, relTo, repoLabel, rootOf, stripSlash } from "./model";
import { useVcs } from "./store";
import { commitTodoRules, todoCheckResult, todosForCommit } from "./commitTodo";
import type { CommitCheck, CommitCheckContext, CommitFix } from "./commitCheckRegistry";
import { getCommitChecks, registerCommitCheck } from "./commitCheckRegistry";
import { tx } from "@/platform/i18n";

export interface PartialCommitModification {
  path: string;
  prepared: { before: string; text: string };
  workingBefore: string;
  workingEdits: TextEdit[];
}

export async function syncCommitEdits(path: string, before: string, edits: TextEdit[], isCurrent: () => boolean) {
  const doc = await call(commands.docOpen(path));
  try {
    if (doc.large || doc.readOnly || !isCurrent()) return;
    const snapshot = await call(commands.docSnapshot(doc.id));
    if (snapshot.dirty || snapshot.text !== before || !isCurrent()) return;
    await call(commands.applyWorkspaceEdit({ files: [{ kind: "edit", path, edits, version: snapshot.version }] }));
    await call(commands.docAutosave(doc.id));
  } finally {
    void commands.docClose(doc.id);
  }
}

/** Before-commit code modifications (reformat, cleanup, Ruff) are not available without language servers. */
export async function runCommitModifications(
  _included: readonly FileStatus[],
  _selection: CommitCheckContext["selection"],
): Promise<PartialCommitModification[]> {
  return [];
}

/** Before-commit snapshot modifications (reformat, cleanup, Ruff) are not available without language servers. */
export async function prepareSnapshotModifications(
  _file: FileStatus,
  _before: string,
  _mods: { reformat: boolean; optimizeImports: boolean; cleanup: boolean; ruffFix: boolean },
  _isCurrent: () => boolean,
): Promise<undefined> {
  return undefined;
}

// ---------------------------------------------------------------------------
// Problems

/**
 * A before-commit problem, shown in the commit panel (as IDEA). Errors hold the
 * commit back while the Commit button turns into "Commit Anyway"; warnings are
 * shown without stopping it.
 */
export interface CommitProblem {
  title: string;
  text: ReactNode;
  /** "Review" / "Show details" link. */
  details?: CommitFix;
}

// ---------------------------------------------------------------------------
// Git: names invalid on Windows, large files

const WINDOWS_RESERVED = new Set(
  ["CON", "PRN", "AUX", "NUL"].concat([1, 2, 3, 4, 5, 6, 7, 8, 9].flatMap((n) => [`COM${n}`, `LPT${n}`])),
);
// eslint-disable-next-line no-control-regex
const WINDOWS_INVALID = /[<>:"\\|?*\u0000-\u001f]/;

/** The first path segment below `root` that Windows rejects (IDEA's GitFileNameCheckinHandler). */
export function badFileName(
  paths: readonly string[],
  root: string,
): { name: string; kind: "reserved" | "char" } | null {
  for (const p of paths) {
    for (const name of relTo(root, p).split("/")) {
      const dot = name.lastIndexOf(".");
      const stem = dot > 0 ? name.slice(0, dot) : name;
      if (WINDOWS_RESERVED.has(stem.toUpperCase())) return { name, kind: "reserved" };
      if (WINDOWS_INVALID.test(name)) return { name, kind: "char" };
    }
  }
  return null;
}

async function commitRepoFiles(ctx: CommitCheckContext) {
  const { repositories } = await ctx.selection();
  const roots = useVcs.getState().roots;
  const paths = ctx.included.map(({ path }) => stripSlash(path));
  return repositories.map(({ root, options }) => ({
    root,
    options,
    paths: paths.filter((path) => (rootOf(path, roots) ?? (repositories.length === 1 ? root : null)) === root),
  }));
}

async function commitHeadProblem(ctx: CommitCheckContext) {
  if (!ctx.settings.git.warnDetachedHead) return null;
  const { repositories } = await ctx.selection();
  const { heads, operations } = useVcs.getState();
  for (const { root } of repositories) {
    const head = heads[root];
    if (head?.headCommit && !head.head && !head.interactiveRebase) {
      return { name: repoLabel(root, ctx.root), rebase: operations[root] === "rebase" };
    }
  }
  return null;
}

// ---------------------------------------------------------------------------
// Built-in checks, in the order they are reported

/** Every built-in check stops the commit (Commit Anyway goes on), as before the registry. */
const builtinChecks: readonly CommitCheck[] = [
  {
    id: "vcs.rebase",
    title: "Commit during rebase",
    order: 10,
    run: async (ctx) => {
      const problem = await commitHeadProblem(ctx);
      if (!problem?.rebase) return null;
      return {
        severity: "error",
        text: tx`A rebase is in progress in ${problem.name}. A commit created during this rebase may be lost.`,
        fix: { label: "More about Git rebase", run: () => openExternalUrl("https://git-scm.com/docs/git-rebase") },
      };
    },
  },
  {
    id: "vcs.detachedHead",
    title: "Commit in detached HEAD",
    order: 11,
    run: async (ctx) => {
      const problem = await commitHeadProblem(ctx);
      if (!problem || problem.rebase) return null;
      return {
        severity: "error",
        text: tx`${problem.name} is in detached HEAD. Create a branch to keep new commits.`,
        fix: {
          label: "More about detached HEAD",
          run: () => openExternalUrl("https://git-scm.com/docs/git-checkout#_detached_head"),
        },
      };
    },
  },
  {
    id: "vcs.fileNames",
    title: "File names",
    order: 20,
    run: (ctx) => {
      if (!ctx.settings.git.warnBadFileNames) return null;
      // New paths only: a name already in the repository is not this commit's problem.
      const kinds = new Map(ctx.status.map((f) => [stripSlash(f.path), effectiveKind(f)]));
      const added = ctx.existing.filter((p) => ["added", "untracked", "renamed"].includes(kinds.get(p) ?? ""));
      const bad = badFileName(added, ctx.root);
      if (!bad) return null;
      return {
        severity: "error",
        text:
          bad.kind === "reserved"
            ? tx`Some files use reserved names that are not allowed on Windows: '${bad.name}'. If you commit, it will not be possible to check out the Git repository on Windows.`
            : tx`Some of the file names contain characters that are not allowed on Windows: '${bad.name}'. If you commit, it might not be possible to check out the Git repository on Windows.`,
      };
    },
  },
  {
    id: "vcs.largeFiles",
    title: "Large files",
    order: 30,
    run: async (ctx) => {
      if (!ctx.settings.git.warnLargeFiles || !ctx.included.length) return null;
      const limit = ctx.settings.git.largeFileMb * 1024 * 1024;
      const large = (
        await Promise.all(
          (await commitRepoFiles(ctx)).map(({ root, paths, options }) =>
            call(commands.vcsCommitLargeFiles(root, paths, options, limit, nextRequestId())).catch(() => []),
          ),
        )
      ).flat();
      if (!large.length) return null;
      const mb = Math.floor(large.reduce((n, f) => n + f.size, 0) / (1024 * 1024));
      return {
        severity: "error",
        text:
          large.length === 1
            ? tx`You are about to commit a large file into the repository: ${baseName(large[0]!.path)} (${mb} MB). It is not recommended to store large files in a Git repository. Consider using Git LFS.`
            : tx`You are about to commit ${large.length} large files into the repository with the total size of ${mb} MB. It is not recommended to store large files in a Git repository. Consider using Git LFS.`,
      };
    },
  },
  {
    id: "vcs.todo",
    title: "TODO",
    order: 50,
    run: async (ctx) => {
      if (!ctx.settings.commit.checkTodo || !isTauri() || !ctx.included.length) return null;
      const rules = commitTodoRules();
      const selection = await ctx.selection();
      const subject = selection.message.trim().split(/\r?\n/, 1)[0] ?? "";
      return todoCheckResult(await todosForCommit(ctx.included, selection, rules), subject);
    },
  },
  {
    id: "vcs.crlf",
    title: "Line separators",
    order: 60,
    run: async (ctx) => {
      if (!ctx.settings.git.warnCrlf || !ctx.included.length) return null;
      const crlf = (
        await Promise.all(
          (await commitRepoFiles(ctx)).map(({ root, paths, options }) =>
            call(commands.vcsCommitCrlfPaths(root, paths, options, nextRequestId())).catch(() => []),
          ),
        )
      ).flat();
      if (!crlf.length) return null;
      const crlfNames = crlf.slice(0, 5).map(baseName).join(", ") + (crlf.length > 5 ? ", …" : "");
      return {
        severity: "error",
        text: (
          <>
            {crlf.length === 1
              ? tx`${crlf.length} selected file has CRLF (${crlfNames}).`
              : tx`${crlf.length} selected files have CRLF (${crlfNames}).`}{" "}
            {tx("Convert to LF via the status bar or run")} <code>git config core.autocrlf input</code>.{" "}
            {tx("Re-stage if needed.")}
          </>
        ),
      };
    },
  },
];

/** Registers the built-in checks; called when the VCS feature activates. */
export function installCommitChecks(): () => void {
  const disposers = builtinChecks.map(registerCommitCheck);
  return () => disposers.reverse().forEach((dispose) => dispose());
}

// ---------------------------------------------------------------------------

/** What the before-commit pipeline found: the problems to show, and whether they hold the commit. */
export interface CommitCheckRun {
  problems: CommitProblem[];
  blocked: boolean;
  /** A blocked commit still has to run the checks that were deferred. */
  deferredAdvancedChecks?: true;
  /** Prepared edits for the same selection when the user chooses Commit Anyway. */
  partialModifications?: PartialCommitModification[];
}

const failureText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * Runs the registered checks for the files
 * about to be committed. `blocked` means a check reported an error (or could not
 * run): the commit waits for Commit Anyway; warnings are shown without stopping it.
 */
export async function runCommitChecks(
  included: readonly FileStatus[],
  amend: boolean,
  selection: CommitCheckContext["selection"],
  scope?: Partial<Pick<CommitCheckContext, "root" | "status">> & { advancedChecks?: "omit" | "only" },
): Promise<CommitCheckRun> {
  const { commit, git } = workflowSettings().vcs;
  const { root, status } = useVcs.getState();
  const ctx: CommitCheckContext = {
    existing: included
      .filter((f) => effectiveKind(f) !== "deleted" && !addedThenDeleted(f))
      .map((f) => stripSlash(f.path)),
    included,
    selection,
    amend,
    root: scope?.root ?? root ?? "",
    status: scope?.status ?? status,
    settings: { commit, git },
    diagnostics: problemCounts,
  };
  const problems: CommitProblem[] = [];
  let blocked = false;
  for (const check of getCommitChecks()) {
    const advanced = check.id === "vcs.analysis" || check.id === "vcs.todo" || check.id === "vcs.tests";
    if (scope?.advancedChecks && advanced !== (scope.advancedChecks === "only")) continue;
    try {
      // oxlint-disable-next-line no-await-in-loop -- checks run in registration order, share a blocked flag, and must rethrow AbortError to cancel the commit
      const result = await check.run(ctx);
      if (!result) continue;
      problems.push({ title: check.title, text: result.text, details: result.fix });
      if (result.severity === "error") blocked = true;
    } catch (e) {
      if (e instanceof DOMException && e.name === "AbortError") throw e;
      // A broken check must not break the commit: report it and let Commit Anyway go on.
      problems.push({ title: check.title, text: tx`The check could not run: ${failureText(e)}` });
      blocked = true;
    }
  }
  return { problems, blocked };
}
