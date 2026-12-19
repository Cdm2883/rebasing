import { useEffect, useState } from "react";
import { create } from "zustand";
import { registerActions } from "@/platform/actions";
import { choosePath } from "@/platform/choosePath";
import { call, commands, isCancelled, nextRequestId, onIdeEvent, type RequestId } from "@/platform/ipc";
import { tx } from "@/platform/i18n";
import { ipcPath } from "@/platform/paths";
import { useProject } from "@/platform/project";
import {
  getLibrarySourceOrigin,
  invalidateLibrarySourceOriginsForJar,
  requestLibrarySourceOrigin,
  sourceOriginBinaryJar,
  useLibrarySourceOrigin,
} from "@/platform/libraryOrigin";
import { invalidateVirtualDocument, invalidateVirtualDocuments } from "@/platform/virtualDocs";
import { maybeEditorService, notifications } from "@/workbench/contributions";

interface SourceState {
  request?: RequestId;
  message?: string;
}

const useSourceState = create<Record<string, SourceState>>(() => ({}));

async function retrieve(path: string, choose: boolean) {
  if (useSourceState.getState()[path]?.request !== undefined) return;
  const editor = maybeEditorService();
  const project = useProject.getState().project;
  if (!editor || !project) return;
  const cursor = editor.activeCursor();
  const pos = cursor?.path === path ? { line: cursor.line, col: cursor.col } : { line: 0, col: 0 };
  const request = nextRequestId();
  useSourceState.setState({ [path]: { request } });
  try {
    let sources: string | null = null;
    if (choose) {
      const selected = await choosePath({
        directory: false,
        title: tx("Choose Sources…"),
        filters: [{ name: tx("Source archives"), extensions: ["jar", "zip"] }],
      });
      if (typeof selected !== "string") return;
      sources = selected;
    }
    if (useProject.getState().project !== project) return;
    const off = useProject.subscribe((state) => {
      if (state.project !== project) void commands.cancelRequest(request);
    });
    try {
      const prevOrigin = getLibrarySourceOrigin(path);
      const jar = prevOrigin ? sourceOriginBinaryJar(prevOrigin) : null;
      void request; void pos; void sources;
      const location = null;
      if (!location) {
        useSourceState.setState({ [path]: { message: "Sources not found" } });
        return;
      }
    } finally {
      off();
    }
  } catch (error) {
    if (!isCancelled(error) && useProject.getState().project === project) {
      useSourceState.setState({ [path]: { message: "Cannot load library sources" } });
      notifications().notify({
        level: "error",
        title: "Cannot load library sources",
        body: String(error),
        group: "lsp",
      });
    }
  } finally {
    if (useSourceState.getState()[path]?.request === request) useSourceState.setState({ [path]: {} });
  }
}

export function registerLibrarySourcesActions(): () => void {
  const path = (arg: unknown) => (typeof arg === "string" ? arg : maybeEditorService()?.activePath());
  const clear = () => {
    for (const state of Object.values(useSourceState.getState())) {
      if (state.request !== undefined) void commands.cancelRequest(state.request);
    }
    useSourceState.setState({}, true);
  };
  const offProject = useProject.subscribe((state, previous) => {
    if (state.project !== previous.project) clear();
  });
  // A reload may have replaced a library jar in place (a SNAPSHOT installed again): reopened
  // classes fetch their contents again (the backend refreshes the open ones).
  const offRoots = onIdeEvent("projectRootsChanged", () => invalidateVirtualDocuments());
  const offActions = registerActions([
    {
      id: "editor.downloadSources",
      title: "Download Sources",
      category: "Code",
      hidden: true,
      run: ({ arg }) => {
        const p = path(arg);
        return p ? retrieve(p, false) : undefined;
      },
    },
    {
      id: "editor.chooseSources",
      title: "Choose Sources…",
      category: "Code",
      hidden: true,
      run: ({ arg }) => {
        const p = path(arg);
        return p ? retrieve(p, true) : undefined;
      },
    },
    {
      id: "editor.cancelSourceDownload",
      title: "Cancel",
      category: "Code",
      hidden: true,
      run: async ({ arg }) => {
        const p = path(arg);
        const request = p ? useSourceState.getState()[p]?.request : undefined;
        if (request !== undefined) await commands.cancelRequest(request);
      },
    },
  ]);
  return () => {
    offActions();
    offProject();
    offRoots();
    clear();
  };
}

export function useLibrarySources(path: string, decompiled: boolean) {
  const state = useSourceState((s) => s[path]);
  const project = useProject((s) => s.project);
  const [support, setSupport] = useState<{ path: string; project: typeof project; download: boolean } | null>(null);
  const isVirtualJar = path.startsWith("jdt:") || path.startsWith("jar:");
  const origin = useLibrarySourceOrigin(path, decompiled && !isVirtualJar);
  const materializedJar = !!(origin?.decompiled && sourceOriginBinaryJar(origin));
  const choose = decompiled && !!project?.trusted && (isVirtualJar || materializedJar);
  useEffect(() => {
    // Downloading library sources relied on language-server support, which is
    // not part of this Git client.
    setSupport(null);
  }, [path, choose, project]);
  const download = choose && support?.path === path && support.project === project && support.download;
  return { download, choose, busy: state?.request !== undefined, message: state?.message };
}
